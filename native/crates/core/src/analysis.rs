use crate::{
    dsp::{self, Window}, filter::{self, FilterConfig}, ground::{self, Quantity, RealCurve},
    traces::{self, PowerDisplay, TraceKind, ValueMode}, Dataset, Error, Result,
};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpectralMethod { Periodogram, Welch, MatlabTfestimate }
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
        Self { sample_start: 0, sample_end: None, reference_channel: 0, method: SpectralMethod::Welch,
            window: SpectralWindow::HannPeriodic, block_size: 2048, overlap_percent: 50.0,
            detrend: true, filter: FilterConfig::default(), trim_filter_edges: true,
            quantity: Quantity::Original, integration_highpass_hz: None,
            calibrations: vec![], correlations: false }
    }
}
impl AnalysisOptions {
    pub fn for_dataset(dataset:&Dataset)->Result<Self> {
        let mut options=Self::default();
        if let Some(calibrations)=dataset.metadata.get("channel_calibrations") {
            options.calibrations=serde_json::from_value(calibrations.clone())?;
            if options.calibrations.len()!=dataset.channel_names.len() {
                return Err(Error::Invalid("Recorded calibration count does not match channels".into()));
            }
        }
        Ok(options)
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
}
fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(Error::Invalid("Analysis cancelled".into())) } else { Ok(()) }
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
    for (i, raw) in dataset.values.iter().enumerate() {
        check_cancel(cancel)?;
        let calibration = options.calibrations.get(i).cloned().unwrap_or_else(|| Calibration {
            unit: dataset.units.get(i).cloned().unwrap_or_else(|| "V".into()), ..Default::default()
        });
        let mut engineering = EngineeringSignal::from_raw(&dataset.channel_names[i], &raw[start..end], &calibration)?;
        let physical=crate::units::physical(&engineering.unit);
        for value in &mut engineering.values{*value*=physical.scale;}
        if engineering.values.iter().any(|v|!v.is_finite()){return Err(Error::Invalid("物理单位换算溢出".into()));}
        let filtered = filter::apply(&engineering.values, dataset.sample_rate, &options.filter)?;
        trim = filtered.trim_samples;
        let (left, right) = if options.trim_filter_edges { (trim, filtered.values.len() - trim) }
            else { (0, filtered.values.len()) };
        signals.push((physical, filtered.values[left..right].to_vec()));
    }
    let trim = if options.trim_filter_edges { trim } else { 0 };
    let count = signals[0].1.len();
    let block = if options.method == SpectralMethod::Periodogram { count } else { options.block_size.min(count) };
    let window = if options.method == SpectralMethod::MatlabTfestimate { Window::HannSymmetric } else { options.window.dsp() };
    let detrend = options.method != SpectralMethod::MatlabTfestimate && options.detrend;
    let overlap = if options.method == SpectralMethod::Periodogram { 0.0 } else { options.overlap_percent };
    let reference = &signals[options.reference_channel].1;
    let mut channels = vec![];
    for (i, (unit, values)) in signals.iter().enumerate() {
        check_cancel(cancel)?;
        let estimate = dsp::welch(reference, values, dataset.sample_rate, block, overlap, window, detrend)?;
        let conversion=crate::units::Conversion::new(unit,options.quantity);
        let converted = conversion.apply_time(values,dataset.sample_rate,options.integration_highpass_hz)?;
        let fft = dsp::legacy_fft(&converted, window)?;
        let mut psd = estimate.response_psd.clone();
        for (f,p) in estimate.frequencies.iter().zip(&mut psd){*p*=conversion.power_gain(*f,options.integration_highpass_hz);}
        let impulse_size = 2 * (estimate.frf.len() - 1);
        let impulse_response = dsp::inverse_real(&estimate.frf, impulse_size)?;
        let auto_correlation = if options.correlations { traces::correlation(values, values)? } else { vec![] };
        let cross_correlation = if options.correlations { traces::correlation(values, reference)? } else { vec![] };
        let cumulative = ground::cumulative(&estimate.frequencies, &psd);
        let third_octave = if unit.kind==crate::units::Kind::Force{RealCurve{x:vec![],y:vec![]}}else{
            ground::third_octave_velocity(&estimate.frequencies,&crate::units::acceleration_psd(unit,&estimate.frequencies,&estimate.response_psd),
                dataset.sample_rate/block as f64)};
        let dynamic_stiffness = crate::units::stiffness(unit,&signals[options.reference_channel].0,&estimate.frequencies,&estimate.frf);
        channels.push(AnalysisChannel {
            name: dataset.channel_names[i].clone(),
            source_unit: unit.unit.clone(),calibration_unit:unit.original.clone(),unit:conversion.unit,
            statistics: Statistics::of(&converted), time: converted, fft, psd,
            cross_psd: estimate.cross_psd, frf: estimate.frf, coherence: estimate.coherence,
            auto_correlation, cross_correlation, impulse_response, cumulative, third_octave, dynamic_stiffness,
        });
        progress(i + 1, signals.len());
    }
    let offset = start + trim;
    let origin=dataset.metadata.get("time_origin_seconds").and_then(serde_json::Value::as_f64).unwrap_or_else(||
        dataset.metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64).unwrap_or(0)as f64/dataset.sample_rate);
    if !origin.is_finite(){return Err(Error::Invalid("Nonfinite data time origin".into()));}
    Ok(AnalysisResult {
        title: dataset.title.clone(), sample_rate: dataset.sample_rate, source_samples: n,
        start_sample: offset, end_sample: end - trim, filter_trim_samples: trim, options: options.clone(),
        time_axis: (0..count).map(|i| origin+(offset+i)as f64/dataset.sample_rate).collect(),
        fft_frequencies: dsp::frequencies(count, dataset.sample_rate),
        frequencies: dsp::frequencies(block, dataset.sample_rate), rbw_hz: dataset.sample_rate / block as f64,
        channels,
    })
}
impl AnalysisResult {
    pub fn curve(&self, channel: usize, kind: TraceKind, display: &PowerDisplay) -> Result<RealCurve> {
        let values = self.channels.get(channel).ok_or_else(|| Error::Invalid("Analysis channel is out of range".into()))?;
        let complex_curve = |x: &[f64], values: &[Complex64]| traces::spectral_curve(kind, x, values, display);
        let real_curve = |x: &[f64], values: &[f64]| RealCurve {
            x: x.to_vec(),
            y: values.iter().map(|&value| traces::real_display_value(kind, display.mode, value)).collect(),
        };
        Ok(match kind {
            TraceKind::Time => real_curve(&self.time_axis, &values.time),
            TraceKind::Fft => complex_curve(&self.fft_frequencies, &values.fft),
            TraceKind::Psd | TraceKind::Autospectrum => {
                let mut config = display.clone();
                config.rbw_hz = self.rbw_hz;
                if kind == TraceKind::Psd {
                    config.mode = match config.mode {
                        ValueMode::Db => ValueMode::DbPerSqrtHz,
                        ValueMode::Linear => ValueMode::LinearPerSqrtHz,
                        ValueMode::Power => ValueMode::PowerPerHz, mode => mode,
                    };
                }
                RealCurve { x: self.frequencies.clone(),
                    y: traces::power_display(&self.frequencies,
                        &values.psd.iter().map(|v| v * self.rbw_hz).collect::<Vec<_>>(), &config) }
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
            TraceKind::Cumulative => values.cumulative.clone(),
            TraceKind::ThirdOctave => values.third_octave.clone(),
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
}
