use crate::{Error, Result};
use num_complex::Complex64;
use rustfft::FftPlanner;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TraceKind {
    Time, Fft, Autospectrum, Psd, CrossSpectrum, Frf, Coherence,
    AutoCorrelation, CrossCorrelation, ImpulseResponse, Cumulative, ThirdOctave, DynamicStiffness, Xy,
}
impl Default for TraceKind { fn default() -> Self { Self::Time } }

impl TraceKind {
    pub fn analysis_gain(self, scale: f64) -> f64 {
        match self {
            Self::Psd | Self::Autospectrum | Self::CrossSpectrum | Self::AutoCorrelation | Self::CrossCorrelation =>
                scale * scale,
            Self::Coherence | Self::DynamicStiffness => 1.,
            _ => scale,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ValueMode {
    Raw, Linear, Power, LinearPerSqrtHz, PowerPerHz, Pk, P2p, Mag, Db, DbPerSqrtHz,
    Real, Imag, Phase, PhaseU, Nyquist,
}
impl Default for ValueMode { fn default() -> Self { Self::Linear } }

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum XAxisUnit {
    #[default]
    Native,
    Milliseconds,
    Microseconds,
    Kilohertz,
    Rpm,
    Krpm,
}

impl XAxisUnit {
    pub fn choices(trace: TraceKind) -> &'static [(Self, &'static str)] {
        use XAxisUnit::*;
        match trace {
            TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse =>
                &[(Native, "s"), (Milliseconds, "ms"), (Microseconds, "µs")],
            TraceKind::Xy => &[],
            _ => &[(Native, "Hz"), (Kilohertz, "kHz"), (Rpm, "rpm"), (Krpm, "krpm")],
        }
    }

    pub fn symbol(self) -> Option<&'static str> {
        match self {
            Self::Native => None,
            Self::Milliseconds => Some("ms"),
            Self::Microseconds => Some("µs"),
            Self::Kilohertz => Some("kHz"),
            Self::Rpm => Some("rpm"),
            Self::Krpm => Some("krpm"),
        }
    }

    pub fn from_legacy(trace: TraceKind, index: usize) -> Self {
        Self::choices(trace).get(index.saturating_sub(1)).map_or(Self::Native, |&(unit, _)| unit)
    }

    pub fn legacy_index(self, trace: TraceKind) -> usize {
        Self::choices(trace).iter().position(|&(unit, _)| unit == self).map_or(1, |index| index + 1)
    }

    pub fn effective(self, choices: &[(Self, &str)]) -> Self {
        if choices.iter().any(|&(unit, _)| unit == self) { self } else { Self::Native }
    }

    fn scale(self) -> f64 {
        match self {
            Self::Native => 1.,
            Self::Milliseconds => 1e3,
            Self::Microseconds => 1e6,
            Self::Kilohertz => 1e-3,
            Self::Rpm => 60.,
            Self::Krpm => 0.06,
        }
    }

    pub fn display(self, canonical: f64) -> f64 { canonical * self.scale() }
    pub fn canonical(self, display: f64) -> f64 { display / self.scale() }
}

pub fn integration_order(index: usize) -> i32 {
    match index { 2 => -1, 3 => -2, 4 => 1, 5 => 2, _ => 0 }
}

pub fn spectral_values(
    kind: TraceKind, frequencies: &[f64], samples: &[Complex64], display: &PowerDisplay,
) -> Vec<f64> {
    let order = integration_order(display.integration_index);
    let scaled;
    let samples = if order != 0 && matches!(kind, TraceKind::Fft | TraceKind::Frf | TraceKind::CrossSpectrum) {
        scaled = frequencies.iter().zip(samples).map(|(&frequency, &sample)|
            scaled_sample(kind, frequency, sample, order)).collect::<Vec<_>>();
        &scaled
    } else {
        samples
    };
    if kind == TraceKind::CrossSpectrum && display.mode == ValueMode::Db {
        return samples.iter().map(|value| {
            if value.re.is_finite() && value.im.is_finite() {
                10. * value.norm().max(1e-307).log10()
            } else {
                f64::NAN
            }
        }).collect();
    }
    if order != 0 && matches!(kind, TraceKind::Fft | TraceKind::Frf | TraceKind::CrossSpectrum)
        && display.mode == ValueMode::PhaseU
    {
        // NumPy's unwrap accumulates NaN from the first undefined bin after spectral scaling.
        if let Some(gap) = samples.iter().position(|value| !value.re.is_finite() || !value.im.is_finite()) {
            let mut result = transform(&samples[..gap], display.mode);
            result.resize(samples.len(), f64::NAN);
            return result;
        }
    }
    transform(samples, display.mode)
}

pub fn is_nyquist(kind: TraceKind, mode: ValueMode) -> bool {
    mode == ValueMode::Nyquist && matches!(kind, TraceKind::Frf | TraceKind::CrossSpectrum)
}

pub fn is_xy_plane(kind: TraceKind, mode: ValueMode) -> bool {
    kind == TraceKind::Xy || is_nyquist(kind, mode)
}

pub fn paired_time_curve(x: &[f64], y: &[f64], x_factor: f64, y_factor: f64,
    x_mode: ValueMode, y_mode: ValueMode) -> crate::ground::RealCurve {
    let (x, y) = x.iter().zip(y).map(|(&x, &y)| {
        let x = real_display_value(TraceKind::Time, x_mode, x * x_factor);
        let y = real_display_value(TraceKind::Time, y_mode, y * y_factor);
        if x.is_finite() && y.is_finite() { (x, y) } else { (f64::NAN, f64::NAN) }
    }).unzip();
    crate::ground::RealCurve { x, y }
}

pub fn paired_fft_curve(
    x_bins: &[Complex64], y_bins: &[Complex64], frequencies: &[f64],
    x_factor: f64, y_factor: f64, x_mode: ValueMode, display: &PowerDisplay,
) -> crate::ground::RealCurve {
    let count = x_bins.len().min(y_bins.len()).min(frequencies.len());
    let y_samples: Vec<_> = y_bins[..count].iter().map(|bin| bin * y_factor).collect();
    let y_values = spectral_values(TraceKind::Fft, &frequencies[..count], &y_samples, display);
    let (x, y) = x_bins[..count].iter().zip(y_values).map(|(bin, y)| {
        let bin = bin * x_factor;
        let x = match x_mode {
            ValueMode::Imag => bin.im,
            ValueMode::Mag => bin.norm(),
            _ => bin.re,
        };
        if bin.re.is_finite() && bin.im.is_finite() && x.is_finite() && y.is_finite() {
            (x, y)
        } else {
            (f64::NAN, f64::NAN)
        }
    }).unzip();
    crate::ground::RealCurve { x, y }
}

pub fn real_display_value(kind: TraceKind, mode: ValueMode, value: f64) -> f64 {
    if !value.is_finite() || !matches!(kind,
        TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse)
    {
        return value;
    }
    match mode {
        ValueMode::Mag => value.abs(),
        ValueMode::Imag => 0.,
        _ => value,
    }
}

fn scaled_sample(kind: TraceKind, frequency: f64, sample: Complex64, order: i32) -> Complex64 {
    if order == 0 { return sample; }
    if frequency == 0. { return Complex64::new(f64::NAN, f64::NAN); }
    let omega = 2. * PI * frequency;
    let multiplier = if kind == TraceKind::CrossSpectrum {
        Complex64::new(omega.powi(2 * order), 0.)
    } else {
        Complex64::new(0., omega).powi(order)
    };
    sample * multiplier
}

pub fn spectral_curve(
    kind: TraceKind, frequencies: &[f64], samples: &[Complex64], display: &PowerDisplay,
) -> crate::ground::RealCurve {
    let count = frequencies.len().min(samples.len());
    let frequencies = &frequencies[..count];
    let samples = &samples[..count];
    let (x, y) = if is_nyquist(kind, display.mode) {
        let order = integration_order(display.integration_index);
        frequencies.iter().zip(samples).map(|(&frequency, &sample)| {
            let value = scaled_sample(kind, frequency, sample, order);
            if value.re.is_finite() && value.im.is_finite() { (value.re, value.im) }
            else { (f64::NAN, f64::NAN) }
        }).unzip()
    } else {
        (frequencies.to_vec(), spectral_values(kind, frequencies, samples, display))
    };
    crate::ground::RealCurve { x, y }
}
pub fn transform(values: &[Complex64], mode: ValueMode) -> Vec<f64> {
    let mut previous_phase: Option<f64> = None;
    let mut unwrapped = 0.0;
    values.iter().map(|value| {
        if !value.re.is_finite() || !value.im.is_finite() {
            previous_phase = None;
            return f64::NAN;
        }
        match mode {
            ValueMode::Raw | ValueMode::Power | ValueMode::PowerPerHz | ValueMode::Real => value.re,
            ValueMode::Linear | ValueMode::Mag => value.norm(),
            ValueMode::LinearPerSqrtHz => value.norm().max(1e-20).sqrt(),
            ValueMode::Pk => value.norm() * 2f64.sqrt(),
            ValueMode::P2p => value.norm() * 2.0 * 2f64.sqrt(),
            ValueMode::Db => 20.0 * value.norm().max(1e-20).log10(),
            ValueMode::DbPerSqrtHz => 20.0 * value.norm().sqrt().max(1e-20).log10(),
            ValueMode::Imag | ValueMode::Nyquist => value.im,
            ValueMode::Phase => value.arg().to_degrees(),
            ValueMode::PhaseU => {
                let phase = value.arg();
                if let Some(previous) = previous_phase {
                    let delta = phase - previous;
                    let mut corrected = (delta + PI).rem_euclid(2.0 * PI) - PI;
                    if corrected == -PI && delta > 0.0 { corrected = PI; }
                    unwrapped += if delta.abs() < PI { delta } else { corrected };
                } else { unwrapped = phase; }
                previous_phase = Some(phase);
                unwrapped.to_degrees()
            }
        }
    }).collect()
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerDisplay {
    pub mode: ValueMode,
    pub rbw_hz: f64,
    pub engineering_factor: f64,
    pub db_reference: f64,
    pub units_factor: f64,
    pub window_correction: f64,
    pub apply_window_correction: bool,
    /// Legacy yintfac index: 1 none, 2/3 integrate, 4/5 differentiate.
    pub integration_index: usize,
}
impl Default for PowerDisplay {
    fn default() -> Self {
        Self { mode: ValueMode::Power, rbw_hz: 1.0, engineering_factor: 1.0, db_reference: 1.0,
            units_factor: 1.0, window_correction: 1.0, apply_window_correction: false, integration_index: 1 }
    }
}
pub fn power_display(frequencies: &[f64], power: &[f64], config: &PowerDisplay) -> Vec<f64> {
    let eu = config.engineering_factor * config.units_factor;
    let window = if config.apply_window_correction { config.window_correction } else { 1.0 };
    frequencies.iter().zip(power).map(|(&f, &p)| {
        let omega = 2.0 * PI * f;
        let order = integration_order(config.integration_index);
        let integration = if order != 0 && omega == 0. { f64::NAN } else { omega.powi(2 * order) };
        let scaled = window * eu.powi(2) * p.abs() * integration;
        let density = scaled / config.rbw_hz.max(1e-20);
        if scaled.is_nan() && matches!(config.mode,ValueMode::Db|ValueMode::DbPerSqrtHz|ValueMode::Linear|
            ValueMode::LinearPerSqrtHz|ValueMode::Power|ValueMode::PowerPerHz|ValueMode::Pk|ValueMode::P2p) {
            return f64::NAN;
        }
        match config.mode {
            ValueMode::Db => 10.0 * (scaled / config.db_reference.abs().max(1e-20).powi(2)).max(1e-307).log10(),
            ValueMode::DbPerSqrtHz => 10.0 * (density / config.db_reference.abs().max(1e-20).powi(2)).max(1e-307).log10(),
            ValueMode::Linear => scaled.max(0.0).sqrt(),
            ValueMode::LinearPerSqrtHz => density.max(0.0).sqrt(),
            ValueMode::Power => scaled,
            ValueMode::PowerPerHz => density,
            ValueMode::Pk => scaled.max(0.0).sqrt() * 2f64.sqrt(),
            ValueMode::P2p => scaled.max(0.0).sqrt() * 2.0 * 2f64.sqrt(),
            _ => p.abs(),
        }
    }).collect()
}
pub fn correlation(response: &[f64], reference: &[f64]) -> Result<Vec<f64>> {
    if response.is_empty() || reference.is_empty() || response.iter().chain(reference).any(|v| !v.is_finite()) {
        return Err(Error::Invalid("Invalid correlation input".into()));
    }
    let count = response.len().checked_add(reference.len()).and_then(|n| n.checked_sub(1))
        .ok_or_else(|| Error::Invalid("Correlation length overflow".into()))?;
    if count > 2_097_152 { return Err(Error::Invalid("Correlation exceeds processing limit".into())); }
    let size = count.next_power_of_two();
    let mut x = vec![Complex64::default(); size];
    let mut y = x.clone();
    for (output, value) in x.iter_mut().zip(response) { output.re = *value; }
    for (output, value) in y.iter_mut().zip(reference) { output.re = *value; }
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(size);
    forward.process(&mut x); forward.process(&mut y);
    for (x, y) in x.iter_mut().zip(&y) { *x *= y.conj(); }
    planner.plan_fft_inverse(size).process(&mut x);
    Ok(x[size - (reference.len() - 1)..].iter().chain(&x[..response.len()])
        .map(|v| v.re / size as f64).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fft_channel_plane_keeps_bin_order_and_missing_coordinates() {
        let x = [Complex64::new(1., 2.), Complex64::new(-2., 3.), Complex64::new(0., 2.),
            Complex64::new(f64::NAN, 1.)];
        let y = [Complex64::new(3., 4.), Complex64::new(1., -2.), Complex64::new(5., 0.), Complex64::from(5.)];
        let display = PowerDisplay { mode: ValueMode::Imag, ..Default::default() };
        let curve = paired_fft_curve(&x, &y, &[0., 1., 2., 3.], 2., 3., ValueMode::Imag, &display);
        assert_eq!(curve.x[..3], [4., 6., 4.]);
        assert_eq!(curve.y[..3], [12., -6., 0.]);
        assert!(curve.x[3].is_nan() && curve.y[3].is_nan());
        let curve = paired_fft_curve(&x, &x, &[0., 1., 2.], 1., 1., ValueMode::Real, &display);
        assert_eq!(curve.x, [1., -2., 0.]);
        assert_eq!(curve.y, [2., 3., 2.]);
    }
    #[test]
    fn paired_time_uses_calibration_once_and_never_sorts_the_samples() {
        let x = [0., 1., 0., -1., 0., f64::NAN];
        let y = [1., 0., -1., 0., 1., 2.];
        let result = paired_time_curve(&x, &y, 2., 3., ValueMode::Real, ValueMode::Real);
        assert_eq!(result.x[..5], [0., 2., 0., -2., 0.]);
        assert_eq!(result.y[..5], [3., 0., -3., 0., 3.]);
        assert!(result.x[5].is_nan() && result.y[5].is_nan());
        let result = paired_time_curve(&x, &y, 2., 3., ValueMode::Mag, ValueMode::Imag);
        assert_eq!(result.x[..5], [0., 2., 0., 2., 0.]);
        assert_eq!(result.y[..5], [0.; 5]);
    }
    #[test]
    fn cross_spectrum_db_uses_power_scaling_after_frequency_integration() {
        let frequencies = [0., 2., 3.];
        let samples = [Complex64::new(0., 0.), Complex64::new(3., 4.), Complex64::new(1., f64::NAN)];
        let mut config = PowerDisplay { mode: ValueMode::Db, ..Default::default() };
        let cross = spectral_values(TraceKind::CrossSpectrum, &frequencies, &samples, &config);
        let frf = spectral_values(TraceKind::Frf, &frequencies, &samples, &config);
        assert_eq!(cross[0], -3070.);
        assert_eq!(cross[1], 10. * 5f64.log10());
        assert_eq!(frf[1], 2. * cross[1]);
        assert!(cross[2].is_nan());
        config.integration_index = 2;
        let integrated = spectral_values(TraceKind::CrossSpectrum, &frequencies, &samples, &config);
        assert!(integrated[0].is_nan());
        assert!((integrated[1] - 10. * (5. / (4. * PI).powi(2)).log10()).abs() < 1e-12);
        assert!(integrated[2].is_nan());
    }

    #[test]
    fn legacy_real_trace_modes_preserve_gaps_and_do_not_modify_other_traces() {
        for kind in [TraceKind::Time, TraceKind::AutoCorrelation, TraceKind::CrossCorrelation, TraceKind::ImpulseResponse] {
            assert_eq!(real_display_value(kind, ValueMode::Real, -2.), -2.);
            assert_eq!(real_display_value(kind, ValueMode::Mag, -2.), 2.);
            assert_eq!(real_display_value(kind, ValueMode::Imag, -2.), 0.);
            assert!(real_display_value(kind, ValueMode::Imag, f64::NAN).is_nan());
        }
        assert_eq!(real_display_value(TraceKind::Xy, ValueMode::Mag, -2.), -2.);
    }
    #[test]
    fn nyquist_retains_frequency_order_and_missing_complex_samples() {
        let frequencies = [0., 1., 2., 3.];
        let samples = [Complex64::new(3., -2.), Complex64::new(1., 2.),
            Complex64::new(f64::NAN, 0.), Complex64::new(2., 3.)];
        let mut display = PowerDisplay { mode: ValueMode::Nyquist, ..Default::default() };
        let curve = spectral_curve(TraceKind::Frf, &frequencies, &samples, &display);
        assert_eq!([curve.x[0], curve.x[1], curve.x[3]], [3., 1., 2.]);
        assert_eq!([curve.y[0], curve.y[1], curve.y[3]], [-2., 2., 3.]);
        assert!(curve.x[2].is_nan() && curve.y[2].is_nan());
        display.integration_index = 2;
        let integrated = spectral_curve(TraceKind::Frf, &frequencies, &samples, &display);
        assert!(integrated.x[0].is_nan() && integrated.y[0].is_nan());
        assert!((integrated.x[1] - 1. / PI).abs() < 1e-12);
        assert!((integrated.y[1] + 0.5 / PI).abs() < 1e-12);
    }
    #[test]
    fn spectral_display_integration_propagates_undefined_dc_in_unwrapped_phase() {
        let display = PowerDisplay { mode: ValueMode::PhaseU, integration_index: 2, ..Default::default() };
        let frequencies = [0., 10., 20.];
        let samples = [Complex64::new(1., 0.); 3];
        for (kind, phase) in [(TraceKind::Frf, -90.), (TraceKind::CrossSpectrum, 0.)] {
            let integrated = spectral_values(kind, &frequencies, &samples, &display);
            assert!(integrated.iter().all(|value| value.is_nan()));
            let positive = spectral_values(kind, &frequencies[1..], &samples[1..], &display);
            assert_eq!(positive, vec![phase; 2]);
            let wrapped = PowerDisplay { mode: ValueMode::Phase, ..display.clone() };
            let wrapped = spectral_values(kind, &frequencies, &samples, &wrapped);
            assert!(wrapped[0].is_nan());
            assert_eq!(&wrapped[1..], &[phase; 2]);
        }
    }
    #[test]
    fn correlation_full_lags_match_direct_definition() {
        let response = [2.0, -1.0, 4.0];
        let reference = [3.0, 5.0];
        let actual = correlation(&response, &reference).unwrap();
        for (a, b) in actual.iter().zip([10.0, 1.0, 17.0, 12.0]) { assert!((a - b).abs() < 1e-12); }
    }
    #[test]
    fn phase_unwrap_and_power_density_units_are_distinct() {
        let values = [170.0f64, -170.0, -150.0].map(|v| Complex64::from_polar(1.0, v.to_radians()));
        for (a, b) in transform(&values, ValueMode::PhaseU).iter().zip([170.0, 190.0, 210.0]) {
            assert!((a - b).abs() < 1e-10);
        }
        let config = PowerDisplay { mode: ValueMode::PowerPerHz, rbw_hz: 2.0,
            engineering_factor: 10.0, ..Default::default() };
        assert_eq!(power_display(&[1.0], &[4.0], &config), vec![200.0]);
    }
    #[test]
    fn undefined_integration_dc_is_not_replaced_by_a_finite_display_floor() {
        let config=PowerDisplay{mode:ValueMode::Db,integration_index:2,..Default::default()};
        let values=power_display(&[0.0,1.0],&[1.0;2],&config);
        assert!(values[0].is_nan());
        assert!(values[1].is_finite());
        assert!(transform(&[Complex64::new(f64::NAN,0.0)],ValueMode::Db)[0].is_nan());
    }
}
