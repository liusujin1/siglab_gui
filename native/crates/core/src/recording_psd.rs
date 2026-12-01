use super::{check_cancel, spectral_settings, AnalysisOptions};
use crate::{dsp, filter, units, Dataset, Error, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::AtomicBool;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingPsd {
    pub sample_count: u64,
    pub frequencies: Vec<f64>,
    pub density: Vec<Vec<f64>>,
    pub rbw_hz: f64,
}

/// Average consecutive windows of the recording without retaining the time series.
pub fn scan_recording_psd(
    dataset: &Dataset,
    options: &AnalysisOptions,
    sample_count: u64,
    mut read: impl FnMut(u64) -> Result<Vec<Vec<f64>>>,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(u64, u64),
) -> Result<RecordingPsd> {
    let block = (options.block_size as u64).min(sample_count) as usize;
    let rate = dataset.sample_rate;
    let calibrations = options.editable_calibrations(dataset)?;
    let (kind, overlap, detrend) = spectral_settings(options);
    if calibrations.is_empty() || !rate.is_finite() || rate <= 0.
        || !overlap.is_finite() || !(0. ..100.).contains(&overlap)
    {
        return Err(Error::Invalid("全程 PSD 的通道、采样率或重叠率无效".into()));
    }
    let mut fft = dsp::Spectrum::new(block)?;
    let hop = dsp::welch_hop(block, overlap);
    let weights = dsp::window(block, kind);
    let energy = weights.iter().map(|weight| weight * weight).sum::<f64>();
    if energy <= 0. {
        return Err(Error::Invalid("全程 PSD 的窗函数能量为零".into()));
    }
    let frequencies = dsp::frequencies(block, rate);
    let mut density = vec![vec![0.; frequencies.len()]; calibrations.len()];
    let mut raw = vec![Vec::new(); calibrations.len()];
    let needs_filter = options.filter.highpass_enabled || options.filter.lowpass_enabled
        || options.filter.detrend_enabled;
    let mut add_window = |raw: &[Vec<f64>], start: usize, weight: f64| -> Result<()> {
        for (samples, sum) in raw.iter().zip(&mut density) {
            check_cancel(cancel)?;
            let window = &samples[start..start + block];
            let filtered;
            let values = if needs_filter {
                filtered = filter::apply(window, rate, &options.filter)?;
                &filtered.values
            } else {
                window
            };
            let spectrum = fft.transform(values, &weights, detrend)?;
            for (sum, value) in sum.iter_mut().zip(spectrum) {
                *sum += weight * value.norm_sqr();
            }
        }
        Ok(())
    };

    let mut received = 0;
    let mut next = 0;
    let mut total_weight = 0.;
    while received < sample_count {
        check_cancel(cancel)?;
        let rows = read(sample_count - received)?;
        let count = rows.first().map_or(0, Vec::len);
        if count == 0 || rows.len() != raw.len() || count as u64 > sample_count - received
            || rows.iter().any(|row| row.len() != count)
        {
            return Err(Error::Invalid("用于计算 PSD 的记录提前结束或通道长度不一致".into()));
        }
        for (buffer, row) in raw.iter_mut().zip(rows) {
            buffer.extend(row);
        }
        while next + block <= raw[0].len() {
            add_window(&raw, next, 1.)?;
            total_weight += 1.;
            next += hop;
        }
        // Keep a complete end window, including any samples that overlap the last one.
        let consumed = next.saturating_sub(block);
        if consumed > 0 {
            for buffer in &mut raw {
                buffer.drain(..consumed);
            }
            next -= consumed;
        }
        received += count as u64;
        progress(received, sample_count);
    }
    let last_start = raw[0].len() - block;
    let new_samples = last_start - (next - hop);
    if new_samples > 0 {
        let weight = new_samples as f64 / hop as f64;
        add_window(&raw, last_start, weight)?;
        total_weight += weight;
    }
    for (calibration, row) in calibrations.iter().zip(&mut density) {
        let physical = units::physical(&calibration.unit);
        let conversion = units::Conversion::new(&physical, options.quantity);
        let normalization = (calibration.factor * physical.scale).powi(2) / (rate * energy * total_weight);
        for (bin, (&frequency, power)) in frequencies.iter().zip(row.iter_mut()).enumerate() {
            let sided = if bin == 0 || (block % 2 == 0 && bin == block / 2) { 1. } else { 2. };
            *power *= sided * normalization * conversion.power_gain(frequency, options.conversion_highpass_hz());
        }
        if detrend && matches!(kind, dsp::Window::Boxcar) {
            row[0] = 0.;
        }
        if row.iter().any(|power| !power.is_finite()) {
            return Err(Error::Invalid("全程 PSD 的标定或频谱计算溢出".into()));
        }
    }
    Ok(RecordingPsd { sample_count, frequencies, density, rbw_hz: rate / block as f64 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_psd_matches_welch_across_reads_and_includes_the_final_samples() {
        let signal: Vec<_> = (0..256).map(|i| (i as f64 * 0.19).sin() + (i as f64 * 0.41).cos()).collect();
        let dataset = Dataset {
            title: "Continuous".into(), sample_rate: 256., channel_names: vec!["ai0".into()],
            units: vec!["V".into()], values: vec![], metadata: Default::default(),
        };
        let mut options = AnalysisOptions { block_size: 64, ..Default::default() };
        let run = |samples: &[f64], options: &AnalysisOptions| {
            let mut chunks = samples.chunks(23);
            let result = scan_recording_psd(&dataset, options, samples.len() as u64,
                |_| Ok(vec![chunks.next().unwrap().to_vec()]), &AtomicBool::new(false), &mut |_, _| {}).unwrap();
            assert!(chunks.next().is_none());
            result
        };
        let streamed = run(&signal, &options);
        let regular = dsp::welch(&signal, &signal, 256., 64, 50., dsp::Window::HannPeriodic, true).unwrap();
        assert_eq!(streamed.frequencies, regular.frequencies);
        for (actual, expected) in streamed.density[0].iter().zip(&regular.response_psd) {
            assert!((actual - expected).abs() < 1e-12);
        }
        options.overlap_percent = 0.;
        let mut tail = vec![0.; 65];
        // The end-aligned window includes this sample, beyond the last complete regular window.
        tail[64] = 4.;
        let streamed = run(&tail, &options);
        assert_eq!(streamed.sample_count, 65);
        assert!(streamed.density[0].iter().any(|power| *power > 0.));
    }
}
