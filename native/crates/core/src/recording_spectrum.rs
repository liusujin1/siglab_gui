use super::{
    check_cancel, recording_filter::{self, PreparedFilter, CHUNK}, spectral_settings,
    AnalysisOptions, AnalysisResult, SpectralMethod,
};
use crate::{dsp, filter, ground, mimo, traces, units, Dataset, Error, Result};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::{f64::consts::PI, ops::Range, sync::atomic::AtomicBool};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordingSpectrum {
    pub range: Range<u64>,
    pub sample_count: u64,
    pub fft_grid_size: usize,
}

struct SpectralProducts {
    auto: Vec<Vec<f64>>,
    cross: Vec<Vec<Complex64>>,
    workbench_cross: Option<Vec<Vec<Complex64>>>,
    weight: f64,
}

impl SpectralProducts {
    fn new(channels: usize, size: usize, workbench: bool) -> Self {
        let cross = vec![vec![Complex64::default(); size / 2 + 1]; channels];
        Self {
            auto: vec![vec![0.; size / 2 + 1]; channels],
            workbench_cross: workbench.then(|| cross.clone()),
            cross,
            weight: 0.,
        }
    }

    fn add(&mut self, spectra: &[Vec<Complex64>], reference: usize, weight: f64) {
        for (channel, spectrum) in spectra.iter().enumerate() {
            for (bin, value) in spectrum.iter().enumerate() {
                self.auto[channel][bin] += value.norm_sqr() * weight;
                self.cross[channel][bin] += spectra[reference][bin].conj() * value * weight;
                if let Some(rows) = &mut self.workbench_cross {
                    rows[channel][bin] += spectra[0][bin].conj() * value * weight;
                }
            }
        }
        self.weight += weight;
    }

    fn normalize(&mut self, size: usize, rate: f64, energy: f64, zero_dc: bool) -> Result<()> {
        if self.weight <= 0. || energy <= 0. {
            return Err(Error::Invalid("连续记录频谱没有可用的窗函数能量".into()));
        }
        for (channel, powers) in self.auto.iter_mut().enumerate() {
            for (bin, power) in powers.iter_mut().enumerate() {
                let scale = if zero_dc && bin == 0 { 0. }
                    else { sided(bin, size) / (rate * energy * self.weight) };
                *power *= scale;
                self.cross[channel][bin] *= scale;
                if let Some(rows) = &mut self.workbench_cross {
                    rows[channel][bin] *= scale;
                }
                let cross = self.cross[channel][bin];
                if !power.is_finite() || !cross.re.is_finite() || !cross.im.is_finite() {
                    return Err(Error::Invalid("连续记录频谱计算溢出".into()));
                }
            }
        }
        Ok(())
    }
}

fn sided(bin: usize, size: usize) -> f64 {
    if bin == 0 || (size % 2 == 0 && bin == size / 2) { 1. } else { 2. }
}

fn coherence(reference: &[f64], response: &[f64], cross: &[Complex64]) -> Vec<f64> {
    cross.iter().zip(reference.iter().zip(response)).map(|(xy, (xx, yy))| {
        if *xx > 0. && *yy > 0. {
            (xy.norm() / xx.sqrt() / yy.sqrt()).powi(2).min(1.)
        } else {
            f64::NAN
        }
    }).collect()
}

fn spectral_correlation(density: impl Iterator<Item = Complex64>, size: usize, rate: f64) -> Result<Vec<f64>> {
    let bins: Vec<_> = density.enumerate().map(|(bin, value)| value * (rate / sided(bin, size))).collect();
    let mut lag = dsp::inverse_real(&bins, size)?;
    lag.rotate_right(size / 2);
    Ok(lag)
}

/// All samples contribute to the whole-record transform. Folding the windowed
/// input modulo the FFT length evaluates its DFT at k*fs/length exactly, without
/// creating an unbounded output array or discarding time samples.
fn fft_grid(count: usize, channels: usize) -> usize {
    let limit = 1_048_576.min(8_000_000 / channels);
    if count <= limit { count } else { (limit + 1).next_power_of_two() / 2 }
}

pub fn update_recording_spectra(
    result: &mut AnalysisResult,
    dataset: &Dataset,
    options: &AnalysisOptions,
    range: Range<u64>,
    mut read: impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(u64, u64),
) -> Result<()> {
    let calibrations = options.editable_calibrations(dataset)?;
    let channel_count = dataset.channel_names.len();
    let rate = dataset.sample_rate;
    let sample_count = range.end.saturating_sub(range.start);
    let length = usize::try_from(sample_count).ok().filter(|len| *len >= 2)
        .ok_or_else(|| Error::Invalid("连续记录分析区间至少需要两个样本".into()))?;
    if channel_count == 0 || channel_count > 256 || channel_count != calibrations.len()
        || channel_count != result.channels.len() || options.reference_channel >= channel_count
        || options.block_size < 2 || calibrations.iter().any(|cal| !cal.factor.is_finite())
        || !options.overlap_percent.is_finite() || !(0. ..100.).contains(&options.overlap_percent)
        || !rate.is_finite() || rate <= 0.
        || sample_count.checked_mul(channel_count as u64 * 8).is_none()
    {
        return Err(Error::Invalid("连续记录分析的通道、采样率、重叠率或区间无效".into()));
    }
    let mut read = |start, count| read(range.start + start, count);
    let plan = filter::plan(length, rate, &options.filter)?;
    let trim = plan.as_ref().filter(|_| options.trim_filter_edges).map_or(0, |plan| plan.trim);
    let passes = 1 + plan.as_ref().map_or(0, |plan| if plan.coefficients.is_some() { 3 } else { 1 });
    let total = sample_count.saturating_mul(passes);
    let mut prepared = if let Some(plan) = plan {
        recording_filter::prepare(plan, &mut read, sample_count, channel_count,
            options.filter.detrend_enabled, cancel, &mut |current| progress(current, total))?
    } else {
        PreparedFilter::None
    };

    let count = length - 2 * trim;
    let grid_size = fft_grid(count, channel_count);
    let periodogram = options.method == SpectralMethod::Periodogram;
    let block = if periodogram { grid_size } else { count.min(options.block_size) };
    let mut block_fft = (!periodogram).then(|| dsp::Spectrum::new(block)).transpose()?;
    let (window, overlap, detrend) = spectral_settings(options);
    let hop = dsp::welch_hop(block, overlap);
    let block_weights = (!periodogram).then(|| dsp::window(block, window)).unwrap_or_default();
    let block_energy = block_weights.iter().map(|weight| weight * weight).sum::<f64>();
    let physical: Vec<_> = calibrations.iter().map(|cal| units::physical(&cal.unit)).collect();
    let gain: Vec<_> = physical.iter().zip(calibrations).map(|(unit, cal)| unit.scale * cal.factor).collect();
    let conversions: Vec<_> = physical.iter().map(|unit| units::Conversion::new(unit, options.quantity)).collect();
    let highpass = options.conversion_highpass_hz();
    let reference = options.reference_channel;
    let workbench = options.method == SpectralMethod::Workbench;
    let mut products = SpectralProducts::new(channel_count, block, workbench && reference != 0);
    let mut folded = vec![vec![0.; grid_size]; channel_count];
    let mut folded_weights = vec![0.; grid_size];
    let mut sums = vec![0.; channel_count];
    let mut weight_sum = 0.;
    let mut energy = 0.;
    let mut accumulated = vec![Vec::<f64>::new(); channel_count];
    let mut next = 0;
    let mut whole = (grid_size == count && (options.correlations || conversions.iter().any(|unit| unit.derivative != 0)))
        .then(|| vec![Vec::with_capacity(count); channel_count]);
    let add_window = |fft: &mut dsp::Spectrum, rows: &[Vec<f64>], start: usize, weight: f64,
                      products: &mut SpectralProducts| -> Result<()> {
        check_cancel(cancel)?;
        let spectra = rows.iter().map(|row| fft.transform(&row[start..start + block], &block_weights, detrend))
            .collect::<Result<Vec<_>>>()?;
        products.add(&spectra, reference, weight);
        Ok(())
    };
    let window_denominator = if matches!(window, dsp::Window::HannSymmetric) { count - 1 } else { count } as f64;
    for start in (0..count).step_by(CHUNK) {
        check_cancel(cancel)?;
        let size = (count - start).min(CHUNK);
        let mut rows = prepared.read(&mut read, (trim + start) as u64, size, channel_count)?;
        for (row, &gain) in rows.iter_mut().zip(&gain) {
            for value in row {
                *value *= gain;
            }
        }
        for i in 0..size {
            let index = start + i;
            let bin = index % grid_size;
            let weight = match window {
                dsp::Window::Boxcar => 1.,
                _ => 0.5 - 0.5 * (2. * PI * index as f64 / window_denominator).cos(),
            };
            folded_weights[bin] += weight;
            weight_sum += weight;
            energy += weight * weight;
            for ((destination, row), sum) in folded.iter_mut().zip(&rows).zip(&mut sums) {
                destination[bin] += row[i] * weight;
                *sum += row[i];
            }
        }
        if let Some(whole) = &mut whole {
            for (full, row) in whole.iter_mut().zip(&rows) {
                full.extend_from_slice(row);
            }
        }
        if let Some(fft) = &mut block_fft {
            for (buffer, row) in accumulated.iter_mut().zip(rows) {
                buffer.extend(row);
            }
            while next + block <= accumulated[0].len() {
                add_window(fft, &accumulated, next, 1., &mut products)?;
                next += hop;
            }
            // Preserve the samples required to include the final short hop.
            let consumed = next.saturating_sub(block);
            if consumed > 0 {
                for buffer in &mut accumulated {
                    buffer.drain(..consumed);
                }
                next -= consumed;
            }
        }
        progress((passes - 1) * sample_count + (start + size) as u64, total);
    }
    if let Some(fft) = &mut block_fft {
        let end = accumulated[0].len() - block;
        let extra = end - (next - hop);
        if extra > 0 {
            add_window(fft, &accumulated, end, extra as f64 / hop as f64, &mut products)?;
        }
    }

    if weight_sum <= 0. || energy <= 0. {
        return Err(Error::Invalid("连续记录 FFT 的窗函数能量为零".into()));
    }
    let mut fft = dsp::Spectrum::new(grid_size)?;
    let unity = vec![1.; grid_size];
    let mut whole_bins = Vec::with_capacity(channel_count);
    for row in &folded {
        check_cancel(cancel)?;
        whole_bins.push(fft.transform(row, &unity, false)?);
    }
    if periodogram {
        if detrend {
            for (row, &sum) in folded.iter_mut().zip(&sums) {
                let mean = sum / count as f64;
                for (value, weight) in row.iter_mut().zip(&folded_weights) {
                    *value -= mean * weight;
                }
            }
            let detrended = folded.iter().map(|row| {
                check_cancel(cancel)?;
                fft.transform(row, &unity, false)
            }).collect::<Result<Vec<_>>>()?;
            products.add(&detrended, reference, 1.);
        } else {
            products.add(&whole_bins, reference, 1.);
        }
    }
    products.normalize(block, rate, if periodogram { energy } else { block_energy },
        detrend && matches!(window, dsp::Window::Boxcar))?;

    let frequencies = dsp::frequencies(block, rate);
    let fft_frequencies = dsp::frequencies(grid_size, rate);
    let rbw = rate / block as f64;
    for (channel, values) in result.channels.iter_mut().enumerate() {
        check_cancel(cancel)?;
        let cross = &products.cross[channel];
        let reference_psd = &products.auto[reference];
        let response_psd = &products.auto[channel];
        values.frf = cross.iter().zip(reference_psd).map(|(xy, xx)| {
            if *xx > 0. { *xy / xx } else { Complex64::default() }
        }).collect();
        values.cross_psd.clone_from(cross);
        values.coherence = coherence(reference_psd, response_psd, cross);
        values.workbench_coherence = products.workbench_cross.as_ref()
            .map(|cross| coherence(&products.auto[0], response_psd, &cross[channel]));
        let short_psd = if workbench && count == block {
            Some(dsp::periodogram(&accumulated[channel], rate, dsp::Window::Boxcar, true)?.1)
        } else {
            None
        };
        let raw_psd = short_psd.as_ref().unwrap_or(response_psd);
        let conversion = &conversions[channel];
        values.psd = frequencies.iter().zip(raw_psd).map(|(&f, power)| {
            power * conversion.power_gain(f, highpass)
        }).collect();
        values.cumulative = if workbench {
            let (f, p): (Vec<_>, Vec<_>) = frequencies.iter().copied().zip(values.psd.iter().copied())
                .filter(|(f, p)| *f > 0. && p.is_finite() && *p > 0.).unzip();
            ground::cumulative(&f, &p)
        } else {
            ground::cumulative(&frequencies, &values.psd)
        };
        let unit = &physical[channel];
        values.source_unit.clone_from(&unit.unit);
        values.calibration_unit.clone_from(&unit.original);
        values.unit.clone_from(&conversion.unit);
        values.third_octave = if unit.kind == units::Kind::Force {
            ground::RealCurve { x: vec![], y: vec![] }
        } else {
            ground::third_octave_velocity(&frequencies, &units::acceleration_psd(unit, &frequencies, raw_psd), rbw)
        };
        values.dynamic_stiffness = units::stiffness(unit, &physical[reference], &frequencies, &values.frf);
        values.impulse_response = dsp::inverse_real(&values.frf, 2 * (values.frf.len() - 1))?;
        values.fft = if let Some(rows) = whole.as_ref().filter(|_| conversion.derivative != 0) {
            dsp::legacy_fft(&conversion.apply_time(&rows[channel], rate, highpass)?, window)?
        } else {
            whole_bins[channel].iter().zip(&fft_frequencies).enumerate().map(|(i, (bin, &f))| {
                let gain = conversion.spectral_gain(f, highpass);
                bin * gain * (sided(i, grid_size).sqrt() / weight_sum)
            }).collect()
        };
        if options.correlations {
            if let Some(rows) = &whole {
                values.auto_correlation = traces::correlation(&rows[channel], &rows[channel])?;
                values.cross_correlation = traces::correlation(&rows[channel], &rows[reference])?;
            } else {
                values.auto_correlation = spectral_correlation(response_psd.iter().copied().map(Complex64::from), block, rate)?;
                values.cross_correlation = spectral_correlation(cross.iter().copied(), block, rate)?;
            }
        }
        if values.psd.iter().any(|value| !value.is_finite())
            || values.fft.iter().chain(&values.frf).any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(Error::Invalid("连续记录频谱的标定或物理量换算溢出".into()));
        }
    }
    result.frequencies = frequencies;
    result.fft_frequencies = fft_frequencies;
    result.rbw_hz = rbw;
    result.recording_spectrum = Some(RecordingSpectrum { range, sample_count: count as u64, fft_grid_size: grid_size });
    progress(total, total);
    Ok(())
}

pub(crate) fn recording_joint(
    dataset: &Dataset, options: &AnalysisOptions, range: Range<u64>,
    inputs: &[usize], outputs: &[usize], settings: &mimo::EstimateOptions,
    mut read: impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>,
    cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
) -> Result<mimo::JointEstimate> {
    let count = usize::try_from(range.end.saturating_sub(range.start))
        .ok().filter(|&count| count >= 2)
        .ok_or_else(|| Error::Invalid("连续记录分析区间至少需要两个样本".into()))?;
    let rate = dataset.sample_rate;
    let channels = dataset.channel_names.len();
    let calibrations = options.editable_calibrations(dataset)?;
    let selected = inputs.iter().chain(outputs).map(|&index| {
        let calibration = calibrations.get(index).filter(|cal| cal.factor.is_finite())
            .ok_or_else(|| Error::Invalid("连续记录通道标定无效".into()))?;
        let physical = units::physical(&calibration.unit);
        Ok((index, calibration.factor * physical.scale, units::Conversion::new(&physical, options.quantity)))
    }).collect::<Result<Vec<_>>>()?;
    let mut read = |start, count| read(range.start + start, count);
    let plan = filter::plan(count, rate, &options.filter)?;
    let trim = plan.as_ref().filter(|_| options.trim_filter_edges).map_or(0, |plan| plan.trim);
    let mut prepared = if let Some(plan) = plan {
        recording_filter::prepare(plan, &mut read, count as u64, channels,
            options.filter.detrend_enabled, cancel, &mut |_| {})?
    } else {
        PreparedFilter::None
    };
    let highpass = options.conversion_highpass_hz();
    mimo::estimate_joint_windows(count - 2 * trim, inputs.len(), outputs.len(), rate, settings,
        true, cancel, progress, |start, block, fft, window| {
            let rows = prepared.read(&mut read, (start + trim) as u64, block, channels)?;
            selected.iter().map(|(index, gain, conversion)| {
                let mut bins = fft.transform(&rows[*index], window, true)?;
                for (bin, value) in bins.iter_mut().enumerate() {
                    let frequency = bin as f64 * rate / block as f64;
                    *value *= *gain * conversion.spectral_gain(frequency, highpass);
                }
                Ok(bins)
            }).collect()
        })
}

pub fn recording_target_pairs(
    options: &AnalysisOptions, range: Range<u64>, rate: f64, channels: usize,
    selected: [(usize, f64); 3], periodogram: bool,
    mut read: impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>, cancel: &AtomicBool,
) -> Result<Option<[crate::coupling::TargetPair; 6]>> {
    let length = usize::try_from(range.end.saturating_sub(range.start))
        .map_err(|_| Error::Invalid("连续记录选区样本数超限".into()))?;
    if length < 8 || options.block_size < 3 {
        return Ok(None);
    }
    if selected.iter().any(|&(index, gain)| index >= channels || !gain.is_finite()) {
        return Err(Error::Invalid("连续记录互谱的通道校准无效".into()));
    }
    let mut read = |start, count| read(range.start + start, count);
    let plan = filter::plan(length, rate, &options.filter)?;
    let trim = plan.as_ref().map_or(0, |plan| plan.trim);
    let mut prepared = if let Some(plan) = plan {
        recording_filter::prepare(plan, &mut read, length as u64, channels,
            options.filter.detrend_enabled, cancel, &mut |_| {})?
    } else {
        PreparedFilter::None
    };
    let count = length - 2 * trim;
    if count < 8 { return Ok(None); }
    if periodogram {
        let block = fft_grid(count, 3);
        let mut folded = vec![vec![0.; block]; 3];
        for start in (0..count).step_by(CHUNK) {
            check_cancel(cancel)?;
            let size = (count - start).min(CHUNK);
            let rows = prepared.read(&mut read, (trim + start) as u64, size, channels)?;
            for (dest, &(index, gain)) in folded.iter_mut().zip(&selected) {
                for (offset, value) in rows[index].iter().enumerate() {
                    dest[(start + offset) % block] += value * gain;
                }
            }
        }
        let mut fft = dsp::Spectrum::new(block)?;
        let window = vec![1.; block];
        return crate::coupling::target_pairs_from_windows(rate, block, count as f64,
            std::iter::once((0, 1.)), cancel, |_| {
                folded.iter().map(|row| fft.transform(row, &window, false)).collect()
            });
    }
    let block = options.block_size.min(count);
    let detrend = block < count;
    let window = dsp::window(block, if detrend { dsp::Window::HannPeriodic } else { dsp::Window::Boxcar });
    let energy = window.iter().map(|weight| weight * weight).sum::<f64>() * count as f64 / block as f64;
    let tail = count % block;
    let starts = (0..=count - block).step_by(block).map(|start| (start, 1.))
        .chain((tail > 0).then_some((count - block, tail as f64 / block as f64)));
    let mut fft = dsp::Spectrum::new(block)?;
    crate::coupling::target_pairs_from_windows(rate, block, energy, starts, cancel, |start| {
        let rows = prepared.read(&mut read, (trim + start) as u64, block, channels)?;
        selected.iter().map(|&(index, gain)| {
            let mut bins = fft.transform(&rows[index], &window, detrend)?;
            for value in &mut bins { *value *= gain; }
            Ok(bins)
        }).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dataset(rows: Vec<Vec<f64>>) -> Dataset {
        Dataset {
            title: "Continuous".into(),
            sample_rate: 1024.,
            channel_names: ["force", "response", "other"].into_iter().take(rows.len()).map(str::to_owned).collect(),
            units: ["N", "m/s^2", "m/s^2"].into_iter().take(rows.len()).map(str::to_owned).collect(),
            values: rows,
            metadata: Default::default(),
        }
    }

    fn scan(dataset: &Dataset, options: &AnalysisOptions, range: Range<u64>) -> AnalysisResult {
        let preview = Dataset { values: dataset.values.iter().map(|row| row[..64].to_vec()).collect(), ..dataset.clone() };
        let mut result = crate::analysis::analyze(&preview, options).unwrap();
        update_recording_spectra(&mut result, &preview, options, range,
            |start, count| {
                let start = start as usize;
                let count = count.min(1907); // Simulate a segment ending before the requested read.
                Ok(dataset.values.iter().map(|row| row[start..start + count].to_vec()).collect())
            }, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        result
    }

    #[test]
    fn recording_spectra_match_one_whole_selection_filter_and_use_the_correct_references() {
        let count = 16_384;
        let start = 37;
        let raw: Vec<_> = (0..start + count).map(|i| {
            (i as f64 * 0.19).sin() + (i as f64 * 0.41).cos() + i as f64 * 0.000_01
        }).collect();
        let dataset = dataset(vec![raw.clone(), raw.iter().map(|v| v * -3.).collect(),
            (0..raw.len()).map(|i| (i as f64 * 0.69).cos()).collect()]);
        let options = AnalysisOptions {
            method: SpectralMethod::Workbench, block_size: 256, reference_channel: 1,
            trim_filter_edges: false, filter: filter::FilterConfig {
                highpass_enabled: true, highpass_hz: 12., lowpass_enabled: true,
                lowpass_hz: 180., detrend_enabled: true, order: 2,
            }, ..AnalysisOptions::default()
        };
        let actual = scan(&dataset, &options, start as u64..(start + count) as u64);
        let expected = crate::analysis::analyze(&dataset, &AnalysisOptions {
            sample_start: start, ..options
        }).unwrap();
        assert_eq!(actual.frequencies, expected.frequencies);
        assert_eq!(actual.fft_frequencies, expected.fft_frequencies);
        assert_eq!(actual.recording_spectrum.unwrap().sample_count, count as u64);
        for (actual, expected) in actual.channels.iter().zip(&expected.channels) {
            for (&a, &b) in actual.psd.iter().zip(&expected.psd) {
                assert!((a - b).abs() < 1e-12);
            }
            for (a, b) in actual.fft.iter().zip(&expected.fft) {
                assert!((a - b).norm() < 1e-10);
            }
            for (a, b) in actual.cross_psd.iter().zip(&expected.cross_psd) {
                assert!((a - b).norm() < 1e-12);
            }
        }
        let peak = actual.frequencies.iter().position(|f| *f == 32.).unwrap();
        assert!((actual.channels[0].frf[peak].re + 1. / 3.).abs() < 1e-10);
        assert!((actual.channels[0].coherence[peak] - 1.).abs() < 1e-10);
        assert!((actual.channels[2].workbench_coherence.as_ref().unwrap()[peak]
            - expected.channels[2].workbench_coherence.as_ref().unwrap()[peak]).abs() < 1e-10);
    }

    #[test]
    fn periodogram_uses_the_selection_length_and_welch_includes_the_final_samples() {
        let mut signal = vec![0.; 145];
        signal[143] = 4.;
        let dataset = dataset(vec![signal.clone(), signal.iter().map(|value| value * -2.).collect()]);
        let mut options = AnalysisOptions {
            method: SpectralMethod::Periodogram, window: super::super::SpectralWindow::Boxcar,
            block_size: 64, detrend: false, ..Default::default()
        };
        let actual = scan(&dataset, &options, 0..145);
        assert_eq!(actual.frequencies, dsp::frequencies(145, dataset.sample_rate));
        assert_eq!(actual.fft_frequencies, actual.frequencies);
        options.method = SpectralMethod::Welch;
        options.overlap_percent = 0.;
        let actual = scan(&dataset, &options, 0..145);
        assert_eq!(actual.frequencies, dsp::frequencies(64, dataset.sample_rate));
        assert!(actual.channels[0].psd[8] > 0.);
        assert!((actual.channels[1].frf[8].re + 2.).abs() < 1e-12);
        assert!((actual.channels[1].coherence[8] - 1.).abs() < 1e-12);
    }

    #[test]
    fn long_fft_uses_samples_on_both_sides_of_one_grid_length() {
        let count = 1_048_580;
        let mut signal = vec![0.; count];
        signal[3] = 4.;
        signal[count - 1] = -2.;
        let dataset = dataset(vec![signal]);
        let options = AnalysisOptions {
            method: SpectralMethod::Periodogram, window: super::super::SpectralWindow::Boxcar,
            detrend: false, ..Default::default()
        };
        let result = scan(&dataset, &options, 0..count as u64);
        let grid = result.recording_spectrum.as_ref().unwrap().fft_grid_size;
        assert!(grid < count);
        let bin = 17;
        let value = |index| Complex64::from_polar(1., -2. * PI * bin as f64 * index as f64 / grid as f64);
        let expected = 4. * value(3) - 2. * value(count - 1);
        assert!((result.channels[0].fft[bin] - expected * (2_f64.sqrt() / count as f64)).norm() < 1e-14);
        let density = 2. * expected.norm_sqr() / (count as f64 * dataset.sample_rate);
        assert!((result.channels[0].psd[bin] - density).abs() < 1e-15);
    }

    #[test]
    fn recording_joint_estimate_reads_the_last_window_and_keeps_channel_calibration() {
        let start = 5;
        let count = 145;
        let mut raw = vec![0.; start + count];
        raw[start + count - 1] = 8.;
        let source = dataset(vec![raw.clone(), raw.iter().map(|value| value * -2.).collect()]);
        let mut options = AnalysisOptions::default();
        options.calibrations = source.channel_names.iter().map(|name| super::super::Calibration {
            factor: if name == "force" { 2. } else { 3. },
            unit: "V".to_owned(),
        }).collect();
        let estimate = recording_joint(
            &source, &options, start as u64..(start + count) as u64, &[0], &[1],
            &mimo::EstimateOptions { block_size: 64, regularization_floor: 0., ..Default::default() },
            |offset, size| {
                let offset = offset as usize;
                let size = size.min(31);
                Ok(source.values.iter().map(|row| row[offset..offset + size].to_vec()).collect())
            }, &AtomicBool::new(false), &mut |_, _| {},
        ).unwrap();
        assert_eq!(estimate.segments, 3);
        assert!(estimate.input_psd.values[7][0][0].re > 0.);
        assert!((estimate.transfer.values[7][0][0] - Complex64::from(-3.)).norm() < 1e-12);

        options.block_size = 64;
        for periodogram in [false, true] {
            let pairs = recording_target_pairs(
                &options, start as u64..(start + count) as u64, source.sample_rate, 2,
                [(0, 2.), (1, 3.), (0, 2.)], periodogram,
                |offset, size| {
                    let offset = offset as usize;
                    Ok(source.values.iter().map(|row| row[offset..offset + size].to_vec()).collect())
                }, &AtomicBool::new(false),
            ).unwrap().unwrap();
            assert_eq!(pairs[0].primary.x[0], source.sample_rate / if periodogram { 145. } else { 64. });
            let power = pairs[0].primary.y[7].re;
            assert!(power > 0.);
            assert!((pairs[1].primary.y[7] / power - Complex64::from(-3.)).norm() < 1e-12);
        }
    }
}
