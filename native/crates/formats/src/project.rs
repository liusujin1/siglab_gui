use crate::{external_import::Imported, format_error, session};
use serde::{Deserialize, Serialize, ser::SerializeStruct};
use std::{collections::{BTreeMap, HashSet}, fs::File, io::{BufReader, Read, Write}, path::{Path, PathBuf},
    sync::{Arc, atomic::{AtomicBool, Ordering}}};
use vna_core::{analysis::AnalysisOptions, coupling::{Evaluation, Model}, logs, traces::{TraceKind, ValueMode},
    workspace::{self, MAX_WORKSPACE_CURVES}, Dataset, Error, Result, SessionConfig};

const MAX_EXPANDED: u64 = 2 * 1024 * 1024 * 1024;
const ENTRY: &str = "project.json";
pub const MAX_DATA_SOURCES: usize = 128;
pub const MAX_STANDALONE_TABLE_CELLS: usize = 32_000_000;

/// Embed an imported table and its provenance without serializing its shared raw
/// dataset a second time. Loading reconnects that Arc to the dataset entry.
#[derive(Clone, Deserialize)]
#[serde(transparent)]
pub struct ProjectImport(pub Arc<Imported>);
impl Serialize for ProjectImport {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut out = serializer.serialize_struct("ProjectImport", 5 + usize::from(self.0.options.is_some()))?;
        out.serialize_field("kind", &self.0.kind)?;
        out.serialize_field("source", &self.0.source)?;
        out.serialize_field("table", &self.0.table)?;
        out.serialize_field("curves", &self.0.curves)?;
        out.serialize_field("warnings", &self.0.warnings)?;
        if let Some(options) = &self.0.options { out.serialize_field("options", options)?; }
        out.end()
    }
}
impl ProjectImport {
    pub fn reconnect(self, dataset: Option<Arc<Dataset>>) -> Arc<Imported> {
        let mut imported = Arc::try_unwrap(self.0).unwrap_or_else(|v| v.as_ref().clone());
        imported.dataset = dataset;
        Arc::new(imported)
    }
    fn validate(&self) -> Result<()> {
        let source = &self.0;
        let table = &source.table;
        if table.headers.is_empty() || table.headers.len() > 4096
            || table.rows.len().checked_mul(table.headers.len()).map_or(true, |n| n > 8_000_000)
            || table.rows.iter().any(|row| row.len() != table.headers.len())
            || source.curves.len() > MAX_WORKSPACE_CURVES {
            return Err(Error::Invalid("Invalid project source table".into()));
        }
        for row in &table.rows {
            for cell in row {
                if matches!(cell, crate::tables::Cell::Number(v) | crate::tables::Cell::DateTime(v) if !v.is_finite()) {
                    return Err(Error::Invalid("Nonfinite project table value".into()));
                }
            }
        }
        for curve in &source.curves { curve.data.validate()?; }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct DatasetEntry {
    pub id: u64,
    pub source: PathBuf,
    pub dataset: Arc<Dataset>,
    pub options: AnalysisOptions,
    pub session: SessionConfig,
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<Arc<crate::text::ConditionReadme>>,
    pub imported: Option<ProjectImport>,
    pub attached_lower: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vna_curves: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub archived_spectra: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub source_curve_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_vna: Option<Arc<crate::recorded_vna::RecordedSpectra>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct TableEntry {
    pub id: u64,
    pub source: PathBuf,
    pub imported: ProjectImport,
    pub notes: String,
    pub readme: Option<Arc<crate::text::ConditionReadme>>,
    pub plot: [Vec<u64>; 2],
}

impl TableEntry {
    pub fn cell_count(&self) -> usize {
        let table = &self.imported.0.table;
        table.rows.len().saturating_mul(table.headers.len())
    }

    pub fn title(&self) -> String {
        let file = self.source.file_name().unwrap_or(self.source.as_os_str()).to_string_lossy();
        if crate::tables::is_workbook(&self.source) {
            format!("{file} · {}", self.imported.0.table.name)
        } else {
            file.into_owned()
        }
    }
}
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Annotation {
    pub name: String,
    pub x: f64,
    pub y: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_time: Option<crate::recording::RecordingTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_offset: Option<[f32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_quadrant: Option<[bool; 2]>,
}
pub const ANNOTATION_OFFSET_LIMIT: f32 = 4096.;
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrokePattern { #[default] Solid, Dash, Dot }

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurveStyle {
    pub palette_index: u8,
    pub width: u8,
    pub pattern: StrokePattern,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_rgba: Option<[u8; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width_hundredths: Option<u16>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CurvePresentation {
    pub label: Option<String>,
    pub hidden: bool,
}

pub fn valid_curve_label(label: &str) -> bool {
    !label.is_empty() && label.trim() == label && label.len() <= 2048
        && !label.chars().any(char::is_control)
}

pub type AxisRanges = [Option<[f64; 2]>; 2];
pub const VIEW_HISTORY_LIMIT: usize = 32;
pub const HELD_CURVES_LIMIT: usize = 64;
pub const HELD_POINTS_LIMIT: usize = 8_000_000;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewHistory {
    /// Each stack ends with the adjacent view.
    pub previous: Vec<AxisRanges>,
    pub next: Vec<AxisRanges>,
}

impl ViewHistory {
    pub fn is_empty(&self) -> bool { self.previous.is_empty() && self.next.is_empty() }

    pub fn map(&self, convert: impl Fn(AxisRanges) -> Option<AxisRanges>) -> Self {
        Self {
            previous: self.previous.iter().copied().filter_map(&convert).collect(),
            next: self.next.iter().copied().filter_map(&convert).collect(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LegendSize {
    #[default]
    Auto,
    Hidden,
    Small,
    Normal,
    Large,
    Points(u8),
}

pub const LEGEND_POINT_RANGE: std::ops::RangeInclusive<u8> = 6..=30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlotAppearance {
    pub show_grid: bool,
    pub show_axis_labels: bool,
    pub legend_size: LegendSize,
}

impl Default for PlotAppearance {
    fn default() -> Self {
        Self { show_grid: true, show_axis_labels: true, legend_size: LegendSize::Auto }
    }
}

impl PlotAppearance {
    fn is_default(&self) -> bool { *self == Self::default() }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlotLabels {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<String>,
}

impl PlotLabels {
    fn is_default(&self) -> bool { *self == Self::default() }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PlotView {
    pub x: Option<[f64; 2]>,
    pub y: Option<[f64; 2]>,
    pub cursor: Option<f64>,
    pub annotations: Vec<Annotation>,
    pub markers: [Option<Annotation>; 2],
    pub tracking: bool,
    #[serde(skip_serializing_if = "PlotAppearance::is_default")]
    pub appearance: PlotAppearance,
    #[serde(skip_serializing_if = "PlotLabels::is_default")]
    pub labels: PlotLabels,
    pub log_axes: [bool; 2],
    pub x_unit: vna_core::traces::XAxisUnit,
    pub xy_channel: Option<String>,
    pub xy_x_mode: ValueMode,
    pub fft_channel_plane: bool,
    #[serde(skip_serializing_if = "ViewHistory::is_empty")]
    pub history: ViewHistory,
    pub curve_styles: std::collections::BTreeMap<String, CurveStyle>,
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub curve_presentation: std::collections::BTreeMap<String, CurvePresentation>,
    #[serde(skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub removed_curves: std::collections::BTreeSet<String>,
    pub value_mode: Option<ValueMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acquisition_value_log: Option<bool>,
    pub channel_selection: Option<Vec<String>>,
    pub integration_index: Option<usize>,
    pub show_vna_spectra: bool,
    pub vna_reference: Option<String>,
    pub legacy_window_correction: Option<bool>,
    pub legacy_display_units: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlays_visible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vc_levels: Option<Vec<vna_core::vc::Level>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interpolation: Option<vna_core::resample::PlotGrid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_interpolations: Option<Arc<Vec<vna_core::resample::PlotGrid>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interpolation_steps: Option<Arc<Vec<vna_core::resample::PlotInterpolation>>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub cleared: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub held_curves: Vec<Arc<vna_core::overlays::Capture>>,
}
impl Default for PlotView {
    fn default() -> Self {
        Self { x: None, y: None, cursor: None, annotations: vec![], markers: [None, None], tracking: true,
            appearance: PlotAppearance::default(), labels: PlotLabels::default(), log_axes: [false; 2],
            x_unit: Default::default(), history: ViewHistory::default(),
            xy_channel: None, xy_x_mode: ValueMode::Real, fft_channel_plane: false,
            curve_styles: Default::default(), curve_presentation: Default::default(),
            removed_curves: Default::default(), value_mode: None, acquisition_value_log: None,
            channel_selection: None, integration_index: None, show_vna_spectra: false, vna_reference: None,
            legacy_window_correction: None, legacy_display_units: false, overlays_visible: None,
            vc_levels: None, interpolation: None, previous_interpolations: None, interpolation_steps: None,
            cleared: false, held_curves: Vec::new() }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AnalysisChannelKey {
    pub dataset: u64,
    pub channel: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct WorkspaceControls {
    pub analysis: AnalysisOptions,
    pub draft: Option<workspace::BatchDerivation<workspace::DerivationTarget>>,
    pub export_template: String,
    pub show_page: bool,
}

impl WorkspaceControls {
    fn validate(&self) -> Result<()> {
        if self.export_template.len() > 1024 {
            return Err(Error::Invalid("工程中的处理输出名称过长".into()));
        }
        if let Some(draft) = &self.draft {
            draft.options.validate()?;
            if draft.targets.is_empty() || draft.targets.len() > 128
                || !matches!(draft.trace, TraceKind::Psd | TraceKind::Time)
                || draft.trace == TraceKind::Time && draft.result != workspace::PsdResult::Psd
                || draft.name_template.len() > 1024 || draft.output_unit.len() > 1024
            {
                return Err(Error::Invalid("工程中的处理任务无效".into()));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Display {
    pub top: TraceKind,
    pub bottom: TraceKind,
    pub value_mode: Option<ValueMode>,
    pub visible_channels: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub all_channels_hidden: bool,
    pub dark: bool,
    pub views: [PlotView; 2],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis_third: Option<(TraceKind, PlotView)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub analysis_third_overlays: Vec<vna_core::overlays::Capture>,
    pub overlays: vna_core::overlays::Store,
    pub vc_levels: Vec<vna_core::vc::Level>,
    pub integration_index: usize,
    pub single_plot: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub link_x_axes: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub hold_plots: bool,
    #[serde(skip_serializing_if = "unit_analysis_scale")]
    pub analysis_scale: f64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub analysis_psd_from_time: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis_selection: Option<Vec<AnalysisChannelKey>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis_plotted_channels: Option<Vec<AnalysisChannelKey>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_log_controls: Option<HostLogControls>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_controls: Option<Box<WorkspaceControls>>,
}

fn unit_analysis_scale(value: &f64) -> bool { *value == 1. }

pub const ANALYSIS_SCALE_RANGE: std::ops::RangeInclusive<f64> = 1e-12..=1e12;

impl Default for Display {
    fn default() -> Self {
        Self { top: TraceKind::Time, bottom: TraceKind::Psd, value_mode: None,
            visible_channels: vec![], all_channels_hidden: false, dark: false, views: Default::default(),
            analysis_third: None, analysis_third_overlays: vec![], overlays: Default::default(),
            vc_levels: vec![], integration_index: 1, single_plot: false,
            link_x_axes: false, hold_plots: false, analysis_scale: 1., analysis_psd_from_time: false,
            analysis_selection: None, analysis_plotted_channels: None, host_log_controls: None,
            workspace_controls: None }
    }
}
impl Display {
    pub fn channel_visible(&self, name: &str) -> bool {
        !self.all_channels_hidden && (self.visible_channels.is_empty() || self.visible_channels.iter().any(|visible| visible == name))
    }

    pub fn vc_levels_for_plot<'a>(&'a self, view: &'a PlotView) -> &'a [vna_core::vc::Level] {
        view.vc_levels.as_deref().unwrap_or(&self.vc_levels)
    }

    pub fn validate(&self) -> Result<()> {
        if !(1..=5).contains(&self.integration_index) {
            return Err(Error::Invalid("工程绘图的积分档位无效".into()));
        }
        if !ANALYSIS_SCALE_RANGE.contains(&self.analysis_scale) {
            return Err(Error::Invalid("工程的主图倍率无效".into()));
        }
        if let Some(controls) = &self.workspace_controls {
            controls.validate()?;
        }
        self.overlays.validate()?;
        vna_core::overlays::Store::validate_slot(&self.analysis_third_overlays)?;
        let views = self.views.iter().chain(self.analysis_third.iter().map(|(_, view)| view));
        for levels in std::iter::once(&self.vc_levels).chain(views.clone().filter_map(|view| view.vc_levels.as_ref())) {
            if levels.len() > 6 || levels.iter().enumerate().any(|(i, v)| levels[..i].contains(v)) {
                return Err(Error::Invalid("Invalid project VC reference selection".into()));
            }
        }
        if self.visible_channels.len() > 256 || (self.all_channels_hidden && !self.visible_channels.is_empty()) {
            return Err(Error::Invalid("Invalid project channel visibility".into()));
        }
        for selection in [&self.analysis_selection, &self.analysis_plotted_channels].into_iter().flatten() {
            let mut distinct = HashSet::new();
            if selection.len() > MAX_DATA_SOURCES * 256 || selection.iter().any(|key| {
                key.dataset == 0 || !valid_curve_label(&key.channel) || !distinct.insert(key)
            }) {
                return Err(Error::Invalid("工程的分析通道选择无效".into()));
            }
        }
        for view in views {
            if matches!(view.appearance.legend_size, LegendSize::Points(size) if !LEGEND_POINT_RANGE.contains(&size))
                || [&view.labels.title, &view.labels.x, &view.labels.y].into_iter().flatten()
                    .any(|label| label.len() > 2048)
            {
                return Err(Error::Invalid("工程图窗的字号或标题无效".into()));
            }
            for grid in view.previous_interpolations.iter().flat_map(|grids| grids.iter()).chain(&view.interpolation) {
                grid.validate()?;
            }
            if view.held_curves.len() > HELD_CURVES_LIMIT
                || view.held_curves.iter().map(|curve| curve.x.len()).sum::<usize>() > HELD_POINTS_LIMIT {
                return Err(Error::Invalid("工程中的保持曲线超出上限".into()));
            }
            for curve in &view.held_curves { curve.validate()?; }
            if view.xy_channel.as_ref().is_some_and(|name| !valid_curve_label(name))
                || !matches!(view.xy_x_mode, ValueMode::Real | ValueMode::Mag | ValueMode::Imag) {
                return Err(Error::Invalid("工程图形的 XY 横轴设置无效".into()));
            }
            if view.channel_selection.as_ref().is_some_and(|channels| channels.len() > 256)
                || view.integration_index.is_some_and(|index| !(1..=5).contains(&index)) {
                return Err(Error::Invalid("工程图形的通道选择或积分档位无效".into()));
            }
            if view.history.previous.len().saturating_add(view.history.next.len()) > VIEW_HISTORY_LIMIT {
                return Err(Error::Invalid("工程图形的缩放历史超出上限".into()));
            }
            for range in [view.x, view.y].iter()
                .chain(view.history.previous.iter().chain(&view.history.next).flatten()).flatten() {
                if range.iter().any(|v| !v.is_finite()) || range[1] <= range[0] || !(range[1] - range[0]).is_finite() {
                    return Err(Error::Invalid("Invalid project plot range".into()));
                }
            }
            let valid_curve_key = |key: &str| !key.trim().is_empty() && key.len() <= 2048;
            for step in view.interpolation_steps.iter().flat_map(|steps| steps.iter()) {
                step.grid.validate()?;
                if step.curve_keys.as_ref().is_some_and(|keys| {
                    keys.is_empty() || keys.iter().any(|key| !valid_curve_key(key))
                }) || step.psd_labels.len() > MAX_WORKSPACE_CURVES || step.psd_labels.iter().any(|(key, label)| {
                    !valid_curve_key(key) || !step.applies_to(key) || label.trim().is_empty() || label.len() > 4096
                }) {
                    return Err(Error::Invalid("工程中的插值曲线标识无效".into()));
                }
            }
            if view.cursor.map_or(false, |v| !v.is_finite()) || view.annotations.len() > 1024
                || view.annotations.iter().chain(view.markers.iter().flatten())
                    .any(|v| !v.x.is_finite() || !v.y.is_finite() || v.name.len() > 1024
                        || v.curve_key.as_deref().is_some_and(|key| !valid_curve_key(key))
                        || v.label_offset.is_some_and(|offset| offset.iter().any(|v| !v.is_finite()
                            || v.abs() > ANNOTATION_OFFSET_LIMIT))) {
                return Err(Error::Invalid("Invalid project cursor/annotation".into()));
            }
            if view.removed_curves.len() > MAX_WORKSPACE_CURVES || view.removed_curves.iter().any(|key| !valid_curve_key(key)) {
                return Err(Error::Invalid("工程中的已删除图窗曲线标识无效".into()));
            }
            if view.curve_styles.len() > MAX_WORKSPACE_CURVES || view.curve_styles.iter().any(|(name, style)| {
                name.trim().is_empty() || name.len() > 2048 || style.palette_index >= 8 || !(1..=4).contains(&style.width)
                    || style.width_hundredths.is_some_and(|value| !(50..=500).contains(&value))
            }) {
                return Err(Error::Invalid("工程中含有无效的曲线样式".into()));
            }
            let mut labels = std::collections::BTreeSet::new();
            if view.curve_presentation.len() > MAX_WORKSPACE_CURVES || view.curve_presentation.iter().any(|(name, curve)| {
                name.trim().is_empty() || name.len() > 2048
                    || curve.label.as_ref().is_some_and(|label| !valid_curve_label(label) || !labels.insert(label))
            }) {
                return Err(Error::Invalid("工程中含有无效或重复的曲线图例".into()));
            }
        }
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub struct LogSelection { pub source: String, pub options: logs::Options }

pub const HOST_LOG_POINTS_LIMIT: usize = 8_000_000;

#[derive(Clone, Serialize, Deserialize)]
pub struct HostLogCurve {
    pub selection: LogSelection,
    pub label: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HostLogPlot {
    pub files: Vec<String>,
    pub curves: Vec<HostLogCurve>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct HostLogControls {
    pub current: Option<LogSelection>,
    pub selected: Vec<String>,
    pub ranges: BTreeMap<String, (usize, Option<usize>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed_sources: Vec<String>,
    pub subplots: bool,
    pub hold: bool,
    pub show_page: bool,
}

impl LogSelection {
    fn validate(&self, workspace: &workspace::Document) -> Result<usize> {
        let source = workspace.log_sources.get(&self.source)
            .ok_or_else(|| Error::Invalid("Project log source is missing".into()))?;
        let options = &self.options;
        let end = options.end.unwrap_or(source.rows);
        if options.start == 0 || end < options.start || end > source.rows
            || options.group >= source.groups.len() || options.channels.is_empty()
            || options.channels.len() > source.headers.len()
            || options.channels.iter().any(|i| !source.groups[options.group].indices.contains(i)) {
            return Err(Error::Invalid("Invalid project log selection".into()));
        }
        let distinct: HashSet<_> = options.channels.iter().collect();
        if distinct.len() != options.channels.len() || options.channels.iter().any(|channel|
            !workspace.curves.iter().any(|curve|
                curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str) == Some(self.source.as_str())
                && curve.provenance.metadata.get("log_channel").and_then(serde_json::Value::as_u64) == Some(*channel as u64)
                && curve.data.axis().len() == source.rows)) {
            return Err(Error::Invalid("Project log selection references deleted raw channels".into()));
        }
        Ok((end - options.start + 1).saturating_mul(options.channels.len()))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FoundationSource {
    Dataset(u64),
    Archive(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundationSelection {
    pub vibration_source: Option<FoundationSource>,
    pub stiffness_source: Option<FoundationSource>,
    pub vibration_channels: Vec<usize>,
    pub response_channels: Vec<usize>,
    pub reference_channel: usize,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FoundationReport {
    pub selection: FoundationSelection,
    pub vibration: Vec<workspace::WorkspaceCurve>,
    pub stiffness: Vec<workspace::WorkspaceCurve>,
    pub coherence: Vec<workspace::WorkspaceCurve>,
    pub warnings: Vec<String>,
}

impl FoundationReport {
    pub fn curves(&self, trace: TraceKind) -> &[workspace::WorkspaceCurve] {
        match trace {
            TraceKind::ThirdOctave => &self.vibration,
            TraceKind::DynamicStiffness => &self.stiffness,
            TraceKind::Coherence => &self.coherence,
            _ => &[],
        }
    }

    fn validate(&self) -> Result<()> {
        let mut total = 0usize;
        for (trace, unit) in [(TraceKind::ThirdOctave, "um/s"), (TraceKind::DynamicStiffness, "N/m"),
            (TraceKind::Coherence, "1")] {
            for curve in self.curves(trace) {
                if curve.trace != trace || curve.unit != unit || !matches!(curve.data, workspace::CurveData::Real { .. })
                    || !valid_curve_label(&curve.name) {
                    return Err(Error::Invalid("工程地面振动结果的曲线无效".into()));
                }
                curve.data.validate()?;
                total = total.saturating_add(curve.data.axis().len());
            }
        }
        if total > 16_000_000 {
            return Err(Error::Invalid("工程地面振动结果超出大小限制".into()));
        }
        Ok(())
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Document {
    pub format: String,
    pub version: u32,
    pub title: String,
    pub session: SessionConfig,
    pub notes: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub readme: Option<Arc<crate::text::ConditionReadme>>,
    pub datasets: Vec<DatasetEntry>,
    pub active_dataset: Option<u64>,
    pub imported: Option<ProjectImport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<TableEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_table: Option<u64>,
    pub workspace: Arc<workspace::Document>,
    #[serde(default)]
    pub workspace_history: workspace::History,
    #[serde(default)]
    pub modal_draft: Option<Arc<ModalDraft>>,
    #[serde(default, skip_serializing_if = "ModalResults::is_empty")]
    pub modal_results: ModalResults,
    pub workspace_upper: Vec<u64>,
    pub workspace_lower: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_third: Vec<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_derivation_ids: Vec<u64>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub derivation_psd: Arc<std::collections::BTreeMap<u64, workspace::DerivationPsdBasis>>,
    pub log_upper: Option<LogSelection>,
    pub log_lower: Option<LogSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub log_third: Option<LogSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_log_plot: Option<HostLogPlot>,
    pub mimo_model: Option<Arc<Model>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mimo_result: Option<Arc<Evaluation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foundation_report: Option<Arc<FoundationReport>>,
    pub display: Display,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModalDraft {
    pub measurements: Vec<vna_core::modal::Measurement>,
    pub included: Vec<bool>,
    pub driving: usize,
    #[serde(default, skip_serializing_if = "crate::modal::embedded_sources_empty")]
    pub embedded_sources: crate::modal::EmbeddedSources,
    #[serde(default, skip_serializing_if = "crate::modal::embedded_autospectra_empty")]
    pub embedded_autospectra: crate::modal::EmbeddedAutospectra,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference_axis: Option<usize>,
    #[serde(default, skip_serializing_if = "crate::modal::FileOptionsMap::is_empty")]
    pub file_options: crate::modal::FileOptionsMap,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identification_controls: Option<crate::modal::IdentificationControls>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_list: Option<crate::modal::CandidateList>,
    pub settings: vna_core::modal::Settings,
    pub candidate_settings: vna_core::modal::candidates::Settings,
    #[serde(skip)]
    pub candidates_stale: bool,
    #[serde(skip)]
    pub fit_stale: bool,
    #[serde(skip)]
    pub local_stale: bool,
    pub lines: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub line_rows: Vec<crate::modal::LineRow>,
    pub camera: Option<vna_core::modal::shape::Camera>,
    #[serde(default, skip_serializing_if = "crate::modal::PreviewViews::is_default")]
    pub preview_views: crate::modal::PreviewViews,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_frequency_hz: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub geometry_points: Vec<crate::point_map::Row>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub point_order: Vec<[String; 2]>,
}

impl ModalDraft {
    fn reference_group(&self) -> crate::modal::ReferenceGroup<'_> {
        crate::modal::ReferenceGroup::configured(self.measurements.iter().zip(self.included.iter().copied()),
            self.driving, self.reference_axis, Some(&self.file_options))
    }

    fn ungrouped_candidate_fingerprint(&self) -> Option<String> {
        let measurements = self.measurements.iter().zip(&self.included)
            .filter_map(|(measurement, &included)| included.then_some(measurement));
        crate::modal::candidate_fingerprint(&crate::modal::candidate_request(
            measurements, &self.settings, &self.candidate_settings))
    }

    pub fn validate(&self) -> Result<()> {
        self.settings.validate()?;
        self.candidate_settings.validate()?;
        self.preview_views.validate()?;
        if let Some(list) = &self.candidate_list { list.validate()?; }
        crate::modal::validate_embedded_sources(&self.embedded_sources)?;
        crate::modal::validate_embedded_autospectra(&self.embedded_autospectra)?;
        if self.local_frequency_hz.is_some_and(|value| !crate::modal::valid_local_frequency(value))
            || self.reference_axis.is_some_and(|axis| axis > 2) {
            return Err(Error::Invalid("工程模态预览频率或力参考方向无效".into()));
        }
        if self.lines.len() > 1024 * 1024 {
            return Err(Error::Invalid("工程模态骨架草稿超过 1 MiB".into()));
        }
        crate::modal::validate_line_rows(&self.line_rows)?;
        crate::point_map::validate_geometry(&self.geometry_points)?;
        crate::point_map::validate_order(&self.point_order)?;
        crate::modal::validate_file_options(&self.file_options)?;
        if self.measurements.is_empty() && self.included.is_empty() && self.driving == 0 {
            if let Some(camera) = &self.camera { camera.project(&[[0.; 3]], 640., 480.)?; }
            return Ok(());
        }
        crate::modal::validate_draft(&self.measurements, &self.included, self.driving, self.camera.as_ref())
    }

    pub fn fingerprints(&self, identification: bool, candidates: bool) -> (Option<String>, Option<String>) {
        use vna_core::modal;
        let group = self.reference_group();
        let identification = if identification {
            group.identification_request(&self.settings).and_then(|request| {
                modal::prepare(&request.measurements, request.driving_index, &request.settings).ok()
            }).map(|input| input.fingerprint)
        } else { None };
        let candidates = if candidates {
            crate::modal::candidate_fingerprint(&group.candidate_request(&self.settings, &self.candidate_settings))
        } else { None };
        (identification, candidates)
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ModalResults {
    pub identified: Option<crate::modal::Identified>,
    pub candidates: Option<vna_core::modal::candidates::SearchResult>,
    pub local: Option<crate::modal::Local>,
}
impl ModalResults {
    fn is_empty(&self) -> bool {
        self.identified.is_none() && self.candidates.is_none() && self.local.is_none()
    }

    fn validate(&self, draft: Option<&ModalDraft>) -> Result<()> {
        if self.is_empty() { return Ok(()); }
        let draft = draft.ok_or_else(|| Error::Invalid("工程模态结果缺少对应草稿".into()))?;
        let (identification, candidates) = draft.fingerprints(
            self.identified.is_some() || self.local.is_some(),
            self.candidates.as_ref().is_some_and(|value| !value.stale));
        if self.identified.as_ref().map_or(false, |value| identification.as_ref() != Some(&value.input.fingerprint))
            || self.local.as_ref().map_or(false, |value| identification.as_ref() != Some(&value.input.fingerprint))
            || self.candidates.as_ref().is_some_and(|value| {
                !value.stale && candidates.as_ref() != Some(&value.fingerprint)
                    && draft.ungrouped_candidate_fingerprint().as_ref() != Some(&value.fingerprint)
            }) {
            return Err(Error::Invalid("工程模态结果与保存的测点或参数不一致".into()));
        }
        crate::modal::validate_results(self.identified.as_ref(), self.candidates.as_ref(), self.local.as_ref())
    }
}
impl Document {
    pub fn validate(&self) -> Result<()> {
        if self.format != "pythonvna-native-project" || self.version != 1 || self.datasets.len() > MAX_DATA_SOURCES
            || self.tables.len() > MAX_DATA_SOURCES
            || self.title.len() > 4096 || self.notes.len() > 1024 * 1024 {
            return Err(Error::Invalid("Unsupported or oversized native project".into()));
        }
        self.session.validate()?;
        if let Some(readme) = &self.readme { readme.validate()?; }
        self.workspace.validate()?;
        self.workspace_history.validate()?;
        if let Some(draft) = &self.modal_draft { draft.validate()?; }
        self.modal_results.validate(self.modal_draft.as_deref())?;
        self.display.validate()?;
        let curve_ids: HashSet<_> = self.workspace.curves.iter().map(|c| c.id).collect();
        let check_curves = |ids: &[u64]| -> Result<()> {
            if ids.len() > curve_ids.len() {
                return Err(Error::Invalid("Project references a missing/duplicate curve".into()));
            }
            let distinct: HashSet<_> = ids.iter().collect();
            if distinct.len() != ids.len() || ids.iter().any(|id| !curve_ids.contains(id)) {
                return Err(Error::Invalid("Project references a missing/duplicate curve".into()));
            }
            Ok(())
        };
        check_curves(&self.workspace_upper)?;
        check_curves(&self.workspace_lower)?;
        check_curves(&self.workspace_third)?;
        check_curves(&self.last_derivation_ids)?;
        let mut basis_points = 0usize;
        for (id, basis) in self.derivation_psd.iter() {
            basis.validate()?;
            basis_points = basis_points.saturating_add(basis.data.axis().len());
            if !self.last_derivation_ids.contains(id) || basis_points > 16_000_000 {
                return Err(Error::Invalid("工程换算 PSD 基准超限或缺少换算结果".into()));
            }
        }
        let mut ids = HashSet::new();
        let mut total = 0usize;
        let mut total_recorded = 0usize;
        for entry in &self.datasets {
            if entry.id == 0 || entry.id == u64::MAX || !ids.insert(entry.id) || entry.notes.len() > 1024 * 1024 {
                return Err(Error::Invalid("Invalid/duplicate project dataset identity".into()));
            }
            if let Some(readme) = &entry.readme { readme.validate()?; }
            let data = &entry.dataset;
            let count = data.values.first().map_or(0, Vec::len);
            let archive_only = data.values.is_empty() && entry.recorded_vna.as_ref()
                .is_some_and(|archive| archive.has_spectra() || archive.has_modal_samples());
            if (!archive_only && (count < 2 || data.values.len() != data.channel_names.len())) || count > 1_048_576
                || data.channel_names.is_empty() || data.channel_names.len() > 256
                || count.saturating_mul(data.channel_names.len()) > 8_000_000
                || !data.sample_rate.is_finite() || data.sample_rate <= 0.
                || data.values.iter().any(|row| row.len() != count || row.iter().any(|v| !v.is_finite()))
                || data.channel_names.iter().collect::<HashSet<_>>().len() != data.channel_names.len()
                || (!data.units.is_empty() && data.units.len() != data.channel_names.len()) {
                return Err(Error::Invalid("Invalid embedded project dataset".into()));
            }
            total = total.checked_add(count * data.values.len()).ok_or_else(|| Error::Invalid("Project size overflow".into()))?;
            if total > 16_000_000 { return Err(Error::Invalid("Project exceeds 16 million channel samples".into())); }
            entry.session.validate()?;
            if let Some(archive) = &entry.recorded_vna {
                archive.validate(&data.channel_names, data.sample_rate)?;
                total_recorded = total_recorded.saturating_add(archive.bin_values());
                if total_recorded > 16_000_000 {
                    return Err(Error::Invalid("工程原始 VNA 频谱超出大小限制".into()));
                }
            }
            if entry.session.ai_channels.iter().filter(|c| c.enabled).map(|c| &c.name).collect::<Vec<_>>()
                != data.channel_names.iter().collect::<Vec<_>>() || entry.session.acquisition.sample_rate != data.sample_rate {
                return Err(Error::Invalid("Project session disagrees with embedded channel order/rate".into()));
            }
            if let Some(source) = &entry.imported {
                // A freshly saved project may still hold the shared dataset Arc.
                if source.0.dataset.as_ref().map_or(false, |d| !Arc::ptr_eq(d, data)) {
                    return Err(Error::Invalid("Project import has a different raw dataset".into()));
                }
                source.validate()?;
            }
            check_curves(&entry.attached_lower)?;
            check_curves(&entry.vna_curves)?;
            check_curves(&entry.archived_spectra)?;
            if entry.source_curve_ids.len() > MAX_WORKSPACE_CURVES
                || entry.source_curve_ids.iter().collect::<HashSet<_>>().len() != entry.source_curve_ids.len()
                || entry.source_curve_ids.iter().any(|&id| id == 0 || id >= self.workspace.next_id) {
                return Err(Error::Invalid("工程中的原始曲线标识无效".into()));
            }
        }
        if self.active_dataset.map_or(false, |id| !ids.contains(&id)) {
            return Err(Error::Invalid("Project active dataset does not exist".into()));
        }
        for key in [&self.display.analysis_selection, &self.display.analysis_plotted_channels]
            .into_iter().flatten().flatten()
        {
            if !self.datasets.iter().any(|entry| entry.id == key.dataset && (
                entry.dataset.channel_names.contains(&key.channel)
                || entry.recorded_vna.as_ref().is_some_and(|archive| archive.channel_names().contains(&key.channel))
            )) {
                return Err(Error::Invalid("工程选择了不存在的分析通道".into()));
            }
        }
        if let Some(source) = &self.imported {
            if source.0.dataset.is_some() { return Err(Error::Invalid("Project current table must not duplicate a dataset".into())); }
            source.validate()?;
        }
        let mut table_ids = HashSet::new();
        let mut table_cells = 0usize;
        for entry in &self.tables {
            table_cells = table_cells.saturating_add(entry.cell_count());
            if entry.id == 0 || entry.id == u64::MAX || !table_ids.insert(entry.id)
                || entry.notes.len() > 1024 * 1024 || entry.imported.0.dataset.is_some()
                || table_cells > MAX_STANDALONE_TABLE_CELLS {
                return Err(Error::Invalid("工程的独立表格标识或大小无效".into()));
            }
            entry.imported.validate()?;
            if let Some(readme) = &entry.readme { readme.validate()?; }
            for plot in &entry.plot { check_curves(plot)?; }
        }
        if self.active_table.is_some_and(|id| !table_ids.contains(&id) || self.active_dataset.is_some() || self.imported.is_some()) {
            return Err(Error::Invalid("工程活动表格不存在或与活动数据集冲突".into()));
        }
        if let Some(model) = &self.mimo_model { model.validate()?; }
        if let Some(result) = &self.mimo_result {
            result.validate(self.mimo_model.as_deref()
                .ok_or_else(|| Error::Invalid("工程中缺少与校核结果对应的耦合模型".into()))?)?;
        }
        if let Some(report) = &self.foundation_report { report.validate()?; }
        for log in [&self.log_upper, &self.log_lower, &self.log_third].into_iter().flatten() {
            log.validate(&self.workspace)?;
        }
        if let Some(plot) = &self.host_log_plot {
            let mut points = 0usize;
            for curve in &plot.curves {
                if curve.selection.options.channels.len() != 1 || curve.label.is_empty() {
                    return Err(Error::Invalid("工程专题日志的曲线引用无效".into()));
                }
                points = points.saturating_add(curve.selection.validate(&self.workspace)?);
                if points > HOST_LOG_POINTS_LIMIT {
                    return Err(Error::Invalid("工程专题日志超过绘图点数上限".into()));
                }
            }
        }
        Ok(())
    }
}
struct Cancellable<T> { inner: T, cancel: Arc<AtomicBool>, bytes: u64 }
impl<T> Cancellable<T> {
    fn check(&self) -> std::io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            Err(std::io::Error::new(std::io::ErrorKind::Other, "Project operation cancelled"))
        } else { Ok(()) }
    }
}
impl<T: Write> Write for Cancellable<T> {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.check()?;
        if self.bytes.saturating_add(data.len() as u64) > MAX_EXPANDED {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Expanded project exceeds 2 GiB"));
        }
        let count = self.inner.write(data)?;
        self.bytes += count as u64;
        Ok(count)
    }
    fn flush(&mut self) -> std::io::Result<()> { self.check()?; self.inner.flush() }
}
impl<T: Read> Read for Cancellable<T> {
    fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
        self.check()?;
        let count = self.inner.read(data)?;
        self.bytes = self.bytes.saturating_add(count as u64);
        if self.bytes > MAX_EXPANDED {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "Expanded project exceeds 2 GiB"));
        }
        Ok(count)
    }
}
pub fn save(path: &Path, document: &Document, cancel: Arc<AtomicBool>) -> Result<()> {
    document.validate()?;
    session::atomic_write(path, |file| {
        let mut zip = zip::ZipWriter::new(file);
        zip.start_file(ENTRY, zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated))
            .map_err(format_error)?;
        write_json(&mut zip, document, cancel.clone())?;
        zip.finish().map_err(format_error)?;
        if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("Project save cancelled".into())); }
        Ok(())
    })
}
pub fn load(path: &Path, cancel: Arc<AtomicBool>) -> Result<Document> {
    let mut zip = zip::ZipArchive::new(File::open(path)?).map_err(format_error)?;
    if zip.len() != 1 { return Err(Error::Invalid("Project must contain one project.json entry".into())); }
    let entry = zip.by_index(0).map_err(format_error)?;
    if entry.name() != ENTRY || entry.size() > MAX_EXPANDED {
        return Err(Error::Invalid("Unsupported/oversized project archive".into()));
    }
    read_json(entry, cancel)
}

pub fn write_json(output: impl Write, document: &Document, cancel: Arc<AtomicBool>) -> Result<()> {
    let mut output = std::io::BufWriter::new(Cancellable { inner: output, cancel, bytes: 0 });
    serde_json::to_writer(&mut output, document)?;
    output.flush()?;
    Ok(())
}

pub fn read_json(input: impl Read, cancel: Arc<AtomicBool>) -> Result<Document> {
    let input = Cancellable { inner: input, cancel: cancel.clone(), bytes: 0 };
    let mut document: Document = serde_json::from_reader(BufReader::new(input))?;
    if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("Project load cancelled".into())); }
    document.validate()?;
    if let Some((draft, result)) = document.modal_draft.as_ref().zip(document.modal_results.candidates.as_mut()) {
        let group = draft.reference_group();
        if !result.stale && group.excluded > 0 {
            let request = group.candidate_request(&draft.settings, &draft.candidate_settings);
            result.stale = crate::modal::candidate_fingerprint(&request).as_ref() != Some(&result.fingerprint);
        }
    }
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn document() -> Document {
        Document { format: "pythonvna-native-project".into(), version: 1, title: "分析工程".into(),
            session: SessionConfig::default(), notes: "中文工况".into(), readme: None, datasets: vec![], active_dataset: None,
            tables: vec![], active_table: None,
            imported: None, workspace: Arc::new(workspace::Document::default()), workspace_upper: vec![],
            workspace_lower: vec![], workspace_third: vec![], last_derivation_ids: vec![],
            derivation_psd: Default::default(),
            log_upper: None, log_lower: None, log_third: None, host_log_plot: None, mimo_model: None, mimo_result: None,
            foundation_report: None, display: Display::default(),
            workspace_history: Default::default(), modal_draft: None, modal_results: Default::default() }
    }
    #[test]
    fn project_is_compressed_portable_and_cancellation_preserves_the_previous_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("中文工程.vnaproject");
        let mut original = document();
        let source = folder.path().join("readme.txt");
        std::fs::write(&source, "004：原始工况\n").unwrap();
        original.readme = Some(Arc::new(crate::text::read_condition_notes(&folder.path().join("测量004.csv"), false)));
        save(&path, &original, Arc::new(AtomicBool::new(false))).unwrap();
        std::fs::remove_file(&source).unwrap();
        let restored = load(&path, Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(restored.notes, original.notes);
        assert_eq!(restored.readme, original.readme);
        assert_eq!(restored.title, original.title);
        let bytes = std::fs::read(&path).unwrap();
        assert!(save(&path, &original, Arc::new(AtomicBool::new(true))).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert!(load(&path, Arc::new(AtomicBool::new(true))).is_err());
        let mut invalid = original.clone();
        invalid.active_dataset = Some(3);
        assert!(save(&path, &invalid, Arc::new(AtomicBool::new(false))).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1);
    }
    #[test]
    fn invalid_plot_ranges_and_dangling_curve_ids_are_rejected() {
        let mut doc = document();
        doc.display.views[0].x = Some([2., 1.]);
        assert!(doc.validate().is_err());
        doc.display.views[0].x = Some([1., 2.]);
        doc.workspace_lower.push(1);
        assert!(doc.validate().is_err());
        doc.workspace_lower.clear();
        doc.version = 2;
        assert!(doc.validate().is_err());
    }
    #[test]
    fn project_keeps_overlay_gaps_and_vc_selection_while_reading_older_display_defaults() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("overlays.vnaproject");
        let mut original = document();
        original.display.overlays.capture(1, TraceKind::Psd, ValueMode::Db,
            "参考传感器 [V]".into(), 1, &vna_core::ground::RealCurve {
                x: vec![1., 2., 3.], y: vec![-20., f64::NAN, 40.] }).unwrap();
        original.display.analysis_third = Some((TraceKind::Frf, PlotView::default()));
        original.display.analysis_third_overlays.push(vna_core::overlays::Capture::from_display(
            TraceKind::Frf, &vna_core::traces::PowerDisplay { mode: ValueMode::Db, ..Default::default() },
            "第三图参考".into(), 0, vec![10., 20., 30.], &[2., f64::NAN, 6.], None,
        ).unwrap());
        original.display.vc_levels = vec![vna_core::vc::Level::B, vna_core::vc::Level::C];
        original.display.views[0].vc_levels = Some(vec![]);
        original.display.views[0].cleared = true;
        original.display.views[1].interpolation = Some(vna_core::resample::PlotGrid::Frequency { step_hz: 0.5 });
        original.display.link_x_axes = true;
        original.display.all_channels_hidden = true;
        save(&path, &original, Arc::new(AtomicBool::new(false))).unwrap();
        let restored = load(&path, Arc::new(AtomicBool::new(false))).unwrap();
        assert_eq!(restored.display.vc_levels, original.display.vc_levels);
        assert!(restored.display.views[0].cleared);
        assert_eq!(restored.display.views[1].interpolation, original.display.views[1].interpolation);
        assert!(restored.display.vc_levels_for_plot(&restored.display.views[0]).is_empty());
        assert_eq!(restored.display.vc_levels_for_plot(&restored.display.views[1]), original.display.vc_levels);
        let capture = &restored.display.overlays.slots[1][0];
        assert_eq!(capture.y, vec![Some(-20.), None, Some(40.)]);
        let third_capture = &restored.display.analysis_third_overlays[0];
        assert_eq!(third_capture.x, [10., 20., 30.]);
        assert_eq!(third_capture.y, [Some(2.), None, Some(6.)]);
        assert!(restored.display.overlays.enabled);
        assert!(restored.display.link_x_axes);
        assert!(restored.display.all_channels_hidden);
        assert!(!restored.display.channel_visible("ai0"));
        let old: Display = serde_json::from_value(serde_json::json!({
            "top": "time", "bottom": "psd", "dark": false
        })).unwrap();
        assert!(old.overlays.slots.iter().all(Vec::is_empty));
        assert!(old.analysis_third_overlays.is_empty());
        assert!(old.vc_levels.is_empty());
        assert!(!old.link_x_axes);
        assert!(!old.views[0].cleared && old.views[1].interpolation.is_none());
        assert!(old.channel_visible("ai0"));
        original.display.visible_channels.push("ai0".into());
        assert!(original.validate().is_err());
        original.display.visible_channels.clear();
        original.display.analysis_third_overlays[0].x.push(40.);
        assert!(original.validate().is_err());
        original.display.analysis_third_overlays[0].x.pop();
        original.display.views[1].vc_levels = Some(vec![vna_core::vc::Level::A; 2]);
        assert!(original.validate().is_err());
        original.display.views[1].vc_levels = None;
        original.display.vc_levels.push(vna_core::vc::Level::B);
        assert!(original.validate().is_err());
    }
}
