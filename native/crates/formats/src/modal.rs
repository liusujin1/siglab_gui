use crate::{format_error,session};
use ndarray::{ArrayD,IxDyn};
use ndarray_npy::WriteNpyExt;
use num_complex::Complex64;
use serde::{Deserialize,Serialize};
use serde_json::{json,Value};
use std::{collections::{BTreeMap,HashSet},fs::File,io::{Read,Write},path::Path,sync::Arc};
use vna_core::{modal::{self,candidates,shape::{Camera, Point, Shape},Identification,Input,LocalPreview,Measurement,Settings},Error,Result};

#[path = "modal_file_options.rs"]
mod file_options;
#[path = "modal_force_selection.rs"]
mod force_selection;
#[path = "modal_source_name.rs"]
mod source_name;
#[path = "modal_python_groups.rs"]
mod python_groups;
#[path = "modal_python_sources.rs"]
mod python_sources;
#[path = "modal_python_result.rs"]
mod python_result;
#[path = "modal_numpy.rs"]
mod numpy;
use numpy::read_array;
#[path = "modal_analysis_sources.rs"]
mod analysis_sources;
pub use analysis_sources::AnalysisDataset;
#[path = "modal_analysis_export.rs"]
mod analysis_export;
pub use analysis_export::AnalysisArchiveSource;
pub use file_options::{file_key, FileOptions, FileOptionsMap};
pub use force_selection::selected_force;
pub use source_name::matches_source;
pub(crate) use file_options::validate_file_options;

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Identified {pub input:Input,pub result:Identification}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Local {pub input:Input,pub result:LocalPreview}

pub struct ReferenceGroup<'a> {
    measurements: Vec<&'a Measurement>,
    driving: Option<usize>,
    pub excluded: usize,
    pub unassigned: usize,
    file_options: Option<&'a FileOptionsMap>,
}

impl<'a> ReferenceGroup<'a> {
    pub fn new(rows: impl Iterator<Item = (&'a Measurement, bool)> + Clone, driving: usize, axis: Option<usize>) -> Self {
        Self::configured(rows, driving, axis, None)
    }

    pub fn configured(
        rows: impl Iterator<Item = (&'a Measurement, bool)> + Clone,
        driving: usize,
        axis: Option<usize>,
        file_options: Option<&'a FileOptionsMap>,
    ) -> Self {
        let axis = axis.or_else(|| rows.clone().nth(driving).map(|(driver, _)| driver.axis));
        let mut group = Self { measurements: Vec::new(), driving: None, excluded: 0, unassigned: 0, file_options };
        for (index, (measurement, enabled)) in rows.enumerate() {
            if !enabled { continue; }
            let options = file_options.and_then(|options| options.get(&file_key(&measurement.file_name)));
            if options.and_then(|options| options.force_key.as_deref())
                .is_some_and(|force| force != measurement.force_key) {
                continue;
            }
            let force_axis = options.and_then(|options| options.force_axis).or(measurement.force_axis);
            if axis.is_some() && force_axis.is_some() && force_axis != axis {
                group.excluded += 1;
                continue;
            }
            if index == driving && Some(measurement.axis) == axis {
                group.driving = Some(group.measurements.len());
            }
            if force_axis.is_none() { group.unassigned += 1; }
            group.measurements.push(measurement);
        }
        group
    }

    pub fn identification_request(&self, settings: &Settings) -> Option<modal::Request> {
        let driving_index = self.driving?;
        let mut measurements: Vec<_> = self.measurements.iter().map(|measurement| {
            let mut measurement = (*measurement).clone();
            if let Some(options) = self.file_options.and_then(|options| options.get(&file_key(&measurement.file_name))) {
                options.apply(&mut measurement);
            }
            measurement
        }).collect();
        // Keep the identification fingerprint of legacy drafts with no assigned force axes.
        if self.unassigned < measurements.len() {
            let axis = measurements[driving_index].axis;
            for measurement in &mut measurements {
                measurement.force_axis.get_or_insert(axis);
            }
        }
        Some(modal::Request { measurements, driving_index, settings: settings.clone(), selected_poles: None })
    }

    pub fn candidate_request(&self, settings: &Settings, candidates: &candidates::Settings) -> candidates::Request {
        candidate_request(self.measurements.iter().copied(), settings, candidates)
    }
}

pub(crate) fn candidate_request<'a>(
    measurements: impl Iterator<Item = &'a Measurement>,
    settings: &Settings,
    candidates: &candidates::Settings,
) -> candidates::Request {
    let mut candidates = candidates.clone();
    candidates.minimum_hz = settings.minimum_hz;
    candidates.maximum_hz = settings.maximum_hz;
    let curves = measurements.map(|measurement| candidates::Curve {
        label: measurement.label.clone(),
        frequency_hz: measurement.frequency_hz.clone(),
        values: measurement.values.iter()
            .map(|value| value.map(|value| value * measurement.response_factor / measurement.force_factor))
            .collect(),
    }).collect();
    candidates::Request { curves, settings: candidates }
}

pub(crate) fn candidate_fingerprint(request: &candidates::Request) -> Option<String> {
    candidates::prepare(&request.curves, &request.settings).ok().map(|input| input.fingerprint)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResponseQuantity {
    #[default]
    Displacement,
    Velocity,
    Acceleration,
}

impl ResponseQuantity {
    pub const ALL: [Self; 3] = [Self::Displacement, Self::Velocity, Self::Acceleration];
    pub fn unit(self) -> &'static str {
        match self { Self::Displacement => "m/N", Self::Velocity => "m/s/N", Self::Acceleration => "m/s^2/N" }
    }
    pub fn convert(self, frequency: f64, receptance: Complex64) -> Complex64 {
        receptance * Complex64::new(0., std::f64::consts::TAU * frequency).powu(self as u32)
    }
}

pub fn export_reconstruction(
    path: &Path, result: &Identification, channel: usize, quantity: ResponseQuantity,
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    let reconstructed = result.reconstructed.as_ref()
        .ok_or_else(|| Error::Invalid("没有可导出的重构 FRF".into()))?;
    if result.is_historical() || result.measured.len() != result.frequency_hz.len()
        || reconstructed.len() != result.frequency_hz.len() {
        return Err(Error::Invalid("重构结果过期或频率轴不匹配".into()));
    }
    session::atomic_write(path, |file| {
        writeln!(file, "frequency_hz,measured_real,measured_imag,reconstructed_real,reconstructed_imag,response_unit")?;
        for ((&frequency, measured), fitted) in result.frequency_hz.iter().zip(&result.measured).zip(reconstructed) {
            if cancelled() { return Err(Error::Invalid("已取消重构 FRF 导出".into())); }
            let get = |row: &[Complex64]| row.get(channel).copied()
                .map(|value| quantity.convert(frequency, value))
                .filter(|value| value.re.is_finite() && value.im.is_finite())
                .ok_or_else(|| Error::Invalid("重构 FRF 通道或换算数值无效".into()));
            let a = get(measured)?;
            let b = get(fitted)?;
            let unit = quantity.unit();
            writeln!(file, "{frequency:.17e},{:.17e},{:.17e},{:.17e},{:.17e},{unit}", a.re, a.im, b.re, b.im)?;
        }
        Ok(())
    })
}

pub fn export_identification(path: &Path, input: &Input, result: &Identification,
    cancelled: impl Fn() -> bool) -> Result<()> {
    if result.modes.is_empty() {
        return Err(Error::Invalid("没有可导出的拟合模态".into()));
    }
    if result.fingerprint != input.fingerprint || result.driving_index != input.driving_index {
        return Err(Error::Invalid("拟合结果与模态输入不匹配".into()));
    }
    let check_cancelled = || {
        if cancelled() { Err(Error::Invalid("已取消模态结果导出".into())) } else { Ok(()) }
    };
    check_cancelled()?;
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or_default();
    if extension.eq_ignore_ascii_case("json") {
        #[derive(Serialize)]
        struct Export<'a> {
            format: &'static str,
            version: u32,
            input: &'a Input,
            identification: &'a Identification,
        }
        return session::atomic_write(path, |file| {
            serde_json::to_writer(file, &Export {
                format: "pythonvna-native-identification", version: 1, input, identification: result,
            })?;
            check_cancelled()
        });
    }
    if !extension.eq_ignore_ascii_case("csv") {
        return Err(Error::Invalid("模态结果文件扩展名应为 .csv 或 .json".into()));
    }
    let driver = input.measurements.get(input.driving_index)
        .ok_or_else(|| Error::Invalid("模态结果缺少驱动点".into()))?;
    let axis = driver.force_axis.and_then(|index| ["X", "Y", "Z"].get(index).copied())
        .unwrap_or("unspecified");
    session::atomic_write(path, |file| {
        file.write_all(b"\xEF\xBB\xBF")?;
        let mut writer = csv::WriterBuilder::new().flexible(true).terminator(csv::Terminator::CRLF).from_writer(file);
        writer.write_record(["fingerprint", &result.fingerprint, "normalization", "driving_point_unity",
            "driver", &driver.label, "force_axis", axis]).map_err(format_error)?;
        writer.write_record(["mode", "frequency_hz", "damping_ratio", "mass_kg", "stiffness_n_m",
            "damping_n_s_m", "fit_error", "status", "coherence"]).map_err(format_error)?;
        let optional = |value: Option<f64>| value.map(|value| value.to_string()).unwrap_or_default();
        for (index, mode) in result.modes.iter().enumerate() {
            check_cancelled()?;
            writer.write_record([
                (index + 1).to_string(), mode.frequency_hz.to_string(), mode.damping_ratio.to_string(),
                optional(mode.mass_kg), optional(mode.stiffness_n_m), optional(mode.damping_n_s_m),
                mode.fit_error.to_string(), mode.status.clone(), optional(mode.coherence),
            ]).map_err(format_error)?;
        }
        writer.flush()?;
        check_cancelled()
    })
}

pub fn export_candidates(
    path: &Path, request: &candidates::Request, result: &candidates::SearchResult,
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    let check_cancelled = || {
        if cancelled() { Err(Error::Invalid("已取消模态候选导出".into())) } else { Ok(()) }
    };
    check_cancelled()?;
    let current = !result.stale && candidates::prepare(&request.curves, &request.settings)
        .is_ok_and(|input| input.fingerprint == result.fingerprint);
    if !current {
        return Err(Error::Invalid("候选待更新，请重新搜索后导出".into()));
    }
    check_cancelled()?;
    session::atomic_write(path, |file| {
        file.write_all(b"\xEF\xBB\xBF")?;
        let mut writer = csv::WriterBuilder::new().flexible(true).terminator(csv::Terminator::CRLF).from_writer(file);
        writer.write_record(["fingerprint", &result.fingerprint, "type", "modal_candidates_not_identified_modes"])
            .map_err(format_error)?;
        writer.write_record(["frequency_hz", "methods", "cross_checked", "stable_orders", "damping_ratio", "channels", "bands_hz"])
            .map_err(format_error)?;
        for candidate in &result.candidates {
            check_cancelled()?;
            let labels = candidate.channels.iter().map(|&index| {
                result.labels.get(index).map(String::as_str)
                    .ok_or_else(|| Error::Invalid("候选结果包含无效通道".into()))
            }).collect::<Result<Vec<_>>>()?;
            writer.write_record([
                candidate.frequency_hz.to_string(), candidate.methods.join(" + "),
                if candidate.confirmed { "True" } else { "False" }.into(),
                candidate.stable_orders.to_string(),
                candidate.damping_ratio.map(|value| value.to_string()).unwrap_or_default(),
                labels.join(" | "), format!("{:?}", candidate.bands),
            ]).map_err(format_error)?;
        }
        writer.flush()?;
        check_cancelled()
    })
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PreviewViews {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skeleton: Option<Camera>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode_shape: Option<Camera>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view_angles: Option<[f64; 2]>,
    pub mode_selected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playback: Option<PreviewPlayback>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub single_frequency: Option<SingleFrequencyPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_selection: Option<PreviewResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_result_row: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playback_speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub show_labels: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub historical_cmif: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PreviewResult {
    Fitted(usize),
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SingleFrequencyPreview {
    pub shape: Shape,
    pub requested_frequency_hz: f64,
    pub base_scale: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub historical_fit: Option<LocalPreview>,
    #[serde(default, skip_serializing_if = "vna_core::modal::shape::PreviewQuality::is_empty")]
    pub quality: vna_core::modal::shape::PreviewQuality,
}

impl SingleFrequencyPreview {
    pub fn amplitude_per_gain(&self) -> f64 {
        let (_, radius) = self.shape.center_radius();
        self.base_scale * (self.shape.maximum_displacement() / radius)
    }

    pub fn validate(&self) -> Result<()> {
        self.shape.validate()?;
        if !self.shape.preview_only
            || !valid_local_frequency(self.requested_frequency_hz)
            || !self.base_scale.is_finite() || self.base_scale <= 0.
            || !(self.base_scale * 20.).is_finite()
            || !(self.amplitude_per_gain() * 20.).is_finite()
            || self.shape.points.iter().any(|point| point.label.trim().is_empty()) {
            return Err(invalid());
        }
        if let Some(fit) = &self.historical_fit {
            if self.shape.frequency_hz <= 0. || !fit.preview_only || fit.mass_kg.is_some() || fit.normalization != "display_only"
                || fit.fingerprint.is_empty() || fit.frequency_hz != self.shape.frequency_hz
                || !(0. ..0.5).contains(&fit.damping_ratio) || fit.damping_ratio == 0.
                || fit.accepted.len() > 256 || !fit.accepted.iter().any(|&value| value)
                || fit.accepted.len() != fit.coefficients.len() || fit.accepted.len() != fit.errors.len()
                || fit.errors.iter().any(|value| !value.is_finite() || *value < 0.)
                || fit.coefficients.iter().zip(&fit.accepted).any(|(value, &accepted)| {
                    value.is_some() != accepted || value.is_some_and(|v| !v.re.is_finite() || !v.im.is_finite())
                }) {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PreviewPlayback {
    pub gain: f64,
    pub gif_frames: usize,
    pub phase_turns: f64,
    pub animate: bool,
    pub original: bool,
}

impl Default for PreviewPlayback {
    fn default() -> Self {
        Self { gain: 3., gif_frames: 24, phase_turns: 0., animate: true, original: true }
    }
}

impl PreviewViews {
    pub fn is_default(&self) -> bool {
        self.skeleton.is_none() && self.mode_shape.is_none() && self.view_angles.is_none() && !self.mode_selected
            && self.playback.is_none() && self.single_frequency.is_none() && self.result_selection.is_none()
            && self.current_result_row.is_none() && self.playback_speed.is_none() && self.show_labels.is_none()
            && self.historical_cmif.is_empty()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        for camera in [&self.skeleton, &self.mode_shape].into_iter().flatten() {
            camera.project(&[], 640., 480.)?;
        }
        if self.playback.is_some_and(|view| {
            !(0.1..=20.).contains(&view.gain) || !(8..=96).contains(&view.gif_frames)
                || !(0. ..1.).contains(&view.phase_turns)
        }) || self.playback_speed.is_some_and(|speed| !(0.2..=2.5).contains(&speed))
            || self.view_angles.is_some_and(|[azimuth, elevation]| {
                !(-180. ..=180.).contains(&azimuth) || !(-89. ..=89.).contains(&elevation)
            })
            || matches!(self.result_selection, Some(PreviewResult::Fitted(index)) if index >= 40)
            || self.current_result_row.is_some_and(|index| index >= 40) {
            return Err(invalid());
        }
        if let Some(preview) = &self.single_frequency { preview.validate()?; }
        if !self.historical_cmif.is_empty() && !valid_historical_cmif(&self.historical_cmif) {
            return Err(invalid());
        }
        Ok(())
    }
}

fn valid_historical_cmif(points: &[[f64; 2]]) -> bool {
    (2..=1_000_000).contains(&points.len())
        && points.iter().all(|point| point[0] > 0. && finite(point))
        && points.windows(2).all(|pair| pair[0][0] < pair[1][0])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineRow {
    pub enabled: bool,
    pub endpoints: [String; 2],
    pub source: String,
}

impl LineRow {
    pub fn new(endpoints: [String; 2], source: &str) -> Self {
        Self { enabled: true, endpoints, source: source.into() }
    }
}

pub(crate) fn validate_line_rows(rows: &[LineRow]) -> Result<()> {
    let bytes = rows.iter().flat_map(|row| row.endpoints.iter().chain(std::iter::once(&row.source)))
        .map(String::len).try_fold(0_usize, usize::checked_add);
    if rows.len() > 100_000 || bytes.map_or(true, |bytes| bytes > 1024 * 1024) {
        return Err(Error::Invalid("模态连线表超过大小限制".into()));
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IdentificationControls {
    pub driver: Option<String>,
    pub force_confirmed: bool,
    pub driver_confirmed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CandidateList {
    pub manual: Vec<f64>,
    pub automatic: Option<Vec<f64>>,
    pub active_hz: Option<f64>,
    pub editor_hz: Option<f64>,
}

impl CandidateList {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.manual.len() > 24 || self.automatic.as_ref().is_some_and(|values| values.len() > 200)
            || self.manual.iter().chain(self.automatic.iter().flatten()).chain(&self.active_hz)
                .any(|&value| !valid_local_frequency(value))
            || self.editor_hz.is_some_and(|value| !(0. ..=1e9).contains(&value)) {
            return Err(invalid());
        }
        Ok(())
    }

    fn from_python(state: &Value) -> Option<Self> {
        if state.get("manual_peaks").is_none() && state.get("auto_peaks").is_none() && state.get("active_frequency").is_none() {
            return None;
        }
        let peaks = |field: &str, limit| state[field].as_array().map(|rows| {
            rows.iter().filter_map(Value::as_f64).filter(|value| valid_local_frequency(*value)).take(limit).collect()
        });
        Some(Self {
            manual: peaks("manual_peaks", 24).unwrap_or_default(),
            automatic: peaks("auto_peaks", 200),
            active_hz: state["active_frequency"].as_f64().filter(|value| valid_local_frequency(*value)),
            editor_hz: state["controls"]["frequency_edit"].as_f64().filter(|value| (0. ..=1e9).contains(value)),
        })
    }
}

#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(default)]
pub struct Document{
    pub version:u32,pub measurements:Vec<Measurement>,pub included:Vec<bool>,pub driving:usize,
    #[serde(skip_serializing_if = "embedded_sources_empty")]
    pub embedded_sources: EmbeddedSources,
    #[serde(skip_serializing_if = "embedded_autospectra_empty")]
    pub embedded_autospectra: EmbeddedAutospectra,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reference_axis: Option<usize>,
    #[serde(skip_serializing_if = "FileOptionsMap::is_empty")]
    pub file_options: FileOptionsMap,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identification_controls: Option<IdentificationControls>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_list: Option<CandidateList>,
    pub settings:Settings,pub candidate_settings:candidates::Settings,pub lines:Vec<[String;2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub line_rows: Vec<LineRow>,
    pub camera:Option<Camera>,pub identified:Option<Identified>,pub candidates:Option<candidates::SearchResult>,
    pub local:Option<Local>,pub warnings:Vec<String>,
    pub local_frequency_hz: Option<f64>,
    #[serde(skip_serializing_if = "PreviewViews::is_default")]
    pub preview_views: PreviewViews,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub geometry_points: Vec<crate::point_map::Row>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub point_order: Vec<[String; 2]>,
}
impl Default for Document{
    fn default()->Self{Self{version:1,measurements:vec![],included:vec![],driving:0,embedded_sources:Default::default(),embedded_autospectra:Default::default(),reference_axis:None,file_options:Default::default(),
        identification_controls:None,candidate_list:None,settings:Default::default(),
        candidate_settings:Default::default(),lines:vec![],line_rows:vec![],camera:None,identified:None,candidates:None,local:None,
        warnings:vec![],local_frequency_hz:None,preview_views: PreviewViews::default(),geometry_points:vec![],point_order:vec![]}}
}

pub type EmbeddedSources = Arc<Vec<Measurement>>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Autospectrum {
    pub file_name: String,
    pub channel: usize,
    pub frequency_hz: Vec<f64>,
    pub values: Vec<Option<Complex64>>,
}

pub type EmbeddedAutospectra = Arc<Vec<Autospectrum>>;

pub(crate) fn embedded_autospectra_empty(sources: &EmbeddedAutospectra) -> bool {
    sources.is_empty()
}

pub(crate) fn validate_embedded_autospectra(sources: &[Autospectrum]) -> Result<()> {
    let mut bins = 0usize;
    let mut identities = HashSet::new();
    for source in sources {
        bins = bins.saturating_add(source.values.len());
        if source.file_name.trim().is_empty() || source.channel == 0 || source.channel > 256
            || !identities.insert((file_key(&source.file_name), source.channel))
            || source.values.is_empty() || source.frequency_hz.len() != source.values.len()
            || !finite(&source.frequency_hz)
            || source.frequency_hz.windows(2).any(|pair| pair[0] >= pair[1])
            || source.values.iter().flatten().any(|value| !value.re.is_finite() || !value.im.is_finite())
        {
            return Err(Error::Invalid(format!("{}：通道 {} 的内嵌自谱无效或重复", source.file_name, source.channel)));
        }
    }
    if bins > modal::MAX_MODAL_VALUES {
        return Err(Error::Invalid("模态会话的内嵌自谱超过 1600 万个频点".into()));
    }
    Ok(())
}

pub(crate) fn embedded_sources_empty(sources: &EmbeddedSources) -> bool {
    sources.is_empty()
}

pub(crate) fn validate_embedded_sources(sources: &[Measurement]) -> Result<()> {
    if sources.is_empty() {
        return Ok(());
    }
    if sources.iter().any(|source| {
        source.file_name.trim().is_empty() || source.force_key.trim().is_empty()
            || crate::point_map::channel_number(&source.response_key).is_none()
    }) {
        return Err(invalid());
    }
    validate_measurement_spectra(sources, "内嵌 FRF")
}
fn invalid()->Error{Error::Invalid("模态会话维度、数值或版本无效".into())}
pub(crate) fn valid_local_frequency(value: f64) -> bool { value.is_finite() && value > 0. }
fn finite(values:&[f64])->bool{values.iter().all(|v|v.is_finite())}
fn complex(values:&[Complex64])->bool{values.iter().all(|v|v.re.is_finite()&&v.im.is_finite())}
pub(crate) fn validate_draft(measurements: &[Measurement], included: &[bool], driving: usize,
    camera: Option<&Camera>) -> Result<()> {
    if measurements.is_empty() || measurements.len() > modal::MAX_MAPPED_RESPONSES
        || driving >= measurements.len() || included.len() != measurements.len() {
        return Err(Error::Invalid(format!("模态测点映射或驱动点无效，最多支持 {} 条测点响应", modal::MAX_MAPPED_RESPONSES)));
    }
    validate_measurement_spectra(measurements, "测点响应")?;
    if let Some(camera) = camera { camera.project(&[[0.; 3]], 640., 480.)?; }
    Ok(())
}

fn validate_measurement_spectra(measurements: &[Measurement], kind: &str) -> Result<()> {
    if measurements.iter().fold(0usize, |count, value| count.saturating_add(value.values.len()))
        > modal::MAX_MODAL_VALUES {
        return Err(Error::Invalid(format!("模态会话的{kind}超过 1600 万个频点")));
    }
    for m in measurements {
            if m.axis>2||m.force_axis.is_some_and(|axis|axis>2)||!finite(&m.coordinates)||m.frequency_hz.len()!=m.values.len()||m.values.len()<2
                ||!finite(&m.frequency_hz)||m.frequency_hz.windows(2).any(|p|p[1]<=p[0])
                ||m.values.iter().flatten().any(|v|!v.re.is_finite()||!v.im.is_finite())
                ||!m.response_factor.is_finite()||m.response_factor==0.||!m.force_factor.is_finite()||m.force_factor<=0.
                ||(!m.coherence.is_empty()&&m.coherence.len()!=m.values.len())
                ||m.coherence.iter().flatten().any(|v|!v.is_finite()||!(0.0..=1.0).contains(v)){
            return Err(Error::Invalid(format!("{} · {}：{kind}的频率、标定或相干性无效", m.file_name, m.label)));
        }
    }
    Ok(())
}
impl Document{
    pub fn validate(&self)->Result<()>{
        self.settings.validate()?;self.candidate_settings.validate()?;
        if self.version != 1 || self.lines.len() > 100_000 || self.reference_axis.is_some_and(|axis| axis > 2) ||
            self.local_frequency_hz.is_some_and(|value| !valid_local_frequency(value)) { return Err(invalid()); }
        crate::point_map::validate_geometry(&self.geometry_points)?;
        crate::point_map::validate_order(&self.point_order)?;
        validate_file_options(&self.file_options)?;
        validate_embedded_sources(&self.embedded_sources)?;
        validate_embedded_autospectra(&self.embedded_autospectra)?;
        validate_line_rows(&self.line_rows)?;
        self.preview_views.validate()?;
        if let Some(list) = &self.candidate_list { list.validate()?; }
        if self.measurements.is_empty() && (!self.geometry_points.is_empty()
            || !self.embedded_sources.is_empty() || !self.embedded_autospectra.is_empty())
            && self.included.is_empty() && self.driving == 0 {
            if let Some(camera) = &self.camera { camera.project(&[[0.; 3]], 640., 480.)?; }
        } else {
            validate_draft(&self.measurements, &self.included, self.driving, self.camera.as_ref())?;
        }
        let points:HashSet<_>=self.measurements.iter().map(|m|m.point.to_uppercase())
            .chain(self.geometry_points.iter().map(|row| row.point.to_uppercase())).collect();
        if self.lines.iter().any(|[a,b]|a.eq_ignore_ascii_case(b)||!points.contains(&a.to_uppercase())||!points.contains(&b.to_uppercase())){return Err(invalid());}
        validate_results(self.identified.as_ref(), self.candidates.as_ref(), self.local.as_ref())
    }
}

pub(crate) fn validate_results(identified: Option<&Identified>, candidates: Option<&candidates::SearchResult>,
    local: Option<&Local>) -> Result<()> {
        if let Some(identified)=identified{
            let input=&identified.input;input.validate()?;
            let prepared=modal::prepare(&input.measurements,input.driving_index,&input.settings)?;
            if prepared.fingerprint!=input.fingerprint||prepared.receptance!=input.receptance{return Err(invalid());}
            let result=&identified.result;let n=input.frequency_hz.len();let channels=input.measurements.len();
            let matrix=|m:&[Vec<Complex64>],rows|m.len()==rows&&m.iter().all(|r|r.len()==channels&&complex(r));
            if result.fingerprint!=input.fingerprint||result.frequency_hz!=input.frequency_hz||result.driving_index!=input.driving_index
                ||result.measured!=input.receptance||serde_json::to_value(&result.settings)?!=serde_json::to_value(&input.settings)?
                ||!matrix(&result.measured,n)||result.modes.len()>40||result.poles.len()>100_000
                ||result.automac.len()!=result.modes.len()||result.automac.iter().any(|r|r.len()!=result.modes.len()||!finite(r))
                ||result.reconstructed.as_ref().map_or(false,|m|!matrix(m,n))
                ||result.residual_coefficients.as_ref().map_or(false,|m|!matrix(m,2))
                ||result.channel_errors.as_ref().map_or(false,|v|v.len()!=channels||!finite(v)||v.iter().any(|v|*v<0.)){return Err(invalid());}
            if result.reconstructed.is_some()&&(result.channel_errors.is_none()||result.residual_coefficients.is_none()){return Err(invalid());}
            for mode in &result.modes{
                if !finite(&[mode.frequency_hz,mode.damping_ratio,mode.fit_error,mode.local_error,mode.complexity])
                    ||mode.frequency_hz<=0.||!(0.0..0.5).contains(&mode.damping_ratio)||mode.damping_ratio==0.
                    ||mode.shape.len()!=channels||mode.coefficients.len()!=channels||!complex(&mode.shape)||!complex(&mode.coefficients)
                    ||mode.normalization!="driving_point_unity"
                    ||[mode.mass_kg,mode.stiffness_n_m,mode.damping_n_s_m].iter().flatten().any(|v|!v.is_finite()||*v<=0.)
                    ||mode.coherence.map_or(false,|v|!v.is_finite()||!(0.0..=1.0).contains(&v)){return Err(invalid());}
            }
            for pole in &result.poles{
                if !finite(&[pole.frequency_hz,pole.damping_ratio,pole.relative_contribution])||pole.frequency_hz<=0.
                    ||pole.damping_ratio<=0.||pole.damping_ratio>=0.5||pole.vector.len()!=channels||!complex(&pole.vector)
                    ||[pole.frequency_change,pole.damping_change,pole.shape_mac].iter().flatten().any(|v|!v.is_finite()){return Err(invalid());}
            }
        }
        if let Some(result)=candidates{
            result.settings.validate()?;
            let n=result.frequency_hz.len();
            if n<8||!finite(&result.frequency_hz)||result.frequency_hz[0]<=0.||result.frequency_hz.windows(2).any(|p|p[1]<=p[0])
                ||result.indicator_db.len()!=n||result.indicator_db.iter().flatten().any(|v|!v.is_finite())
                ||result.labels.is_empty()||result.labels.len()>modal::MAX_MAPPED_RESPONSES||result.candidates.len()>200||result.poles.len()>100_000{return Err(invalid());}
            for row in &result.candidates{
                if !finite(&[row.frequency_hz,row.score])||row.frequency_hz<result.frequency_hz[0]||row.frequency_hz>result.frequency_hz[n-1]
                    ||row.channels.iter().any(|i|*i>=result.labels.len())||row.methods.is_empty()||row.families.is_empty()
                    ||row.methods.iter().any(|v|!["CMIF","突出度","分频段极点"].contains(&v.as_str()))
                    ||row.families.iter().any(|v|!["spectral","pole"].contains(&v.as_str()))
                    ||row.confirmed!=(row.families.iter().collect::<HashSet<_>>().len()>=2)
                    ||row.damping_ratio.map_or(false,|v|!v.is_finite()||v<=0.||v>=0.3)
                    ||row.bands.iter().any(|b|!finite(b)||b[0]>=b[1]){return Err(invalid());}
            }
            if result.poles.iter().any(|pole| {
                !finite(&[pole.frequency_hz, pole.damping_ratio]) || pole.frequency_hz <= 0.
                    || !(0. ..0.3).contains(&pole.damping_ratio) || pole.damping_ratio == 0.
                    || !finite(&pole.band) || pole.band[0] >= pole.band[1]
            }) { return Err(invalid()); }
        }
        if let Some(local)=local{
            local.input.validate()?;let result=&local.result;
            let prepared=modal::prepare(&local.input.measurements,local.input.driving_index,&local.input.settings)?;
            if prepared.fingerprint!=local.input.fingerprint||prepared.receptance!=local.input.receptance{return Err(invalid());}
            if result.errors.len()!=local.input.measurements.len()||!finite(&result.errors)
                ||result.errors.iter().any(|v|*v<0.)
                ||!finite(&[result.frequency_hz,result.damping_ratio])||result.damping_ratio<=0.||result.damping_ratio>=0.5
                ||result.target_frequency_hz.is_some_and(|value| !valid_local_frequency(value))
                ||result.normalization!="display_only"{return Err(invalid());}
            modal::shape::Shape::from_local(&local.input,result,&[])?;
        }
        Ok(())
}

struct Encoder{arrays:Vec<(String,Vec<u8>)>}
impl Encoder{
    fn new()->Self{Self{arrays:vec![]}}
    fn value(&mut self,value:&Value)->Value{
        match value{
            Value::Array(items)=>json!({"type":"list","value":items.iter().map(|v|self.value(v)).collect::<Vec<_>>()}),
            Value::Object(items)=>json!({"type":"dict","value":items.iter().map(|(k,v)|json!([k,self.value(v)])).collect::<Vec<_>>()}),
            _=>value.clone(),
        }
    }
    fn array<T:ndarray_npy::WritableElement>(&mut self,shape:&[usize],values:Vec<T>)->Result<Value>{
        let name=format!("arrays/{}.npy",self.arrays.len());let mut bytes=vec![];
        ArrayD::from_shape_vec(IxDyn(shape),values).map_err(format_error)?.write_npy(&mut bytes).map_err(format_error)?;
        self.arrays.push((name.clone(),bytes));Ok(json!({"type":"array","value":name}))
    }
    fn object(&mut self,items:BTreeMap<String,Value>)->Value{
        json!({"type":"dict","value":items.into_iter().map(|(k,v)|json!([k,v])).collect::<Vec<_>>()})
    }

    fn source_catalog(&mut self, sources: &[Measurement]) -> Result<Value> {
        let rows = sources.iter().map(|source| {
            let mut fields = serde_json::Map::new();
            let metadata = json!({
                "label": source.label, "file_name": source.file_name, "point": source.point,
                "force_key": source.force_key, "response_key": source.response_key,
                "axis": source.axis, "coordinates": source.coordinates,
                "force_unit": source.force_unit, "response_unit": source.response_unit,
                "force_factor": source.force_factor, "response_factor": source.response_factor,
                "force_axis": source.force_axis, "mass_warning": source.mass_warning,
            });
            for (key, value) in metadata.as_object().ok_or_else(invalid)? {
                fields.insert(key.clone(), self.value(value));
            }
            let count = source.values.len();
            fields.insert("frequency_hz".into(), self.array(&[count], source.frequency_hz.clone())?);
            let values = source.values.iter().map(|v| v.unwrap_or(Complex64::new(f64::NAN, f64::NAN))).collect();
            fields.insert("values".into(), self.array(&[count], values)?);
            let coherence = source.coherence.iter().map(|v| v.unwrap_or(f64::NAN)).collect();
            fields.insert("coherence".into(), self.array(&[source.coherence.len()], coherence)?);
            Ok(self.object(fields.into_iter().collect()))
        }).collect::<Result<Vec<_>>>()?;
        Ok(json!({"type":"list","value":rows}))
    }

    fn autospectrum_catalog(&mut self, sources: &[Autospectrum]) -> Result<Value> {
        let rows = sources.iter().map(|source| {
            let count = source.values.len();
            let frequency = self.array(&[count], source.frequency_hz.clone())?;
            let values = self.array(&[count], spectrum_values(source))?;
            Ok(self.object(BTreeMap::from([
                ("file_name".into(), json!(source.file_name)),
                ("channel".into(), json!(source.channel)),
                ("frequency_hz".into(), frequency),
                ("values".into(), values),
            ])))
        }).collect::<Result<Vec<_>>>()?;
        Ok(json!({"type":"list","value":rows}))
    }
}

fn spectrum_values(source: &Autospectrum) -> Vec<Complex64> {
    source.values.iter().map(|value| value.unwrap_or(Complex64::new(f64::NAN, f64::NAN))).collect()
}

pub fn save(path:&Path,document:&Document)->Result<()>{
    save_with_analysis(path, document, &[])
}

pub fn save_with_analysis(path: &Path, document: &Document, sources: &[AnalysisArchiveSource<'_>]) -> Result<()> {
    document.validate()?;
    let source_order: BTreeMap<_, _> = sources.iter().enumerate().map(|(index, source)| {
        (file_key(&source.path.to_string_lossy()), index)
    }).collect();
    let mut sources: BTreeMap<_, _> = sources.iter().map(|source| {
        (file_key(&source.path.to_string_lossy()), source)
    }).collect();
    let reference_axis = document.reference_axis.or_else(|| document.measurements.get(document.driving).map(|value| value.axis));
    let mut encoder=Encoder::new();
    let mut native_document = document.clone();
    native_document.embedded_sources = Default::default();
    native_document.embedded_autospectra = Default::default();
    let identified = native_document.identified.take();
    let mut native_fields = python_result::fields(&mut encoder, native_document)?;
    let legacy_identification = if let Some(identified) = identified {
        let (native_result, legacy_result) = python_result::encode(&mut encoder, identified)?;
        native_fields.insert("identified".into(), native_result);
        legacy_result
    } else {
        Value::Null
    };
    let mut native = encoder.object(native_fields);
    if !document.embedded_sources.is_empty() {
        native["value"].as_array_mut().ok_or_else(invalid)?
            .push(json!(["embedded_sources", encoder.source_catalog(&document.embedded_sources)?]));
    }
    if !document.embedded_autospectra.is_empty() {
        native["value"].as_array_mut().ok_or_else(invalid)?
            .push(json!(["embedded_autospectra", encoder.autospectrum_catalog(&document.embedded_autospectra)?]));
    }
    let python_groups::PythonGroups { mut datasets, mut points, mut options, measurements, drafts } =
        python_groups::export(&mut encoder, document, reference_axis, &mut sources)?;
    for (i,m) in document.measurements.iter().enumerate(){
        if measurements.contains(&i) { continue; }
        let mut effective;
        let m = if let Some(options) = document.file_options.get(&file_key(&m.file_name)) {
            effective = m.clone();
            options.apply(&mut effective);
            &effective
        } else {
            m
        };
        let filename=format!("native-frf-{:03}.npz",i+1);let mut channels=vec![String::new();3];let mut scales=vec!["1".to_string();3];
        channels[m.axis]="2".into();scales[m.axis]=m.response_factor.to_string();
        // A separate embedded dataset keeps each original frequency grid intact.
        let series=vec![
            json!({"type":"AnalysisSeries","value":{"dataset_id":i+1,"channel_index":0,"channel_key":"ai0","display_name":"力","unit":m.force_unit,"scale":1.}}),
            json!({"type":"AnalysisSeries","value":{"dataset_id":i+1,"channel_index":1,"channel_key":"ai1","display_name":m.label,"unit":m.response_unit,"scale":1.}}),
        ];
        let frequency=encoder.array(&[m.frequency_hz.len()],m.frequency_hz.clone())?;
        let values=encoder.array(&[m.values.len()],m.values.iter().map(|v|v.unwrap_or(Complex64::new(f64::NAN,f64::NAN))).collect())?;
        let frf=encoder.object(BTreeMap::from([("ai0->ai1".into(),values)]));
        let fields=json!({"id":i+1,"path":null,"name":m.label,"sample_rate":1.,"series":null,
            "frequency_hz":null,"frf":null,"metadata":{"native_modal_amplitude_warning":m.mass_warning}});
        let mut fields=fields.as_object().unwrap().iter().map(|(k,v)|(k.clone(),encoder.value(v))).collect::<serde_json::Map<_,_>>();
        fields.insert("path".into(),json!({"type":"path","value":filename}));
        fields.insert("series".into(),json!({"type":"list","value":series}));
        fields.insert("frequency_hz".into(),frequency);fields.insert("frf".into(),frf);
        if !m.coherence.is_empty() {
            let coherence = encoder.array(&[m.coherence.len()], m.coherence.iter()
                .map(|value| value.unwrap_or(f64::NAN)).collect())?;
            fields.insert("coherence".into(), encoder.object(BTreeMap::from([("ai0->ai1".into(), coherence)])));
        }
        datasets.push(json!({"type":"AnalysisDataset","value":fields}));
        let mut point=vec![json!(document.included[i]),json!(m.point),json!(filename)];
        point.extend(channels.into_iter().map(|v|json!(if v.is_empty(){"0".into()}else{v})));
        point.extend(scales.into_iter().map(Value::String));point.extend(m.coordinates.iter().map(|v|json!(v.to_string())));
        points.push((Value::Array(point), None));
        // Python infers a missing force direction from each file's mapped axes.
        // Synthetic files here contain only one response, so use the chosen drive
        // direction for an unassigned force instead of inferring from that response.
        let force_axis = m.force_axis.or(reference_axis);
        options.insert(filename,json!({"force_key":"ai0","force_unit":m.force_unit,"response_unit":m.response_unit,
            "force_factor":m.force_factor,"response_factor":1.,"force_axis":force_axis.map(|i|["X","Y","Z"][i]).unwrap_or(""),
            "force_unit_auto":false}));
    }
    let next_id = datasets.iter().filter_map(|dataset| dataset["value"]["id"].as_u64())
        .max().unwrap_or_default() as usize + 1;
    for (offset, source) in sources.values().enumerate() {
        datasets.push(analysis_export::dataset(&mut encoder, next_id + offset, source, &[])?);
    }
    if !source_order.is_empty() {
        datasets.sort_by_cached_key(|row| {
            row["value"]["path"]["value"].as_str()
                .and_then(|path| source_order.get(&file_key(path)).copied())
                .unwrap_or(usize::MAX)
        });
    }
    for (index, row) in document.geometry_points.iter().enumerate() {
        if !drafts.contains(&index) {
            points.push((python_groups::point(row), Some(index)));
        }
    }
    points.sort_by_key(|(_, index)| index.unwrap_or(usize::MAX));
    if !document.point_order.is_empty() {
        crate::point_map::sort_in_point_order(&mut points, &document.point_order, |(row, _)| {
            crate::point_map::order_key(row[1].as_str().unwrap_or_default(), row[2].as_str().unwrap_or_default())
        });
    }
    let points: Vec<_> = points.into_iter().map(|(row, _)| row).collect();
    let settings=&document.settings;
    let views = &document.preview_views;
    let playback = views.playback.unwrap_or_default();
    let phase_index = (playback.phase_turns * playback.gif_frames as f64).round() as usize % playback.gif_frames;
    let legacy_shared = document.camera.as_ref();
    let cameras: BTreeMap<_, _> = [
        ("layout_plot", views.skeleton.as_ref().or(legacy_shared)),
        ("mode_plot", views.mode_shape.as_ref().or(legacy_shared)),
    ].into_iter().filter_map(|(name, camera)| {
        let camera = camera.filter(|camera| camera.legacy_projection && camera.pan == [0.; 2])?;
        let fov = (2. * ((camera.fov.to_radians() / 2.).tan() / camera.zoom).atan()).to_degrees();
        (1. ..170.).contains(&fov).then(|| (name, json!({
            "center": camera.center, "distance": camera.distance, "azimuth": camera.azimuth,
            "elevation": camera.elevation, "fov": fov
        })))
    }).collect();
    let last_mode = views.single_frequency.as_ref().map(|preview| {
        let shape = &preview.shape;
        let dimensions = [shape.points.len(), 3];
        let coordinates = encoder.array(&dimensions, shape.points.iter().flat_map(|point| point.coordinates).collect())?;
        let displacements = encoder.array(&dimensions, shape.points.iter().flat_map(|point| point.displacement).collect())?;
        let properties = json!({
            "requested_frequency": preview.requested_frequency_hz,
            "actual_frequency": shape.frequency_hz,
            "labels": shape.points.iter().map(|point| &point.label).collect::<Vec<_>>(),
            "lines": shape.lines.iter().map(|[a, b]| json!({
                "start": shape.points[*a].label, "end": shape.points[*b].label, "source": "native"
            })).collect::<Vec<_>>(),
            "base_scale": preview.base_scale, "scale": preview.base_scale * playback.gain,
            "raw_frequency_preview": preview.historical_fit.is_none(),
        });
        let mut encoded: BTreeMap<_, _> = properties.as_object().unwrap().iter()
            .map(|(key, value)| (key.clone(), encoder.value(value))).collect();
        encoded.insert("coords".into(), coordinates);
        encoded.insert("disp_complex".into(), displacements);
        if let Some(fit) = &preview.historical_fit {
            let coefficients = encoder.array(&[fit.coefficients.len()], fit.coefficients.iter().map(|value| {
                value.unwrap_or(Complex64::new(f64::NAN, f64::NAN))
            }).collect())?;
            let accepted = encoder.array(&[fit.accepted.len()], fit.accepted.clone())?;
            let errors = encoder.array(&[fit.errors.len()], fit.errors.clone())?;
            let mut local = BTreeMap::from([
                ("coefficients".into(), coefficients),
                ("accepted".into(), accepted),
                ("errors".into(), errors),
            ]);
            let fields = serde_json::to_value(fit)?;
            for (key, value) in fields.as_object().ok_or_else(invalid)? {
                if !local.contains_key(key) { local.insert(key.clone(), encoder.value(value)); }
            }
            encoded.insert("preview_only".into(), Value::Bool(true));
            encoded.insert("local_fit".into(), encoder.object(local));
        }
        Ok::<_, Error>(encoder.object(encoded))
    }).transpose()?;
    let line_rows: Vec<_> = if document.line_rows.is_empty() {
        document.lines.iter().map(|[a,b]|json!([true,a,b,"native"])).collect()
    } else {
        document.line_rows.iter().map(|row| json!([row.enabled, row.endpoints[0], row.endpoints[1], row.source])).collect()
    };
    let list = document.candidate_list.as_ref();
    let [azimuth, elevation] = views.view_angles.unwrap_or([35., 24.]);
    let automatic = list.and_then(|list| list.automatic.as_deref()).map_or_else(
        || document.candidates.as_ref().map(|result| result.candidates.iter().map(|candidate| candidate.frequency_hz).collect()).unwrap_or_default(),
        <[f64]>::to_vec,
    );
    let state=json!({"points":points,"lines":line_rows,
        "auto_peaks":automatic,
        "manual_peaks":list.map(|list| list.manual.as_slice()).unwrap_or_default(),
        "active_frequency":list.map_or(document.local_frequency_hz, |list| list.active_hz),"last_mode":null,
        "controls":{"frequency_edit":list.and_then(|list| list.editor_hz).or(document.local_frequency_hz).unwrap_or(1.),"view_azimuth_spin":azimuth,"view_elevation_spin":elevation,
            "mode_gain_spin":playback.gain,"gif_frame_count_spin":playback.gif_frames},
        "phase_index":phase_index,"preview_tab":usize::from(views.mode_selected),"work_tab":0,"cameras":cameras,
        "identification":{"schema_version":1,"files":options,"controls":{
            "modal_frequency_min":settings.minimum_hz,"modal_frequency_max":settings.maximum_hz,"modal_max_order":settings.maximum_order,
            "modal_frequency_tol":settings.frequency_tolerance,"modal_damping_tol":settings.damping_tolerance,
            "modal_mac_tol":settings.mac_tolerance,"modal_fit_tol":settings.maximum_fit_error,"modal_complexity_tol":settings.maximum_complexity},
            "driver":document.identification_controls.as_ref().map_or_else(
                || document.measurements.get(document.driving).map(|measurement| measurement.point.as_str()),
                |controls| controls.driver.as_deref()).unwrap_or("请选择"),
            "direction":reference_axis.unwrap_or(0),
            "force_confirm":document.identification_controls.as_ref().is_some_and(|controls| controls.force_confirmed),
            "driver_confirm":document.identification_controls.as_ref().is_some_and(|controls| controls.driver_confirmed),
            "selected_result":views.current_result_row.map_or(-1, |index| index as i64),
            "stale":true,"result":null},
        "candidate_search":{"settings":document.candidate_settings,"result":document.candidates.as_ref().map(|result| {
            let mut result = result.clone();
            result.stale = true;
            result
        })}});
    let mut identification = python_result::fields(&mut encoder, &state["identification"])?;
    identification.insert("result".into(), legacy_identification);
    let identification = encoder.object(identification);
    let mut state=python_result::fields(&mut encoder, state)?;
    state.insert("identification".into(), identification);
    state.insert("datasets".into(),json!({"type":"list","value":datasets}));
    state.insert("native_state".into(),native);
    if let Some(last_mode) = last_mode { state.insert("last_mode".into(), last_mode); }
    let encoded=encoder.object(state);
    let wire=json!({"format":"vianalysis-modal","version":1,"state":encoded});
    let wire = serde_json::to_vec(&wire)?;
    let total = encoder.arrays.iter().fold(wire.len() as u64, |bytes, (_, data)| bytes.saturating_add(data.len() as u64));
    check_archive_limits(encoder.arrays.len() + 1, total, wire.len() as u64)?;
    session::atomic_write(path,|file|{
        let mut archive=zip::ZipWriter::new(file);let options=zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        archive.start_file("session.json",options).map_err(format_error)?;archive.write_all(&wire)?;
        for (name,data) in &encoder.arrays{archive.start_file(name,options).map_err(format_error)?;archive.write_all(data)?;}
        archive.finish().map_err(format_error)?;Ok(())
    })
}
fn decode(value:&Value,arrays:&BTreeMap<String,Vec<u8>>,depth:usize)->Result<Value>{
    if depth>64{return Err(invalid());}
    let Some(object)=value.as_object()else{return Ok(value.clone())};
    let kind=object.get("type").and_then(Value::as_str).ok_or_else(invalid)?;let payload=&value["value"];
    match kind{
        "array"=>read_array(arrays.get(payload.as_str().ok_or_else(invalid)?).ok_or_else(invalid)?),
        "complex"=>{let values:Vec<f64>=serde_json::from_value(payload.clone())?;if values.len()!=2{return Err(invalid());}Ok(json!(values))}
        "path"=>Ok(payload.clone()),
        "dict"=>{
            let mut result=serde_json::Map::new();
            for row in payload.as_array().ok_or_else(invalid)?{
                let fields=row.as_array().ok_or_else(invalid)?;if fields.len()!=2{return Err(invalid());}
                let key=decode(&fields[0],arrays,depth+1)?.as_str().ok_or_else(invalid)?.to_string();
                if result.insert(key,decode(&fields[1],arrays,depth+1)?).is_some(){return Err(invalid());}
            }Ok(Value::Object(result))
        }
        "list"|"tuple"=>Ok(Value::Array(payload.as_array().ok_or_else(invalid)?.iter().map(|v|decode(v,arrays,depth+1)).collect::<Result<_>>()?)),
        "AnalysisDataset"|"AnalysisSeries"|"ContinuousSegmentInfo"=>{
            let result=payload.as_object().ok_or_else(invalid)?.iter().map(|(k,v)|Ok((k.clone(),decode(v,arrays,depth+1)?))).collect::<Result<serde_json::Map<_,_>>>()?;
            Ok(Value::Object(result))
        }
        _=>Err(Error::Invalid(format!("未知模态会话类型：{kind}"))),
    }
}
const MAX_SESSION_BYTES: u64 = 512 * 1024 * 1024;
const MAX_SESSION_METADATA_BYTES: u64 = 256 * 1024 * 1024;

fn check_archive_limits(entries: usize, total: u64, metadata: u64) -> Result<()> {
    if entries > 10_000 || total > MAX_SESSION_BYTES || metadata > MAX_SESSION_METADATA_BYTES {
        return Err(Error::Invalid("模态会话超过存档容量（总计 512 MiB、会话信息 256 MiB 或 10000 项），请分批保存".into()));
    }
    Ok(())
}

fn read_archive(path: &Path) -> Result<Value> {
    let mut archive=zip::ZipArchive::new(File::open(path)?).map_err(format_error)?;
    let entries = archive.len();
    check_archive_limits(entries, 0, 0)?;
    let mut total=0u64;let mut arrays=BTreeMap::new();let mut wire=None;let mut names=HashSet::new();
    for i in 0..entries{
        let mut entry=archive.by_index(i).map_err(format_error)?;
        total=total.checked_add(entry.size()).ok_or_else(invalid)?;
        check_archive_limits(entries, total, if entry.name() == "session.json" { entry.size() } else { 0 })?;
        if entry.enclosed_name().is_none()||!names.insert(entry.name().to_string()){return Err(invalid());}
        if entry.name()=="session.json"{
            wire=Some(serde_json::from_reader((&mut entry).take(MAX_SESSION_METADATA_BYTES+1))?);
        }else if entry.name().starts_with("arrays/")&&entry.name().ends_with(".npy"){
            let mut bytes=vec![];(&mut entry).take(MAX_SESSION_BYTES+1).read_to_end(&mut bytes)?;
            arrays.insert(entry.name().to_string(),bytes);
        }
    }
    let wire:Value=wire.ok_or_else(invalid)?;
    if wire["format"]!="vianalysis-modal"||wire["version"]!=1{return Err(invalid());}
    decode(&wire["state"],&arrays,0)
}

pub fn load(path: &Path) -> Result<Document> {
    document_from_state(&read_archive(path)?)
}

pub fn load_for_analysis(path: &Path, cancel: &std::sync::atomic::AtomicBool)
    -> Result<(Document, Vec<AnalysisDataset>)>
{
    let state = read_archive(path)?;
    let mut document = document_from_state(&state)?;
    if state.get("native_state").is_none()
        && state["identification"]["result"]["modes"].as_array().is_some_and(|modes| !modes.is_empty())
    {
        if let Some([azimuth, elevation]) = document.preview_views.view_angles {
            for camera in [&mut document.preview_views.skeleton, &mut document.preview_views.mode_shape]
                .into_iter().flatten()
            {
                camera.azimuth = azimuth;
                camera.elevation = elevation;
            }
        }
    }
    let datasets = analysis_sources::read(&state["datasets"], cancel)?;
    Ok((document, datasets))
}

fn document_from_state(state: &Value) -> Result<Document> {
    let mut document: Document = if let Some(native)=state.get("native_state"){serde_json::from_value(native.clone())?}else{from_python(state)?};
    document.validate()?;
    if let Some(result) = document.candidates.as_mut().filter(|result| !result.stale) {
        let group = ReferenceGroup::configured(document.measurements.iter().zip(document.included.iter().copied()),
            document.driving, document.reference_axis, Some(&document.file_options));
        let request = group.candidate_request(&document.settings, &document.candidate_settings);
        result.stale = candidate_fingerprint(&request).as_ref() != Some(&result.fingerprint);
    }
    Ok(document)
}
fn from_python(state:&Value)->Result<Document>{
    let source=&state["identification"]["result"];
    if source.is_null(){return from_python_inputs(state);}
    let has_embedded_mapping = state["datasets"].as_array().is_some_and(|rows| !rows.is_empty())
        && state["points"].as_array().is_some_and(|rows| !rows.is_empty());
    let mut draft = if has_embedded_mapping {
        Some(from_python_inputs(state)?)
    } else {
        None
    };
    let stale = state["identification"]["stale"].as_bool() == Some(true);
    let mut normalized=source.clone();
    if normalized["diagnostics"].is_object(){normalized["diagnostics"]=source["diagnostics"]["lines"].clone();}
    if normalized["diagnostics"].is_null(){normalized["diagnostics"]=json!([]);}
    let cached = serde_json::from_value::<Identification>(normalized).ok().zip(source["measurements"].as_array())
        .filter(|(result, rows)| result.frequency_hz.len() >= 32
            && result.measured.len() == result.frequency_hz.len()
            && result.measured.iter().all(|row| row.len() == rows.len()));
    let Some((mut result, rows)) = cached else {
        if let Some(mut draft) = draft {
            draft.warnings.push("历史识别结果格式无效，已恢复原始输入，请重新识别".into());
            return Ok(draft);
        }
        return Err(invalid());
    };
    if let Some(mut draft) = draft.take() {
        if stale {
            retain_historical_cmif(&mut draft.preview_views, &result);
            draft.warnings.push("Python 会话的历史识别结果已过期，请重新识别".into());
            return Ok(draft);
        }
        let group = ReferenceGroup::configured(draft.measurements.iter().zip(draft.included.iter().copied()),
            draft.driving, draft.reference_axis, Some(&draft.file_options));
        let input = group.identification_request(&draft.settings)
            .and_then(|request| modal::prepare(&request.measurements, request.driving_index, &request.settings).ok());
        if let Some(input) = input.filter(|input| matches_python_result(input, &result, rows)) {
            result.fingerprint.clone_from(&input.fingerprint);
            result.frequency_hz.clone_from(&input.frequency_hz);
            result.measured.clone_from(&input.receptance);
            suppress_cross_implementation_qualification(&mut result);
            let identified = Identified { input, result };
            if validate_results(Some(&identified), None, None).is_ok() {
                draft.identified = Some(identified);
                draft.warnings.push("已恢复原始复数 FRF，历史识别结果可供比对，稳定性与质量需重新识别".into());
            } else {
                draft.warnings.push("历史识别结果校验失败，已恢复原始输入，请重新识别".into());
            }
        } else {
            retain_historical_cmif(&mut draft.preview_views, &result);
            draft.warnings.push("历史识别结果与当前测点或参数不一致，已恢复原始输入，请重新识别".into());
        }
        return Ok(draft);
    }
    let frequency = &result.frequency_hz;
    let mut measurements=vec![];
    for (i,m) in rows.iter().enumerate(){
        measurements.push(Measurement{
            label:m["label"].as_str().ok_or_else(invalid)?.into(),point:m["point"].as_str().ok_or_else(invalid)?.into(),
            file_name:m["file_name"].as_str().ok_or_else(invalid)?.into(),force_key:m["force_key"].as_str().ok_or_else(invalid)?.into(),
            response_key:m["response_key"].as_str().ok_or_else(invalid)?.into(),axis:m["axis"].as_u64().ok_or_else(invalid)?as usize,
            coordinates:serde_json::from_value(m["coordinates"].clone())?,frequency_hz:frequency.clone(),
            values:result.measured.iter().map(|r|Some(r[i])).collect(),response_unit:"m".into(),force_unit:"N".into(),
            response_factor:1.,force_factor:1.,coherence:vec![],force_axis:m["force_axis"].as_u64().map(|v|v as usize),
            mass_warning:m["mass_warning"].as_str().unwrap_or("").into(),
        });
    }
    let input=modal::prepare(&measurements,result.driving_index,&result.settings)?;
    result.fingerprint=input.fingerprint.clone();
    suppress_cross_implementation_qualification(&mut result);
    result.diagnostics.push("由 Python 会话的 SI 位移/力 FRF 恢复；原工程换算未重复应用，质量与稳定性需重新识别".into());
    let geometry_points = legacy_geometry(state)?;
    let (line_rows, lines) = legacy_lines(state, &measurements, &geometry_points);
    let candidate_settings=state.get("candidate_search").and_then(|v|v.get("settings")).map(|v|serde_json::from_value(v.clone())).transpose()?.unwrap_or_default();
    let mut preview_views = legacy_preview_views(state)?;
    if stale {
        retain_historical_cmif(&mut preview_views, &result);
    }
    Ok(Document{included:vec![true;measurements.len()],driving:input.driving_index,settings:input.settings.clone(),
        identification_controls:python_identification_controls(state),
        candidate_list:CandidateList::from_python(state),
        preview_views,local_frequency_hz: legacy_local_frequency(state),
        geometry_points,
        candidate_settings,measurements,lines,line_rows,identified:(!stale).then_some(Identified{input,result}),
        candidates: legacy_candidates(state),
        warnings:vec![if stale {
            "已从历史结果恢复共同频段；原始 FRF 未嵌入，请重新识别".into()
        } else {
            "Python 会话已恢复，历史结果仅供比对；请重新执行识别以校核质量".into()
        }],..Default::default()})
}

fn retain_historical_cmif(views: &mut PreviewViews, result: &Identification) {
    if !result.measured.iter().all(|row| !row.is_empty() && complex(row)) {
        return;
    }
    let cmif = result.accelerance_cmif();
    if valid_historical_cmif(&cmif) {
        views.historical_cmif = cmif;
    }
}

fn matches_python_result(input: &Input, result: &Identification, rows: &[Value]) -> bool {
    input.driving_index == result.driving_index
        && input.frequency_hz == result.frequency_hz
        && input.measurements.len() == rows.len()
        && serde_json::to_value(&input.settings).ok() == serde_json::to_value(&result.settings).ok()
        && input.measurements.iter().zip(rows).all(|(measurement, row)| {
            row["point"].as_str() == Some(measurement.point.as_str())
                && row["axis"].as_u64() == Some(measurement.axis as u64)
                && row["force_key"].as_str() == Some(measurement.force_key.as_str())
                && row["response_key"].as_str() == Some(measurement.response_key.as_str())
                && serde_json::from_value::<[f64; 3]>(row["coordinates"].clone()).ok() == Some(measurement.coordinates)
        })
        && input.receptance.iter().zip(&result.measured).all(|(input, cached)| {
            input.iter().zip(cached).all(|(&a, &b)| (a - b).norm() <= 1e-18 + 1e-6 * a.norm().max(b.norm()))
        })
}

fn suppress_cross_implementation_qualification(result: &mut Identification) {
    result.historical = true;
    for pole in &mut result.poles {
        pole.stable = false;
        pole.stable_count = 0;
        pole.stability_reason = "跨实现导入，请重新识别".into();
    }
    for mode in &mut result.modes {
        mode.source_pole_stable = Some(false);
        mode.mass_kg = None;
        mode.stiffness_n_m = None;
        mode.damping_n_s_m = None;
        mode.status = "历史结果，仅供比对，请重新识别".into();
    }
}

fn legacy_candidates(state: &Value) -> Option<candidates::SearchResult> {
    let mut result: candidates::SearchResult =
        serde_json::from_value(state["candidate_search"]["result"].clone()).ok()?;
    validate_results(None, Some(&result), None).ok()?;
    result.stale = true;
    let warning = "已保留 Python 候选供比对，请重新搜索后使用候选拟合".to_string();
    if !result.warnings.contains(&warning) {
        result.warnings.push(warning);
    }
    Some(result)
}

fn from_python_inputs(state:&Value)->Result<Document>{
    let datasets=state["datasets"].as_array().ok_or_else(invalid)?;
    let rows=state["points"].as_array().ok_or_else(invalid)?;
    let controls=&state["identification"]["controls"];let mut settings=Settings::default();
    for (key,target) in [("modal_frequency_min",&mut settings.minimum_hz),("modal_frequency_max",&mut settings.maximum_hz),
        ("modal_frequency_tol",&mut settings.frequency_tolerance),("modal_damping_tol",&mut settings.damping_tolerance),
        ("modal_mac_tol",&mut settings.mac_tolerance),("modal_fit_tol",&mut settings.maximum_fit_error),("modal_complexity_tol",&mut settings.maximum_complexity)]{
        if let Some(value)=controls[key].as_f64(){*target=value;}
    }
    if let Some(value)=controls["modal_max_order"].as_f64(){if value.fract()!=0.||value<0.{return Err(invalid());}settings.maximum_order=value as usize;}
    let direction=state["identification"]["direction"].as_u64().unwrap_or(0)as usize;
    if direction>2{return Err(invalid());}
    let (embedded_sources, file_options) = python_sources::read(datasets, &state["identification"]["files"])?;
    let embedded_autospectra = python_sources::read_autospectra(datasets)?;
    let points = rows.iter().map(|row| python_point_row(row.as_array().ok_or_else(invalid)?))
        .collect::<Result<Vec<_>>>()?;
    let sources: Vec<_> = points.iter().map(|point| {
        let name = &point.file_name;
        datasets.iter().find(|dataset| dataset["path"].as_str().is_some_and(|path| {
            file_key(path) == file_key(name)
        })).or_else(|| datasets.iter().find(|dataset| dataset["path"].as_str().is_some_and(|path| {
            matches_source(name, path, dataset["name"].as_str().unwrap_or(""))
        })))
    }).collect();
    let mut mapped_axes = BTreeMap::new();
    for (point, source) in points.iter().zip(&sources).filter(|(point, _)| point.enabled && !point.is_geometry_only()) {
        let Some(path) = source.and_then(|dataset| dataset["path"].as_str()) else { continue };
        let axes = mapped_axes.entry(path).or_insert(0u8);
        for (axis, &channel) in point.channels.iter().enumerate() {
            if channel > 0 { *axes |= 1 << axis; }
        }
    }
    let mut warnings = Vec::new();
    let mut measurements=vec![];let mut included=vec![];
    let mut geometry_points = Vec::new();
    let mut point_order = Vec::new();
    for (mut point, source) in points.into_iter().zip(sources) {
        if point.point.is_empty() { continue; }
        if let Some(path) = source.and_then(|dataset| dataset["path"].as_str()) {
            point_order.push(crate::point_map::order_key(&point.point, path));
        } else {
            point_order.push(point.order_key());
        }
        if point.is_geometry_only() {
            geometry_points.push(point);
            continue;
        }
        let Some(dataset) = source else {
            warnings.push(format!("测点映射文件不存在：{}", point.file_name));
            geometry_points.push(point);
            continue;
        };
        if dataset["continuous_segments"].as_array().map_or(false,|rows|!rows.is_empty()){return Err(Error::Invalid("模态会话必须包含已嵌入的数据".into()));}
        let path=dataset["path"].as_str().ok_or_else(invalid)?;
        let file = point.file_name.clone();
        point.file_name = path.into();
        let options=&state["identification"]["files"][path];
        let force_axis = match options["force_axis"].as_str().unwrap_or("") {
            "X" => Some(0),
            "Y" => Some(1),
            "Z" => Some(2),
            _ => mapped_axes.get(path).and_then(|axes| {
                (axes.count_ones() == 1).then(|| axes.trailing_zeros() as usize)
            }),
        };
        let frf=dataset["frf"].as_object().ok_or_else(invalid)?;
        let forces: std::collections::BTreeSet<_> = frf.keys().filter_map(|key|key.split_once("->").map(|p|p.0)).collect();
        let forces: Vec<_> = forces.into_iter().collect();
        let Some(force) = selected_force(&forces, options["force_key"].as_str()) else {
            warnings.push(format!("{file}：没有唯一可用的力参考"));
            geometry_points.push(point);
            continue;
        };
        let frequency:Vec<f64>=serde_json::from_value(dataset["frequency_hz"].clone())?;
        for axis in 0..3{
            let number = point.channels[axis];
            if number==0{continue;}
            let mut aliases=HashSet::new();
            let mut found_legacy_key = false;
            if let Some(series)=dataset["series"].as_array().and_then(|rows|rows.iter()
                .find(|v|v["channel_index"].as_u64()==Some(number as u64-1))){
                if let Some(key)=series["channel_key"].as_str(){aliases.insert(key.into());}
                if let Some(metadata)=dataset["metadata"]["legacy_channels"].as_object(){
                    for (key,value) in metadata{
                        if value["label"]==series["channel_key"]||value["label"]==series["display_name"] {
                            aliases.insert(key.clone());
                            found_legacy_key = true;
                        }
                    }
                }
            }
            if !found_legacy_key { aliases.insert(format!("ai{}",number-1)); }
            let matches=frf.iter().filter_map(|(key,values)|key.split_once("->")
                .filter(|(f,r)|*f==force&&aliases.contains(*r)).map(|(_,r)|(key,r,values))).collect::<Vec<_>>();
            if matches.is_empty(){
                warnings.push(format!("{}-{}：未找到对应复数 FRF", point.point, ["X", "Y", "Z"][axis]));
                continue;
            }
            if matches.len() != 1 {
                warnings.push(format!("{}-{}：测点对应多个 FRF，无法唯一匹配", point.point, ["X", "Y", "Z"][axis]));
                continue;
            }
            let (key,response,values)=matches[0];
            let (response_unit,response_scale)=python_sources::endpoint(dataset,response);
            let (force_unit,force_scale)=python_sources::endpoint(dataset,force);
            measurements.push(Measurement{
                label:format!("{}-{} | {file} | {key}",point.point,["X","Y","Z"][axis]),
                file_name:path.into(),force_key:force.into(),response_key:response.into(),point:point.point.clone(),
                axis,coordinates:point.coordinates,frequency_hz:frequency.clone(),
                values:serde_json::from_value(values.clone())?,response_unit,
                force_unit,
                response_factor:point.factors[axis] * response_scale,
                force_factor:force_scale,
                coherence:dataset["coherence"].get(key).map(|v|serde_json::from_value(v.clone())).transpose()?.unwrap_or_default(),
                force_axis,mass_warning:amplitude_warning(dataset,force)?,
            });
            included.push(point.enabled);
        }
        geometry_points.push(point);
    }
    let driver=state["identification"]["driver"].as_str().unwrap_or("");
    let matches_direction = |m: &Measurement| m.axis == direction && m.force_axis.map_or(true, |axis| axis == direction);
    let driving=measurements.iter().zip(&included).rposition(|(m, &enabled)| enabled && m.point==driver && matches_direction(m))
        .or_else(|| measurements.iter().zip(&included).position(|(m, &enabled)| enabled && matches_direction(m)))
        .or_else(|| included.iter().position(|&enabled| enabled)).unwrap_or(0);
    let (line_rows, lines) = legacy_lines(state, &measurements, &geometry_points);
    let candidate_settings=state.get("candidate_search").and_then(|v|v.get("settings")).map(|v|serde_json::from_value(v.clone())).transpose()?.unwrap_or_default();
    warnings.insert(0, "已恢复 Python 会话复数 FRF 与测点映射".into());
    Ok(Document{measurements,included,driving,reference_axis:Some(direction),settings,candidate_settings,lines,line_rows,preview_views:legacy_preview_views(state)?,
        identification_controls:python_identification_controls(state),
        candidate_list:CandidateList::from_python(state),
        embedded_sources: Arc::new(embedded_sources), embedded_autospectra: Arc::new(embedded_autospectra), file_options,
        local_frequency_hz:legacy_local_frequency(state),geometry_points,point_order,
        candidates: legacy_candidates(state), warnings,..Default::default()})
}

fn python_identification_controls(state: &Value) -> Option<IdentificationControls> {
    let identification = state.get("identification")?.as_object()?;
    let driver = identification.get("driver").and_then(Value::as_str)
        .filter(|point| !point.trim().is_empty() && *point != "请选择").map(str::to_owned);
    Some(IdentificationControls {
        driver,
        force_confirmed: identification.get("force_confirm").and_then(Value::as_bool).unwrap_or(false),
        driver_confirmed: identification.get("driver_confirm").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn legacy_lines(state: &Value, measurements: &[Measurement], geometry: &[crate::point_map::Row])
    -> (Vec<LineRow>, Vec<[String; 2]>)
{
    let rows: Vec<_> = state["lines"].as_array().into_iter().flatten().filter_map(|row| {
        Some(LineRow {
            enabled: row[0].as_bool()?,
            endpoints: [row[1].as_str()?.into(), row[2].as_str()?.into()],
            source: row[3].as_str().unwrap_or("manual").into(),
        })
    }).collect();
    let lines = active_lines(&rows, measurements.iter().map(|row| row.point.as_str())
        .chain(geometry.iter().map(|row| row.point.as_str())));
    (rows, lines)
}

pub fn active_lines<'a>(rows: &[LineRow], points: impl IntoIterator<Item = &'a str>) -> Vec<[String; 2]> {
    let point_keys: HashSet<_> = points.into_iter().map(|point| point.trim().to_uppercase()).collect();
    rows.iter().filter(|row| row.enabled).filter_map(|row| {
        let [left, right] = row.endpoints.each_ref().map(|endpoint| endpoint.trim());
        let (left_key, right_key) = (left.to_uppercase(), right.to_uppercase());
        (!left.is_empty() && !right.is_empty() && left_key != right_key
            && point_keys.contains(&left_key) && point_keys.contains(&right_key))
            .then(|| [left.to_owned(), right.to_owned()])
    }).collect()
}

fn python_point_row(fields: &[Value]) -> Result<crate::point_map::Row> {
    if fields.len() != 12 { return Err(invalid()); }
    let number = |index: usize, default: f64| {
        let field = &fields[index];
        if field.is_null() || field.as_str().is_some_and(|text| text.trim().is_empty()) {
            return Ok(default);
        }
        field.as_f64().or_else(|| field.as_str().and_then(|text| text.trim().parse::<f64>().ok()))
            .filter(|value| value.is_finite()).ok_or_else(invalid)
    };
    let mut channels = [0; 3];
    let mut factors = [1.; 3];
    let mut coordinates = [0.; 3];
    let file_name = fields[2].as_str().unwrap_or_default().trim();
    for axis in 0..3 {
        // The Python table uses X=1, Y=2, Z=3 when a bound row leaves a cell blank.
        let default_channel = if file_name.is_empty() { 0. } else { (axis + 1) as f64 };
        let channel = number(3 + axis, default_channel)?;
        if !(0. ..=u32::MAX as f64).contains(&channel) || channel.fract() != 0. { return Err(invalid()); }
        channels[axis] = channel as usize;
        factors[axis] = number(6 + axis, 1.)?;
        coordinates[axis] = number(9 + axis, 0.)?;
    }
    Ok(crate::point_map::Row {
        point: fields[1].as_str().ok_or_else(invalid)?.trim().into(),
        file_name: file_name.into(),
        enabled: fields[0].as_bool().ok_or_else(invalid)?,
        channels, factors, coordinates,
        blank_coordinates: std::array::from_fn(|axis| {
            let field = &fields[9 + axis];
            field.is_null() || field.as_str().is_some_and(|text| text.trim().is_empty())
        }),
    })
}

fn legacy_geometry(state: &Value) -> Result<Vec<crate::point_map::Row>> {
    let mut geometry = Vec::new();
    if let Some(rows) = state["points"].as_array() {
        for row in rows {
            let fields = row.as_array().ok_or_else(invalid)?;
            let point = python_point_row(fields)?;
            if !point.point.is_empty() && point.is_geometry_only() { geometry.push(point); }
        }
    }
    Ok(geometry)
}

fn legacy_local_frequency(state: &Value) -> Option<f64> {
    state["active_frequency"].as_f64().filter(|value| valid_local_frequency(*value))
        .or_else(|| state["controls"]["frequency_edit"].as_f64().filter(|value| valid_local_frequency(*value)))
}

fn legacy_preview_views(state: &Value) -> Result<PreviewViews> {
    let parse = |key| {
        let view = state["cameras"].get(key)?;
        let camera = Camera {
            center: serde_json::from_value(view["center"].clone()).ok()?,
            distance: view["distance"].as_f64()?,
            azimuth: view["azimuth"].as_f64()?,
            elevation: view["elevation"].as_f64()?,
            fov: view["fov"].as_f64()?,
            pan: [0.; 2],
            zoom: 1.,
            legacy_projection: true,
        };
        camera.project(&[], 640., 480.).ok()?;
        Some(camera)
    };
    let controls = &state["controls"];
    let gain = controls["mode_gain_spin"].as_f64().filter(|value| (0.1..=20.).contains(value));
    let gif_frames = controls["gif_frame_count_spin"].as_u64().map(|value| value as usize)
        .filter(|value| (8..=96).contains(value));
    let phase_index = state["phase_index"].as_i64();
    let playback = if gain.is_some() || gif_frames.is_some() || phase_index.is_some() {
        let defaults = PreviewPlayback::default();
        let gif_frames = gif_frames.unwrap_or(defaults.gif_frames);
        Some(PreviewPlayback {
            gain: gain.unwrap_or(defaults.gain),
            gif_frames,
            phase_turns: phase_index.unwrap_or(0).rem_euclid(gif_frames as i64) as f64 / gif_frames as f64,
            animate: false,
            ..defaults
        })
    } else { None };
    let mode = &state["last_mode"];
    let single_frequency = if mode["raw_frequency_preview"].as_bool() == Some(true)
        || mode["preview_only"].as_bool() == Some(true) {
        Some(read_single_frequency_preview(mode, gain.unwrap_or(PreviewPlayback::default().gain))?)
    } else { None };
    Ok(PreviewViews {
        skeleton: parse("layout_plot"),
        mode_shape: parse("mode_plot"),
        view_angles: controls["view_azimuth_spin"].as_f64().zip(controls["view_elevation_spin"].as_f64())
            .filter(|(azimuth, elevation)| (-180. ..=180.).contains(azimuth) && (-89. ..=89.).contains(elevation))
            .map(|(azimuth, elevation)| [azimuth, elevation]),
        mode_selected: state["preview_tab"].as_u64() == Some(1),
        playback,
        single_frequency,
        current_result_row: state["identification"]["selected_result"].as_u64()
            .filter(|&index| index < 40).map(|index| index as usize),
        ..Default::default()
    })
}

fn read_single_frequency_preview(mode: &Value, gain: f64) -> Result<SingleFrequencyPreview> {
    let frequency = mode["actual_frequency"].as_f64().ok_or_else(invalid)?;
    let requested_frequency_hz = mode["requested_frequency"].as_f64().unwrap_or(frequency);
    let base_scale = mode["base_scale"].as_f64()
        .or_else(|| mode["scale"].as_f64().map(|scale| scale / gain)).ok_or_else(invalid)?;
    let coordinates: Vec<[f64; 3]> = serde_json::from_value(mode["coords"].clone())?;
    let displacements: Vec<[Complex64; 3]> = serde_json::from_value(mode["disp_complex"].clone())?;
    let labels = mode["labels"].as_array().ok_or_else(invalid)?;
    if coordinates.len() != displacements.len() || coordinates.len() != labels.len() {
        return Err(invalid());
    }
    let mut indices = BTreeMap::new();
    let mut points = Vec::with_capacity(labels.len());
    for ((label, coordinates), displacement) in labels.iter().zip(coordinates).zip(displacements) {
        let label = label.as_str().ok_or_else(invalid)?.trim();
        if indices.insert(label.to_uppercase(), points.len()).is_some() { return Err(invalid()); }
        points.push(Point { label: label.into(), coordinates, displacement });
    }
    let lines = mode["lines"].as_array().into_iter().flatten().filter_map(|row| {
        let a = indices.get(&row["start"].as_str()?.trim().to_uppercase())?;
        let b = indices.get(&row["end"].as_str()?.trim().to_uppercase())?;
        (a != b).then_some([*a, *b])
    }).collect();
    let preview = SingleFrequencyPreview {
        shape: Shape { points, lines, frequency_hz: frequency, preview_only: true },
        requested_frequency_hz,
        base_scale,
        quality: Default::default(),
        historical_fit: if mode["preview_only"].as_bool() == Some(true) {
            Some(serde_json::from_value(mode["local_fit"].clone())?)
        } else { None },
    };
    preview.validate()?;
    Ok(preview)
}
fn amplitude_warning(dataset:&Value,force:&str)->Result<String>{
    let metadata=&dataset["metadata"];
    if let Some(warnings)=metadata["native_modal_amplitude_warnings"].as_object(){
        return Ok(warnings.get(force).and_then(Value::as_str).unwrap_or("").into());
    }
    if let Some(warning)=metadata["native_modal_amplitude_warning"].as_str().filter(|v|!v.is_empty()){return Ok(warning.into());}
    let index=metadata["legacy_config_state"].get("window_index").unwrap_or(&metadata["legacy_winsel"]);
    let window=metadata["processing_window"].as_str().unwrap_or("").to_lowercase();
    if index.as_i64()!=Some(2)&&!["hann","hanning"].contains(&window.as_str()){return Ok(String::new());}
    let label=metadata["legacy_channels"][force]["label"].as_str().unwrap_or(force);
    let Some(values)=dataset["channels"].get(label)else{return Ok(String::new())};
    let values:Vec<f64>=match serde_json::from_value(values.clone()){Ok(values)=>values,Err(_)=>return Ok(String::new())};
    if values.len()<32||!finite(&values){return Ok(String::new());}
    let mut sorted=values.clone();sorted.sort_by(f64::total_cmp);
    let median=if sorted.len()%2==0{(sorted[sorted.len()/2-1]+sorted[sorted.len()/2])*0.5}else{sorted[sorted.len()/2]};
    let centered:Vec<_>=values.iter().map(|v|v-median).collect();
    let peak=centered.iter().map(|v|v.abs()).fold(0.,f64::max);
    let rms=(centered.iter().map(|v|v*v).sum::<f64>()/centered.len()as f64).sqrt();
    let position=centered.iter().position(|v|v.abs()==peak).unwrap_or(0)as f64/centered.len()as f64;
    if peak>8.*rms&&(position<0.1||position>0.9){
        Ok(format!("锤击位于记录 {:.2}% 处且使用 Hanning 窗，绝对留数可能受瞬态加窗偏差影响；需重新处理完整记录/重新测量",position*100.))
    }else{Ok(String::new())}
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn modal_line_table_keeps_drafts_in_native_and_python_session_state() {
        let geometry = |name: &str, x| crate::point_map::Row {
            point: name.into(), file_name: String::new(), channels: [0; 3], factors: [1.; 3],
            blank_coordinates: [false; 3], coordinates: [x, 0., 0.], enabled: true,
        };
        let edge = |a: &str, b: &str| [a.to_owned(), b.to_owned()];
        let line_rows = vec![
            LineRow::new(edge("P1", "测点 A"), "manual"),
            LineRow { enabled: false, endpoints: edge("P1", "P3"), source: "auto".into() },
            LineRow::new(edge("P3", ""), "manual"),
        ];
        let document = Document {
            lines: vec![edge("P1", "测点 A")],
            line_rows,
            geometry_points: vec![geometry("P1", 0.), geometry("测点 A", 1.), geometry("P3", 2.)],
            ..Default::default()
        };
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("lines.vnamodal");
        save(&path, &document).unwrap();
        let reopened = load(&path).unwrap();
        assert_eq!(reopened.line_rows, document.line_rows);
        assert_eq!(reopened.lines, document.lines);

        let mut archive = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let root: Value = serde_json::from_reader(archive.by_name("session.json").unwrap()).unwrap();
        let state = decode(&root["state"], &BTreeMap::new(), 0).unwrap();
        assert_eq!(state["lines"], json!([[true, "P1", "测点 A", "manual"],
            [false, "P1", "P3", "auto"], [true, "P3", "", "manual"]]));
        let (table, active) = legacy_lines(&state, &[], &document.geometry_points);
        assert_eq!(table, document.line_rows);
        assert_eq!(active, document.lines);
    }

    #[test]
    fn modal_numpy_reader_bounds_shape_before_allocating_and_keeps_fortran_axes(){
        let header=b"{'descr': '<f8', 'fortran_order': False, 'shape': (18446744073709551615, 2), }\n";
        let mut bytes=b"\x93NUMPY\x01\x00".to_vec();
        bytes.extend_from_slice(&(header.len()as u16).to_le_bytes());bytes.extend_from_slice(header);
        assert!(read_array(&bytes).is_err());
        let header = format!("{{'descr': '<f2', 'fortran_order': False, 'shape': ({}, 0), }}\n",
            vna_core::modal::MAX_MODAL_VALUES + 1);
        let header = header.as_bytes();
        let mut bytes=b"\x93NUMPY\x01\x00".to_vec();
        bytes.extend_from_slice(&(header.len()as u16).to_le_bytes());bytes.extend_from_slice(header);
        assert!(read_array(&bytes).is_err());
        use ndarray::ShapeBuilder;
        let values=ndarray::Array::from_shape_vec((2,2).f(),vec![1.,3.,2.,4.]).unwrap();
        let mut bytes=vec![];values.write_npy(&mut bytes).unwrap();
        assert_eq!(read_array(&bytes).unwrap(),json!([[1.,2.],[3.,4.]]));
        let mut bytes=vec![];
        ndarray::arr1(&[i16::MIN, -1, i16::MAX]).write_npy(&mut bytes).unwrap();
        assert_eq!(read_array(&bytes).unwrap(),json!([-32768, -1, 32767]));
        bytes.clear();
        ndarray::arr1(&[0u16, u16::MAX]).write_npy(&mut bytes).unwrap();
        assert_eq!(read_array(&bytes).unwrap(),json!([0, 65535]));

        // Non-numeric NumPy string/byte arrays (<U, >U, |S) including Fortran order and oversized guard.
        let make_npy = |descr: &str, fortran: bool, shape: &str, payload: &[u8]| {
            let header = format!(
                "{{'descr': '{descr}', 'fortran_order': {}, 'shape': {shape}, }}\n",
                if fortran { "True" } else { "False" }
            );
            let mut npy = b"\x93NUMPY\x01\x00".to_vec();
            npy.extend_from_slice(&(header.len() as u16).to_le_bytes());
            npy.extend_from_slice(header.as_bytes());
            npy.extend_from_slice(payload);
            npy
        };
        let mut unicode_le = Vec::new();
        for text in ["测点1", "P2"] {
            let mut chars: Vec<u32> = text.chars().map(u32::from).collect();
            chars.resize(4, 0);
            for code in chars { unicode_le.extend_from_slice(&code.to_le_bytes()); }
        }
        assert_eq!(read_array(&make_npy("<U4", false, "(2,)", &unicode_le)).unwrap(), json!(["测点1", "P2"]));
        let mut unicode_be = Vec::new();
        for text in ["A", "B", "C", "D"] {
            let mut chars: Vec<u32> = text.chars().map(u32::from).collect();
            chars.resize(2, 0);
            for code in chars { unicode_be.extend_from_slice(&code.to_be_bytes()); }
        }
        // Fortran (2, 2) stored column-major: [A, B, C, D] -> [[A, C], [B, D]].
        assert_eq!(read_array(&make_npy(">U2", true, "(2, 2)", &unicode_be)).unwrap(), json!([["A", "C"], ["B", "D"]]));
        let byte_strings = b"ai0\0ai1\0";
        assert_eq!(read_array(&make_npy("|S4", false, "(2,)", byte_strings)).unwrap(), json!(["ai0", "ai1"]));
        assert!(read_array(&make_npy("|O", false, "(1,)", &[0; 8])).is_err());
        assert!(read_array(&make_npy("<U9999999", false, "(1000,)", &[])).is_err());
    }
    #[test]
    fn native_modal_archive_preserves_raw_phase_mapping_candidates_and_failed_save(){
        let f:Vec<_>=(0..300).map(|i|0.5+i as f64*0.1).collect();
        let m=Measurement{label:"中文测点".into(),point:"P1".into(),file_name:"中文目录/a.vna".into(),force_key:"ai0".into(),
            response_key:"ai1".into(),axis:0,coordinates:[1.,2.,3.],frequency_hz:f.clone(),
            values:f.iter().map(|f|{let q=f/10.;Some(Complex64::new(-q*q,0.)/Complex64::new(1.-q*q,0.04*q))}).collect(),
            response_unit:"m/s^2".into(),force_unit:"N".into(),response_factor:0.5,force_factor:2.,coherence:vec![],force_axis:Some(0),mass_warning:"幅值待校核".into()};
        let settings=Settings{maximum_order:10,..Default::default()};
        let input=modal::prepare(&[m.clone()],0,&settings).unwrap();
        let result=modal::identify(&input,&std::sync::atomic::AtomicBool::new(false),&mut|_,_|{}).unwrap();
        let (shape, base_scale, _) = Shape::from_frequency(std::slice::from_ref(&m), &[true], 10.25, [], &[]).unwrap();
        let preview_views = PreviewViews {
            single_frequency: Some(SingleFrequencyPreview {
                shape, requested_frequency_hz: 10.25, base_scale, historical_fit: None, quality: Default::default(),
            }),
            ..Default::default()
        };
        let document=Document{measurements:vec![m],included:vec![true],settings,local_frequency_hz:Some(10.25),preview_views,
            identified:Some(Identified{input,result}),..Default::default()};
        let root=tempfile::tempdir().unwrap();let path=root.path().join("模态.vnamodal");
        save(&path,&document).unwrap();let loaded=load(&path).unwrap();
        assert_eq!(loaded.measurements[0].values,document.measurements[0].values);
        assert_eq!(loaded.measurements[0].response_factor,0.5);
        assert_eq!(loaded.local_frequency_hz, Some(10.25));
        assert_eq!(serde_json::to_value(&loaded.preview_views).unwrap(),
            serde_json::to_value(&document.preview_views).unwrap());
        assert_eq!(loaded.identified.as_ref().unwrap().result.modes.len(),document.identified.as_ref().unwrap().result.modes.len());
        let original=std::fs::read(&path).unwrap();let mut bad=document;bad.driving=5;
        assert!(save(&path,&bad).is_err());assert_eq!(std::fs::read(path).unwrap(),original);
    }

    #[test]
    fn candidate_csv_matches_reference_columns_labels_and_missing_damping() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("候选.csv");
        let request = candidates::Request {
            curves: ["Z, 加速度", "X"].into_iter().map(|label| candidates::Curve {
                label: label.into(), frequency_hz: (1..=16).map(f64::from).collect(),
                values: vec![Some(Complex64::new(1., 1.)); 16],
            }).collect(),
            settings: Default::default(),
        };
        let mut result = candidates::execute(&request, &std::sync::atomic::AtomicBool::new(false), &mut |_, _| {}).unwrap();
        result.candidates = vec![candidates::Candidate {
            frequency_hz: 10.5, methods: vec!["CMIF".into(), "分频段极点".into()],
            families: vec!["spectral".into(), "pole".into()], score: 3., channels: vec![1, 0],
            stable_orders: 4, damping_ratio: None, bands: vec![[8., 13.]], confirmed: true,
        }];
        export_candidates(&path, &request, &result, || false).unwrap();
        let expected = format!(
            "\u{feff}fingerprint,{},type,modal_candidates_not_identified_modes\r\n\
             frequency_hz,methods,cross_checked,stable_orders,damping_ratio,channels,bands_hz\r\n\
             10.5,CMIF + 分频段极点,True,4,,\"X | Z, 加速度\",\"[[8.0, 13.0]]\"\r\n",
            result.fingerprint,
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
        let checks = std::cell::Cell::new(0);
        assert!(export_candidates(&path, &request, &result, || {
            checks.set(checks.get() + 1);
            checks.get() == 4
        }).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);
    }

    #[test]
    fn geometry_only_legacy_session_reopens_and_roundtrips_without_frf() {
        let state = json!({
            "datasets": [],
            "points": [
                [true, "测点 A", "", "2", "3", "4", "1", "1", "1", "0", "0", "0"],
                [true, "测点 B", "", "0", "0", "0", "1", "1", "1", "1", "0", "0"]
            ],
            "lines": [[true, "测点 A", "测点 B", "manual"]],
        });
        let document = from_python_inputs(&state).unwrap();
        document.validate().unwrap();
        assert!(document.measurements.is_empty());
        assert_eq!(document.geometry_points[0].channels, [2, 3, 4]);
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("geometry.vnamodal");
        save(&path, &document).unwrap();
        let restored = load(&path).unwrap();
        assert_eq!(restored.geometry_points, document.geometry_points);
        let shape = modal::shape::Shape::from_skeleton_with_geometry(&[], &[],
            restored.geometry_points.iter().map(|point| (point.point.as_str(), point.coordinates, point.enabled)),
            &restored.lines).unwrap();
        assert_eq!(shape.points.len(), 2);
        assert_eq!(shape.lines, [[0, 1]]);
    }
}
