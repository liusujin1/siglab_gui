use crate::{mat::MatValue, recorded_vna::RecordedSpectra};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::{BTreeMap, BTreeSet}, path::Path, sync::atomic::{AtomicBool, Ordering}};
use vna_core::{
    analysis::Calibration,
    traces::{TraceKind, ValueMode},
    workspace::{CurveData, Provenance, WorkspaceCurve},
    ChannelConfig, Dataset, Error, Frame, Measurement, Result, SessionConfig,
};

#[path = "legacy_acquisition.rs"]
mod acquisition;
pub use acquisition::{read_acquisition_settings, read_configuration_only, LegacyAcquisition};
pub(crate) use acquisition::parse_measurement as parse_measurement_settings;

pub(crate) fn numeric(real: Vec<f64>) -> MatValue {
    MatValue::Numeric { dims: vec![real.len(), 1], real, imaginary: vec![] }
}

fn number(real: f64) -> MatValue { numeric(vec![real]) }

fn complex(values: &[Complex64]) -> MatValue {
    MatValue::Numeric { dims: vec![values.len(), 1],
        real: values.iter().map(|value| value.re).collect(),
        imaginary: values.iter().map(|value| value.im).collect() }
}

pub(crate) fn structure(rows: usize, columns: usize, values: Vec<BTreeMap<String, MatValue>>) -> MatValue {
    MatValue::Struct { dims: vec![rows, columns], values }
}

pub fn write(path: &Path, session: &SessionConfig, frame: &Frame, measurement: Option<&Measurement>) -> Result<()> {
    write_with_display(path, session, frame, measurement, None)
}

pub fn write_with_display(
    path: &Path, session: &SessionConfig, frame: &Frame, measurement: Option<&Measurement>, display: Option<&LegacyDisplay>,
) -> Result<()> {
    write_document(path, session, Some(frame), measurement, display, None)
}

pub fn write_configuration(path: &Path, session: &SessionConfig, display: Option<&LegacyDisplay>) -> Result<()> {
    write_document(path, session, None, None, display, None)
}

pub fn write_recorded(
    path: &Path, session: &SessionConfig, frame: &Frame, display: Option<&LegacyDisplay>, recorded: &RecordedSpectra,
) -> Result<()> {
    recorded.validate(&frame.channel_names, frame.sample_rate)?;
    let session = recorded.export_session(session)?;
    write_document(path, &session, Some(frame), None, display, Some(recorded))
}

pub fn write_archived_spectra(
    path: &Path, session: &SessionConfig, display: Option<&LegacyDisplay>, recorded: &RecordedSpectra,
) -> Result<()> {
    if !recorded.has_spectra() {
        return Err(Error::Invalid("VNA 存档没有可导出的频谱".into()));
    }
    let session = recorded.export_session(session)?;
    write_document(path, &session, None, None, display, Some(recorded))
}

fn write_document(
    path: &Path, session: &SessionConfig, frame: Option<&Frame>, measurement: Option<&Measurement>,
    display: Option<&LegacyDisplay>, recorded: Option<&RecordedSpectra>,
) -> Result<()> {
    crate::mat::write_variables(path, measurement_variables(session, frame, measurement, display, recorded)?)
}

pub(crate) fn measurement_variables(
    session: &SessionConfig, frame: Option<&Frame>, measurement: Option<&Measurement>,
    display: Option<&LegacyDisplay>, recorded: Option<&RecordedSpectra>,
) -> Result<BTreeMap<String, MatValue>> {
    session.validate()?;
    let samples = frame.map(Frame::validate).transpose()?.unwrap_or(0);
    if frame.is_some() && samples < 2 { return Err(Error::Invalid("VNA 存档至少需要两个采样点".into())); }
    let configuration_only = frame.is_none() && recorded.is_none();
    let sample_rate = frame.map(|frame| frame.sample_rate).or_else(|| recorded.map(RecordedSpectra::sample_rate))
        .unwrap_or(session.acquisition.sample_rate);
    let channel_names = frame.map_or(&[][..], |frame| frame.channel_names.as_slice());
    let positions: Vec<_> = session.ai_channels.iter().map(|channel| channel_names.iter().position(|name| name == &channel.name))
        .collect();
    if positions.iter().flatten().count() != channel_names.len()
        || (frame.is_some() && recorded.is_none()
            && session.ai_channels.iter().zip(&positions).any(|(channel, index)| channel.enabled != index.is_some())) {
        return Err(Error::Invalid("VNA 采样通道与会话配置不一致".into()));
    }
    let reference = session.ai_channels.iter()
        .position(|channel| channel.enabled && channel.name == session.acquisition.reference_channel)
        .or_else(|| session.ai_channels.iter().position(|channel| channel.enabled)).unwrap();
    if let Some(data) = measurement {
        if data.sample_rate != sample_rate || data.channel_names != channel_names
            || data.frequencies.len() < 2 || data.frequencies.iter().any(|f| !f.is_finite())
            || data.frequencies.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(Error::Invalid("VNA 频谱与存档时程不匹配".into()));
        }
    }
    let window = vna_core::dsp::acquisition_window_index(&session.acquisition.processing_window)
        .unwrap_or(0);
    let power_correction = measurement.and_then(|data| data.metadata.get("window_power_correction"))
        .and_then(serde_json::Value::as_f64).filter(|value| *value > 0. && value.is_finite())
        .unwrap_or(vna_core::dsp::ACQUISITION_WINDOWS[window].power_correction);
    let zero_padding = f64::from(u8::from(session.acquisition.zero_padding));
    let count = session.ai_channels.len();
    let mut channel_rows = vec![];
    let mut pair_rows = vec![];
    let mut settings = vec![0.; count * 7];
    let mut responses = vec![];
    let mut native_calibration = serde_json::Map::new();
    let mut dc_channels = serde_json::Map::new();
    let default_dc_cutoff = ChannelConfig::default().dc_removal_cutoff_hz;
    for (index, (channel, position)) in session.ai_channels.iter().zip(&positions).enumerate() {
        let data = measurement.zip(*position);
        let raw = frame.zip(*position).map_or(MatValue::Empty, |(frame, i)| numeric(frame.volts[i].clone()));
        let fft = data.and_then(|(result, index)| result.fft.get(index)).map_or(MatValue::Empty, |v| complex(v));
        let autospectrum = data.and_then(|(result, index)| result.autospectrum.get(index))
            .map_or(MatValue::Empty, |v| numeric(v.iter().map(|v| v / power_correction).collect()));
        let padded = |auto| -> Result<_> {
            let Some((result, channel)) = data else { return Ok(MatValue::Empty); };
            Ok(vna_core::dsp::padded_correlation(result, channel, auto)?
                .map_or(MatValue::Empty, numeric))
        };
        let label = channel.display_name();
        let factor = channel.eu_per_volt();
        let full_scale = if channel.full_scale == -1. { 11. } else {
            (0..10).min_by(|&a, &b| {
                (channel.full_scale - 10. * 0.5_f64.powi(a)).abs()
                    .total_cmp(&(channel.full_scale - 10. * 0.5_f64.powi(b)).abs())
            }).map_or(1., |value| f64::from(value + 1))
        };
        let (eu_mode, sensitivity) = if configuration_only {
            let mode = match channel.per_eu_mode.to_ascii_lowercase().as_str() {
                "/volt" => 1., "/mv" => 2., "/uv" => 3., "/kv" => 4., _ => 0.,
            };
            (mode, channel.sensitivity)
        } else { (1., factor) };
        for (column, value) in [full_scale, f64::from(channel.enabled as u8),
            match channel.coupling.as_str() { "dc" => 1., "bias" => 2., _ => 0. },
            channel.db_reference, eu_mode, channel.offset, sensitivity].into_iter().enumerate() {
            settings[column * count + index] = value;
        }
        native_calibration.insert(format!("ai{index}"), json!({
            "sensitivity": factor, "iepe_enabled": channel.iepe_enabled,
            "iepe_current_ma": channel.iepe_current_ma, "full_scale_v": channel.full_scale
        }));
        if channel.dc_removal_enabled || channel.dc_removal_configured
            || channel.dc_removal_cutoff_hz != default_dc_cutoff {
            dc_channels.insert(format!("ai{index}"), json!({
                "enabled": channel.dc_removal_enabled, "cutoff_hz": channel.dc_removal_cutoff_hz,
                "configured": channel.dc_removal_configured,
            }));
        }
        channel_rows.push([
            ("tdmeas".into(), raw), ("fft".into(), fft), ("aspec".into(), autospectrum),
            ("label".into(), MatValue::Text(label.into())), ("eu_string".into(), MatValue::Text(channel.engineering_unit.clone())),
            ("fs_val".into(), number(channel.full_scale)), ("db_ref".into(), number(channel.db_reference)),
            ("euscale_fac".into(), number(factor)), ("eu_on_off".into(), number(1.)),
            ("eu_val".into(), number(factor)), ("a_r_flag".into(), number(0.)), ("acor".into(), padded(true)?),
        ].into());
        if index != reference && (position.is_some() || configuration_only && channel.enabled
            && session.acquisition.response_channels.contains(&channel.name)) {
            responses.push((index + 1) as f64);
        }
        let frf = data.and_then(|(result, index)| result.frf.get(index)).map_or(MatValue::Empty, |v| complex(v));
        let cross = data.and_then(|(result, index)| result.cross_spectrum.get(index)).map_or(MatValue::Empty, |v| complex(v));
        let coherence = data.and_then(|(result, index)| result.coherence.get(index))
            .map_or(MatValue::Empty, |v| numeric(v.clone()));
        pair_rows.push([("xfer".into(), frf), ("coh".into(), coherence), ("cspec".into(), cross),
            ("ccor".into(), padded(false)?), ("imp".into(), MatValue::Empty)].into());
    }
    let metadata = frame.map(|frame| &frame.metadata);
    let time_origin = metadata.and_then(|metadata| metadata.get("time_origin_seconds"))
        .and_then(serde_json::Value::as_f64).unwrap_or(0.);
    let times = (0..samples).map(|index| time_origin + index as f64 / sample_rate).collect::<Vec<_>>();
    let frequencies = measurement.map_or_else(|| {
        if samples == 0 { return vec![]; }
        (0..=samples / 2).map(|bin| bin as f64 * sample_rate / samples as f64).collect()
    }, |data| data.frequencies.clone());
    let rbw = if frequencies.len() >= 2 { number(frequencies[1] - frequencies[0]) } else { MatValue::Empty };
    let channel_list: Vec<_> = positions.iter().enumerate()
        .filter(|(index, position)| position.is_some() || configuration_only && session.ai_channels[*index].enabled)
        .map(|(index, _)| (index + 1) as f64).collect();
    let state = structure(1, 1, vec![[("resp".into(), structure(1, 1, vec![[("r".into(), numeric(responses))].into()])),
        ("refc".into(), number((reference + 1) as f64)), ("clist".into(), numeric(channel_list.clone()))].into()]);
    let mut slm_fields: BTreeMap<_, _> = [
        ("tdxvec".into(), if times.is_empty() { MatValue::Empty } else { numeric(times) }),
        ("fdxvec".into(), if frequencies.is_empty() { MatValue::Empty } else { numeric(frequencies) }),
        ("rbw".into(), rbw), ("winsel".into(), number((window + 1) as f64)),
        ("zpad".into(), number(zero_padding)), ("wincor".into(), number(power_correction)),
        ("clist".into(), numeric(channel_list)),
        ("scmeas".into(), structure(1, count, channel_rows)), ("xcstate".into(), state),
        ("xcmeas".into(), structure(1, count, pair_rows)),
        ("navg".into(), number(measurement.map_or(1., |v| v.average_count.max(1) as f64))),
    ].into();
    if configuration_only {
        let trigger = &session.acquisition.trigger;
        let modal = &session.acquisition.modal;
        let settings = serde_json::to_value(modal)?;
        let impact = json!({"version": 1, "settings": settings, "trigger": {
            "level_v": trigger.level, "level_percent": trigger.level_percent,
        }});
        slm_fields.insert("modal".into(), structure(1, 1, vec![[
            ("forcewin".into(), number(modal.force_window_fraction * 100.)),
            ("expdecay".into(), number(modal.exponential_decay_fraction * 100.)),
            ("dblpcnt".into(), number(modal.double_hit_threshold * 100.)),
            ("dbldelay".into(), number(modal.double_hit_delay_fraction * 100.)),
            ("py_hit_selection_json".into(), MatValue::Text(impact.to_string())),
        ].into()]));
    }
    let processing_options = recorded.and_then(|archive| archive.restore_fields(&mut slm_fields));
    let slm = structure(1, 1, vec![slm_fields]);
    let acquisition = &session.acquisition;
    let extension = json!({
        "version": 1, "writer": "rust-native",
        "backend": metadata.and_then(|metadata| metadata.get("backend")).and_then(serde_json::Value::as_str).unwrap_or(""),
        "sample_rate": sample_rate, "bandwidth_hz": acquisition.bandwidth_hz, "channel_settings": native_calibration,
        "overlap_percent": acquisition.overlap_percent,
        "provenance": metadata,
    });
    let mut variables: BTreeMap<_, _> = [
        ("key".into(), MatValue::Text("DSPt vna_2 file".into())),
        ("SampleRate".into(), number(sample_rate)),
        ("num_io".into(), numeric(vec![count as f64, 0.])),
        ("vdlg1_s1".into(), MatValue::Numeric { dims: vec![count, 7], real: settings, imaginary: vec![] }),
        ("Cmprssd_Notes".into(), MatValue::Text(session.notes.clone())),
        ("PythonVNAAcquisition_json".into(), MatValue::Text(extension.to_string())),
        ("SLm".into(), slm),
    ].into();
    if let Some(options) = processing_options {
        variables.insert("vdlg2_s1".into(), options);
    } else if recorded.is_none() {
        let average = &acquisition.averaging;
        let average_index = match average.mode.as_str() {
            "exponential" => 2.,
            "peak" => 3.,
            _ => 1.,
        };
        let overlap_index = match acquisition.overlap_percent { 50 => 2., 100 => 3., _ => 1. };
        let reject_index = match (acquisition.modal.reject_double_hit, acquisition.modal.reject_overload) {
            (true, true) => 4.,
            (true, false) => 3.,
            (false, true) => 2.,
            (false, false) => 1.,
        };
        variables.insert("vdlg2_s1".into(), numeric(vec![
            average_index, average.count.max(1) as f64, (1. - average.exponential_alpha).clamp(0., 1.),
            1., (window + 1) as f64, overlap_index, reject_index, zero_padding,
        ]));
    }
    if configuration_only {
        write_configuration_fields(&mut variables, session)?;
    }
    if !dc_channels.is_empty() {
        variables.insert("PythonVNADcRemoval_json".into(),
            MatValue::Text(json!({"version": 1, "channels": dc_channels}).to_string()));
    }
    if let Some(archive) = recorded { archive.restore_dialogs(&mut variables); }
    if let Some(display) = display {
        let slm = &variables["SLm"];
        let references = slm.field("xcstate").and_then(|state| state.field("refc"))
            .map_or(&[][..], MatValue::numbers);
        let channels = slm.field("clist").map_or(&[][..], MatValue::numbers);
        let (settings, axes) = write_display(display, session, reference, references, channels);
        variables.insert("xplot_s1".into(), settings);
        variables.insert("xplot_axes".into(), axes);
        let mut native = display.clone();
        let saved_name = |channel: &ChannelConfig| {
            if configuration_only { channel.name.clone() } else { channel.display_name().to_owned() }
        };
        for panel in native.panels.iter_mut().flatten() {
            if let Some(selection) = &mut panel.channels {
                *selection = session.ai_channels.iter().filter(|channel| channel.enabled && selection.contains(&channel.name))
                    .map(saved_name)
                    .collect();
            }
            panel.reference = panel.reference.as_ref().and_then(|name| {
                session.ai_channels.iter().find(|channel| channel.enabled && channel.name == *name).map(saved_name)
            });
            panel.xy_channel = panel.xy_channel.as_ref().and_then(|name| {
                session.ai_channels.iter().find(|channel| channel.enabled && channel.name == *name).map(saved_name)
            });
        }
        variables.insert("PythonVNADisplay_json".into(), MatValue::Text(serde_json::to_string(&native)?));
    }
    Ok(variables)
}

fn write_configuration_fields(variables: &mut BTreeMap<String, MatValue>, session: &SessionConfig) -> Result<()> {
    use vna_core::trigger::Mode;
    let acquisition = &session.acquisition;
    let trigger = &acquisition.trigger;
    let mode = match Mode::parse(trigger)? {
        Mode::Free => 1., Mode::Every => 2., Mode::First => 3., Mode::Manual => 4., Mode::FirstManual => 5.,
    };
    let clock = 51_200.;
    let sample_index = [1., 2., 4., 10., 20., 40., 100., 200., 400., 1000., 2000.].iter()
        .enumerate().min_by(|(_, a), (_, b)| {
            (clock / *a - acquisition.sample_rate).abs().total_cmp(&(clock / *b - acquisition.sample_rate).abs())
        }).map_or(1., |(index, _)| (index + 1) as f64);
    let trigger_name = if mode == 1. { &acquisition.reference_channel } else { &trigger.source };
    let source = trigger_name.rsplit('/').next().unwrap_or_default();
    let trigger_channel = session.ai_channels.iter().position(|channel| channel.name.rsplit('/').next() == Some(source))
        .map_or(1., |index| (index + 1) as f64);
    let tier = trigger.level_percent.map_or(9., |percent| {
        (1..=17_i32).min_by(|&a, &b| {
            let delta = |index| (f64::from(9 - index) * 100. * 2_f64.sqrt() / 16. - percent).abs();
            delta(a).total_cmp(&delta(b))
        }).map_or(9., f64::from)
    });
    let excitation = &acquisition.excitation;
    variables.extend([
        ("SystemClk".into(), number(clock)),
        ("hdlg1_s1".into(), numeric(vec![sample_index, 0., acquisition.frame_size as f64,
            10_000., f64::from(u8::from(acquisition.anti_alias_filters_enabled)), clock, sample_index, sample_index])),
        ("hdlg2_s1".into(), numeric(vec![trigger_channel, 0., trigger.pretrigger_samples as f64, tier,
            f64::from(u8::from(trigger.slope == "falling")), 0., mode, session.ai_channels.len() as f64, 1.])),
        ("exdlg2_s1".into(), numeric(vec![excitation.amplitude, excitation.offset,
            if excitation.mode == "chirp" { 1. } else { 2. }, f64::from(u8::from(excitation.enabled))])),
        ("PythonVNAConfiguration_json".into(), MatValue::Text(json!({"version": 2, "session": session}).to_string())),
    ]);
    Ok(())
}

pub(crate) fn scalar(value: Option<&MatValue>) -> Option<f64> {
    value?.numbers().first().copied().filter(|value| value.is_finite())
}

pub(crate) fn object_rows(value: Option<&MatValue>) -> Vec<Option<&BTreeMap<String, MatValue>>> {
    match value {
        Some(MatValue::Struct { values, .. }) => values.iter().map(Some).collect(),
        Some(MatValue::Cell { values, .. }) => values.iter().map(MatValue::fields).collect(),
        _ => vec![],
    }
}

fn text_at(value: Option<&MatValue>, index: usize) -> Option<&str> {
    let text = match value? {
        MatValue::Text(value) if index == 0 => value,
        MatValue::TextRows(rows) => rows.get(index)?,
        MatValue::Cell { values, .. } => return text_at(values.get(index), 0),
        _ => return None,
    }.trim_matches(|character: char| character.is_whitespace() || character == '\0' || character == '~');
    (!text.is_empty()).then_some(text)
}

fn matrix_at(matrix: Option<&MatValue>, row: usize, col: usize) -> Option<f64> {
    let MatValue::Numeric { dims, real, .. } = matrix? else { return None };
    if dims.len() != 2 || row >= dims[0] || col >= dims[1] { return None; }
    real.get(col * dims[0] + row).copied().filter(|value| value.is_finite())
}

pub fn channel_db_reference(dataset: &Dataset, index: usize) -> Option<f64> {
    dataset.metadata.get("legacy_db_references")?.get(index)?.as_f64()
        .filter(|value| value.is_finite() && *value > 0.)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecordedChannelSettings {
    pub channel_index: usize,
    pub full_scale: f64,
    pub coupling: String,
    pub offset: f64,
    pub iepe_enabled: bool,
    pub iepe_current_ma: f64,
    pub dc_removal_enabled: bool,
    pub dc_removal_cutoff_hz: f64,
    pub dc_removal_configured: bool,
}

impl RecordedChannelSettings {
    /// Transfer settings to a file export, not to a live acquisition session.
    pub fn apply_to_export(&self, channel: &mut ChannelConfig) {
        channel.full_scale = self.full_scale;
        channel.coupling.clone_from(&self.coupling);
        channel.offset = self.offset;
        channel.iepe_enabled = self.iepe_enabled;
        channel.iepe_current_ma = self.iepe_current_ma;
        channel.dc_removal_enabled = self.dc_removal_enabled;
        channel.dc_removal_cutoff_hz = self.dc_removal_cutoff_hz;
        channel.dc_removal_configured = self.dc_removal_configured;
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct LegacyDisplay {
    pub panels: [Option<LegacyPanel>; 2],
    pub single: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LegacyPanel {
    pub trace: TraceKind,
    pub value_mode: Option<ValueMode>,
    pub log_axes: [bool; 2],
    #[serde(default, skip_serializing_if = "is_native_axis_unit")]
    pub x_unit: vna_core::traces::XAxisUnit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xy_channel: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xy_x_mode: Option<ValueMode>,
    pub x: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "crate::project::ViewHistory::is_empty")]
    pub history: crate::project::ViewHistory,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub original_display_units: bool,
    pub channels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub integration_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_correction: Option<bool>,
}

fn is_native_axis_unit(unit: &vna_core::traces::XAxisUnit) -> bool {
    *unit == vna_core::traces::XAxisUnit::Native
}

fn valid_range(range: [f64; 2], logarithmic: bool) -> bool {
    let [start, end] = range;
    start.is_finite() && end.is_finite() && (end - start).is_finite() && start < end
        && (!logarithmic || start > 0.)
}

pub(crate) fn matlab_view_limits(path: &Path) -> bool {
    use std::io::Read;
    const SIGNATURE: &[u8] = b"MATLAB 5.0 MAT-file,";
    let mut header = [0; SIGNATURE.len()];
    std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut header)).is_ok()
        && header == SIGNATURE
}

fn write_display(display: &LegacyDisplay, session: &SessionConfig, reference: usize, references: &[f64],
    channel_list: &[f64]) -> (MatValue, MatValue) {
    let mut axes = vec![-1.; 50];
    let rows = display.panels.iter().enumerate().map(|(slot, panel)| {
        let trace = panel.as_ref().map_or(TraceKind::Time, |panel| panel.trace);
        let mode = panel.as_ref().and_then(|panel| panel.value_mode).unwrap_or(ValueMode::Raw);
        let density = trace == TraceKind::Psd;
        let log = panel.as_ref().map_or([false; 2], |panel| panel.log_axes);
        let trace_index = match trace {
            TraceKind::Autospectrum | TraceKind::Psd => 2,
            TraceKind::Frf => 3,
            TraceKind::Coherence => 4,
            TraceKind::CrossSpectrum => 5,
            TraceKind::AutoCorrelation => 6,
            TraceKind::CrossCorrelation => 7,
            TraceKind::ImpulseResponse => 8,
            TraceKind::Fft => 9,
            _ => 1,
        };
        let legacy_trace = if trace_index == 1 { TraceKind::Time } else { trace };
        let x_unit = panel.as_ref().map_or_else(Default::default, |panel| panel.x_unit)
            .effective(vna_core::traces::XAxisUnit::choices(legacy_trace));
        let x_unit_index = x_unit.legacy_index(legacy_trace);
        let channel_plane = trace == TraceKind::Xy
            || (trace == TraceKind::Fft && panel.as_ref().is_some_and(|panel| panel.xy_x_mode.is_some()));
        let display_unit = if channel_plane || mode == ValueMode::Nyquist { Default::default() } else { x_unit };
        let (x_type, x_selection) = if channel_plane {
            let configured = panel.as_ref().and_then(|panel| panel.xy_channel.as_deref());
            let channel = configured.unwrap_or(&session.acquisition.reference_channel);
            let index = if channel_list.is_empty() {
                session.ai_channels.iter().filter(|channel| channel.enabled).position(|entry| entry.name == channel)
            } else {
                session.ai_channels.iter().position(|entry| entry.name == channel).and_then(|slot| {
                    channel_list.iter().position(|number| *number == (slot + 1) as f64)
                })
            }.map_or(1, |index| index + 1);
            let component = match panel.as_ref().and_then(|panel| panel.xy_x_mode) {
                Some(ValueMode::Mag) => 3, Some(ValueMode::Imag) => 4, _ => 2,
            };
            (component, index)
        } else { (if log[0] { 2 } else { 1 }, x_unit_index) };
        let mode_index = match trace_index {
            2 => match mode {
                ValueMode::DbPerSqrtHz => 2.,
                ValueMode::Db => if density { 2. } else { 1. },
                ValueMode::PowerPerHz => if log[1] { 11. } else { 6. },
                ValueMode::Power if density => if log[1] { 11. } else { 6. },
                ValueMode::Power => if log[1] { 9. } else { 4. },
                ValueMode::LinearPerSqrtHz => if log[1] { 10. } else { 5. },
                _ if density => if log[1] { 10. } else { 5. },
                _ => if log[1] { 8. } else { 3. },
            },
            3 | 5 | 9 => match mode {
                ValueMode::Mag | ValueMode::Linear => if log[1] && trace_index != 9 { 5. } else { 2. },
                ValueMode::Imag => 3.,
                ValueMode::Db => 4.,
                ValueMode::Phase if trace_index != 9 => 6.,
                ValueMode::PhaseU if trace_index != 9 => 7.,
                ValueMode::Nyquist if trace_index != 9 => 8.,
                _ => 1.,
            },
            4 => 1.,
            _ => match mode { ValueMode::Mag => 2., ValueMode::Imag => 3., _ => 1. },
        };
        if let Some(panel) = panel {
            for (axis, range) in [panel.x, panel.y].into_iter().enumerate() {
                let range = range.map(|limits| if axis == 0 { limits.map(|value| display_unit.display(value)) } else { limits });
                if let Some([start, end]) = range.filter(|range| valid_range(*range, log[axis])) {
                    axes[slot * 5 + axis * 20] = start;
                    axes[slot * 5 + axis * 20 + 10] = end;
                    axes[slot * 5 + 40] = 1.;
                }
            }
        }
        let flags = session.ai_channels.iter().map(|channel| {
            let selected = panel.as_ref().and_then(|panel| panel.channels.as_ref())
                .map_or(true, |names| names.contains(&channel.name));
            f64::from(channel.enabled && selected)
        }).collect();
        let reference = panel.as_ref().and_then(|panel| panel.reference.as_ref())
            .and_then(|name| session.ai_channels.iter().position(|channel| channel.enabled && channel.name == *name))
            .unwrap_or(reference);
        let reference_ordinal = references.iter().position(|&value| value == (reference + 1) as f64).unwrap_or(0);
        [
            ("ypu1sel".into(), number(f64::from(trace_index))), ("ypu2sel".into(), number(mode_index)),
            ("xpu1sel".into(), number(x_type as f64)), ("xpu2sel".into(), number(x_selection as f64)),
            ("plot_mode".into(), number(if display.single { 1. } else { 2. })),
            ("ylcb".into(), numeric(flags)), ("xcref".into(), number((reference_ordinal + 1) as f64)),
            ("yapcor".into(), number(if panel.as_ref().and_then(|panel| panel.window_correction) == Some(true) { 2. } else { 1. })),
            ("yintfac".into(), number(panel.as_ref().map_or(1, |panel| panel.integration_index) as f64)),
        ].into()
    }).collect();
    (structure(1, 2, rows), MatValue::Numeric { dims: vec![10, 5], real: axes, imaginary: vec![] })
}

fn display_settings(values: &BTreeMap<String, MatValue>, source_indices: &[usize], names: &[String],
    matlab_limits: bool) -> LegacyDisplay {
    if let Some(mut display) = values.get("PythonVNADisplay_json").and_then(|value| {
        serde_json::from_str::<LegacyDisplay>(value.text()).ok()
    }) {
        for panel in display.panels.iter_mut().flatten() {
            panel.x_unit = panel.x_unit.effective(vna_core::traces::XAxisUnit::choices(panel.trace));
            panel.xy_x_mode = panel.xy_x_mode.filter(|mode| matches!(mode, ValueMode::Real | ValueMode::Mag | ValueMode::Imag));
            if vna_core::traces::is_xy_plane(panel.trace, panel.value_mode.unwrap_or_default())
                || (panel.trace == TraceKind::Fft && panel.xy_x_mode.is_some()) { panel.log_axes = [false; 2]; }
            panel.x = panel.x.filter(|range| valid_range(*range, panel.log_axes[0]));
            panel.y = panel.y.filter(|range| valid_range(*range, panel.log_axes[1]));
            let log = panel.log_axes;
            if panel.history.previous.len().saturating_add(panel.history.next.len()) > crate::project::VIEW_HISTORY_LIMIT {
                panel.history = Default::default();
            } else {
                panel.history = panel.history.map(|ranges| {
                    let filtered = std::array::from_fn(|axis| ranges[axis].filter(|range| valid_range(*range, log[axis])));
                    (ranges == [None, None] || filtered != [None, None]).then_some(filtered)
                });
            }
            panel.integration_index = panel.integration_index.clamp(1, 5);
        }
        return display;
    }
    legacy_display_settings(values, source_indices, names, matlab_limits)
}

fn legacy_display_settings(values: &BTreeMap<String, MatValue>, source_indices: &[usize], names: &[String],
    matlab_limits: bool) -> LegacyDisplay {
    let rows = object_rows(values.get("xplot_s1"));
    let references = values.get("SLm").and_then(|slm| slm.field("xcstate")).and_then(|state| state.field("refc"))
        .map_or(&[][..], MatValue::numbers);
    let channel_list = values.get("SLm").and_then(|slm| slm.field("clist")).map_or(&[][..], MatValue::numbers);
    let index = |row: &BTreeMap<String, MatValue>, name| scalar(row.get(name)).unwrap_or(1.) as usize;
    let panels = std::array::from_fn(|panel| {
        let row = rows.get(panel).copied().flatten()?;
        let x_type = index(row, "xpu1sel");
        let trace = match index(row, "ypu1sel") {
            1 if (2..=4).contains(&x_type) => TraceKind::Xy,
            1 => TraceKind::Time, 2 => TraceKind::Autospectrum, 3 => TraceKind::Frf, 4 => TraceKind::Coherence,
            5 => TraceKind::CrossSpectrum, 6 => TraceKind::AutoCorrelation, 7 => TraceKind::CrossCorrelation,
            8 => TraceKind::ImpulseResponse, 9 => TraceKind::Fft, _ => return None,
        };
        let mode = index(row, "ypu2sel");
        let (value_mode, log_y) = match trace {
            TraceKind::Autospectrum => match mode {
                1 => (Some(ValueMode::Db), false),
                2 => (Some(ValueMode::DbPerSqrtHz), false),
                3 | 8 => (Some(ValueMode::Linear), mode == 8),
                4 | 9 => (Some(ValueMode::Power), mode == 9),
                5 | 10 => (Some(ValueMode::LinearPerSqrtHz), mode == 10),
                6 | 11 => (Some(ValueMode::PowerPerHz), mode == 11),
                _ => (None, false),
            },
            TraceKind::Frf | TraceKind::CrossSpectrum | TraceKind::Fft => match mode {
                1 => (Some(ValueMode::Real), false), 2 | 5 => (Some(ValueMode::Mag), mode == 5),
                3 => (Some(ValueMode::Imag), false), 4 => (Some(ValueMode::Db), false),
                6 => (Some(ValueMode::Phase), false), 7 => (Some(ValueMode::PhaseU), false),
                8 if trace != TraceKind::Fft => (Some(ValueMode::Nyquist), false),
                _ => (None, false),
            },
            TraceKind::Coherence => (Some(ValueMode::Mag), false),
            _ => (Some(match mode { 2 => ValueMode::Mag, 3 => ValueMode::Imag, _ => ValueMode::Raw }), false),
        };
        let log_x = value_mode != Some(ValueMode::Nyquist) && index(row, "xpu1sel") == 2 && matches!(trace, TraceKind::Autospectrum | TraceKind::Frf
            | TraceKind::Coherence | TraceKind::CrossSpectrum);
        let channel_plane = trace == TraceKind::Xy || (trace == TraceKind::Fft && (2..=4).contains(&x_type));
        let x_unit = if channel_plane { Default::default() }
            else { vna_core::traces::XAxisUnit::from_legacy(trace, index(row, "xpu2sel")) };
        let xy_x_mode = channel_plane.then_some(match x_type {
            3 => ValueMode::Mag, 4 => ValueMode::Imag, _ => ValueMode::Real,
        });
        let xy_channel = xy_x_mode.and_then(|_| {
            let ordinal = index(row, "xpu2sel").checked_sub(1)?;
            let source = if channel_list.is_empty() { *source_indices.get(ordinal)? }
                else { let value = *channel_list.get(ordinal)?;
                    if !value.is_finite() || value < 1. || value.fract() != 0. { return None; }
                    value as usize - 1 };
            source_indices.iter().position(|index| *index == source).map(|index| names[index].clone())
        });
        let axis = values.get("xplot_axes");
        let rows = panel * 5..panel * 5 + 4;
        let flag = |row| matrix_at(axis, row, 4);
        // A Python-generated one-row matrix can hold raw Y data limits.
        // Actual MATLAB files or an explicit expansion stack carry display coordinates.
        let has_expansions = rows.clone().any(|row| flag(row) == Some(0.));
        let display_limits = matlab_limits || has_expansions;
        let read_range = |row, first_col, log| {
            let mut range = [matrix_at(axis, row, first_col)?, matrix_at(axis, row, first_col + 1)?];
            if first_col == 0 && value_mode != Some(ValueMode::Nyquist) {
                range = range.map(|value| x_unit.canonical(value));
            }
            valid_range(range, log).then_some(range)
        };
        let ranges = |row| [read_range(row, 0, log_x),
            display_limits.then(|| read_range(row, 2, log_y)).flatten()];
        let active = rows.clone().find(|&row| flag(row) == Some(1.));
        let [x, y] = active.map_or([None, None], ranges);
        let mut history = crate::project::ViewHistory::default();
        for row in rows.filter(|&row| flag(row) == Some(0.)) {
            let previous = ranges(row);
            if previous == [None, None] { continue; }
            if active.is_some_and(|active| row > active) { history.next.push(previous); }
            else { history.previous.push(previous); }
        }
        history.next.reverse();
        let channels = row.get("ylcb").map(MatValue::numbers).filter(|flags| !flags.is_empty()).map(|flags| {
            source_indices.iter().zip(names).filter(|(index, _)| flags.get(**index).is_some_and(|&value| value.is_finite() && value != 0.))
                .map(|(_, name)| name.clone()).collect()
        });
        let integration_index = index(row, "yintfac");
        let reference = index(row, "xcref").checked_sub(1).and_then(|choice| {
            // MATLAB stores the popup ordinal. Python writers with one reference
            // may instead have saved its physical channel index.
            let saved = references.get(choice).or_else(|| references.first()).copied();
            let index = match saved {
                Some(value) if value.is_finite() && value >= 1. && value.fract() == 0. => (value as usize) - 1,
                Some(_) => return None,
                None => choice,
            };
            source_indices.iter().position(|&source| source == index).map(|position| names[position].clone())
        });
        Some(LegacyPanel { trace, value_mode, log_axes: [log_x, log_y], x_unit, xy_channel, xy_x_mode, x, y, history, channels,
            original_display_units: display_limits,
            reference, integration_index: if (1..=5).contains(&integration_index) { integration_index } else { 1 },
            window_correction: matches!(trace, TraceKind::Autospectrum | TraceKind::Fft)
                .then(|| index(row, "yapcor") == 2) })
    });
    let single = rows.first().copied().flatten()
        .and_then(|row| scalar(row.get("plot_mode"))).is_some_and(|value| value == 1.);
    LegacyDisplay { panels, single }
}

#[cfg(test)]
#[test]
fn native_nyquist_view_round_trips_through_legacy_panel_fields() {
    let session = SessionConfig::default();
    let panel = LegacyPanel { trace: TraceKind::Frf, value_mode: Some(ValueMode::Nyquist),
        log_axes: [false; 2], x_unit: vna_core::traces::XAxisUnit::Kilohertz,
        x: Some([-3., 2.]), y: Some([-4., 3.]), history: Default::default(), original_display_units: false,
        xy_channel: None, xy_x_mode: None,
        channels: None, reference: None, integration_index: 1,
        window_correction: None };
    let display = LegacyDisplay { panels: [Some(panel), None], single: true };
    let (plots, axes) = write_display(&display, &session, 0, &[1.], &[]);
    assert_eq!(matrix_at(Some(&axes), 0, 2), Some(-4.));
    assert_eq!(matrix_at(Some(&axes), 0, 3), Some(3.));
    let fields = [("xplot_s1".into(), plots), ("xplot_axes".into(), axes)].into();
    let restored = display_settings(&fields, &[], &[], true);
    let panel = restored.panels[0].as_ref().unwrap();
    assert_eq!(panel.value_mode, Some(ValueMode::Nyquist));
    assert_eq!(panel.x_unit, vna_core::traces::XAxisUnit::Kilohertz);
    assert_eq!(panel.x, Some([-3., 2.]));
    assert_eq!(panel.y, Some([-4., 3.]));
    assert_eq!(panel.log_axes, [false; 2]);
    let python_style = display_settings(&fields, &[], &[], false);
    assert_eq!(python_style.panels[0].as_ref().unwrap().y, None);
}

#[cfg(test)]
#[test]
fn legacy_display_keeps_independent_power_correction_settings() {
    let session = SessionConfig::default();
    let panel = |enabled| Some(LegacyPanel {
        trace: TraceKind::Autospectrum, value_mode: Some(ValueMode::Power), log_axes: [false; 2],
        x_unit: Default::default(), x: None, y: None, channels: None, reference: None,
        xy_channel: None, xy_x_mode: None,
        history: Default::default(), original_display_units: false, integration_index: 1, window_correction: Some(enabled),
    });
    let display = LegacyDisplay { panels: [panel(true), panel(false)], single: false };
    let (plots, axes) = write_display(&display, &session, 0, &[1.], &[]);
    let fields = [("xplot_s1".into(), plots), ("xplot_axes".into(), axes)].into();
    let restored = display_settings(&fields, &[], &[], false);
    assert_eq!(restored.panels[0].as_ref().unwrap().window_correction, Some(true));
    assert_eq!(restored.panels[1].as_ref().unwrap().window_correction, Some(false));
}

#[cfg(test)]
#[test]
fn legacy_lag_profile_converts_milliseconds_and_resolves_reference_popup_ordinal() {
    let panel: BTreeMap<_, _> = [
        ("ypu1sel".into(), number(7.)), ("xpu1sel".into(), number(1.)),
        ("xpu2sel".into(), number(2.)), ("xcref".into(), number(2.)),
    ].into();
    let state = structure(1, 1, vec![[("refc".into(), numeric(vec![1., 4.]))].into()]);
    let slm = structure(1, 1, vec![[("xcstate".into(), state)].into()]);
    let mut axes = vec![-1.; 50];
    axes[0] = -120.;
    axes[10] = 200.;
    axes[40] = 0.;
    axes[1] = -40.;
    axes[11] = 20.;
    axes[41] = 1.;
    let variables = [
        ("SLm".into(), slm), ("xplot_s1".into(), structure(1, 1, vec![panel])),
        ("xplot_axes".into(), MatValue::Numeric { dims: vec![10, 5], real: axes, imaginary: vec![] }),
    ].into();
    let display = display_settings(&variables, &[0, 2, 3], &["参考一".into(), "响应".into(), "参考二".into()], false);
    let panel = display.panels[0].as_ref().unwrap();
    assert_eq!(panel.x_unit, vna_core::traces::XAxisUnit::Milliseconds);
    assert_eq!(panel.x, Some([-0.04, 0.02]));
    assert_eq!(panel.history.previous, [[Some([-0.12, 0.2]), None]]);
    assert_eq!(panel.reference.as_deref(), Some("参考二"));
    let mut session = SessionConfig::default();
    session.ai_channels[3].name = "参考二".into();
    let (saved, _) = write_display(&display, &session, 0, &[1., 4.], &[]);
    assert_eq!(scalar(saved.field("xcref")), Some(2.));
}

fn spectral_slots(slm: &MatValue, channels: &[Option<&BTreeMap<String, MatValue>>]) -> BTreeSet<usize> {
    let has_bins = |row: &BTreeMap<String, MatValue>, fields: &[&str]| {
        fields.iter().any(|field| row.get(*field).is_some_and(|value| !value.numbers().is_empty()))
    };
    let mut slots = channels.iter().enumerate().filter_map(|(index, row)| {
        row.filter(|row| has_bins(row, &["fft", "aspec", "acor"])).map(|_| index)
    }).collect::<BTreeSet<_>>();
    let (Some(state), Some(matrix)) = (slm.field("xcstate"), slm.field("xcmeas")) else { return slots };
    let dims = match matrix {
        MatValue::Cell { dims, .. } | MatValue::Struct { dims, .. } => dims.as_slice(),
        _ => return slots,
    };
    let [rows, columns] = dims else { return slots };
    let entries = object_rows(Some(matrix));
    let lists = object_rows(state.field("resp"));
    let index = |value: f64| {
        (value.fract() == 0. && value >= 1. && value <= 256.).then(|| value as usize - 1)
    };
    for (row, reference) in state.field("refc").map_or(&[][..], MatValue::numbers).iter().take(*rows).enumerate() {
        let Some(reference) = index(*reference) else { continue };
        let Some(Some(list)) = lists.get(row) else { continue };
        for response in list.get("r").map_or(&[][..], MatValue::numbers) {
            let Some(response) = index(*response).filter(|slot| slot < columns) else { continue };
            if entries.get(row + response * rows).copied().flatten()
                .is_some_and(|entry| has_bins(entry, &["xfer", "coh", "cspec", "ccor", "imp"])) {
                slots.extend([reference, response]);
            }
        }
    }
    slots
}

pub(crate) fn read_channels(dataset: &mut Dataset, values: &BTreeMap<String, MatValue>, slm: &MatValue,
    matlab_limits: bool, catalog_only: bool) -> Result<()> {
    let times = slm.field("tdxvec").map_or(&[][..], MatValue::numbers);
    let extension = |name: &str| values.get(name)
        .and_then(|value| serde_json::from_str::<serde_json::Value>(value.text()).ok())
        .filter(|value| value["version"] == 1).unwrap_or_default();
    let dc = extension("PythonVNADcRemoval_json");
    let extension = extension("PythonVNAAcquisition_json");
    for key in ["dc_removed", "dc_removal"] {
        if let Some(value) = extension["provenance"].get(key) {
            dataset.metadata.insert(key.into(), value.clone());
        }
    }
    let native = extension["writer"] == "rust-native"
        || matches!(extension["backend"].as_str(), Some("netdaq" | "replay"));
    let positive = |rate: &f64| rate.is_finite() && *rate > 0.;
    let ext_rate = extension["sample_rate"].as_f64().filter(positive).filter(|_| native);
    let axis_rate = times.get(1).map(|end| 1. / (end - times[0])).filter(positive);
    let stored_rate = scalar(values.get("SampleRate")).filter(positive);
    dataset.sample_rate = ext_rate.or(axis_rate).or(stored_rate).unwrap_or(dataset.sample_rate);
    if let Some(origin) = times.first().filter(|origin| origin.is_finite()) {
        dataset.metadata.insert("time_origin_seconds".into(), json!(origin));
    }
    if let Some(notes) = values.get("Cmprssd_Notes").map(MatValue::text).filter(|text| !text.trim().is_empty()) {
        dataset.metadata.insert("notes".into(), json!(notes));
    }
    let mut indices = Vec::new();
    let mut calibrations = Vec::new();
    let mut db_references = Vec::new();
    let mut recorded_settings = Vec::new();
    let mut enabled_index = 0;
    let channels = object_rows(slm.field("scmeas"));
    let stored_slots = if catalog_only { spectral_slots(slm, &channels) } else { BTreeSet::new() };
    let empty_channel = BTreeMap::new();
    let last_slot = stored_slots.last().map_or(0, |index| index + 1);
    for index in 0..channels.len().max(last_slot) {
        let object = channels.get(index).copied().flatten().unwrap_or(&empty_channel);
        let dialog = values.get("vdlg1_s1");
        let chan_stat = values.get("ChanStat");
        let channel_enabled = matrix_at(dialog, index, 1).map_or(true, |value| value != 0.);
        let packed_index = enabled_index;
        if channel_enabled { enabled_index += 1; }
        let data = match object.get("tdmeas") {
            Some(MatValue::Numeric { real, imaginary, .. }) if real.len() >= 2 && imaginary.is_empty() => Some(real),
            _ => None,
        };
        let modal_time = catalog_only && object.contains_key(crate::recorded_vna::MODAL_RAW_TIME);
        if !stored_slots.contains(&index) && data.is_none() && !modal_time { continue; }
        let packed: Vec<_> = text_at(values.get("vdlg1_s2"), index).unwrap_or("")
            .split('~').map(str::trim).filter(|part| !part.is_empty()).collect();
        let name = packed.first().copied().or_else(|| text_at(values.get("ChanLabel"), packed_index).filter(|_| channel_enabled))
            .or_else(|| text_at(object.get("label"), 0)).map(String::from).unwrap_or_else(|| format!("ai{index}"));
        let unit = packed.get(1).copied().or_else(|| text_at(values.get("EULabel"), packed_index).filter(|_| channel_enabled))
            .or_else(|| text_at(object.get("eu_string"), 0)).unwrap_or("V").to_string();
        let key = format!("ai{index}");
        let settings = &extension["channel_settings"][&key];
        let current = settings["iepe_current_ma"].as_f64().filter(|value| value.is_finite() && *value >= 0.);
        let precise = settings["sensitivity"].as_f64().filter(|factor| native && factor.is_finite()
            && settings["iepe_enabled"].is_boolean() && current.is_some());
        let factor = precise.or_else(|| matrix_at(dialog, index, 6))
            .or_else(|| matrix_at(chan_stat, index, 2))
            .or_else(|| scalar(object.get("euscale_fac"))).filter(|factor| *factor != 0.).unwrap_or(1.);
        let db_reference = matrix_at(dialog, index, 3).filter(positive)
            .or_else(|| scalar(object.get("db_ref")).filter(positive));
        let valid_scale = |value: &f64| value.is_finite() && (*value == -1. || *value > 0.);
        let full_scale = settings["full_scale_v"].as_f64().filter(|value| native && valid_scale(value))
            .or_else(|| match matrix_at(dialog, index, 0) {
                Some(value) if value == 11. => Some(-1.),
                Some(value) if (1. ..=10.).contains(&value) && value.fract() == 0. =>
                    Some(10. * 0.5_f64.powi(value as i32 - 1)),
                _ => None,
            }).or_else(|| matrix_at(chan_stat, index, 4).filter(valid_scale))
            .or_else(|| scalar(object.get("fs_val")).filter(valid_scale)).unwrap_or(10.);
        let coupling = match matrix_at(dialog, index, 2) {
            Some(value) if value == 1. => "dc",
            Some(value) if value == 2. => "bias",
            _ => "ac",
        };
        let (iepe_enabled, iepe_current_ma) = match (settings["iepe_enabled"].as_bool(), current) {
            (Some(enabled), Some(current)) if precise.is_some() => (enabled, current),
            _ => (coupling == "bias", 2.1),
        };
        let dc = &dc["channels"][&key];
        let native_dc = |name: &str| if native { &settings[name] } else { &serde_json::Value::Null };
        let dc_enabled = dc["enabled"].as_bool().or_else(|| native_dc("dc_removal_enabled").as_bool());
        let dc_cutoff = dc["cutoff_hz"].as_f64().or_else(|| native_dc("dc_removal_cutoff_hz").as_f64())
            .unwrap_or(0.7);
        let valid_dc = dc_cutoff.is_finite() && dc_cutoff > 0. && dc_cutoff < dataset.sample_rate / 2.;
        let dc_configured = dc["configured"].as_bool().or_else(|| native_dc("dc_removal_configured").as_bool())
            .unwrap_or(dc_enabled.is_some());
        recorded_settings.push(RecordedChannelSettings {
            channel_index: index, full_scale, coupling: coupling.into(),
            offset: matrix_at(dialog, index, 5).unwrap_or(0.), iepe_enabled, iepe_current_ma,
            dc_removal_enabled: valid_dc && dc_enabled.unwrap_or(false),
            dc_removal_cutoff_hz: if valid_dc { dc_cutoff } else { 0.7 },
            dc_removal_configured: valid_dc && dc_configured,
        });
        indices.push(index);
        dataset.channel_names.push(name);
        if !catalog_only {
            if let Some(data) = data { dataset.values.push(data.clone()); }
        }
        dataset.units.push(unit.clone());
        calibrations.push(Calibration { factor, unit });
        db_references.push(db_reference);
    }
    let frequencies = slm.field("fdxvec").map_or(&[][..], MatValue::numbers);
    let rbw = frequencies.get(1).map(|end| end - frequencies[0]).filter(positive)
        .or_else(|| scalar(slm.field("rbw")).filter(positive));
    let window = values.get("vdlg2_s1").and_then(|value| value.numbers().get(4)).copied()
        .or_else(|| scalar(slm.field("winsel"))).unwrap_or(1.) as usize;
    let correction = window.checked_sub(1).and_then(|index| vna_core::dsp::ACQUISITION_WINDOWS.get(index))
        .map_or(1., |window| window.power_correction);
    let units = object_rows(slm.field("units")).into_iter().next().flatten();
    let display = display_settings(values, &indices, &dataset.channel_names, matlab_limits);
    if display.panels.iter().any(Option::is_some) {
        dataset.metadata.insert("legacy_display".into(), serde_json::to_value(display)?);
        if !values.get("PythonVNADisplay_json").is_some_and(|value| {
            serde_json::from_str::<LegacyDisplay>(value.text()).is_ok()
        }) {
            dataset.metadata.insert("legacy_xplot_axes".into(), json!(true));
        }
    }
    dataset.metadata.extend([
        ("channel_calibrations".into(), json!(calibrations)),
        ("legacy_db_references".into(), json!(db_references)),
        ("legacy_channel_indices".into(), json!(indices)),
        ("legacy_recorded_channel_settings".into(), json!(recorded_settings)),
        ("stored_rbw_hz".into(), json!(rbw)),
        ("legacy_window_power_correction".into(), json!(correction)),
        ("legacy_window_index".into(), json!(window)),
    ]);
    if let Some(factor) = units.and_then(|row| scalar(row.get("val"))) {
        dataset.metadata.insert("legacy_units_value".into(), json!(factor));
    }
    if let Some(factor) = scalar(slm.field("wincor")).filter(|factor| *factor >= 0.) {
        dataset.metadata.insert("legacy_recorded_window_correction".into(), json!(factor));
    }
    Ok(())
}

fn hann_edge_impact_warning(samples: &[f64], cancel: &AtomicBool) -> Result<Option<String>> {
    if samples.len() < 32 || samples.iter().any(|sample| !sample.is_finite()) {
        return Ok(None);
    }
    let mut sorted = samples.to_vec();
    let middle = sorted.len() / 2;
    let (lower, center, _) = sorted.select_nth_unstable_by(middle, f64::total_cmp);
    let median = if samples.len() % 2 == 0 {
        0.5 * *center + 0.5 * lower.iter().copied().fold(f64::NEG_INFINITY, f64::max)
    } else {
        *center
    };
    let mut peak = (0, 0.);
    let mut sum_squares = 0.;
    for (index, sample) in samples.iter().enumerate() {
        if index % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消检查 VNA 锤击窗".into()));
        }
        let value = (sample - median).abs();
        if value > peak.1 {
            peak = (index, value);
        }
        sum_squares += value * value;
    }
    let position = peak.0 as f64 / samples.len() as f64;
    let rms = (sum_squares / samples.len() as f64).sqrt();
    Ok((peak.1 > 8. * rms && (position < 0.1 || position > 0.9)).then(|| {
        format!("锤击位于记录 {:.2}% 处且使用 Hanning 窗，绝对留数可能受瞬态加窗偏差影响；需用合适的锤击窗重新处理完整记录或重新测量",
            position * 100.)
    }))
}

fn recorded_time_curve(field: Option<&MatValue>, rate: f64, scale: f64, lag: bool) -> Option<CurveData> {
    let MatValue::Numeric { real, imaginary, .. } = field? else { return None; };
    if real.is_empty() || !rate.is_finite() || rate <= 0. || !scale.is_finite() { return None; }
    let center = if lag { (real.len() / 2) as f64 } else { 0. };
    let x = (0..real.len()).map(|index| (index as f64 - center) / rate).collect();
    if imaginary.is_empty() {
        let y = real.iter().map(|value| {
            let value = value * scale;
            value.is_finite().then_some(value)
        }).collect();
        Some(CurveData::Real { x, y })
    } else {
        if imaginary.len() != real.len() { return None; }
        let y = real.iter().zip(imaginary).map(|(&real, &imaginary)| {
            let value = Complex64::new(real, imaginary) * scale;
            (value.re.is_finite() && value.im.is_finite()).then_some(value)
        }).collect();
        Some(CurveData::Complex { x, y })
    }
}

#[cfg(test)]
fn stored_curves(path: &Path, slm: &MatValue, dataset: &Dataset, cancel: &AtomicBool)
    -> Result<Vec<WorkspaceCurve>> {
    stored_curves_with_samples(path, slm, dataset, dataset, cancel)
}

pub(crate) fn stored_curves_with_samples(path: &Path, slm: &MatValue, dataset: &Dataset,
    sampled: &Dataset, cancel: &AtomicBool) -> Result<Vec<WorkspaceCurve>> {
    let frequencies = slm.field("fdxvec").map_or(&[][..], MatValue::numbers);
    let frequencies = if frequencies.iter().any(|value| !value.is_finite())
        || frequencies.windows(2).any(|pair| pair[0] >= pair[1]) {
        &[][..]
    } else { frequencies };
    let calibrations: Vec<Calibration> = serde_json::from_value(dataset.metadata["channel_calibrations"].clone())?;
    let indices: Vec<usize> = serde_json::from_value(dataset.metadata["legacy_channel_indices"].clone())?;
    let channels = object_rows(slm.field("scmeas"));
    let rbw = dataset.metadata["stored_rbw_hz"].as_f64();
    let correction = dataset.metadata["legacy_window_power_correction"].as_f64().unwrap_or(1.);
    let physical: Vec<_> = calibrations.iter().map(|value| vna_core::units::physical(&value.unit)).collect();
    let scales: Vec<_> = calibrations.iter().zip(&physical).map(|(calibration, unit)| calibration.factor * unit.scale).collect();
    let provenance = Provenance { description: "旧版 VNA 实测数据".into(),
        source_files: vec![path.to_string_lossy().into_owned()], ..Default::default() };
    let mut window_warnings = BTreeMap::new();
    if dataset.metadata.get("legacy_window_index").and_then(serde_json::Value::as_u64) == Some(2) {
        for (name, samples) in sampled.channel_names.iter().zip(&sampled.values) {
            if let Some(warning) = hann_edge_impact_warning(samples, cancel)? {
                window_warnings.insert(name.as_str(), warning);
            }
        }
    }
    let mut curves = Vec::new();
    let mut add = |name: String, trace, unit: String, data: CurveData, channel: &str, reference: Option<&str>| {
        if data.validate().is_ok() {
            let mut provenance = provenance.clone();
            provenance.metadata.insert("vna_channel".into(), json!(channel));
            match trace {
                TraceKind::AutoCorrelation | TraceKind::CrossCorrelation => {
                    provenance.metadata.insert("vna_axis_kind".into(), json!("lag_s"));
                }
                TraceKind::ImpulseResponse => {
                    provenance.metadata.insert("vna_axis_kind".into(), json!("time_s"));
                }
                _ => {}
            }
            let channel_position = |name: &str| dataset.channel_names.iter().position(|label| label == name);
            if let Some(response) = channel_position(channel) {
                let response_scale = physical[response].scale;
                let response_unit = &calibrations[response].unit;
                let pair = reference.and_then(channel_position)
                    .map(|index| (physical[index].scale, calibrations[index].unit.as_str()));
                let display = match trace {
                    TraceKind::Autospectrum | TraceKind::AutoCorrelation =>
                        Some((response_scale.powi(2), vna_core::units::squared(response_unit))),
                    TraceKind::Psd => Some((response_scale.powi(2), vna_core::units::density(response_unit))),
                    TraceKind::Fft => Some((response_scale, response_unit.clone())),
                    TraceKind::Frf | TraceKind::ImpulseResponse =>
                        pair.map(|(scale, unit)| (response_scale / scale, format!("{response_unit}/{unit}"))),
                    TraceKind::CrossSpectrum | TraceKind::CrossCorrelation =>
                        pair.map(|(scale, unit)| (response_scale * scale, format!("{unit}*{response_unit}"))),
                    _ => None,
                };
                if let Some((scale, unit)) = display.filter(|(scale, _)| scale.is_finite() && *scale > 0.) {
                    provenance.metadata.insert("legacy_display_si_scale".into(), json!(scale));
                    provenance.metadata.insert("legacy_display_unit".into(), json!(unit));
                }
            }
            let source_index = |name: &str| channel_position(name).and_then(|index| indices.get(index).copied());
            if let Some(index) = source_index(channel) {
                provenance.metadata.insert("vna_channel_number".into(), json!(index + 1));
            }
            if let Some(reference) = reference {
                provenance.metadata.insert("vna_reference".into(), json!(reference));
                if let Some(index) = source_index(reference) {
                    provenance.metadata.insert("vna_reference_number".into(), json!(index + 1));
                }
                let unit = |name: &str| dataset.channel_names.iter().position(|label| label == name)
                    .map(|index| physical[index].unit.as_str());
                if trace == TraceKind::Frf {
                    provenance.metadata.insert("vna_response_unit".into(), json!(unit(channel)));
                    provenance.metadata.insert("vna_reference_unit".into(), json!(unit(reference)));
                    if let Some(warning) = window_warnings.get(reference) {
                        provenance.metadata.insert("native_modal_amplitude_warning".into(), json!(warning));
                    }
                }
            }
            if matches!(trace, TraceKind::Autospectrum | TraceKind::Fft) {
                provenance.metadata.insert("stored_rbw_hz".into(), json!(rbw));
                let display_correction = if trace == TraceKind::Fft {
                    dataset.metadata.get("legacy_recorded_window_correction")
                        .and_then(serde_json::Value::as_f64).unwrap_or(correction)
                } else { correction };
                provenance.metadata.insert("legacy_window_power_correction".into(), json!(display_correction));
            }
            if matches!(trace, TraceKind::Autospectrum | TraceKind::Psd | TraceKind::Fft) {
                if let Some(factor) = dataset.metadata.get("legacy_units_value") {
                    provenance.metadata.insert("legacy_units_value".into(), factor.clone());
                }
                if let Some(index) = channel_position(channel) {
                    if let Some(reference) = channel_db_reference(dataset, index) {
                        let normalized = reference * physical[index].scale;
                        if normalized.is_finite() && normalized > 0. {
                            provenance.metadata.insert("display_db_reference".into(), json!(normalized));
                        }
                    }
                }
            }
            curves.push(WorkspaceCurve { id: 0, name, trace, unit, data,
                provenance, nonpositive_clipped: false });
        }
    };
    let real = |field: Option<&MatValue>, scale: f64, absolute: bool| {
        let samples = field?.numbers();
        let count = samples.len().min(frequencies.len());
        (count > 0).then(|| CurveData::Real {
            x: frequencies[..count].to_vec(),
            y: samples[..count].iter().map(|value| {
                let scaled = if absolute { value.abs() } else { *value } * scale;
                scaled.is_finite().then_some(scaled)
            }).collect(),
        })
    };
    let complex = |field: Option<&MatValue>, scale: f64| {
        let MatValue::Numeric { real, imaginary, .. } = field? else { return None };
        let count = real.len().min(frequencies.len());
        (count > 0).then(|| CurveData::Complex {
            x: frequencies[..count].to_vec(),
            y: real[..count].iter().enumerate().map(|(index, value)| {
                let scaled = Complex64::new(*value, imaginary.get(index).copied().unwrap_or(0.)) * scale;
                (scaled.re.is_finite() && scaled.im.is_finite()).then_some(scaled)
            }).collect(),
        })
    };
    for (index, source) in indices.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("已取消载入旧版 VNA".into())); }
        let Some(Some(channel)) = channels.get(*source) else { continue };
        let label = &dataset.channel_names[index];
        let unit = &physical[index].unit;
        if let Some(samples) = channel.get(crate::recorded_vna::MODAL_RAW_TIME).map(MatValue::numbers) {
            let times = slm.field("tdxvec").map_or(&[][..], MatValue::numbers);
            let count = if times.is_empty() { samples.len() } else { samples.len().min(times.len()) };
            let x: Vec<_> = (0..count).map(|i| times.get(i).copied()
                .unwrap_or(i as f64 / dataset.sample_rate)).collect();
            let y = samples[..count].iter().map(|value| {
                let scaled = value * scales[index];
                scaled.is_finite().then_some(scaled)
            }).collect();
            add(format!("{label} 时域"), TraceKind::Time, unit.clone(), CurveData::Real { x, y }, label, None);
        }
        if let Some(data) = recorded_time_curve(channel.get("acor"), dataset.sample_rate, scales[index].powi(2), true) {
            add(format!("{label} 实测自相关"), TraceKind::AutoCorrelation, vna_core::units::squared(unit), data, label, None);
        }
        if let Some(data) = complex(channel.get("fft"), scales[index]) {
            add(format!("{label} 实测 FFT"), TraceKind::Fft, unit.clone(), data, label, None);
        }
        if let Some(data) = real(channel.get("aspec"), scales[index].powi(2), true) {
            add(format!("{label} 实测幅值谱"), TraceKind::Autospectrum, vna_core::units::squared(unit), data, label, None);
        }
        if let Some(data) = rbw.and_then(|rbw| real(channel.get("aspec"), scales[index].powi(2) * correction / rbw, true)) {
            add(format!("{label} 实测 PSD"), TraceKind::Psd, vna_core::units::density(unit), data, label, None);
        }
    }
    let Some(state) = slm.field("xcstate") else { return Ok(curves) };
    let Some(matrix) = slm.field("xcmeas") else { return Ok(curves) };
    let dims = match matrix {
        MatValue::Cell { dims, .. } | MatValue::Struct { dims, .. } => dims,
        _ => return Ok(curves),
    };
    let values = object_rows(Some(matrix));
    if dims.len() != 2 { return Ok(curves); }
    let references = state.field("refc").map_or(&[][..], MatValue::numbers);
    let responses = object_rows(state.field("resp"));
    for (row, reference) in references.iter().enumerate().take(dims[0]) {
        let Some(reference) = indices.iter().position(|index| (*index + 1) as f64 == *reference) else { continue };
        let Some(Some(response_list)) = responses.get(row) else { continue };
        for response in response_list.get("r").map_or(&[][..], MatValue::numbers) {
            if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("已取消载入旧版 VNA".into())); }
            let Some(response) = indices.iter().position(|index| (*index + 1) as f64 == *response) else { continue };
            let column = indices[response];
            if column >= dims[1] { continue; }
            let Some(Some(cross)) = values.get(row + column * dims[0]) else { continue };
            let label = format!("{} → {}", dataset.channel_names[reference], dataset.channel_names[response]);
            let channel = &dataset.channel_names[response];
            let reference_name = Some(dataset.channel_names[reference].as_str());
            let source_unit = &physical[reference].unit;
            let target_unit = &physical[response].unit;
            if let Some(data) = recorded_time_curve(cross.get("ccor"), dataset.sample_rate, scales[response] * scales[reference], true) {
                add(format!("{label} 实测互相关"), TraceKind::CrossCorrelation, format!("{target_unit}*{source_unit}"),
                    data, channel, reference_name);
            }
            if let Some(data) = recorded_time_curve(cross.get("imp"), dataset.sample_rate, scales[response] / scales[reference], false) {
                add(format!("{label} 实测冲激响应"), TraceKind::ImpulseResponse, format!("{target_unit}/{source_unit}"),
                    data, channel, reference_name);
            }
            if let Some(data) = complex(cross.get("xfer"), scales[response] / scales[reference]) {
                add(format!("{label} 实测 FRF"), TraceKind::Frf, format!("{target_unit}/{source_unit}"), data, channel, reference_name);
            }
            if let Some(data) = real(cross.get("coh"), 1., false) {
                add(format!("{label} 实测相干性"), TraceKind::Coherence, String::new(), data, channel, reference_name);
            }
            if let Some(data) = rbw.and_then(|rbw| complex(cross.get("cspec"), scales[reference] * scales[response] / rbw)) {
                add(format!("{label} 实测互谱"), TraceKind::CrossSpectrum, format!("{target_unit}*{source_unit}/Hz"), data, channel, reference_name);
            }
        }
    }
    Ok(curves)
}

#[cfg(test)]
#[test]
fn legacy_channel_db_references_follow_data_order_and_display_units() {
    let channel = |name: &str, unit: &str, db_ref| [
        ("label".into(), MatValue::Text(name.into())),
        ("eu_string".into(), MatValue::Text(unit.into())),
        ("tdmeas".into(), numeric(vec![0., 1., 2.])),
        ("db_ref".into(), number(db_ref)),
        ("aspec".into(), numeric(vec![9., 9.])),
    ].into();
    let slm = structure(1, 1, vec![[
        ("scmeas".into(), structure(1, 3, vec![
            channel("响应", "mm/s", 99.), BTreeMap::new(), channel("参考", "V", 3.),
        ])),
        ("fdxvec".into(), numeric(vec![0., 1.])),
    ].into()]);
    let mut settings = vec![1.; 12];
    settings[9..].copy_from_slice(&[2., 20., 0.]);
    let variables = [("vdlg1_s1".into(), MatValue::Numeric {
        dims: vec![3, 4], real: settings, imaginary: vec![],
    })].into();
    let mut dataset = Dataset { title: String::new(), sample_rate: 2., channel_names: vec![],
        values: vec![], units: vec![], metadata: Default::default() };
    read_channels(&mut dataset, &variables, &slm, false, false).unwrap();
    assert_eq!(dataset.channel_names, ["响应", "参考"]);
    assert_eq!(channel_db_reference(&dataset, 0), Some(2.));
    assert_eq!(channel_db_reference(&dataset, 1), Some(3.));
    let curves = stored_curves(Path::new("db-reference.vna"), &slm, &dataset, &AtomicBool::new(false)).unwrap();
    assert_eq!(curves.iter().map(|curve| curve.provenance.metadata["display_db_reference"].as_f64().unwrap())
        .collect::<Vec<_>>(), [0.002, 0.002, 3., 3.]);
}

#[cfg(test)]
#[test]
fn historical_lag_curves_are_available_without_a_frequency_axis_and_keep_missing_points() {
    let channel = [
        ("label".into(), MatValue::Text("Ch".into())), ("tdmeas".into(), numeric(vec![0., 1., 2., 3.])),
        ("euscale_fac".into(), number(3.)), ("acor".into(), numeric(vec![-1., f64::NAN, 4., 5.])),
    ].into();
    let slm = structure(1, 1, vec![[("scmeas".into(), structure(1, 1, vec![channel]))].into()]);
    let mut dataset = Dataset { title: String::new(), sample_rate: 4., channel_names: vec![], values: vec![],
        units: vec![], metadata: Default::default() };
    read_channels(&mut dataset, &BTreeMap::new(), &slm, false, false).unwrap();
    let curves = stored_curves(Path::new("lag-only.vna"), &slm, &dataset, &AtomicBool::new(false)).unwrap();
    assert_eq!(curves.len(), 1);
    assert_eq!(curves[0].trace, TraceKind::AutoCorrelation);
    let CurveData::Real { x, y } = &curves[0].data else { panic!("expected real stored correlation"); };
    assert_eq!(x, &[-0.5, -0.25, 0., 0.25]);
    assert_eq!(y, &[Some(-9.), None, Some(36.), Some(45.)]);
}

#[cfg(test)]
#[test]
fn hann_risk_identifies_only_short_record_edge_impacts() {
    let cancel = AtomicBool::new(false);
    let mut samples = vec![2.; 512];
    samples[8] = -10.;
    assert!(hann_edge_impact_warning(&samples, &cancel).unwrap().unwrap().contains("1.56%"));
    samples[8] = 2.;
    samples[240] = -10.;
    assert!(hann_edge_impact_warning(&samples, &cancel).unwrap().is_none());
    samples[..60].fill(-10.);
    assert!(hann_edge_impact_warning(&samples, &cancel).unwrap().is_none());
}
