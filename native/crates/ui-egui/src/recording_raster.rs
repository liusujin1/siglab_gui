use std::{
    ops::Range,
    path::Path,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
};

use egui::{Color32, ColorImage};
use egui_plot::PlotBounds;
use vna_core::{Error, Result};
use vna_formats::recording::RecordingReader;

use crate::plot::plot_lines::covered_columns;

const BLOCK: usize = 16_384;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Axes {
    pub x_scale: f64,
    pub logs: [bool; 2],
}

impl Axes {
    pub fn time(self, x: f64) -> f64 {
        (if self.logs[0] { 10_f64.powf(x) } else { x }) / self.x_scale
    }

    fn x(self, time: f64) -> f64 {
        let x = time * self.x_scale;
        if self.logs[0] {
            x.log10()
        } else {
            x
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Trace {
    pub channel: usize,
    pub width: f64,
    pub lane: Option<(f64, f64)>,
    pub stroke: crate::plot::StrokeKind,
}

impl Trace {
    fn y(&self, value: f64, log: bool) -> f64 {
        let value = self
            .lane
            .map_or(value, |(center, scale)| center + value * scale);
        if log {
            value.log10()
        } else {
            value
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ChannelExtent {
    pub low: f64,
    pub high: f64,
    pub positive: f64,
}

pub(crate) struct RecordingInfo {
    rate: f64,
    origin: u64,
    source_channels: Vec<String>,
    start: u64,
    pub count: u64,
    channels: Vec<usize>,
    pub extents: Vec<ChannelExtent>,
}

impl RecordingInfo {
    pub fn time(&self, index: u64) -> f64 {
        (self.origin as f64 + index as f64) / self.rate
    }

    pub fn time_extent(&self, logarithmic: bool) -> [f64; 2] {
        [
            self.time(self.start + u64::from(logarithmic && self.origin == 0 && self.start == 0)),
            self.time(self.start + self.count - 1),
        ]
    }

    fn range(&self, view: View, axes: Axes) -> Range<u64> {
        let [left, right] = [view.bounds.min()[0], view.bounds.max()[0]];
        let margin = (right - left) / view.size[0] as f64;
        self.samples_between(axes.time(left - margin), axes.time(right + margin))
    }

    fn samples_between(&self, left: f64, right: f64) -> Range<u64> {
        let index = |time| time * self.rate - self.origin as f64;
        let limit = self.start + self.count;
        let start = (index(left).floor() as u64).clamp(self.start, limit);
        let end = (index(right).ceil() as u64)
            .saturating_add(1)
            .clamp(self.start, limit);
        start..end
    }

    fn check(&self, reader: &RecordingReader) -> Result<()> {
        if reader.sample_rate != self.rate
            || reader.sample_origin() != self.origin
            || reader.total_samples < self.start + self.count
            || reader.channels != self.source_channels
        {
            return Err(Error::Invalid(
                "记录采样信息已变化，请刷新数据后重新绘图".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct View {
    pub bounds: PlotBounds,
    pub size: [usize; 2],
}

pub(crate) struct Image {
    pub view: View,
    size: [usize; 2],
    masks: Vec<Vec<u64>>,
}

impl Image {
    pub fn size(&self) -> [usize; 2] {
        self.size
    }

    pub fn paint(&self, colors: &[Option<Color32>], size: [usize; 2]) -> ColorImage {
        let [width, height] = self.size;
        let mut image = ColorImage::new(size, Color32::TRANSPARENT);
        for (mask, color) in self.masks.iter().zip(colors) {
            let Some(color) = color else {
                continue;
            };
            for (word_index, &word) in mask.iter().enumerate() {
                let mut occupied = word;
                while occupied != 0 {
                    let bit = occupied.trailing_zeros() as usize;
                    let index = word_index * 64 + bit;
                    let [x, y] = [index / height, index % height];
                    let column = x * size[0] / width;
                    let row = y * size[1] / height;
                    image.pixels[row * size[0] + column] = *color;
                    occupied &= occupied - 1;
                }
            }
        }
        image
    }
}

#[derive(Clone)]
pub(crate) struct Sample {
    pub index: u64,
    pub channel: usize,
    pub time: f64,
    pub recording_time: vna_formats::recording::RecordingTime,
    pub value: f64,
    pub values: Vec<f64>,
}

pub(crate) fn read_extents(
    path: &Path,
    channels: &[String],
    range: Option<Range<u64>>,
    cancel: &AtomicBool,
    progress: &AtomicU32,
) -> Result<RecordingInfo> {
    let mut reader = RecordingReader::open_cancellable(path, cancel)?;
    let indices = channels
        .iter()
        .map(|name| {
            reader
                .channels
                .iter()
                .position(|channel| channel == name)
                .ok_or_else(|| Error::Invalid(format!("记录中找不到通道 {name}")))
        })
        .collect::<Result<Vec<_>>>()?;
    let range = range.unwrap_or(0..reader.total_samples);
    let count = range.end.saturating_sub(range.start);
    if indices.is_empty() || range.end > reader.total_samples || count < 2 {
        return Err(Error::Invalid(
            "完整时程至少需要一个通道和两个原始样本".into(),
        ));
    }
    let start = range.start;
    let mut extents = vec![
        ChannelExtent {
            low: f64::INFINITY,
            high: f64::NEG_INFINITY,
            positive: f64::INFINITY
        };
        indices.len()
    ];
    scan(&mut reader, range, cancel, |position, frame| {
        let rows = &frame.volts;
        for (&channel, extent) in indices.iter().zip(&mut extents) {
            for &value in &rows[channel] {
                extent.low = extent.low.min(value);
                extent.high = extent.high.max(value);
                if value > 0. {
                    extent.positive = extent.positive.min(value);
                }
            }
        }
        progress.store(
            ((position - start + rows[0].len() as u64) as f64 / count as f64 * 1000.) as u32,
            Ordering::Relaxed,
        );
    })?;
    Ok(RecordingInfo {
        rate: reader.sample_rate,
        origin: reader.sample_origin(),
        source_channels: reader.channels,
        start,
        count,
        channels: indices,
        extents,
    })
}

pub(crate) fn detail(
    path: &Path,
    info: &RecordingInfo,
    view: View,
    axes: Axes,
    traces: &[Trace],
    cancel: &AtomicBool,
    progress: &AtomicU32,
) -> Result<Image> {
    let mut reader = RecordingReader::open_cancellable(path, cancel)?;
    info.check(&reader)?;
    rasterize(&mut reader, info, view, axes, traces, cancel, |fraction| {
        progress.store((fraction * 1000.) as u32, Ordering::Relaxed);
    })
}

pub(crate) fn pick(
    path: &Path,
    info: &RecordingInfo,
    axes: Axes,
    traces: &[Trace],
    click: [f64; 2],
    units_per_pixel: [f64; 2],
    cancel: &AtomicBool,
) -> Result<Sample> {
    let mut reader = RecordingReader::open_cancellable(path, cancel)?;
    info.check(&reader)?;
    let [dx, dy] = units_per_pixel.map(f64::abs);
    let radius = 5. * dx;
    let target_time = axes.time(click[0]);
    let samples = info.samples_between(axes.time(click[0] - radius), axes.time(click[0] + radius));
    if samples.is_empty() {
        return Err(Error::Invalid("记录中找不到该样本".into()));
    }
    let score = |time: f64, trace: &Trace, value| {
        let x = (axes.x(time) - click[0]) / dx;
        let y = (trace.y(value, axes.logs[1]) - click[1]) / dy;
        x * x + y * y
    };
    // The shared analysis plot selects the curve at the nearest X, then snaps on it.
    let mut nearest = vec![(f64::INFINITY, f64::INFINITY); traces.len()];
    use vna_formats::recording::{sample_recording_time, RecordingTime};
    let mut points = vec![(f64::INFINITY, 0, 0., RecordingTime::Elapsed); traces.len()];
    scan(&mut reader, samples, cancel, |position, frame| {
        for (i, trace) in traces.iter().enumerate() {
            let channel = info.channels[trace.channel];
            for (offset, &value) in frame.volts[channel].iter().enumerate() {
                let index = position + offset as u64;
                let time = info.time(index);
                let distance = score(time, trace, value);
                if !distance.is_finite() {
                    continue;
                }
                if (time - target_time).abs() < nearest[i].0 {
                    nearest[i] = ((time - target_time).abs(), distance);
                }
                if distance < points[i].0 {
                    let time = sample_recording_time(&frame.metadata, info.rate, offset)
                        .unwrap_or(RecordingTime::Elapsed);
                    points[i] = (distance, index, value, time);
                }
            }
        }
    })?;
    let (chosen, _) = nearest
        .into_iter()
        .enumerate()
        .min_by(|a, b| a.1 .1.total_cmp(&b.1 .1))
        .filter(|(_, (_, score))| score.is_finite())
        .ok_or_else(|| Error::Invalid("记录中找不到该样本".into()))?;
    let (_, index, value, recording_time) = points[chosen];
    let mut values = Vec::new();
    if traces.iter().any(|trace| trace.lane.is_some()) {
        scan(&mut reader, index..index + 1, cancel, |_, frame| {
            values.extend(info.channels.iter().map(|&channel| frame.volts[channel][0]));
        })?;
    }
    Ok(Sample {
        index,
        channel: traces[chosen].channel,
        time: info.time(index),
        recording_time,
        value,
        values,
    })
}

fn scan(
    reader: &mut RecordingReader,
    range: Range<u64>,
    cancel: &AtomicBool,
    mut visit: impl FnMut(u64, &vna_core::Frame),
) -> Result<()> {
    if range.is_empty() {
        return Ok(());
    }
    reader.seek_sample_cancellable(range.start, cancel)?;
    let mut position = range.start;
    while position < range.end {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消记录读取".into()));
        }
        let count = (range.end - position).min(BLOCK as u64) as usize;
        let frame = reader
            .read_cancellable(count, cancel)?
            .ok_or_else(|| Error::Invalid("记录在预期终点前结束".into()))?;
        visit(position, &frame);
        position += frame.volts[0].len() as u64;
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("已取消记录读取".into()));
    }
    Ok(())
}

// Merge overlapping spans only after projecting each original line segment into pixels.
struct Coverage {
    masks: Vec<Vec<u64>>,
    pending: Vec<Vec<Range<usize>>>,
    size: [usize; 2],
}

impl Coverage {
    fn cover(&mut self, trace: usize, radius: f64, a: [f64; 2], b: [f64; 2]) {
        let height = self.size[1];
        let mask = &mut self.masks[trace];
        let pending = &mut self.pending[trace];
        covered_columns(self.size, a, b, radius, |column, top, bottom| {
            let span = &mut pending[column];
            if span.start == span.end {
                *span = top..bottom;
            } else if top <= span.end && bottom >= span.start {
                span.start = span.start.min(top);
                span.end = span.end.max(bottom);
            } else {
                paint_span(mask, height, column, span.clone());
                *span = top..bottom;
            }
        });
    }

    fn finish(mut self, view: View) -> Image {
        for (mask, columns) in self.masks.iter_mut().zip(self.pending) {
            for (column, rows) in columns.into_iter().enumerate() {
                paint_span(mask, self.size[1], column, rows);
            }
        }
        Image {
            view,
            size: self.size,
            masks: self.masks,
        }
    }
}

fn paint_span(mask: &mut [u64], height: usize, column: usize, rows: Range<usize>) {
    if rows.is_empty() {
        return;
    }
    let first = column * height + rows.start;
    let last = column * height + rows.end - 1;
    let [left, right] = [first / 64, last / 64];
    let head = u64::MAX << (first % 64);
    let tail = u64::MAX >> (63 - last % 64);
    if left == right {
        mask[left] |= head & tail;
    } else {
        mask[left] |= head;
        mask[left + 1..right].fill(u64::MAX);
        mask[right] |= tail;
    }
}

fn rasterize(
    reader: &mut RecordingReader,
    info: &RecordingInfo,
    view: View,
    axes: Axes,
    traces: &[Trace],
    cancel: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> Result<Image> {
    let [width, height] = view.size;
    let [left, bottom] = view.bounds.min();
    let [right, top] = view.bounds.max();
    let sx = width as f64 / (right - left);
    let sy = height as f64 / (top - bottom);
    if !sx.is_finite() || !sy.is_finite() || sx <= 0. || sy <= 0. {
        return Err(Error::Invalid("时程绘图范围无效".into()));
    }
    let range = info.range(view, axes);
    let first = range.start;
    let count = range.end - range.start;
    let mut coverage = Coverage {
        size: view.size,
        masks: vec![vec![0; (width * height).div_ceil(64)]; traces.len()],
        pending: vec![vec![0..0; width]; traces.len()],
    };
    let mut previous = vec![None; traces.len()];
    let mut phase = vec![0.; traces.len()];
    let mut xs = Vec::with_capacity(BLOCK);
    scan(reader, range, cancel, |position, frame| {
        let rows = &frame.volts;
        let len = rows[0].len();
        xs.clear();
        xs.extend(
            (position..position + len as u64).map(|index| (axes.x(info.time(index)) - left) * sx),
        );
        for (index, trace) in traces.iter().enumerate() {
            let radius = trace.width * 0.5;
            for (&x, &value) in xs.iter().zip(&rows[info.channels[trace.channel]]) {
                let point = [x, (top - trace.y(value, axes.logs[1])) * sy];
                if point.iter().any(|coordinate| !coordinate.is_finite()) {
                    previous[index] = None;
                    phase[index] = 0.;
                    continue;
                }
                if let Some(last) = previous[index] {
                    if trace.stroke == crate::plot::StrokeKind::Solid {
                        coverage.cover(index, radius, last, point);
                    } else {
                        cover_pattern(&mut coverage, index, trace, last, point, &mut phase[index]);
                    }
                }
                previous[index] = Some(point);
            }
        }
        progress((position + len as u64 - first) as f64 / count as f64);
    })?;
    Ok(coverage.finish(view))
}

fn cover_pattern(
    coverage: &mut Coverage,
    index: usize,
    trace: &Trace,
    start: [f64; 2],
    end: [f64; 2],
    phase: &mut f64,
) {
    use crate::plot::StrokeKind;
    let [dash, period] = match trace.stroke {
        StrokeKind::Dashed => [8., 16.],
        StrokeKind::Dotted => [1., 5.],
        StrokeKind::Solid => unreachable!(),
    };
    let delta = [end[0] - start[0], end[1] - start[1]];
    let length = delta[0].hypot(delta[1]);
    if length == 0. || !length.is_finite() {
        return;
    }
    let radius = trace.width * 0.5;
    // Skip off-screen parts of a segment without restarting its dash phase.
    let mut first = 0_f64;
    let mut last = 1_f64;
    for axis in 0..2 {
        let min = -radius;
        let max = coverage.size[axis] as f64 + radius;
        if delta[axis] == 0. {
            if !(min..=max).contains(&start[axis]) {
                first = 1.;
                last = 0.;
            }
        } else {
            let u = (min - start[axis]) / delta[axis];
            let v = (max - start[axis]) / delta[axis];
            first = first.max(u.min(v));
            last = last.min(u.max(v));
        }
    }
    if first <= last {
        let mut offset = first * length;
        let limit = last * length;
        let mut position = (*phase + offset).rem_euclid(period);
        let at = |distance: f64| {
            std::array::from_fn(|axis| start[axis] + delta[axis] * (distance / length))
        };
        while offset < limit {
            let drawn = position < dash;
            let next = (offset
                + if drawn {
                    dash - position
                } else {
                    period - position
                })
            .min(limit);
            if next <= offset {
                break;
            }
            if drawn {
                coverage.cover(index, radius, at(offset), at(next));
            }
            offset = next;
            position = if drawn { dash } else { 0. };
        }
    }
    *phase = (*phase + length).rem_euclid(period);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        fs::{self, File, OpenOptions},
        io::{Seek, SeekFrom, Write},
        path::PathBuf,
        time::{Instant, SystemTime, UNIX_EPOCH},
    };

    const RATE: f64 = 2560.;
    pub(crate) const START_NS: u64 = 1_790_000_000_000_000_000;

    pub(crate) struct RecordingFixture {
        pub dir: PathBuf,
        pub channels: Vec<String>,
    }

    impl RecordingFixture {
        pub fn new(root: &Path, counts: &[u64], channels: usize) -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = root.join(format!("vna-recording-plot-{}-{nonce}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            let fixture = Self {
                dir,
                channels: (0..channels).map(|n| format!("ai{n}")).collect(),
            };
            let mut session = vna_core::SessionConfig::default();
            session.acquisition.sample_rate = RATE;
            let mut offset = 0;
            let segments: Vec<_> = counts
                .iter()
                .enumerate()
                .map(|(index, &count)| {
                    let name = format!("segment_{index}.bin");
                    File::create(fixture.dir.join(&name))
                        .unwrap()
                        .set_len(count * channels as u64 * 8)
                        .unwrap();
                    let segment = serde_json::json!({
                        "path": name, "samples": count, "segment_start_sample": offset,
                    });
                    offset += count;
                    segment
                })
                .collect();
            let manifest = serde_json::json!({
                "format": "python_vna_continuous_manifest", "format_version": 1,
                "storage_format": "binary", "sample_rate": RATE, "session": session,
                "channel_names": fixture.channels, "total_samples": offset,
                "segments": segments, "completed": true,
                "start_unix_ns": START_NS + 500_000_000, "first_sample_unix_ns": START_NS,
            });
            fs::write(fixture.dir.join("manifest.json"), manifest.to_string()).unwrap();
            fixture
        }

        pub(crate) fn write(&self, segment: usize, index: u64, channel: usize, value: f64) {
            let mut file = OpenOptions::new()
                .write(true)
                .open(self.dir.join(format!("segment_{segment}.bin")))
                .unwrap();
            file.seek(SeekFrom::Start(
                (index * self.channels.len() as u64 + channel as u64) * 8,
            ))
            .unwrap();
            file.write_all(&value.to_le_bytes()).unwrap();
        }
    }

    impl Drop for RecordingFixture {
        fn drop(&mut self) {
            for file in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
                let _ = fs::remove_file(file.path());
            }
            let _ = fs::remove_dir(&self.dir);
        }
    }

    #[test]
    fn full_recording_draws_past_the_preview_and_picks_the_original_sample() {
        let benchmark_root = std::env::var_os("VNA_24H_PLOT_TEST_ROOT").map(PathBuf::from);
        let day = benchmark_root.is_some();
        let count = if day { 24 * 60 * 60 * 2560 } else { 1_100_003 };
        let seam = BLOCK as u64 + 127;
        let colors = [Color32::BLUE, Color32::RED, Color32::GREEN, Color32::YELLOW];
        let colors = &colors[..if day { 4 } else { 2 }];
        let temp = std::env::temp_dir();
        let fixture = RecordingFixture::new(
            benchmark_root.as_deref().unwrap_or(&temp),
            &[seam, count - seam],
            colors.len(),
        );
        fixture.write(0, BLOCK as u64 - 1, 1, -5.);
        fixture.write(0, BLOCK as u64, 1, 5.);
        fixture.write(0, seam - 1, 0, -5.);
        fixture.write(1, 0, 0, 5.);
        fixture.write(1, count - seam - 2, 0, 9.);
        fixture.write(1, count - seam - 1, 0, -4.);
        let cancel = AtomicBool::new(false);
        let progress = AtomicU32::new(0);
        let start = Instant::now();
        let info = read_extents(&fixture.dir, &fixture.channels, None, &cancel, &progress).unwrap();
        let axes = Axes {
            x_scale: 1.,
            logs: [false; 2],
        };
        let traces: Vec<_> = colors
            .iter()
            .enumerate()
            .map(|(channel, _)| Trace {
                channel,
                width: 1.,
                lane: None,
                stroke: crate::plot::StrokeKind::Solid,
            })
            .collect();
        let palette: Vec<_> = colors.iter().copied().map(Some).collect();
        let size = [1024, 256];
        let view = View {
            bounds: PlotBounds::from_min_max([0., -6.], [info.time(count - 1), 10.]),
            size,
        };
        let full = detail(&fixture.dir, &info, view, axes, &traces, &cancel, &progress).unwrap();
        eprintln!(
            "Full overview of {count} samples/channel × {} channels: {:?}",
            colors.len(),
            start.elapsed()
        );
        assert_eq!(progress.load(Ordering::Relaxed), 1000);
        assert_eq!(info.count, count);
        assert_eq!(info.extents[0].high, 9.);
        assert_eq!(full.view.bounds.max()[0], (count - 1) as f64 / RATE);
        assert!(full
            .paint(&palette, size)
            .pixels
            .chunks_exact(1024)
            .any(|row| row[1023] == Color32::BLUE));

        let zoom = |boundary: u64, channel: usize| {
            let bounds =
                PlotBounds::from_min_max([info.time(boundary - 1), -6.], [info.time(boundary), 6.]);
            let size = [100, 100];
            let image = detail(
                &fixture.dir,
                &info,
                View { bounds, size },
                axes,
                &traces[channel..channel + 1],
                &cancel,
                &progress,
            )
            .unwrap();
            let reduced = image.paint(&palette[channel..channel + 1], [4, 4]);
            assert_eq!(
                image.paint(&palette[channel..channel + 1], size).pixels[50 * 100 + 50],
                colors[channel]
            );
            assert!(reduced.pixels.contains(&colors[channel]));
            assert!(image
                .paint(&[None], [4, 4])
                .pixels
                .iter()
                .all(|&color| color == Color32::TRANSPARENT));
        };
        zoom(BLOCK as u64, 1);
        zoom(seam, 0);

        let selected = pick(
            &fixture.dir,
            &info,
            axes,
            &traces[..1],
            [info.time(count - 2) + 0.1 / RATE, 9.],
            [0.4, 0.1],
            &cancel,
        )
        .unwrap();
        assert_eq!(selected.index, count - 2);
        assert_eq!(selected.value, 9.);
        assert_eq!(selected.time, info.time(count - 2));

        cancel.store(true, Ordering::Relaxed);
        assert!(detail(&fixture.dir, &info, view, axes, &traces, &cancel, &progress).is_err());
    }
}
