use crate::{Error, Result};
use nalgebra::{DMatrix, DVector};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct FilterConfig {
    pub lowpass_enabled: bool,
    pub lowpass_hz: f64,
    pub highpass_enabled: bool,
    pub highpass_hz: f64,
    pub detrend_enabled: bool,
    pub order: usize,
}
impl Default for FilterConfig {
    fn default() -> Self {
        Self { lowpass_enabled: false, lowpass_hz: 100.0, highpass_enabled: false,
            highpass_hz: 5.0, detrend_enabled: false, order: 4 }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Filtered {
    pub values: Vec<f64>,
    pub trim_samples: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Coefficients {
    pub b: Vec<f64>,
    pub a: Vec<f64>,
}

fn polynomial(roots: &[Complex64]) -> Vec<Complex64> {
    let mut coefficients = vec![Complex64::new(1.0, 0.0)];
    for root in roots {
        let mut next = vec![Complex64::default(); coefficients.len() + 1];
        for (i, coefficient) in coefficients.iter().enumerate() {
            next[i] += coefficient;
            next[i + 1] -= coefficient * root;
        }
        coefficients = next;
    }
    coefficients
}

pub fn butterworth(rate: f64, order: usize, low: Option<f64>, high: Option<f64>) -> Result<Coefficients> {
    if !rate.is_finite() || rate <= 0.0 || !(1..=12).contains(&order)
        || low.into_iter().chain(high).any(|v| !v.is_finite() || v <= 0.0 || v >= rate / 2.0)
        || low.zip(high).map_or(false, |(low, high)| high >= low)
        || (low.is_none() && high.is_none()) {
        return Err(Error::Invalid("Invalid Butterworth order, rate or passband".into()));
    }
    let poles: Vec<_> = (0..order).map(|k| {
        let m = -(order as f64) + 1.0 + 2.0 * k as f64;
        -Complex64::from_polar(1.0, PI * m / (2.0 * order as f64))
    }).collect();
    let warp = |f: f64| 2.0 * rate * (PI * f / rate).tan();
    let (zeros, poles, gain) = match (low, high) {
        (Some(low), None) => {
            let cutoff = warp(low);
            (vec![], poles.iter().map(|p| p * cutoff).collect::<Vec<_>>(), cutoff.powi(order as i32))
        }
        (None, Some(high)) => {
            let cutoff = warp(high);
            let gain = (Complex64::new(1.0, 0.0) /
                poles.iter().map(|p| -*p).product::<Complex64>()).re;
            (vec![Complex64::default(); order], poles.iter().map(|p| cutoff / p).collect(), gain)
        }
        (Some(low), Some(high)) => {
            let width = warp(low) - warp(high);
            let center_squared = warp(low) * warp(high);
            let transformed = poles.iter().flat_map(|pole| {
                let p = pole * width / 2.0;
                let root = (p * p - center_squared).sqrt();
                [p + root, p - root]
            }).collect();
            (vec![Complex64::default(); order], transformed, width.powi(order as i32))
        }
        _ => unreachable!(),
    };
    let scale = 2.0 * rate;
    let gain = gain * (zeros.iter().map(|z| scale - z).product::<Complex64>() /
        poles.iter().map(|p| scale - p).product::<Complex64>()).re;
    let mut digital_zeros: Vec<_> = zeros.iter().map(|z| (scale + z) / (scale - z)).collect();
    digital_zeros.extend(vec![Complex64::new(-1.0, 0.0); poles.len() - zeros.len()]);
    let digital_poles: Vec<_> = poles.iter().map(|p| (scale + p) / (scale - p)).collect();
    let b: Vec<_> = polynomial(&digital_zeros).iter().map(|v| v.re * gain).collect();
    let a: Vec<_> = polynomial(&digital_poles).iter().map(|v| v.re).collect();
    if b.iter().chain(&a).any(|v| !v.is_finite()) {
        return Err(Error::Invalid("Nonfinite filter coefficients".into()));
    }
    Ok(Coefficients { b, a })
}

pub(crate) fn steady_state(coefficients: &Coefficients) -> Result<Vec<f64>> {
    let n = coefficients.a.len().max(coefficients.b.len()) - 1;
    let b0 = coefficients.b[0];
    let mut matrix = DMatrix::<f64>::identity(n, n);
    let mut rhs = DVector::<f64>::zeros(n);
    for row in 0..n {
        let a = coefficients.a.get(row + 1).copied().unwrap_or(0.0);
        let b = coefficients.b.get(row + 1).copied().unwrap_or(0.0);
        matrix[(row, 0)] += a;
        if row + 1 < n { matrix[(row, row + 1)] -= 1.0; }
        rhs[row] = b - a * b0;
    }
    let solution = matrix.lu().solve(&rhs)
        .ok_or_else(|| Error::Invalid("Singular filter initial condition".into()))?;
    Ok(solution.as_slice().to_vec())
}
pub(crate) fn filter_in_place(values: &mut [f64], coefficients: &Coefficients, state: &mut [f64]) {
    for input in values {
        let output = coefficients.b[0] * *input + state[0];
        for i in 0..state.len() {
            state[i] = state.get(i + 1).copied().unwrap_or(0.0)
                + coefficients.b.get(i + 1).copied().unwrap_or(0.0) * *input
                - coefficients.a.get(i + 1).copied().unwrap_or(0.0) * output;
        }
        *input = output;
    }
}
pub(crate) fn odd_extension(values: &[f64], count: usize) -> Vec<f64> {
    let mut extended = Vec::with_capacity(values.len() + 2 * count);
    extended.extend((1..=count).rev().map(|i| 2.0 * values[0] - values[i]));
    extended.extend_from_slice(values);
    extended.extend((1..=count).map(|i| 2.0 * values[values.len() - 1] - values[values.len() - 1 - i]));
    extended
}
pub fn filtfilt(values: &[f64], coefficients: &Coefficients) -> Result<Vec<f64>> {
    let edge = 3 * coefficients.a.len().max(coefficients.b.len());
    if values.len() <= edge || values.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("Signal is too short or nonfinite for zero-phase filtering".into()));
    }
    let mut extended = odd_extension(values, edge);
    let state = steady_state(coefficients)?;
    let mut initial: Vec<_> = state.iter().map(|v| v * extended[0]).collect();
    filter_in_place(&mut extended, coefficients, &mut initial);
    extended.reverse();
    let mut initial: Vec<_> = state.iter().map(|v| v * extended[0]).collect();
    filter_in_place(&mut extended, coefficients, &mut initial);
    extended.reverse();
    let result = extended[edge..edge + values.len()].to_vec();
    if result.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("Filter produced nonfinite samples".into()));
    }
    Ok(result)
}

pub fn remove_mean(values: &[f64]) -> Vec<f64> {
    let mean = values.iter().sum::<f64>() / values.len().max(1) as f64;
    values.iter().map(|v| v - mean).collect()
}
pub fn detrend_linear(values: &[f64]) -> Vec<f64> {
    if values.len() < 2 { return remove_mean(values); }
    let n = values.len() as f64;
    let center = (n - 1.0) / 2.0;
    let mean = values.iter().sum::<f64>() / n;
    let covariance = values.iter().enumerate().map(|(i, v)| (i as f64 - center) * (v - mean)).sum::<f64>();
    let variance = n * (n * n - 1.0) / 12.0;
    values.iter().enumerate().map(|(i, v)| v - mean - covariance / variance * (i as f64 - center)).collect()
}
pub(crate) struct FilterPlan {
    pub coefficients: Option<Coefficients>,
    pub pad: usize,
    pub trim: usize,
}

pub(crate) fn plan(count: usize, rate: f64, config: &FilterConfig) -> Result<Option<FilterPlan>> {
    if !rate.is_finite() || rate <= 0.0 {
        return Err(Error::Invalid("Invalid signal or sampling rate for filtering".into()));
    }
    let cutoff = |enabled, value: f64| (enabled && value > 0. && value < rate / 2.).then_some(value);
    let low = cutoff(config.lowpass_enabled, config.lowpass_hz);
    let high = cutoff(config.highpass_enabled, config.highpass_hz);
    if low.zip(high).is_some_and(|(low, high)| high >= low)
        || (low.is_none() && high.is_none() && !config.detrend_enabled)
        || count < config.order.saturating_add(1).saturating_mul(3).max(12)
    {
        return Ok(None);
    }
    if low.is_none() && high.is_none() {
        return Ok(Some(FilterPlan { coefficients: None, pad: 0, trim: 0 }));
    }
    let coefficients = butterworth(rate, config.order, low, high)?;
    let pad = ((count - 1) / 2).min((3 * coefficients.a.len().max(coefficients.b.len())).max(24));
    let minimum = low.into_iter().chain(high).fold(f64::INFINITY, f64::min);
    let edge = ((config.order as f64 / minimum).max(0.02) * rate).ceil() as usize;
    let trim = edge.min((count - 2) / 2).min((pad + 1) / 2);
    Ok(Some(FilterPlan { coefficients: Some(coefficients), pad, trim }))
}

pub fn apply(values: &[f64], rate: f64, config: &FilterConfig) -> Result<Filtered> {
    if values.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("Invalid signal or sampling rate for filtering".into()));
    }
    let Some(plan) = plan(values.len(), rate, config)? else {
        return Ok(Filtered { values: values.to_vec(), trim_samples: 0 });
    };
    let work = if config.detrend_enabled { detrend_linear(values) } else { remove_mean(values) };
    let values = if let Some(coefficients) = plan.coefficients {
        let extended = odd_extension(&work, plan.pad);
        filtfilt(&extended, &coefficients)?[plan.pad..plan.pad + work.len()].to_vec()
    } else {
        work
    };
    Ok(Filtered { values, trim_samples: plan.trim })
}

pub struct DcRemoval {
    b0: f64,
    a1: f64,
    previous_input: Option<f64>,
    previous_output: f64,
}
impl DcRemoval {
    pub fn new(rate: f64, cutoff: f64, baseline: Option<f64>) -> Result<Self> {
        if !rate.is_finite() || rate <= 0.0 || !cutoff.is_finite() || cutoff <= 0.0
            || cutoff >= rate / 2.0 || baseline.map_or(false, |v| !v.is_finite()) {
            return Err(Error::Invalid("Invalid DC removal rate, cutoff or baseline".into()));
        }
        let k = (PI * cutoff / rate).tan();
        Ok(Self { b0: 1.0 / (1.0 + k), a1: (k - 1.0) / (k + 1.0),
            previous_input: baseline, previous_output: 0.0 })
    }
    pub fn process(&mut self, values: &[f64]) -> Result<Vec<f64>> {
        let mut output = values.to_vec();
        self.process_in_place(&mut output)?;
        Ok(output)
    }
    pub fn process_in_place(&mut self, values: &mut [f64]) -> Result<()> {
        if values.iter().any(|v| !v.is_finite()) { return Err(Error::Invalid("Nonfinite DC removal input".into())); }
        for value in values {
            let input = *value;
            let previous = self.previous_input.unwrap_or(input);
            let output = self.b0 * (input - previous) - self.a1 * self.previous_output;
            self.previous_input = Some(input); self.previous_output = output;
            *value = output;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dc_filter_retains_state_at_arbitrary_frame_boundaries() {
        let values: Vec<_> = (0..4096).map(|i| 2.0 + (i as f64 * 0.1).sin()).collect();
        let mut continuous = DcRemoval::new(1000.0, 0.7, None).unwrap();
        let expected = continuous.process(&values).unwrap();
        let mut chunked = DcRemoval::new(1000.0, 0.7, None).unwrap();
        let result: Vec<_> = values.chunks(37).flat_map(|chunk| chunked.process(chunk).unwrap()).collect();
        assert_eq!(result, expected);
        assert_eq!(result[0], 0.0);
    }
    #[test]
    fn zero_phase_filter_preserves_passband_and_rejects_stopband() {
        let rate = 1024.0;
        let values: Vec<_> = (0..8192).map(|i| {
            let t = i as f64 / rate;
            (2.0 * PI * 20.0 * t).sin() + (2.0 * PI * 250.0 * t).sin()
        }).collect();
        let result = apply(&values, rate, &FilterConfig { lowpass_enabled: true,
            lowpass_hz: 60.0, ..Default::default() }).unwrap();
        let (_, psd) = crate::dsp::periodogram(&result.values[1024..7168], rate,
            crate::dsp::Window::Boxcar, false).unwrap();
        assert!(psd[120] > 100000.0 * psd[1500]);
        assert!(result.trim_samples > 0);
        assert_eq!(values.len(), result.values.len());
    }

    #[test]
    fn offline_analysis_ignores_unusable_cutoffs_and_short_windows() {
        let values: Vec<_> = (0..64).map(|i| 0.5 + (i as f64 / 4.).sin()).collect();
        let config = FilterConfig { highpass_enabled: true, lowpass_enabled: true,
            lowpass_hz: 0., highpass_hz: 128., ..Default::default() };
        let unchanged = apply(&values, 256., &config).unwrap();
        assert_eq!(unchanged.values, values);
        assert_eq!(unchanged.trim_samples, 0);

        let valid_highpass = FilterConfig { lowpass_hz: 256., highpass_hz: 4., ..config };
        let ignored_lowpass = apply(&values, 256., &valid_highpass).unwrap();
        let highpass_only = apply(&values, 256., &FilterConfig {
            lowpass_enabled: false, ..valid_highpass
        }).unwrap();
        assert_eq!(ignored_lowpass.values, highpass_only.values);
        assert_eq!(ignored_lowpass.trim_samples, highpass_only.trim_samples);

        let crossed = FilterConfig { lowpass_hz: 4., highpass_hz: 8., ..config };
        assert_eq!(apply(&values, 256., &crossed).unwrap().values, values);
        assert_eq!(apply(&values[..8], 256., &valid_highpass).unwrap().values, values[..8]);
    }
}
