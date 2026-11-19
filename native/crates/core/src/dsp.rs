use crate::{AveragingConfig, Error, Frame, Measurement, Result, SessionConfig};
use num_complex::Complex64;
use rustfft::{Fft, FftPlanner};
use std::{f64::consts::PI, sync::Arc};

#[derive(Clone, Copy, Debug)]
pub enum Window { Boxcar, HannPeriodic, HannSymmetric }

pub fn window(n: usize, kind: Window) -> Vec<f64> {
    let denominator = match kind { Window::HannSymmetric => n.saturating_sub(1).max(1), _ => n.max(1) } as f64;
    (0..n).map(|i| match kind {
        Window::Boxcar => 1.0,
        _ => 0.5 - 0.5 * (2.0 * PI * i as f64 / denominator).cos(),
    }).collect()
}

pub struct Spectrum {
    n: usize,
    fft: Arc<dyn Fft<f64>>,
    buffer: Vec<Complex64>,
    scratch: Vec<Complex64>,
}
impl Spectrum {
    pub fn new(n: usize) -> Result<Self> {
        if !(2..=1_048_576).contains(&n) { return Err(Error::Invalid("Invalid FFT length".into())); }
        let fft = FftPlanner::new().plan_fft_forward(n);
        let scratch = vec![Complex64::default(); fft.get_inplace_scratch_len()];
        Ok(Self { n, fft, buffer: vec![Complex64::default(); n], scratch })
    }
    pub fn transform(&mut self, values: &[f64], weights: &[f64], detrend: bool) -> Result<Vec<Complex64>> {
        if values.len() != self.n || weights.len() != self.n || values.iter().any(|v| !v.is_finite()) {
            return Err(Error::Invalid("FFT input shape/nonfinite values".into()));
        }
        let mean = if detrend { values.iter().sum::<f64>() / self.n as f64 } else { 0.0 };
        for i in 0..self.n { self.buffer[i] = Complex64::new((values[i] - mean) * weights[i], 0.0); }
        self.fft.process_with_scratch(&mut self.buffer, &mut self.scratch);
        Ok(self.buffer[..self.n / 2 + 1].to_vec())
    }
}

pub fn frequencies(n: usize, fs: f64) -> Vec<f64> {
    (0..=n / 2).map(|i| i as f64 * fs / n as f64).collect()
}
fn sided(i: usize, n: usize) -> f64 {
    if i == 0 || (n % 2 == 0 && i == n / 2) { 1.0 } else { 2.0 }
}

pub fn legacy_fft(values: &[f64], kind: Window) -> Result<Vec<Complex64>> {
    let n = values.len();
    let weights = window(n, kind);
    let gain = weights.iter().sum::<f64>();
    if gain <= 0.0 { return Err(Error::Invalid("Window has zero coherent gain".into())); }
    let mut result = Spectrum::new(n)?.transform(values, &weights, false)?;
    for (i, value) in result.iter_mut().enumerate() { *value *= sided(i, n).sqrt() / gain; }
    Ok(result)
}

pub fn periodogram(values: &[f64], fs: f64, kind: Window, detrend: bool) -> Result<(Vec<f64>, Vec<f64>)> {
    if !fs.is_finite() || fs <= 0.0 { return Err(Error::Invalid("Invalid PSD sample rate".into())); }
    let weights = window(values.len(), kind);
    let scale = fs * weights.iter().map(|v| v * v).sum::<f64>();
    if scale <= 0.0 { return Err(Error::Invalid("Window has zero energy".into())); }
    let transform = Spectrum::new(values.len())?.transform(values, &weights, detrend)?;
    Ok((frequencies(values.len(), fs), transform.iter().enumerate()
        .map(|(i, v)| v.norm_sqr() * sided(i, values.len()) / scale).collect()))
}

#[derive(Debug, Clone)]
pub struct Welch {
    pub frequencies: Vec<f64>,
    pub reference_psd: Vec<f64>,
    pub response_psd: Vec<f64>,
    pub cross_psd: Vec<Complex64>,
    pub frf: Vec<Complex64>,
    pub coherence: Vec<f64>,
}

pub fn welch(reference: &[f64], response: &[f64], fs: f64, block: usize, overlap_percent: f64,
    kind: Window, detrend: bool) -> Result<Welch> {
    if reference.len() != response.len() || !fs.is_finite() || fs <= 0.0
        || !overlap_percent.is_finite() || !(0.0..100.0).contains(&overlap_percent) {
        return Err(Error::Invalid("Invalid Welch parameters".into()));
    }
    let n = block.min(reference.len());
    let scaled = n as f64 * overlap_percent / 100.0;
    let lower = scaled.floor();
    let round_up = scaled - lower > 0.5 || (scaled - lower == 0.5 && lower as usize % 2 == 1);
    let overlap = (lower as usize + usize::from(round_up)).min(n.saturating_sub(1));
    let hop = n.saturating_sub(overlap).max(1);
    let mut fft = Spectrum::new(n)?;
    let weights = window(n, kind);
    let energy = weights.iter().map(|v| v * v).sum::<f64>();
    if energy <= 0.0 { return Err(Error::Invalid("Window has zero energy".into())); }
    let mut pxx = vec![0.0; n / 2 + 1];
    let mut pyy = pxx.clone();
    let mut cross = vec![Complex64::default(); pxx.len()];
    let mut segments = 0usize;
    for start in (0..=reference.len() - n).step_by(hop) {
        let x = fft.transform(&reference[start..start + n], &weights, detrend)?;
        let y = fft.transform(&response[start..start + n], &weights, detrend)?;
        for i in 0..pxx.len() {
            let scale = sided(i, n) / (fs * energy);
            pxx[i] += x[i].norm_sqr() * scale;
            pyy[i] += y[i].norm_sqr() * scale;
            cross[i] += x[i].conj() * y[i] * scale;
        }
        segments += 1;
    }
    for i in 0..pxx.len() {
        pxx[i] /= segments as f64; pyy[i] /= segments as f64; cross[i] /= segments as f64;
    }
    // A mean-removed rectangular block has zero DC by definition. Tiny
    // summation residuals must not turn 0/0 into an arbitrary DC transfer.
    if detrend && matches!(kind, Window::Boxcar) {
        pxx[0] = 0.0; pyy[0] = 0.0; cross[0] = Complex64::default();
    }
    let frf = cross.iter().zip(&pxx).map(|(xy, xx)|
        if *xx > 0.0 { *xy / xx } else { Complex64::default() }).collect();
    let coherence = cross.iter().enumerate().map(|(i, xy)| {
        let denominator = pxx[i] * pyy[i];
        if denominator > 0.0 { xy.norm_sqr() / denominator } else { f64::NAN }
    }).collect();
    Ok(Welch { frequencies: frequencies(n, fs), reference_psd: pxx, response_psd: pyy,
        cross_psd: cross, frf, coherence })
}

pub struct Processor {
    session: SessionConfig,
    average: bool,
    pub accepted: usize,
    state: Option<Measurement>,
}
impl Processor {
    pub fn new(session: SessionConfig, average: bool) -> Result<Self> {
        session.validate()?;
        Ok(Self { session, average, accepted: 0, state: None })
    }
    pub fn reset(&mut self) { self.accepted = 0; self.state = None; }
    pub fn process(&mut self, frame: &Frame) -> Result<Measurement> {
        let n = frame.validate()?;
        let config = &self.session.acquisition;
        let kind = if matches!(config.processing_window.as_str(), "hann" | "hanning") {
            Window::HannPeriodic } else { Window::Boxcar };
        let power_scale = if matches!(kind, Window::Boxcar) { 1.0 } else { 2.0 / 3.0 };
        let reference = frame.channel_names.iter().position(|c| c == &config.reference_channel).unwrap_or(0);
        let time_data=crate::impact::windowed(frame,config);
        let raw_fft = time_data.iter().map(|row|legacy_fft(row,kind)).collect::<Result<Vec<_>>>()?;
        let raw_power: Vec<Vec<f64>> = raw_fft.iter().map(|row| row.iter().map(|v| v.norm_sqr() * power_scale).collect()).collect();
        let raw_cross: Vec<Vec<Complex64>> = raw_fft.iter().map(|row| row.iter().zip(&raw_fft[reference])
            .map(|(y, x)| x.conj() * y * power_scale).collect()).collect();
        let mut measurement = Measurement {
            sample_rate: frame.sample_rate, channel_names: frame.channel_names.clone(), time_data,
            frequencies: frequencies(n, frame.sample_rate), fft: raw_fft, autospectrum: raw_power,
            psd: vec![], cross_spectrum: raw_cross, frf: vec![], coherence: vec![],
            average_count: 0, frame_index: frame.frame_index, metadata: frame.metadata.clone(),
        };
        if self.average&&config.averaging.mode=="peak"{
            for row in measurement.fft.iter_mut().chain(measurement.cross_spectrum.iter_mut()){
                for value in row{*value=Complex64::new(value.norm(),0.);}
            }
        }
        let same_shape = self.state.as_ref().map_or(false, |old| old.channel_names == measurement.channel_names
            && old.frequencies == measurement.frequencies);
        if !same_shape { self.accepted = 0; self.state = None; }
        self.accepted += 1;
        if self.average {
            if let Some(old) = &self.state {
                for channel in 0..measurement.fft.len() {
                    for i in 0..measurement.fft[channel].len() {
                        measurement.fft[channel][i] = average_complex(old.fft[channel][i], measurement.fft[channel][i],
                            self.accepted, &config.averaging);
                        measurement.autospectrum[channel][i] = average_real(old.autospectrum[channel][i],
                            measurement.autospectrum[channel][i], self.accepted, &config.averaging);
                        measurement.cross_spectrum[channel][i] = average_complex(old.cross_spectrum[channel][i],
                            measurement.cross_spectrum[channel][i], self.accepted, &config.averaging);
                    }
                }
            }
            measurement.average_count = if matches!(config.averaging.mode.as_str(), "linear" | "peak") {
                self.accepted.min(config.averaging.count.max(1)) } else { self.accepted };
        }
        let rbw = frame.sample_rate / n as f64;
        measurement.psd = measurement.autospectrum.iter().map(|row| row.iter().map(|v| v / rbw).collect()).collect();
        if self.average {
            for channel in 0..measurement.fft.len() {
                measurement.frf.push(measurement.cross_spectrum[channel].iter().enumerate().map(|(i, xy)| {
                    let xx = measurement.autospectrum[reference][i];
                    if xx > 0.0 { *xy / xx } else { Complex64::default() }
                }).collect());
                measurement.coherence.push(measurement.cross_spectrum[channel].iter().enumerate().map(|(i, xy)| {
                    let denominator = measurement.autospectrum[reference][i] * measurement.autospectrum[channel][i];
                    if denominator > 0.0 { xy.norm_sqr() / denominator } else { 0.0 }
                }).collect());
            }
        }
        self.state = Some(measurement.clone());
        Ok(measurement)
    }
}

fn average_real(old: f64, new: f64, count: usize, config: &AveragingConfig) -> f64 {
    match config.mode.as_str() {
        "off" => new,
        "peak" => old.abs().max(new.abs()),
        "exponential" => old + config.exponential_alpha.clamp(0.0, 1.0) * (new - old),
        _ if count > config.count.max(1) => old,
        _ => old + (new - old) / count as f64,
    }
}
fn average_complex(old: Complex64, new: Complex64, count: usize, config: &AveragingConfig) -> Complex64 {
    if config.mode == "peak" { return Complex64::new(old.norm().max(new.norm()), 0.0); }
    Complex64::new(average_real(old.re, new.re, count, config), average_real(old.im, new.im, count, config))
}

/// A display envelope only. Input samples remain untouched for DSP and storage.
pub fn min_max_envelope(values: &[f64], width: usize) -> Vec<(usize, f64)> {
    if width == 0 { return vec![]; }
    if values.len() <= width * 2 { return values.iter().copied().enumerate().collect(); }
    let mut result = Vec::with_capacity(width * 2);
    for bucket in 0..width {
        let start = bucket * values.len() / width;
        let end = ((bucket + 1) * values.len() / width).max(start + 1);
        if values[start..end].iter().any(|value|!value.is_finite()){
            // An incomplete display pixel is a gap, never a fabricated bridge.
            result.push((start,f64::NAN));continue;
        }
        let mut min = start; let mut max = start;
        for i in start + 1..end {
            if values[i] < values[min] { min = i; }
            if values[i] > values[max] { max = i; }
        }
        if min <= max { result.extend([(min, values[min]), (max, values[max])]); }
        else { result.extend([(max, values[max]), (min, values[min])]); }
    }
    result
}

pub fn frequency_integrate(values: &[Complex64], frequencies: &[f64], order: i32) -> Result<Vec<Complex64>> {
    if values.len() != frequencies.len() || order.abs() > 4 {
        return Err(Error::Invalid("Invalid frequency integration shape/order".into()));
    }
    Ok(values.iter().zip(frequencies).map(|(v, f)| {
        if *f <= 0.0 { return if order > 0 { Complex64::new(f64::NAN, f64::NAN) } else { *v }; }
        let jw = Complex64::new(0.0, 2.0 * PI * f);
        *v / jw.powi(order)
    }).collect())
}

pub fn inverse_real(values: &[Complex64], n: usize) -> Result<Vec<f64>> {
    if values.len() != n / 2 + 1 || n < 2 { return Err(Error::Invalid("Invalid real inverse FFT shape".into())); }
    let mut buffer = vec![Complex64::default(); n];
    buffer[..values.len()].copy_from_slice(values);
    for i in 1..=(n - 1) / 2 { buffer[n - i] = values[i].conj(); }
    FftPlanner::new().plan_fft_inverse(n).process(&mut buffer);
    Ok(buffer.iter().map(|v| v.re / n as f64).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sine(n: usize, fs: f64, f: f64, amplitude: f64) -> Vec<f64> {
        (0..n).map(|i| amplitude * (2.0 * PI * f * i as f64 / fs).sin()).collect()
    }
    #[test]
    fn legacy_fft_is_rms_and_hann_power_is_energy_corrected() {
        for kind in [Window::Boxcar, Window::HannPeriodic] {
            let values = sine(1024, 1024.0, 64.0, 2.0);
            let fft = legacy_fft(&values, kind).unwrap();
            assert!((fft[64].norm() - 2f64.sqrt()).abs() < 1e-12);
            let factor = if matches!(kind, Window::Boxcar) { 1.0 } else { 2.0 / 3.0 };
            assert!((fft.iter().map(|v| v.norm_sqr() * factor).sum::<f64>() - 2.0).abs() < 1e-12);
        }
    }
    #[test]
    fn periodogram_handles_even_odd_dc_and_nyquist() {
        for n in [1023, 1024] {
            let input = vec![2.0; n];
            let (_, p) = periodogram(&input, 1024.0, Window::Boxcar, false).unwrap();
            assert!((p.iter().sum::<f64>() * 1024.0 / n as f64 - 4.0).abs() < 1e-10);
            let (_, removed) = periodogram(&input, 1024.0, Window::Boxcar, true).unwrap();
            assert!(removed.iter().all(|v| *v < 1e-20));
        }
    }
    #[test]
    fn welch_preserves_gain_and_phase() {
        let x = sine(8192, 1024.0, 64.0, 1.0);
        let y: Vec<_> = x.iter().map(|v| -3.0 * v).collect();
        let estimate = welch(&x, &y, 1024.0, 1024, 50.0, Window::HannPeriodic, true).unwrap();
        assert!((estimate.frf[64].re + 3.0).abs() < 1e-12);
        assert!(estimate.frf[64].im.abs() < 1e-12);
        assert!((estimate.coherence[64] - 1.0).abs() < 1e-12);
    }
    #[test]
    fn average_freezes_spectra_at_target_but_not_time_preview() {
        let mut session = SessionConfig::default();
        session.acquisition.averaging.count = 2;
        let mut processor = Processor::new(session, true).unwrap();
        let make = |gain, index| Frame { sample_rate: 1024.0, channel_names: vec!["ai0".into()],
            volts: vec![sine(1024, 1024.0, 64.0, gain)], frame_index: index, start_unix_ns: 0,
            metadata: Default::default() };
        processor.process(&make(1.0, 0)).unwrap();
        let two = processor.process(&make(2.0, 1)).unwrap();
        let three = processor.process(&make(3.0, 2)).unwrap();
        assert_eq!(three.average_count, 2);
        assert_eq!(three.autospectrum, two.autospectrum);
        assert_ne!(three.time_data, two.time_data);
    }
    #[test]
    fn envelope_keeps_an_isolated_peak_and_sample_order() {
        let mut values = vec![0.0; 10000]; values[6789] = 99.0; values[6790] = -50.0;
        let display = min_max_envelope(&values, 100);
        assert!(display.contains(&(6789, 99.0)) && display.contains(&(6790, -50.0)));
        assert!(display.windows(2).all(|v| v[0].0 <= v[1].0));
        assert_eq!(values.len(), 10000);
    }
    #[test]
    fn integration_retains_phase_and_marks_dc_undefined() {
        let integrated = frequency_integrate(&[Complex64::new(1.0, 0.0); 2], &[0.0, 10.0], 1).unwrap();
        assert!(integrated[0].re.is_nan());
        assert!((integrated[1].im + 1.0 / (20.0 * PI)).abs() < 1e-14);
    }
    #[test]
    fn display_envelope_keeps_missing_pixels_as_gaps(){
        let mut values=vec![0.0;1000];values[300..400].fill(f64::NAN);values[789]=99.0;
        let display=min_max_envelope(&values,100);
        assert!(display.iter().any(|(index,value)|*index>=300&&*index<400&&value.is_nan()));
        assert!(display.contains(&(789,99.0)));
    }
}
