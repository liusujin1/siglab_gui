use vna_core::{ground::RealCurve, traces::{self, PowerDisplay, TraceKind, ValueMode},
    workspace::{CurveData, WorkspaceCurve}};

/// Ratios relative to the calibration already applied when importing the stored spectra.
pub struct ArchivedGains<'a> {
    entry: &'a crate::runtime::DatasetEntry,
    ratios: Vec<f64>,
}

impl<'a> ArchivedGains<'a> {
    pub fn new(entry: &'a crate::runtime::DatasetEntry) -> Self {
        let ratios = if entry.options.calibrations.is_empty() {
            Vec::new()
        } else {
            vna_core::analysis::AnalysisOptions::default().editable_calibrations(&entry.dataset)
                .map(|source| source.iter().zip(&entry.options.calibrations).map(|(original, updated)| {
                    if original.factor == updated.factor { 1. } else { updated.factor / original.factor }
                }).collect()).unwrap_or_default()
        };
        Self { entry, ratios }
    }

    pub fn channel(&self, name: &str) -> f64 {
        self.entry.dataset.channel_names.iter().position(|channel| channel == name)
            .and_then(|index| self.ratios.get(index)).copied().unwrap_or(1.)
    }

    pub fn curve(&self, curve: &WorkspaceCurve) -> f64 {
        let metadata = &curve.provenance.metadata;
        let gain = |name_key, number_key| {
            let name = metadata.get(name_key).and_then(serde_json::Value::as_str).or_else(|| {
                let number = usize::try_from(metadata.get(number_key)?.as_u64()?).ok()?;
                self.entry.archived_channels().iter().enumerate()
                    .find(|(index, _)| self.entry.archived_channel_number(*index) == Some(number))
                    .map(|(_, name)| name.as_str())
            });
            name.map_or(1., |name| self.channel(name))
        };
        let response = gain("vna_channel", "source_response_number");
        let reference = gain("vna_reference", "source_reference_number");
        let value = match curve.trace {
            TraceKind::Psd | TraceKind::Autospectrum | TraceKind::AutoCorrelation => response.powi(2),
            TraceKind::CrossSpectrum | TraceKind::CrossCorrelation => response * reference,
            TraceKind::Frf | TraceKind::ImpulseResponse => response / reference,
            TraceKind::Fft => response,
            _ => 1.,
        };
        if value.is_finite() { value } else { f64::NAN }
    }

    pub(crate) fn apply(&self, curve: &mut WorkspaceCurve) -> vna_core::Result<()> {
        let gain = self.curve(curve);
        if !gain.is_finite() {
            return Err(vna_core::Error::Invalid("无法按当前通道系数换算存档谱".into()));
        }
        if gain != 1. {
            match &mut curve.data {
                CurveData::Real { y, .. } => y.iter_mut().flatten().for_each(|value| *value *= gain),
                CurveData::Complex { y, .. } => y.iter_mut().flatten().for_each(|value| *value *= gain),
            }
            curve.data.validate()?;
        }
        curve.provenance.metadata.insert("archive_calibration_gain".into(), gain.into());
        Ok(())
    }
}

pub fn live_curve(snapshot: &crate::runtime::Snapshot, channel: usize, kind: TraceKind, display: &PowerDisplay) -> RealCurve {
    let empty = || RealCurve { x: vec![], y: vec![] };
    let channel_config = |index| snapshot.session.ai_channels.iter()
        .find(|config| snapshot.channels.get(index) == Some(&config.name));
    let eu = channel_config(channel).map_or(1., |config| config.eu_per_volt());
    let mode = display.mode;
    let real = |value| traces::real_display_value(kind, mode, value);
    if kind == TraceKind::Time {
        let Some(values) = snapshot.time.get(channel) else { return empty(); };
        let rate = snapshot.session.acquisition.sample_rate;
        return RealCurve {
            x: (0..values.len()).map(|index| index as f64 / rate).collect(),
            y: values.iter().map(|value| real(value * eu)).collect(),
        };
    }
    let Some(measurement) = &snapshot.measurement else { return empty(); };
    let Some(raw) = measurement.time_data.get(channel).filter(|samples| !samples.is_empty()) else { return empty(); };
    let rate = measurement.sample_rate;
    let reference = measurement.channel_names.iter().position(|name| name == &snapshot.session.acquisition.reference_channel).unwrap_or(0);
    let reference_eu = channel_config(reference).map_or(1., |config| config.eu_per_volt());
    let transfer = if reference_eu != 0. { eu / reference_eu } else { f64::NAN };
    let rbw = rate / raw.len() as f64;
    let mut config = display.clone();
    config.rbw_hz = rbw;
    config.db_reference = channel_config(channel).map_or(1., |channel| channel.db_reference);
    let axis = &measurement.frequencies;
    let complex = |samples: &[num_complex::Complex64], scale| traces::spectral_curve(
        kind, axis, &samples.iter().map(|sample| sample * scale).collect::<Vec<_>>(), &config,
    );
    match kind {
        TraceKind::Psd | TraceKind::Autospectrum => {
            let Some(power) = measurement.autospectrum.get(channel) else { return empty(); };
            config.engineering_factor = eu;
            if kind == TraceKind::Psd {
                config.mode = match mode {
                    ValueMode::Db => ValueMode::DbPerSqrtHz,
                    ValueMode::Linear => ValueMode::LinearPerSqrtHz,
                    ValueMode::Power => ValueMode::PowerPerHz,
                    other => other,
                };
            }
            RealCurve { x: axis.clone(), y: traces::power_display(axis, power, &config) }
        }
        TraceKind::Fft => measurement.fft.get(channel).map_or_else(empty, |values| complex(values, eu)),
        TraceKind::Frf => measurement.frf.get(channel).map_or_else(empty, |values| complex(values, transfer)),
        TraceKind::Coherence => measurement.coherence.get(channel)
            .map_or_else(empty, |values| RealCurve { x: axis.clone(), y: values.clone() }),
        TraceKind::CrossSpectrum if measurement.average_count > 0 => measurement.cross_spectrum.get(channel)
            .map_or_else(empty, |values| complex(values, eu * reference_eu)),
        TraceKind::AutoCorrelation | TraceKind::CrossCorrelation if measurement.average_count > 0 => {
            let auto = kind == TraceKind::AutoCorrelation;
            let Some(reference_data) = measurement.time_data.get(if auto { channel } else { reference })
                .filter(|samples| !samples.is_empty()) else { return empty(); };
            let (mut values, zero) = match vna_core::dsp::padded_correlation(measurement, channel, auto) {
                Ok(Some(values)) => (values, raw.len() / 2),
                Ok(None) => (traces::correlation(raw, reference_data).unwrap_or_default(), reference_data.len() - 1),
                Err(_) => return empty(),
            };
            let scale = eu * if auto { eu } else { reference_eu };
            values.iter_mut().for_each(|value| *value = real(*value * scale));
            RealCurve { x: (0..values.len()).map(|index| (index as f64 - zero as f64) / rate).collect(), y: values }
        }
        TraceKind::ImpulseResponse => {
            let Some(frf) = measurement.frf.get(channel) else { return empty(); };
            let mut values = vna_core::dsp::inverse_real(frf, raw.len()).unwrap_or_default();
            values.iter_mut().for_each(|value| *value = real(*value * transfer));
            RealCurve { x: (0..values.len()).map(|index| index as f64 / rate).collect(), y: values }
        }
        TraceKind::Cumulative | TraceKind::ThirdOctave => {
            let Some(power) = measurement.psd.get(channel) else { return empty(); };
            let power: Vec<_> = power.iter().map(|value| value * eu * eu).collect();
            if kind == TraceKind::Cumulative {
                vna_core::ground::cumulative(axis, &power)
            } else {
                let unit = vna_core::units::physical(channel_config(channel).map_or("V", |config| &config.engineering_unit));
                if unit.kind == vna_core::units::Kind::Force { return empty(); }
                let si: Vec<_> = power.iter().map(|value| value * unit.scale.powi(2)).collect();
                let acceleration = vna_core::units::acceleration_psd(&unit, axis, &si);
                vna_core::ground::third_octave_velocity(axis, &acceleration, rbw)
            }
        }
        TraceKind::DynamicStiffness => measurement.frf.get(channel)
            .map_or_else(empty, |frf| vna_core::ground::dynamic_stiffness(axis, frf, eu, reference_eu)),
        _ => empty(),
    }
}

pub fn archived_scale(curve: &WorkspaceCurve, original_units: bool) -> f64 {
    if !original_units { return 1.; }
    curve.provenance.metadata.get("legacy_display_si_scale").and_then(serde_json::Value::as_f64)
        .map(f64::recip).filter(|scale| scale.is_finite() && *scale > 0.).unwrap_or(1.)
}

pub fn archived_unit(curve: &WorkspaceCurve, original_units: bool) -> &str {
    if original_units {
        return curve.provenance.metadata.get("legacy_display_unit")
            .and_then(serde_json::Value::as_str).unwrap_or(&curve.unit);
    }
    &curve.unit
}

pub fn archived_fft_gain(curve: &WorkspaceCurve, window_correction: bool) -> f64 {
    let metadata = &curve.provenance.metadata;
    let units = metadata.get("legacy_units_value").and_then(serde_json::Value::as_f64)
        .filter(|value| value.is_finite()).unwrap_or(1.).abs();
    let window = if window_correction {
        metadata.get("legacy_window_power_correction").and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite() && *value >= 0.).unwrap_or(1.).sqrt()
    } else { 1. };
    units * window
}

pub fn workspace_curve(curve: &WorkspaceCurve, display: &PowerDisplay) -> RealCurve {
    workspace_curve_scaled(curve, display, 1.)
}

pub fn workspace_curve_scaled(curve: &WorkspaceCurve, display: &PowerDisplay, gain: f64) -> RealCurve {
    render_curve(curve, display, None, gain, 1.)
}

pub fn stored_curve(curve: &WorkspaceCurve, display: &PowerDisplay, window_correction: Option<bool>,
    original_units: bool) -> RealCurve {
    stored_curve_scaled(curve, display, window_correction, original_units, 1.)
}

pub fn stored_curve_scaled(curve: &WorkspaceCurve, display: &PowerDisplay, window_correction: Option<bool>,
    original_units: bool, gain: f64) -> RealCurve {
    let mut config = display.clone();
    if let Some(factor) = curve.provenance.metadata.get("legacy_units_value")
        .and_then(serde_json::Value::as_f64).filter(|factor| factor.is_finite()) {
        config.units_factor = factor;
    }
    let mut scale = archived_scale(curve, original_units);
    if curve.trace == TraceKind::Fft {
        scale *= archived_fft_gain(curve, window_correction.unwrap_or(false));
    }
    render_curve(curve, &config, window_correction, scale * gain, scale)
}

fn render_curve(curve: &WorkspaceCurve, display: &PowerDisplay, window_correction: Option<bool>,
    scale: f64, reference_scale: f64) -> RealCurve {
    if curve.trace == TraceKind::Frf && !curve.has_transfer_phase()
        && matches!(display.mode, ValueMode::Phase | ValueMode::PhaseU | ValueMode::Real | ValueMode::Imag | ValueMode::Raw | ValueMode::Nyquist) {
        if display.mode == ValueMode::Nyquist {
            return RealCurve { x: vec![], y: vec![] };
        }
        return RealCurve { x: curve.data.axis().to_vec(), y: vec![f64::NAN; curve.data.axis().len()] };
    }
    let y = match &curve.data {
        CurveData::Complex { x, y } => {
            let missing = num_complex::Complex64::new(f64::NAN, f64::NAN);
            let samples: Vec<_> = y.iter().map(|v| v.map_or(missing, |value| value * scale)).collect();
            return traces::spectral_curve(curve.trace, x, &samples, display);
        }
        CurveData::Real { x, y } => {
            if traces::is_nyquist(curve.trace, display.mode) {
                return RealCurve { x: vec![], y: vec![] };
            }
            let values: Vec<_> = y.iter().map(|v| v.map_or(f64::NAN, |value| value * scale)).collect();
            if matches!(curve.trace, TraceKind::Psd | TraceKind::Autospectrum) {
                let mut config = display.clone();
                if let Some(reference) = curve.provenance.metadata.get("display_db_reference")
                    .and_then(serde_json::Value::as_f64).filter(|reference| reference.is_finite() && *reference > 0.) {
                    config.db_reference = reference * reference_scale.sqrt();
                }
                config.rbw_hz = 1.0;
                if curve.trace == TraceKind::Psd {
                    config.mode = match config.mode {
                        ValueMode::Db => ValueMode::DbPerSqrtHz,
                        ValueMode::Linear => ValueMode::LinearPerSqrtHz,
                        ValueMode::Power => ValueMode::PowerPerHz,
                        other => other,
                    };
                } else {
                    config.rbw_hz = curve.provenance.metadata.get("stored_rbw_hz")
                        .and_then(serde_json::Value::as_f64)
                        .filter(|rbw| rbw.is_finite() && *rbw > 0.)
                        .unwrap_or(1.);
                    config.window_correction = curve.provenance.metadata.get("legacy_window_power_correction")
                        .and_then(serde_json::Value::as_f64).unwrap_or(1.);
                    config.apply_window_correction = window_correction.unwrap_or(matches!(config.mode,
                        ValueMode::PowerPerHz | ValueMode::LinearPerSqrtHz | ValueMode::DbPerSqrtHz));
                }
                traces::power_display(x, &values, &config)
            } else {
                values.into_iter().map(|value| traces::real_display_value(curve.trace, display.mode, value)).collect()
            }
        }
    };
    RealCurve { x: curve.data.axis().to_vec(), y }
}

pub fn visible_indices(visible: &[bool], count: usize) -> Vec<usize> {
    (0..count).filter(|&i| visible.get(i).copied().unwrap_or(false)).collect()
}
pub fn legend_indices(primary: usize, total: usize) -> Vec<usize> {
    let raw = if total > primary { primary.min(2) } else { primary.min(3) };
    (0..raw).chain(primary..total).take(3).collect()
}

pub fn visible_y_extent<'a>(curves: impl IntoIterator<Item = &'a (String, usize, RealCurve)>, x: [f64; 2]) -> Option<[f64; 2]> {
    let mut low = f64::INFINITY;
    let mut high = f64::NEG_INFINITY;
    let mut add = |value: f64| {
        if value.is_finite() { low = low.min(value); high = high.max(value); }
    };
    for (_, _, curve) in curves {
        for (axis, value) in curve.x.iter().zip(&curve.y) {
            if *axis >= x[0] && *axis <= x[1] { add(*value); }
        }
        // Include only the visible part of an edge segment. Missing samples
        // never generate an interpolated boundary or bridge a gap.
        for (axis, value) in curve.x.windows(2).zip(curve.y.windows(2)) {
            if !value[0].is_finite() || !value[1].is_finite() { continue; }
            for edge in x {
                if axis[0].min(axis[1]) < edge && axis[0].max(axis[1]) > edge {
                    add(value[0] + (value[1] - value[0]) * (edge - axis[0]) / (axis[1] - axis[0]));
                }
            }
        }
    }
    (low.is_finite() && high.is_finite()).then_some([low, high])
}

/// Split before downsampling: dropping NaNs after downsampling would draw an
/// invented line across missing data.
pub fn finite_runs(curve: &RealCurve) -> Vec<std::ops::Range<usize>> {
    let mut runs = vec![];
    let mut start = None;
    for i in 0..curve.x.len().min(curve.y.len()) {
        if curve.x[i].is_finite() && curve.y[i].is_finite() {
            start.get_or_insert(i);
        } else if let Some(left) = start.take() {
            runs.push(left..i);
        }
    }
    if let Some(left) = start {
        let end = curve.x.len().min(curve.y.len());
        if end>left{runs.push(left..end);}
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_complex::Complex64;
    use vna_core::workspace::Provenance;
    #[test]
    fn compact_legend_always_names_at_least_one_visible_reference() {
        assert_eq!(legend_indices(4, 5), vec![0, 1, 4]);
        assert_eq!(legend_indices(1, 3), vec![0, 1, 2]);
        assert_eq!(legend_indices(0, 6), vec![0, 1, 2]);
        assert_eq!(legend_indices(4, 4), vec![0, 1, 2]);
    }
    #[test]
    fn auto_range_includes_visible_overlay_and_ignores_hidden_peaks_or_missing_edges() {
        let current = ("current".into(), 0, RealCurve { x: vec![0., 1., 2., 3.], y: vec![1.; 4] });
        let overlay = ("old".into(), 1, RealCurve { x: vec![0., 1., 2., 3.], y: vec![100., 10., 20., f64::NAN] });
        let curves = [current, overlay];
        assert_eq!(visible_y_extent(&curves, [1., 2.]), Some([1., 20.]));
        assert_eq!(visible_y_extent(&curves, [1.5, 1.75]), Some([1., 17.5]));
        assert_eq!(visible_y_extent(&curves[1..], [2.5, 3.]), None);
        assert_eq!(visible_y_extent(&curves, [4., 5.]), None);
    }
    #[test]
    fn isolated_valid_samples_on_either_side_of_a_gap_remain_visible(){
        let curve=RealCurve{x:vec![1.,2.,3.],y:vec![4.,f64::NAN,9.]};
        assert_eq!(finite_runs(&curve),vec![0..1,2..3]);
    }
    fn curve(data: CurveData, trace: TraceKind) -> WorkspaceCurve {
        WorkspaceCurve { id: 1, name: "stored".into(), trace, unit: "V".into(),
            data, provenance: Provenance::default(), nonpositive_clipped: false }
    }
    #[test]
    fn stored_psd_is_not_reinterpreted_as_autospectrum_or_recalibrated() {
        let source = curve(CurveData::Real { x: vec![1., 2., 3.], y: vec![Some(4.), None, Some(9.)] }, TraceKind::Psd);
        let result = workspace_curve(&source, &PowerDisplay { mode: ValueMode::Linear, ..Default::default() });
        assert_eq!(result.y[0], 2.);
        assert!(result.y[1].is_nan());
        assert_eq!(result.y[2], 3.);
    }
    #[test]
    fn legacy_window_correction_is_applied_only_for_the_requested_panel() {
        let mut source = curve(CurveData::Real { x: vec![10., 20.], y: vec![Some(18.), Some(36.)] },
            TraceKind::Autospectrum);
        source.provenance.metadata.insert("stored_rbw_hz".into(), 2.into());
        source.provenance.metadata.insert("legacy_window_power_correction".into(), serde_json::json!(2. / 3.));
        let mut config = PowerDisplay { mode: ValueMode::Power, ..Default::default() };
        assert_eq!(stored_curve(&source, &config, Some(true), false).y, [12., 24.]);
        assert_eq!(stored_curve(&source, &config, Some(false), false).y, [18., 36.]);
        config.mode = ValueMode::PowerPerHz;
        assert_eq!(stored_curve(&source, &config, Some(true), false).y, [6., 12.]);
        assert_eq!(stored_curve(&source, &config, Some(false), false).y, [9., 18.]);
        assert_eq!(workspace_curve(&source, &config).y, [6., 12.]);
    }
    #[test]
    fn stored_psd_and_autospectrum_respect_their_channel_db_reference() {
        for trace in [TraceKind::Psd, TraceKind::Autospectrum] {
            let mut source = curve(CurveData::Real { x: vec![10., 20.], y: vec![Some(4.), None] }, trace);
            source.provenance.metadata.insert("display_db_reference".into(), 2.into());
            let db = PowerDisplay { mode: ValueMode::Db, ..Default::default() };
            assert_eq!(workspace_curve(&source, &db).y[0], 0.);
            assert!(workspace_curve(&source, &db).y[1].is_nan());
            let linear = PowerDisplay { mode: ValueMode::Linear, ..Default::default() };
            assert_eq!(workspace_curve(&source, &linear).y[0], 2.);
        }
    }
    #[test]
    fn legacy_display_units_do_not_change_workspace_samples() {
        for trace in [TraceKind::Psd, TraceKind::Autospectrum] {
            let mut source = curve(CurveData::Real { x: vec![10., 20.], y: vec![Some(4.), None] }, trace);
            source.provenance.metadata.insert("legacy_units_value".into(), 3.into());
            source.provenance.metadata.insert("display_db_reference".into(), 2.into());
            let linear = PowerDisplay { mode: ValueMode::Linear, ..Default::default() };
            let db = PowerDisplay { mode: ValueMode::Db, ..Default::default() };
            assert_eq!(stored_curve(&source, &linear, None, false).y[0], 6.);
            let plotted = stored_curve(&source, &db, None, false);
            assert!((plotted.y[0] - 20. * 3f64.log10()).abs() < 1e-12);
            assert!(plotted.y[1].is_nan());
            assert_eq!(workspace_curve(&source, &linear).y[0], 2.);
        }
    }

    #[test]
    fn archive_y_uses_original_engineering_units_with_a_matching_db_reference() {
        let mut source = curve(CurveData::Real { x: vec![1., 2.], y: vec![Some(100.), None] }, TraceKind::Autospectrum);
        source.provenance.metadata.insert("legacy_display_si_scale".into(), 100.into());
        source.provenance.metadata.insert("display_db_reference".into(), 10.into());
        let linear = PowerDisplay { mode: ValueMode::Linear, ..Default::default() };
        let db = PowerDisplay { mode: ValueMode::Db, ..Default::default() };
        assert_eq!(stored_curve(&source, &linear, None, true).y[0], 1.);
        assert_eq!(stored_curve(&source, &db, None, true).y[0], 0.);
        let rescaled = stored_curve_scaled(&source, &db, None, true, 4.);
        assert!((rescaled.y[0] - 20. * 2_f64.log10()).abs() < 1e-12);
        assert_eq!(workspace_curve(&source, &linear).y[0], 10.);
    }

    #[test]
    fn archived_fft_display_applies_amplitude_correction_without_changing_workspace_bins() {
        let mut source = curve(CurveData::Complex { x: vec![1., 2.],
            y: vec![Some(Complex64::new(20., -10.)), None] }, TraceKind::Fft);
        source.provenance.metadata.insert("legacy_units_value".into(), 3.into());
        source.provenance.metadata.insert("legacy_display_si_scale".into(), 10.into());
        source.provenance.metadata.insert("legacy_window_power_correction".into(), serde_json::json!(0.25));
        let display = PowerDisplay { mode: ValueMode::Real, ..Default::default() };
        assert!((stored_curve(&source, &display, Some(true), true).y[0] - 3.).abs() < 1e-12);
        assert!((stored_curve(&source, &display, Some(false), true).y[0] - 6.).abs() < 1e-12);
        assert_eq!(workspace_curve(&source, &display).y[0], 20.);
    }
    #[test]
    fn complex_phase_after_gap_is_valid_and_gaps_remain_disconnected() {
        let source = curve(CurveData::Complex { x: vec![1., 2., 3., 4., 5.],
            y: vec![Some(Complex64::from_polar(1., 170f64.to_radians())),
                Some(Complex64::from_polar(1., -170f64.to_radians())), None,
                Some(Complex64::new(0., 1.)), Some(Complex64::new(0., -1.))] }, TraceKind::Frf);
        let result = workspace_curve(&source, &PowerDisplay { mode: ValueMode::PhaseU, ..Default::default() });
        assert!((result.y[1] - 190.).abs() < 1e-10);
        assert!(result.y[2].is_nan());
        assert_eq!(result.y[3], 90.);
        assert_eq!(finite_runs(&result), vec![0..2, 3..5]);
    }
    #[test]
    fn stored_real_time_curve_applies_magnitude_and_keeps_missing_values() {
        let source = curve(CurveData::Real { x: vec![0., 1., 2.], y: vec![Some(-4.), None, Some(2.)] }, TraceKind::Time);
        let result = workspace_curve(&source, &PowerDisplay { mode: ValueMode::Mag, ..Default::default() });
        assert_eq!([result.y[0], result.y[2]], [4., 2.]);
        assert!(result.y[1].is_nan());
    }
    #[test]
    fn selection_can_reach_channels_beyond_four() {
        assert_eq!(visible_indices(&[false, false, false, false, false, true, true], 7), vec![5, 6]);
    }
}
