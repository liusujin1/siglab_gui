use super::check_cancel;
use crate::{filter, Error, Result};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::atomic::AtomicBool,
};

pub(super) const CHUNK: usize = 8192;

fn scratch_file() -> std::io::Result<File> {
    let Some(root) = std::env::var_os("T3_BUILD_CACHE").filter(|path| !path.is_empty()) else {
        return tempfile::tempfile();
    };
    let directory = PathBuf::from(root).join("build").join("vna").join("recording-filter");
    fs::create_dir_all(&directory)?;
    tempfile::tempfile_in(directory)
}

pub(super) fn read_rows(
    read: &mut impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>,
    start: u64,
    count: usize,
    channels: usize,
) -> Result<Vec<Vec<f64>>> {
    let mut rows = read(start, count)?;
    if rows.len() != channels || rows.iter().any(|row| row.len() > count) {
        return Err(Error::Invalid("连续记录频谱的通道长度不一致".into()));
    }
    // A source read can end at the recording's segment boundary.
    let mut received = rows.first().map_or(0, Vec::len);
    while received < count {
        if received == 0 || rows.iter().any(|row| row.len() != received) {
            return Err(Error::Invalid("连续记录提前结束或通道长度不一致".into()));
        }
        let more = read(start + received as u64, count - received)?;
        let len = more.first().map_or(0, Vec::len);
        if len == 0 || len > count - received || more.len() != channels
            || more.iter().any(|row| row.len() != len)
        {
            return Err(Error::Invalid("连续记录提前结束或通道长度不一致".into()));
        }
        for (row, more) in rows.iter_mut().zip(more) {
            row.extend(more);
        }
        received += len;
    }
    if rows.iter().any(|row| row.len() != count || row.iter().any(|value| !value.is_finite())) {
        return Err(Error::Invalid("连续记录的通道长度或采样值无效".into()));
    }
    Ok(rows)
}

fn disk_rows(file: &mut File, start: u64, count: usize, channels: usize) -> Result<Vec<Vec<f64>>> {
    let mut bytes = vec![0; count * channels * 8];
    file.seek(SeekFrom::Start(start * channels as u64 * 8))?;
    file.read_exact(&mut bytes)?;
    let mut rows = vec![Vec::with_capacity(count); channels];
    for frame in bytes.chunks_exact(channels * 8) {
        for (row, value) in rows.iter_mut().zip(frame.chunks_exact(8)) {
            row.push(f64::from_le_bytes(value.try_into().unwrap()));
        }
    }
    Ok(rows)
}

fn write_rows(file: &mut File, rows: &[Vec<f64>]) -> Result<()> {
    let count = rows[0].len();
    let mut bytes = Vec::with_capacity(count * rows.len() * 8);
    for sample in 0..count {
        for channel in rows {
            let value = channel[sample];
            if !value.is_finite() {
                return Err(Error::Invalid("连续记录滤波出现非有限值".into()));
            }
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    file.write_all(&bytes)?;
    Ok(())
}

pub(super) enum PreparedFilter {
    None,
    Detrend { center: f64, trends: Vec<(f64, f64)> },
    Disk(File),
}

fn remove_trends(rows: &mut [Vec<f64>], start: u64, center: f64, trends: &[(f64, f64)]) {
    for (row, &(mean, slope)) in rows.iter_mut().zip(trends) {
        for (index, value) in row.iter_mut().enumerate() {
            *value = *value - mean - slope * ((start + index as u64) as f64 - center);
        }
    }
}

impl PreparedFilter {
    pub(super) fn read(
        &mut self,
        read: &mut impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>,
        start: u64,
        count: usize,
        channels: usize,
    ) -> Result<Vec<Vec<f64>>> {
        match self {
            Self::None => read_rows(read, start, count, channels),
            Self::Detrend { center, trends } => {
                let mut rows = read_rows(read, start, count, channels)?;
                remove_trends(&mut rows, start, *center, trends);
                Ok(rows)
            }
            Self::Disk(file) => disk_rows(file, start, count, channels),
        }
    }
}

/// Applies one forward and one backward filter across the complete selection.
/// Only the intermediate samples go to disk. Padding and trim match `filter::apply`.
pub(super) fn prepare(
    plan: filter::FilterPlan,
    read: &mut impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>,
    count: u64,
    channels: usize,
    detrend: bool,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(u64),
) -> Result<PreparedFilter> {
    let center = (count - 1) as f64 / 2.;
    let variance = count as f64 * ((count as f64).powi(2) - 1.) / 12.;
    let mut trends = vec![(0., 0.); channels];
    for start in (0..count).step_by(CHUNK) {
        check_cancel(cancel)?;
        let size = (count - start).min(CHUNK as u64) as usize;
        let rows = read_rows(read, start, size, channels)?;
        for ((sum, covariance), row) in trends.iter_mut().zip(rows) {
            for (index, value) in row.into_iter().enumerate() {
                *sum += value;
                if detrend {
                    *covariance += ((start + index as u64) as f64 - center) * value;
                }
            }
        }
        progress(start + size as u64);
    }
    for (mean, slope) in &mut trends {
        *mean /= count as f64;
        *slope /= variance;
    }
    let Some(coefficients) = plan.coefficients else {
        return Ok(PreparedFilter::Detrend { center, trends });
    };
    let edge = 3 * coefficients.a.len().max(coefficients.b.len());
    let pad = plan.pad + edge;
    let endpoint = count.min((pad + 1) as u64) as usize;
    let mut head = read_rows(read, 0, endpoint, channels)?;
    let mut tail = read_rows(read, count - endpoint as u64, endpoint, channels)?;
    remove_trends(&mut head, 0, center, &trends);
    remove_trends(&mut tail, count - endpoint as u64, center, &trends);
    let mut leading = Vec::with_capacity(channels);
    let mut trailing = Vec::with_capacity(channels);
    for (first, last) in head.iter().zip(&tail) {
        let first = filter::odd_extension(first, plan.pad);
        let last = filter::odd_extension(last, plan.pad);
        let mut first = filter::odd_extension(&first, edge);
        let last = filter::odd_extension(&last, edge);
        first.truncate(pad);
        leading.push(first);
        trailing.push(last[last.len() - pad..].to_vec());
    }

    let mut file = scratch_file().map_err(|error| {
        Error::Invalid(format!("无法创建连续记录滤波临时文件：{error}"))
    })?;
    let state = filter::steady_state(&coefficients)?;
    let mut states: Vec<Vec<_>> = leading.iter().map(|row| state.iter().map(|v| v * row[0]).collect()).collect();
    for (row, initial) in leading.iter_mut().zip(&mut states) {
        filter::filter_in_place(row, &coefficients, initial);
    }
    for start in (0..count).step_by(CHUNK) {
        check_cancel(cancel)?;
        let size = (count - start).min(CHUNK as u64) as usize;
        let mut rows = read_rows(read, start, size, channels)?;
        remove_trends(&mut rows, start, center, &trends);
        for (row, initial) in rows.iter_mut().zip(&mut states) {
            filter::filter_in_place(row, &coefficients, initial);
        }
        write_rows(&mut file, &rows)?;
        progress(count + start + size as u64);
    }
    for (row, initial) in trailing.iter_mut().zip(&mut states) {
        filter::filter_in_place(row, &coefficients, initial);
        row.reverse();
        for (initial, value) in initial.iter_mut().zip(&state) {
            *initial = row[0] * value;
        }
        filter::filter_in_place(row, &coefficients, initial);
    }
    let mut end = count;
    while end > 0 {
        check_cancel(cancel)?;
        let start = end.saturating_sub(CHUNK as u64);
        let mut rows = disk_rows(&mut file, start, (end - start) as usize, channels)?;
        for (row, initial) in rows.iter_mut().zip(&mut states) {
            row.reverse();
            filter::filter_in_place(row, &coefficients, initial);
            row.reverse();
        }
        file.seek(SeekFrom::Start(start * channels as u64 * 8))?;
        write_rows(&mut file, &rows)?;
        progress(3 * count - start);
        end = start;
    }
    Ok(PreparedFilter::Disk(file))
}
