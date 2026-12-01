use crate::{
    dsp::{self, Window}, filter::{self, FilterConfig}, ground::{self, Quantity, RealCurve},
    traces::{self, PowerDisplay, TraceKind, ValueMode}, Dataset, Error, Result,
};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[path = "recording_psd.rs"]
mod recording_psd;
pub use recording_psd::{scan_recording_psd, RecordingPsd};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpectralMethod { Periodogram, Welch, MatlabTfestimate, Workbench }
impl Default for SpectralMethod { fn default() -> Self { Self::Welch } }
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpectralWindow { Boxcar, HannPeriodic, HannSymmetric }
impl Default for SpectralWindow { fn default() -> Self { Self::HannPeriodic } }
impl SpectralWindow {
    fn dsp(self) -> Window {
        match self { Self::Boxcar => Window::Boxcar, Self::HannPeriodic => Window::HannPeriodic,
            Self::HannSymmetric => Window::HannSymmetric }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Calibration {
    pub factor: f64,
    pub unit: String,
}
impl Default for Calibration {
    fn default() -> Self { Self { factor: 1.0, unit: "V".into() } }
}
/// Only raw acquisition/dataset arrays can enter this conversion; the output
/// type deliberately has no second calibration method.
pub struct EngineeringSignal {
    pub channel: String,
    pub unit: String,
    pub values: Vec<f64>,
}
impl EngineeringSignal {
    pub fn from_raw(channel: &str, volts: &[f64], calibration: &Calibration) -> Result<Self> {
        if !calibration.factor.is_finite() || volts.iter().any(|v| !v.is_finite()) {
            return Err(Error::Invalid("Nonfinite raw signal or calibration".into()));
        }
        let values: Vec<_> = volts.iter().map(|v| v * calibration.factor).collect();
        if values.iter().any(|v| !v.is_finite()) { return Err(Error::Invalid("Calibration overflow".into())); }
        Ok(Self { channel: channel.into(), unit: calibration.unit.clone(), values })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AnalysisOptions {
    pub sample_start: usize,
    pub sample_end: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_window_seconds: Option<[Option<f64>; 2]>,
    pub reference_channel: usize,
    pub method: SpectralMethod,
    pub window: SpectralWindow,
    pub block_size: usize,
    pub overlap_percent: f64,
    pub detrend: bool,
    pub filter: FilterConfig,
    pub trim_filter_edges: bool,
    pub quantity: Quantity,
    pub integration_highpass_hz: Option<f64>,
    pub calibrations: Vec<Calibration>,
    pub correlations: bool,
}
impl Default for AnalysisOptions {
    fn default() -> Self {
        Self { sample_start: 0, sample_end: None, time_window_seconds: None,
            reference_channel: 0, method: SpectralMethod::Welch,
            window: SpectralWindow::HannPeriodic, block_size: 2048, overlap_percent: 50.0,
            detrend: true, filter: FilterConfig::default(), trim_filter_edges: true,
            quantity: Quantity::Original, integration_highpass_hz: None,
            calibrations: vec![], correlations: false }
    }
}
impl AnalysisOptions {
    pub fn uses_full_recording(&self) -> bool {
        self.time_window_seconds.map_or(self.sample_start == 0 && self.sample_end.is_none(),
            |seconds| seconds == [None; 2])
    }

    pub fn workbench_defaults() -> Self {
        Self {
            method: SpectralMethod::Workbench,
            block_size: 4096,
            overlap_percent: 0.,
            quantity: Quantity::Acceleration,
            ..Self::default()
        }
    }

    pub fn conversion_highpass_hz(&self) -> Option<f64> {
        let frequency = self.filter.highpass_hz;
        if self.method == SpectralMethod::Workbench
            && self.filter.highpass_enabled && frequency.is_finite() && frequency > 0.
        {
            Some(self.integration_highpass_hz.map_or(frequency, |advanced| advanced.max(frequency)))
        } else {
            self.integration_highpass_hz
        }
    }

    pub fn for_dataset(dataset:&Dataset)->Result<Self> {
        Self::default().with_recorded_calibrations(dataset)
    }

    pub fn for_workbench_dataset(dataset: &Dataset) -> Result<Self> {
        Self::workbench_defaults().with_recorded_calibrations(dataset)
    }

    fn with_recorded_calibrations(mut self, dataset: &Dataset) -> Result<Self> {
        if let Some(calibrations)=dataset.metadata.get("channel_calibrations") {
            self.calibrations=serde_json::from_value(calibrations.clone())?;
            if self.calibrations.len()!=dataset.channel_names.len() {
                return Err(Error::Invalid("Recorded calibration count does not match channels".into()));
            }
        }
        Ok(self)
    }

    pub fn editable_calibrations(&self, dataset: &Dataset) -> Result<Vec<Calibration>> {
        let recorded = if self.calibrations.is_empty() {
            Self::for_dataset(dataset)?.calibrations
        } else {
            self.calibrations.clone()
        };
        if !recorded.is_empty() {
            return Ok(recorded);
        }
        Ok(dataset.channel_names.iter().enumerate().map(|(index, _)| Calibration {
            factor: 1.,
            unit: dataset.units.get(index).cloned().unwrap_or_else(|| "V".into()),
        }).collect())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Statistics {
    pub mean: f64,
    pub rms: f64,
    pub peak: f64,
    pub peak_to_peak: f64,
}
impl Statistics {
    fn of(values: &[f64]) -> Self {
        Self { mean: values.iter().sum::<f64>() / values.len() as f64,
            rms: (values.iter().map(|v| v * v).sum::<f64>() / values.len() as f64).sqrt(),
            peak: values.iter().map(|v| v.abs()).fold(0.0, f64::max),
            peak_to_peak: values.iter().copied().fold(f64::NEG_INFINITY, f64::max)
                - values.iter().copied().fold(f64::INFINITY, f64::min) }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisChannel {
    pub name: String,
    pub source_unit: String,
    #[serde(default)]
    pub calibration_unit:String,
    pub unit: String,
    pub time: Vec<f64>,
    pub statistics: Statistics,
    pub fft: Vec<Complex64>,
    pub psd: Vec<f64>,
    pub cross_psd: Vec<Complex64>,
    pub frf: Vec<Complex64>,
    pub coherence: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench_coherence: Option<Vec<f64>>,
    pub auto_correlation: Vec<f64>,
    pub cross_correlation: Vec<f64>,
    pub impulse_response: Vec<f64>,
    pub cumulative: RealCurve,
    pub third_octave: RealCurve,
    pub dynamic_stiffness: RealCurve,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisResult {
    pub title: String,
    pub sample_rate: f64,
    pub source_samples: usize,
    pub start_sample: usize,
    pub end_sample: usize,
    pub filter_trim_samples: usize,
    pub options: AnalysisOptions,
    pub time_axis: Vec<f64>,
    pub fft_frequencies: Vec<f64>,
    pub frequencies: Vec<f64>,
    pub rbw_hz: f64,
    pub channels: Vec<AnalysisChannel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_psd: Option<RecordingPsd>,
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(Error::Invalid("Analysis cancelled".into())) } else { Ok(()) }
}

fn spectral_settings(options: &AnalysisOptions) -> (Window, f64, bool) {
    match options.method {
        SpectralMethod::Workbench => (Window::HannPeriodic, 0., true),
        SpectralMethod::MatlabTfestimate => (Window::HannSymmetric, options.overlap_percent, false),
        SpectralMethod::Periodogram => (options.window.dsp(), 0., options.detrend),
        SpectralMethod::Welch => (options.window.dsp(), options.overlap_percent, options.detrend),
    }
}

fn filtered_channel(
    dataset: &Dataset, options: &AnalysisOptions, channel: usize, start: usize, end: usize,
) -> Result<(crate::units::Physical, Vec<f64>, usize)> {
    let name = dataset.channel_names.get(channel)
        .ok_or_else(|| Error::Invalid("Invalid analysis channel".into()))?;
    let samples = dataset.values.get(channel).and_then(|values| values.get(start..end))
        .filter(|samples| samples.len() >= 2)
        .ok_or_else(|| Error::Invalid("Analysis range must contain at least two samples".into()))?;
    let calibration = options.calibrations.get(channel).cloned().unwrap_or_else(|| Calibration {
        unit: dataset.units.get(channel).cloned().unwrap_or_else(|| "V".into()),
        ..Default::default()
    });
    let mut engineering = EngineeringSignal::from_raw(name, samples, &calibration)?;
    let physical = crate::units::physical(&engineering.unit);
    for value in &mut engineering.values { *value *= physical.scale; }
    if engineering.values.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("物理单位换算溢出".into()));
    }
    let filtered = filter::apply(&engineering.values, dataset.sample_rate, &options.filter)?;
    let trim = if options.trim_filter_edges { filtered.trim_samples } else { 0 };
    let count = filtered.values.len();
    let values = if trim == 0 { filtered.values } else { filtered.values[trim..count - trim].to_vec() };
    Ok((physical, values, trim))
}

/// Recover a measured time trace in its calibrated unit, independent of display quantity.
pub fn calibrated_time(dataset: &Dataset, options: &AnalysisOptions, channel: usize) -> Result<(String, RealCurve)> {
    let count = dataset.values.get(channel).map_or(0, Vec::len);
    let start = options.sample_start;
    let end = options.sample_end.unwrap_or(count).min(count);
    let (unit, mut y, trim) = filtered_channel(dataset, options, channel, start, end)?;
    let origin = dataset.time_origin_seconds();
    let x = (0..y.len()).map(|i| origin + (start + trim + i) as f64 / dataset.sample_rate).collect();
    for value in &mut y { *value /= unit.scale; }
    let time = RealCurve { x, y };
    time.validate()?;
    Ok((unit.original, time))
}

pub fn analyze(dataset: &Dataset, options: &AnalysisOptions) -> Result<AnalysisResult> {
    analyze_cancellable(dataset, options, &AtomicBool::new(false), &mut |_, _| {})
}
pub fn analyze_cancellable(
    dataset: &Dataset, options: &AnalysisOptions, cancel: &AtomicBool,
    progress: &mut impl FnMut(usize, usize),
) -> Result<AnalysisResult> {
    let n = dataset.values.first().map_or(0, Vec::len);
    dataset.frame(0, 0, n)?;
    if options.reference_channel >= dataset.values.len() || options.block_size < 2
        || !options.overlap_percent.is_finite() || !(0.0..100.0).contains(&options.overlap_percent)
        || (!options.calibrations.is_empty() && options.calibrations.len() != dataset.values.len())
        || options.integration_highpass_hz.map_or(false, |v| !v.is_finite() || v <= 0.0 || v >= dataset.sample_rate / 2.0) {
        return Err(Error::Invalid("Invalid offline analysis reference, block, overlap or calibration".into()));
    }
    let end = options.sample_end.unwrap_or(n).min(n);
    let start = options.sample_start;
    if end <= start || end - start < 2 { return Err(Error::Invalid("Analysis range must contain at least two samples".into())); }
    check_cancel(cancel)?;
    let mut signals = vec![];
    let mut trim = 0;
    for i in 0..dataset.values.len() {
        check_cancel(cancel)?;
        let (physical, values, channel_trim) = filtered_channel(dataset, options, i, start, end)?;
        trim = channel_trim;
        signals.push((physical, values));
    }
    let count = signals[0].1.len();
    let block = if options.method == SpectralMethod::Periodogram { count } else { options.block_size.min(count) };
    let (window, overlap, detrend) = spectral_settings(options);
    let reference = &signals[options.reference_channel].1;
    let conversion_highpass = options.conversion_highpass_hz();
    let mut channels = vec![];
    for (i, (unit, values)) in signals.iter().enumerate() {
        check_cancel(cancel)?;
        let estimate = dsp::welch(reference, values, dataset.sample_rate, block, overlap, window, detrend)?;
        // The main workbench's coherence always uses its first channel, independently of FRF.
        let workbench_coherence = if options.method == SpectralMethod::Workbench
            && options.reference_channel != 0 && i != 0
        {
            Some(dsp::welch(&signals[0].1, values, dataset.sample_rate, block, overlap, window, detrend)?.coherence)
        } else {
            None
        };
        let conversion=crate::units::Conversion::new(unit,options.quantity);
        let converted = conversion.apply_time(values, dataset.sample_rate, conversion_highpass)?;
        let fft = dsp::legacy_fft(&converted, window)?;
        // The workbench only uses a rectangular periodogram for the autospectrum
        // when the filtered selection fits in one block. FRF always uses Hann.
        let raw_psd = if options.method == SpectralMethod::Workbench && block == count {
            dsp::periodogram(values, dataset.sample_rate, Window::Boxcar, true)?.1
        } else {
            estimate.response_psd
        };
        let mut psd = raw_psd.clone();
        for (&frequency, power) in estimate.frequencies.iter().zip(&mut psd) {
            *power *= conversion.power_gain(frequency, conversion_highpass);
        }
        let impulse_size = 2 * (estimate.frf.len() - 1);
        let impulse_response = dsp::inverse_real(&estimate.frf, impulse_size)?;
        let auto_correlation = if options.correlations { traces::correlation(values, values)? } else { vec![] };
        let cross_correlation = if options.correlations { traces::correlation(values, reference)? } else { vec![] };
        let cumulative = if options.method == SpectralMethod::Workbench {
            let (frequencies, power): (Vec<_>, Vec<_>) = estimate.frequencies.iter().copied()
                .zip(psd.iter().copied())
                .filter(|(frequency, power)| *frequency > 0. && power.is_finite() && *power > 0.)
                .unzip();
            ground::cumulative(&frequencies, &power)
        } else {
            ground::cumulative(&estimate.frequencies, &psd)
        };
        let third_octave = if unit.kind==crate::units::Kind::Force{RealCurve{x:vec![],y:vec![]}}else{
            ground::third_octave_velocity(&estimate.frequencies,&crate::units::acceleration_psd(unit,&estimate.frequencies,&raw_psd),
                dataset.sample_rate/block as f64)};
        let dynamic_stiffness = crate::units::stiffness(unit,&signals[options.reference_channel].0,&estimate.frequencies,&estimate.frf);
        channels.push(AnalysisChannel {
            name: dataset.channel_names[i].clone(),
            source_unit: unit.unit.clone(),calibration_unit:unit.original.clone(),unit:conversion.unit,
            statistics: Statistics::of(&converted), time: converted, fft, psd,
            cross_psd: estimate.cross_psd, frf: estimate.frf, coherence: estimate.coherence,
            workbench_coherence, auto_correlation, cross_correlation, impulse_response, cumulative,
            third_octave, dynamic_stiffness,
        });
        progress(i + 1, signals.len());
    }
    let offset = start + trim;
    let origin = dataset.time_origin_seconds();
    if !origin.is_finite(){return Err(Error::Invalid("Nonfinite data time origin".into()));}
    Ok(AnalysisResult {
        title: dataset.title.clone(), sample_rate: dataset.sample_rate, source_samples: n,
        start_sample: offset, end_sample: end - trim, filter_trim_samples: trim, options: options.clone(),
        time_axis: (0..count).map(|i| origin+(offset+i)as f64/dataset.sample_rate).collect(),
        fft_frequencies: dsp::frequencies(count, dataset.sample_rate),
        frequencies: dsp::frequencies(block, dataset.sample_rate), rbw_hz: dataset.sample_rate / block as f64,
        channels, recording_psd: None,
    })
}
impl AnalysisResult {
    pub fn psd_density(&self, channel: usize) -> Option<&[f64]> {
        self.recording_psd.as_ref().and_then(|psd| psd.density.get(channel))
            .or_else(|| self.channels.get(channel).map(|values| &values.psd))
            .map(Vec::as_slice)
    }

    pub fn curve(&self, channel: usize, kind: TraceKind, display: &PowerDisplay) -> Result<RealCurve> {
        self.curve_scaled(channel, kind, display, 1.)
    }

    pub fn curve_scaled(&self, channel: usize, kind: TraceKind, display: &PowerDisplay, scale: f64) -> Result<RealCurve> {
        let values = self.channels.get(channel).ok_or_else(|| Error::Invalid("Analysis channel is out of range".into()))?;
        let gain = kind.analysis_gain(scale);
        let complex_curve = |x: &[f64], values: &[Complex64]| {
            if gain == 1. {
                traces::spectral_curve(kind, x, values, display)
            } else {
                let scaled: Vec<_> = values.iter().map(|value| value * gain).collect();
                traces::spectral_curve(kind, x, &scaled, display)
            }
        };
        let real_curve = |x: &[f64], values: &[f64]| RealCurve {
            x: x.to_vec(),
            y: values.iter().map(|&value| traces::real_display_value(kind, display.mode, value * gain)).collect(),
        };
        let scale_real_curve = |curve: &RealCurve| real_curve(&curve.x, &curve.y);
        Ok(match kind {
            TraceKind::Time => real_curve(&self.time_axis, &values.time),
            TraceKind::Fft => complex_curve(&self.fft_frequencies, &values.fft),
            TraceKind::Psd | TraceKind::Autospectrum => {
                let mut config = display.clone();
                let recording = self.recording_psd.as_ref().filter(|_| kind == TraceKind::Psd);
                let frequencies = recording.map_or(&self.frequencies, |psd| &psd.frequencies);
                let density = recording.map_or(&values.psd, |psd| &psd.density[channel]);
                config.rbw_hz = recording.map_or(self.rbw_hz, |psd| psd.rbw_hz);
                if kind == TraceKind::Psd {
                    config.mode = match config.mode {
                        ValueMode::Db => ValueMode::DbPerSqrtHz,
                        ValueMode::Linear => ValueMode::LinearPerSqrtHz,
                        ValueMode::Power => ValueMode::PowerPerHz, mode => mode,
                    };
                }
                RealCurve { x: frequencies.clone(),
                    y: traces::power_display(frequencies,
                        &density.iter().map(|v| v * config.rbw_hz * gain).collect::<Vec<_>>(), &config) }
            }
            TraceKind::CrossSpectrum => complex_curve(&self.frequencies, &values.cross_psd),
            TraceKind::Frf => complex_curve(&self.frequencies, &values.frf),
            TraceKind::Coherence => real_curve(&self.frequencies, &values.coherence),
            TraceKind::AutoCorrelation | TraceKind::CrossCorrelation => {
                let data = if kind == TraceKind::AutoCorrelation { &values.auto_correlation } else { &values.cross_correlation };
                let axis: Vec<_> = (0..data.len()).map(|i| (i as f64 - (values.time.len() - 1) as f64) / self.sample_rate).collect();
                real_curve(&axis, data)
            }
            TraceKind::ImpulseResponse => {
                let axis: Vec<_> = (0..values.impulse_response.len()).map(|i| i as f64 / self.sample_rate).collect();
                real_curve(&axis, &values.impulse_response)
            }
            TraceKind::Cumulative => {
                let cumulative = self.recording_psd.as_ref().map(|psd| {
                    let (frequencies, power): (Vec<_>, Vec<_>) = psd.frequencies.iter().copied()
                        .zip(psd.density[channel].iter().copied())
                        .filter(|(frequency, power)| self.options.method != SpectralMethod::Workbench
                            || (*frequency > 0. && power.is_finite() && *power > 0.))
                        .unzip();
                    ground::cumulative(&frequencies, &power)
                });
                scale_real_curve(cumulative.as_ref().unwrap_or(&values.cumulative))
            }
            TraceKind::ThirdOctave => scale_real_curve(&values.third_octave),
            TraceKind::DynamicStiffness => values.dynamic_stiffness.clone(),
            TraceKind::Xy=>return Err(Error::Invalid("普通 XY 曲线由表格导入，不由时域频谱计算生成".into())),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn dataset() -> Dataset {
        let values: Vec<_> = (0..8192).map(|i| (i as f64 * 0.13).sin() + (i as f64 * 0.023).cos()).collect();
        Dataset { title: "test".into(), sample_rate: 1024.0, channel_names: vec!["force".into(), "response".into()],
            values: vec![values.clone(), values.iter().map(|v| v * -3.0).collect()], units: vec!["N".into(), "m/s^2".into()],
            metadata: Default::default() }
    }
    #[test]
    fn offline_analysis_retains_full_source_and_calibrates_once() {
        let data = dataset();
        let original = data.values.clone();
        let options = AnalysisOptions { calibrations: vec![
            Calibration { factor: 2.0, unit: "N".into() },
            Calibration { factor: 5.0, unit: "m/s^2".into() }], ..Default::default() };
        let result = analyze(&data, &options).unwrap();
        assert_eq!(result.source_samples, 8192);
        assert_eq!(result.channels[0].time.len(), 8192);
        assert_eq!(result.channels[0].time[0], 2.0 * data.values[0][0]);
        assert!((result.channels[1].frf[43].re + 7.5).abs() < 1e-8);
        assert_eq!(data.values, original);
    }
    #[test]
    fn cropped_time_axis_and_cancel_do_not_publish_partial_success() {
        let options = AnalysisOptions { sample_start: 100, sample_end: Some(2100), ..Default::default() };
        let result = analyze(&dataset(), &options).unwrap();
        assert_eq!(result.time_axis.len(), 2000);
        assert_eq!(result.time_axis[0], 100.0 / 1024.0);
        let cancel = AtomicBool::new(true);
        assert!(analyze_cancellable(&dataset(), &options, &cancel, &mut |_, _| {}).is_err());
    }

    #[test]
    fn analysis_curve_gain_matches_python_main_view_quantity_rules() {
        let result = analyze(&dataset(), &AnalysisOptions::default()).unwrap();
        let scale = 2.5_f64;
        for (kind, mode, gain, offset) in [
            (TraceKind::Time, ValueMode::Real, scale, 0.),
            (TraceKind::Psd, ValueMode::Power, scale * scale, 0.),
            (TraceKind::Cumulative, ValueMode::Linear, scale, 0.),
            (TraceKind::Frf, ValueMode::Db, 1., 20. * scale.log10()),
            (TraceKind::Frf, ValueMode::Phase, 1., 0.),
            (TraceKind::Coherence, ValueMode::Linear, 1., 0.),
        ] {
            let display = PowerDisplay { mode, ..Default::default() };
            let ordinary = result.curve(1, kind, &display).unwrap();
            let scaled = result.curve_scaled(1, kind, &display, scale).unwrap();
            assert_eq!(ordinary.x, scaled.x);
            assert!(!scaled.y.is_empty());
            for (&before, &after) in ordinary.y.iter().zip(&scaled.y) {
                let expected = before * gain + offset;
                assert!((expected - after).abs() <= 1e-10 * expected.abs().max(1.), "{kind:?}: {expected} != {after}");
            }
        }
    }
}
