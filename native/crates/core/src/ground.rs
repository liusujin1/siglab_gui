use crate::{Error, Result};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Quantity { Original, Acceleration, Velocity, Displacement, Force }
impl Default for Quantity { fn default() -> Self { Self::Original } }
impl Quantity {
    pub fn order(self) -> i32 {
        match self { Self::Velocity => 1, Self::Displacement => 2, _ => 0 }
    }
    pub fn time_unit(self) -> &'static str {
        match self { Self::Acceleration => "m/s^2", Self::Velocity => "um/s",
            Self::Displacement => "um", Self::Force => "N",Self::Original=>"" }
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RealCurve {
    pub x: Vec<f64>,
    pub y: Vec<f64>,
}
impl RealCurve {
    pub fn validate(&self) -> Result<()> {
        if self.x.len() != self.y.len() || self.x.iter().chain(&self.y).any(|v| !v.is_finite())
            || self.x.windows(2).any(|v| v[1] <= v[0]) {
            return Err(Error::Invalid("Invalid curve shape, values or axis order".into()));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OctaveBands {
    pub centers: Vec<f64>,
    pub lower: Vec<f64>,
    pub upper: Vec<f64>,
}
pub fn convert_time(values: &[f64], rate: f64, quantity: Quantity, highpass: Option<f64>) -> Result<Vec<f64>> {
    if !rate.is_finite() || rate <= 0.0 || values.len() < 2 || values.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("Invalid time-series conversion input".into()));
    }
    if quantity.order() == 0 { return Ok(values.to_vec()); }
    let work = crate::filter::remove_mean(values);
    let n = work.len();
    let mut spectrum = crate::dsp::Spectrum::new(n)?.transform(&work, &vec![1.0; n], false)?;
    for (index, value) in spectrum.iter_mut().enumerate() {
        let f = index as f64 * rate / n as f64;
        if index == 0 || highpass.map_or(false, |cutoff| f < cutoff) { *value = Complex64::default(); }
        else { *value = *value / Complex64::new(0.0, 2.0 * PI * f).powi(quantity.order()) * 1e6; }
    }
    crate::dsp::inverse_real(&spectrum, n)
}
pub fn convert_psd(frequencies: &[f64], power: &[f64], quantity: Quantity, highpass: Option<f64>) -> RealCurve {
    let mut result = RealCurve { x: vec![], y: vec![] };
    for (&f, &p) in frequencies.iter().zip(power) {
        if !f.is_finite() || !p.is_finite() || f <= 0.0 || p <= 0.0 { continue; }
        if quantity.order() > 0 && highpass.map_or(false, |cutoff| f < cutoff) { continue; }
        let value = if quantity.order() == 0 { p } else {
            p / (2.0 * PI * f).powi(quantity.order() * 2) * 1e12
        };
        if value.is_finite() && value > 0.0 { result.x.push(f); result.y.push(value); }
    }
    result
}
pub fn cumulative(frequencies: &[f64], power: &[f64]) -> RealCurve {
    let mut points: Vec<_> = frequencies.iter().copied().zip(power.iter().copied())
        .filter(|(f, p)| f.is_finite() && p.is_finite() && *f > 0.0 && *p >= 0.0).collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    if points.len() < 2 { return RealCurve { x: vec![], y: vec![] }; }
    let mut sum = 0.0;
    let mut y = vec![0.0];
    for pair in points.windows(2) {
        sum += (pair[0].1 + pair[1].1) * 0.5 * (pair[1].0 - pair[0].0).max(0.0);
        y.push(3.0 * sum.max(0.0).sqrt());
    }
    RealCurve { x: points.iter().map(|v| v.0).collect(), y }
}
fn significant(value: f64, multiple: f64) -> f64 {
    if value == 0.0 { return 0.0; }
    let mut decade = value.abs().log10().ceil();
    if value.abs() == 10f64.powf(decade) { decade += 1.0; }
    let scale = 10f64.powf(3.0 - decade) / multiple;
    (scale * value).round() / scale
}
fn preferred(value: f64) -> f64 {
    let a = significant(value, 5.0);
    let b = significant(value, 100.0);
    if b != 0.0 && (100.0 * (1.0 - a / b)).abs() < 1.0 { b } else { a }
}
pub fn third_octave_bands(minimum: f64, maximum: f64) -> OctaveBands {
    let mut result = OctaveBands { centers: vec![], lower: vec![], upper: vec![] };
    if !minimum.is_finite() || !maximum.is_finite() || minimum <= 0.0 || maximum <= minimum { return result; }
    let upper_steps = (3.0 * (maximum / 1000.0).log2().ceil() + 1.0).round().max(1.0) as usize;
    let lower_steps = (3.0 * (1000.0 / minimum).log2().ceil() + 1.0).round().max(1.0) as usize;
    let ratio = 10f64.powf(0.1);
    let mut centers = vec![1000.0];
    let mut value = 1000.0;
    for _ in 0..upper_steps.min(4096) { value *= ratio; centers.push(value); }
    value = 1000.0;
    for _ in 0..lower_steps.min(4096) { value /= ratio; centers.push(value); }
    centers.sort_by(f64::total_cmp); centers.dedup();
    let edge_ratio = 2f64.powf(1.0 / 6.0);
    for center in centers {
        if center < maximum * edge_ratio && center > minimum / edge_ratio {
            result.centers.push(preferred(center));
            result.lower.push(significant(center / edge_ratio, 5.0));
            result.upper.push(significant(center * edge_ratio, 5.0));
        }
    }
    if result.upper.last().map_or(false, |v| maximum < *v) {
        result.centers.pop(); result.lower.pop(); result.upper.pop();
    }
    result
}
pub fn third_octave_velocity(frequencies: &[f64], acceleration_psd: &[f64], rbw: f64) -> RealCurve {
    let valid: Vec<_> = frequencies.iter().copied().zip(acceleration_psd.iter().copied())
        .filter(|(f, p)| f.is_finite() && p.is_finite() && *f > 0.0 && *p > 0.0).collect();
    let mut result = RealCurve { x: vec![], y: vec![] };
    if valid.len() < 2 || !rbw.is_finite() || rbw <= 0.0 { return result; }
    let low = valid.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let high = valid.iter().map(|p| p.0).fold(0.0, f64::max);
    let bands = third_octave_bands(low, high);
    for i in 0..bands.centers.len() {
        let variance: f64 = valid.iter().filter(|(f, _)| *f >= bands.lower[i] && *f <= bands.upper[i])
            .map(|(f, p)| p / (2.0 * PI * f).powi(2) * rbw).sum();
        if variance > 0.0 { result.x.push(bands.centers[i]); result.y.push(variance.sqrt() * 1e6); }
    }
    result
}
pub fn dynamic_stiffness(frequencies: &[f64], frf: &[Complex64], response_factor: f64, force_factor: f64) -> RealCurve {
    let mut result = RealCurve { x: vec![], y: vec![] };
    if force_factor == 0.0 || !response_factor.is_finite() || !force_factor.is_finite() { return result; }
    for (&f, &h) in frequencies.iter().zip(frf) {
        let denominator = h / (2.0 * PI * f).max(f64::EPSILON).powi(2) * (response_factor / force_factor);
        let value = 1.0 / denominator.norm();
        if f.is_finite() && f > 0.0 && value.is_finite() && value > 0.0 {
            result.x.push(f); result.y.push(value);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn integration_uses_micrometers_and_preserves_phase() {
        let values: Vec<_> = (0..1024).map(|i| (2.0 * PI * 16.0 * i as f64 / 1024.0).sin()).collect();
        let result = convert_time(&values, 1024.0, Quantity::Velocity, None).unwrap();
        for (i, value) in result.iter().enumerate() {
            let expected = -(2.0 * PI * 16.0 * i as f64 / 1024.0).cos() / (2.0 * PI * 16.0) * 1e6;
            assert!((value - expected).abs() < 1e-8);
        }
    }
    #[test]
    fn cumulative_is_three_sigma_and_zero_band_has_no_false_rms() {
        let result = cumulative(&[1.0, 2.0, 3.0], &[4.0; 3]);
        assert_eq!(result.y, vec![0.0, 6.0, 3.0 * 8f64.sqrt()]);
        assert!(third_octave_velocity(&[1.0, 2.0], &[0.0; 2], 1.0).y.is_empty());
    }
}
