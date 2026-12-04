use crate::{acquisition_view::UsbAxisRange, analysis_main_controls, theme::{self, Palette}};
use egui::Color32;
use egui_plot::{AxisHints, Line, LineStyle, Plot, PlotBounds, PlotItem, PlotPoint, PlotPoints, PlotTransform, Points, Text, VLine};
#[path = "acquisition_plot_options.rs"]
mod acquisition_options;
#[path = "acquisition_axis_labels.rs"]
mod acquisition_axis;
#[path = "plot_context.rs"]
mod context;
#[path = "plot_curve_names.rs"]
mod curve_names;
#[path = "analysis_plot_mode.rs"]
mod analysis_mode;
#[path = "analysis_plot_range.rs"]
mod analysis_range;
#[path = "analysis_plot_snap.rs"]
mod analysis_snap;
#[path = "analysis_readout.rs"]
mod analysis_readout;
#[path = "plot_detached.rs"]
mod detached_view;
#[path = "plot_image.rs"]
mod image;
#[path = "plot_interpolation_status.rs"]
mod interpolation_status;
#[path = "plot_grid.rs"]
mod grid;
#[path = "plot_grid_view.rs"]
pub(crate) mod grid_view;
#[path = "plot_labels.rs"]
mod labels;
#[path = "plot_overlay.rs"]
mod overlay_paint;
#[path = "plot_legend.rs"]
mod legend_placement;
#[path = "plot_lines.rs"]
pub(crate) mod plot_lines;
#[path = "plot_marker.rs"]
mod marker;
#[path = "plot_ticks.rs"]
pub(crate) mod ticks;
#[path = "plot_wheel.rs"]
mod wheel;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex},
};
use vna_core::{
    overlays::Capture,
    resample::{self, InterpolationDefaults, PlotGrid, PlotInterpolation},
    traces::{self, PowerDisplay, TraceKind, ValueMode, XAxisUnit},
    vc,
    workspace::{CurveData, PsdResult, WorkspaceCurve, MAX_WORKSPACE_CURVES},
};
use vna_formats::project::{AnalysisChannelKey, Annotation, LegendSize, PlotAppearance, PlotLabels, PlotView};
use vna_ui::{
    mimo_display::{self, MimoDisplay, PlotData, ResultMode, TimePsd},
    runtime::{DatasetEntry, PlotSlot, Snapshot, WorkspacePowerSource},
};

const ASSIGNED_XY_LABEL: &str = "XY 曲线";

pub const ALL_TRACES: &[(TraceKind, &str)] = &[
    (TraceKind::Time, "时域波形"),
    (TraceKind::Psd, "功率谱密度 (PSD)"),
    (TraceKind::Autospectrum, "自谱"),
    (TraceKind::Fft, "FFT 频谱"),
    (TraceKind::Frf, "频响函数 (FRF)"),
    (TraceKind::CrossSpectrum, "互谱"),
    (TraceKind::Coherence, "相干性"),
    (TraceKind::AutoCorrelation, "自相关"),
    (TraceKind::CrossCorrelation, "互相关"),
    (TraceKind::ImpulseResponse, "冲激响应"),
    (TraceKind::Cumulative, "累积谱 (3σ)"),
    (TraceKind::ThirdOctave, "1/3 倍频程速度"),
    (TraceKind::DynamicStiffness, "动刚度"),
    (TraceKind::Xy, "XY 李萨如"),
];

pub const VALUE_MODES: &[(ValueMode, &str)] = &[
    (ValueMode::Linear, "线性 / 幅值"),
    (ValueMode::Db, "dB"),
    (ValueMode::Power, "功率"),
    (ValueMode::PowerPerHz, "功率 / Hz"),
    (ValueMode::LinearPerSqrtHz, "幅值 / √Hz"),
    (ValueMode::DbPerSqrtHz, "dB / √Hz"),
    (ValueMode::Pk, "峰值"),
    (ValueMode::P2p, "峰峰值"),
    (ValueMode::Mag, "模值"),
    (ValueMode::Raw, "原始"),
    (ValueMode::Real, "实部"),
    (ValueMode::Imag, "虚部"),
    (ValueMode::Phase, "相位 (°)"),
    (ValueMode::PhaseU, "解卷相位 (°)"),
    (ValueMode::Nyquist, "Nyquist"),
];

pub const INTEGRATION_LABELS: &[&str] = &["原始", "1次积分", "2次积分", "1次微分", "2次微分"];

const TRACE_CURVE_WIDTH: f32 = 1.45;
const TRACE_CURVE_ALPHA: u8 = 225;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StrokeKind {
    Solid,
    Dashed,
    Dotted,
}

#[derive(Clone)]
pub struct CurveStyleOverride {
    pub alias: String,
    pub hidden: bool,
    pub color: Option<Color32>,
    pub width: f32,
    pub stroke: StrokeKind,
}

impl Default for CurveStyleOverride {
    fn default() -> Self {
        Self {
            alias: String::new(),
            hidden: false,
            color: None,
            width: TRACE_CURVE_WIDTH,
            stroke: StrokeKind::Solid,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MarkerPickMode {
    None,
    PickA,
    PickB,
}

#[derive(Clone)]
struct CurveRename {
    key: String,
    draft: String,
    error: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnalysisPlotTarget {
    Panel(&'static str),
    Detached(egui::ViewportId),
}

#[derive(Clone, Default)]
pub(crate) struct PlotExportFocus(Arc<Mutex<Option<AnalysisPlotTarget>>>);

impl PlotExportFocus {
    pub(crate) fn target(&self) -> Option<AnalysisPlotTarget> {
        *self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    fn choose(&self, target: Option<AnalysisPlotTarget>) {
        *self.0.lock().unwrap_or_else(|error| error.into_inner()) = target;
    }

    fn forget_detached(&self, viewport: egui::ViewportId) {
        let mut target = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if *target == Some(AnalysisPlotTarget::Detached(viewport)) {
            *target = None;
        }
    }
}

#[derive(Default)]
struct AnalysisInteraction {
    mode: analysis_mode::Mode,
    revision: u64,
    interpolation_defaults: InterpolationDefaults,
    last_data_directory: Option<PathBuf>,
}

#[derive(Clone, Default)]
pub(crate) struct AnalysisPlotMode(Arc<Mutex<AnalysisInteraction>>, PlotExportFocus);

impl AnalysisPlotMode {
    fn get(&self) -> (analysis_mode::Mode, u64) {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        (state.mode, state.revision)
    }

    pub(crate) fn restore_tracking(&self, tracking: bool) {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.mode = if tracking { analysis_mode::Mode::Cursor } else { analysis_mode::Mode::Off };
        state.revision += 1;
    }

    pub(crate) fn tracking(&self) -> bool {
        self.get().0 == analysis_mode::Mode::Cursor
    }

    fn apply(&self, action: analysis_mode::Action) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let next = state.mode.after(action);
        if next == state.mode { return false; }
        state.mode = next;
        state.revision += 1;
        true
    }

    pub(crate) fn target(&self) -> Option<AnalysisPlotTarget> {
        self.1.target()
    }

    pub(crate) fn clear_target(&self) {
        self.1.choose(None);
    }

    pub(crate) fn remember_input(&self, path: &Path) {
        let directory = if path.is_dir() { Some(path) } else { path.parent() };
        if let Some(directory) = directory.filter(|path| !path.as_os_str().is_empty()) {
            self.remember_directory(directory);
        }
    }

    fn remember_directory(&self, directory: &Path) {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).last_data_directory =
            Some(directory.to_path_buf());
    }

    fn data_directory(&self) -> Option<PathBuf> {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).last_data_directory.clone()
    }
}

#[derive(Clone)]
pub struct PlotPanelState {
    pub id: &'static str,
    pub title: &'static str,
    pub trace: TraceKind,
    pub value_mode: ValueMode,
    pub x_unit: XAxisUnit,
    pub integration_index: usize,
    pub log_x: bool,
    pub log_y: bool,
    pub time_stacked: bool,
    pub show_area_fill: bool,
    pub inline_legend: bool,
    pub(crate) log_subplots: bool,
    host_log: bool,
    pub(crate) acquisition_value_log: Option<bool>,
    pub xy_channel: usize,
    pub xy_x_mode: ValueMode,
    pub fft_channel_plane: bool,
    pub(crate) assigned_xy: bool,
    pub channel_selection: Option<Vec<String>>,
    pub show_vna_spectra: bool,
    pub analysis_scale: f64,
    pub(crate) analysis_psd_from_time: Option<bool>,
    pub(crate) analysis_channels: Option<Arc<[AnalysisChannelKey]>>,
    pub vna_reference: Option<String>,
    pub legacy_window_correction: Option<bool>,
    pub legacy_display_units: bool,
    pub history: vna_formats::project::ViewHistory,
    pub show_vc: [bool; 6],
    pub overlays: Vec<vna_core::overlays::Capture>,
    pub show_overlays: bool,
    pub reset_view_once: bool,
    pub tracking: bool,
    pub appearance: PlotAppearance,
    pub labels: PlotLabels,
    label_editor: Option<labels::Editor>,
    painted_legend: Option<egui::Rect>,
    // The stored cursor uses canonical x coordinates, independent of display units and logarithmic axes.
    pub cursor: Option<f64>,
    cursor_sample: Option<(String, usize)>,
    recording_cursor: Option<crate::recording_raster::Sample>,
    interpolated_cursor_curve: Option<String>,
    // A/B markers stored in displayed linear/physical coordinates (not log10)
    pub marker_a: Option<[f64; 2]>,
    pub marker_b: Option<[f64; 2]>,
    pub marker_pick: MarkerPickMode,
    marker_follows_cursor: bool,
    marker_drag: Option<MarkerDrag>,
    pub annotations: Vec<Annotation>,
    annotation_pick: bool,
    analysis_interaction: Option<AnalysisPlotMode>,
    diagnostic_export_focus: Option<PlotExportFocus>,
    analysis_detached_id: Option<egui::ViewportId>,
    analysis_mode_revision: Option<u64>,
    // Manual axis bounds
    pub manual_x: bool,
    pub manual_x_min: f64,
    pub manual_x_max: f64,
    pub manual_y: bool,
    pub manual_y_min: f64,
    pub manual_y_max: f64,
    pub apply_bounds_once: bool,
    usb_axis_range: Option<UsbAxisRange>,
    // Per-curve visual customization
    pub styles: BTreeMap<String, CurveStyleOverride>,
    removed_curves: BTreeSet<String>,
    allow_curve_removal: bool,
    selected_curve: Option<String>,
    hovered_legend_curve: Option<String>,
    last_legend_corner: Option<legend_placement::Corner>,
    curve_manager_open: bool,
    curve_manager_selection: Option<crate::curve_manager_selection::CurveManagerSelection>,
    curve_rename: Option<CurveRename>,
    pub cleared: bool,
    interpolation_steps: Option<Arc<Vec<PlotInterpolation>>>,
    pub held_curves: Vec<Arc<Capture>>,
    interpolation_draft: Option<PlotGrid>,
    interpolation_just_opened: bool,
    local_interpolation_defaults: InterpolationDefaults,
    range_draft: Option<(bool, [f64; 2], bool, [f64; 2])>,
    mimo: Option<Arc<PlotData>>,
    workspace_preview: Option<(Arc<vna_core::workspace::Document>, Vec<u64>)>,
    workspace_result_axis: bool,
    workspace_source_ids: Vec<u64>,
    workspace_time_psd: Option<Arc<BTreeMap<u64, TimePsd>>>,
    workspace_reference_display: Option<MimoDisplay>,
    workspace_axis_mixed: bool,
    frozen_series: Option<Arc<PlotSeries>>,
    diagnostic_points: Option<&'static str>,
    diagnostic_frequency: Option<f64>,
    foundation_plot: bool,
    cache: Option<(PlotKey, Arc<PlotSeries>)>,
    source_delete_pending_replot: bool,
    draw_cache: Option<(Arc<PlotSeries>, [bool; 2], bool, Arc<DrawPoints>)>,
    raster_cache: Option<plot_lines::RasterCache>,
    overlay_draw_cache: Option<(OverlayDrawKey, Arc<Vec<Vec<Vec<[f64; 2]>>>>)>,
    series_extents: Option<(Arc<PlotSeries>, [bool; 2], analysis_range::Extent, Vec<[analysis_range::Extent; 2]>)>,
    legend_samples: Option<(Arc<PlotSeries>, [bool; 2], Vec<Vec<[f64; 2]>>)>,
    last_bounds: Option<vna_formats::project::AxisRanges>,
    drag_origin: Option<vna_formats::project::AxisRanges>,
    box_zoom_origin: Option<egui::Pos2>,
    host_cursor_press: Option<egui::Pos2>,
    detached: Vec<Arc<Mutex<DetachedPlot>>>,
    painted_plot: Option<(egui::Rect, f32)>,
    data_rect: Option<egui::Rect>,
    workspace_transform: Option<PlotTransform>,
    pending_image: Option<image::Action>,
    exporting_image: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct OverlayDrawKey {
    signature: Vec<(String, usize, usize, usize)>,
    axis_unit: XAxisUnit,
    logs: [bool; 2],
}

#[derive(Clone, Copy, Debug)]
struct MarkerDrag {
    index: usize,
    offset: f32,
}

struct DetachedPlot {
    viewport: egui::ViewportId,
    title: String,
    diagnostic: bool,
    panel: PlotPanelState,
    lower: Option<PlotPanelState>,
    snapshot: Snapshot,
    visible_channels: Vec<bool>,
    recording: Option<crate::recording_plot::RecordingPlot>,
    closed: bool,
    status: Option<String>,
}

fn interpolation_value<'a>(value: &'a mut f64, unit: &'static str) -> egui::DragValue<'a> {
    egui::DragValue::new(value).clamp_range(1e-12..=1e12).fixed_decimals(9)
        .speed(0.001).suffix(unit)
}

#[path = "time_interpolation_fields.rs"]
mod time_interpolation_fields;

fn render_time_interpolation(ui: &mut egui::Ui, id: egui::Id, grid: PlotGrid) -> PlotGrid {
    use time_interpolation_fields::{count_for_step, step_for_count};

    let (mut by_points, mut step, mut duration, mut count) = match grid {
        PlotGrid::TimeStep { step_s, duration_s } =>
            (false, step_s, duration_s, count_for_step(step_s, duration_s, resample::MAX_POINTS)),
        PlotGrid::TimePoints { count, duration_s } =>
            (true, step_for_count(duration_s, count), duration_s, count),
        PlotGrid::Frequency { .. } => return grid,
    };
    ui.label("输出方式");
    egui::ComboBox::from_id_source(id.with("mode")).selected_text(if by_points { "按点数" } else { "按步长" })
        .show_ui(ui, |ui| {
            ui.selectable_value(&mut by_points, false, "按步长");
            ui.selectable_value(&mut by_points, true, "按点数");
        });
    ui.end_row();
    ui.label("时间步长");
    ui.add_enabled(!by_points, interpolation_value(&mut step, " s"));
    ui.end_row();
    ui.label("总时间");
    ui.add(interpolation_value(&mut duration, " s"));
    ui.end_row();
    if !by_points {
        count = count_for_step(step, duration, resample::MAX_POINTS);
    }
    ui.label("数据点数");
    ui.add_enabled(by_points, egui::DragValue::new(&mut count)
        .clamp_range(2..=resample::MAX_POINTS));
    ui.end_row();
    let updated = if by_points {
        PlotGrid::TimePoints { count, duration_s: duration }
    } else {
        PlotGrid::TimeStep { step_s: step, duration_s: duration }
    };
    if updated != grid {
        ui.ctx().request_repaint();
    }
    updated
}

type PlotSeries = (Vec<DisplaySeries>, String, String, Vec<String>);
enum DrawPoints {
    Vector(Vec<Vec<Vec<[f64; 2]>>>),
    Raster(Arc<Vec<plot_lines::CurveBounds>>),
}

#[derive(Clone, PartialEq)]
struct PlotKey {
    revision: u64,
    trace: TraceKind,
    mode: ValueMode,
    analysis_scale: f64,
    analysis_psd_from_time: Option<bool>,
    workbench_coherence: bool,
    log_subplots: bool,
    analysis_channels: Option<Arc<[AnalysisChannelKey]>>,
    unit: XAxisUnit,
    integration: usize,
    channels: Vec<bool>,
    channel_selection: Option<Vec<String>>,
    x_channel: usize,
    x_mode: ValueMode,
    channel_plane: bool,
    stored: bool,
    reference: Option<String>,
    correction: Option<bool>,
    original_units: bool,
    vc: [bool; 6],
    cleared: bool,
    interpolation_steps: Option<Arc<Vec<PlotInterpolation>>>,
    dark: bool,
    palette_revision: u64,
}

impl PlotPanelState {
    pub(crate) fn new_acquisition(id: &'static str, title: &'static str, trace: TraceKind) -> Self {
        let mut panel = Self::new(id, title, trace);
        if let Some(option) = acquisition_options::COMMON.iter().find(|option| option.trace == trace) {
            panel.set_acquisition_defaults(option);
        }
        panel
    }

    fn set_acquisition_defaults(&mut self, option: &acquisition_options::TraceOption) {
        self.trace = option.trace;
        (self.value_mode, self.log_y) = option.default_mode;
        self.log_x = option.log_x;
        self.acquisition_value_log = Some(self.log_y);
        self.fft_channel_plane = false;
    }

    fn select_acquisition_trace(&mut self, option: &acquisition_options::TraceOption, snapshot: &Snapshot) {
        let active_channel = channels_for_plot(snapshot, self).get(self.xy_channel).cloned();
        self.set_acquisition_defaults(option);
        self.xy_channel = channels_for_plot(snapshot, self).iter()
            .position(|name| Some(name) == active_channel.as_ref()).unwrap_or(0);
        self.channel_selection = None;
        self.styles.retain(|key, _| key.starts_with("held/"));
        self.removed_curves.retain(|key| key.starts_with("held/"));
        self.cleared = false;
        self.reset_curve_view();
    }

    fn select_acquisition_mode(&mut self, mode: ValueMode, log_y: bool) {
        let mut x = self.ranges()[0];
        if traces::is_nyquist(self.trace, self.value_mode) != traces::is_nyquist(self.trace, mode) {
            x = None;
        }
        self.value_mode = mode;
        self.acquisition_value_log = Some(log_y);
        self.log_y = log_y;
        self.cleared = false;
        self.restore_ranges([x, None]);
    }

    pub fn new(id: &'static str, title: &'static str, trace: TraceKind) -> Self {
        let log_y = matches!(trace, TraceKind::Psd | TraceKind::ThirdOctave | TraceKind::DynamicStiffness);
        let value_mode = match trace {
            TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse => ValueMode::Real,
            TraceKind::Psd | TraceKind::Autospectrum => ValueMode::Power,
            _ => ValueMode::Linear,
        };
        Self {
            id,
            title,
            trace,
            value_mode,
            x_unit: XAxisUnit::Native,
            integration_index: 1,
            log_x: false,
            log_y,
            time_stacked: false,
            show_area_fill: false,
            inline_legend: false,
            log_subplots: false,
            host_log: false,
            acquisition_value_log: None,
            xy_channel: 0,
            xy_x_mode: ValueMode::Real,
            fft_channel_plane: false,
            assigned_xy: false,
            channel_selection: None,
            show_vna_spectra: false,
            analysis_psd_from_time: None,
            analysis_scale: 1.,
            analysis_channels: None,
            vna_reference: None,
            legacy_window_correction: None,
            legacy_display_units: false,
            history: Default::default(),
            show_vc: [false; 6],
            overlays: Vec::new(),
            show_overlays: true,
            reset_view_once: false,
            tracking: true,
            appearance: PlotAppearance::default(),
            labels: PlotLabels::default(),
            label_editor: None,
            painted_legend: None,
            cursor: None,
            cursor_sample: None,
            recording_cursor: None,
            interpolated_cursor_curve: None,
            marker_a: None,
            marker_b: None,
            marker_pick: MarkerPickMode::None,
            marker_follows_cursor: false,
            marker_drag: None,
            annotations: Vec::new(),
            annotation_pick: false,
            analysis_interaction: None,
            diagnostic_export_focus: None,
            analysis_detached_id: None,
            analysis_mode_revision: None,
            manual_x: false,
            manual_x_min: 0.0,
            manual_x_max: 1000.0,
            manual_y: false,
            manual_y_min: -10.0,
            manual_y_max: 10.0,
            apply_bounds_once: false,
            usb_axis_range: None,
            styles: BTreeMap::new(),
            removed_curves: BTreeSet::new(),
            allow_curve_removal: false,
            selected_curve: None,
            hovered_legend_curve: None,
            last_legend_corner: None,
            curve_manager_open: false,
            curve_manager_selection: None,
            curve_rename: None,
            cleared: false,
            interpolation_steps: None,
            held_curves: Vec::new(),
            interpolation_draft: None,
            interpolation_just_opened: false,
            local_interpolation_defaults: Default::default(),
            range_draft: None,
            mimo: None,
            workspace_preview: None,
            workspace_result_axis: false,
            workspace_source_ids: Vec::new(),
            workspace_time_psd: None,
            workspace_reference_display: None,
            workspace_axis_mixed: false,
            frozen_series: None,
            diagnostic_points: None,
            diagnostic_frequency: None,
            foundation_plot: false,
            cache: None,
            source_delete_pending_replot: false,
            draw_cache: None,
            raster_cache: None,
            overlay_draw_cache: None,
            series_extents: None,
            legend_samples: None,
            last_bounds: None,
            drag_origin: None,
            box_zoom_origin: None,
            host_cursor_press: None,
            detached: Vec::new(),
            painted_plot: None,
            data_rect: None,
            workspace_transform: None,
            pending_image: None,
            exporting_image: false,
        }
    }

    pub fn channel_plane(&self) -> bool {
        (self.trace == TraceKind::Xy && !self.assigned_xy)
            || (self.trace == TraceKind::Fft && self.fft_channel_plane)
    }

    pub fn can_link_x_with(&self, other: &Self) -> bool {
        use TraceKind::*;

        #[derive(PartialEq, Eq)]
        enum AxisDomain { Time, Lag, Frequency }

        let axis_domain = |panel: &Self| {
            if panel.trace == TraceKind::Xy || panel.channel_plane() || traces::is_nyquist(panel.trace, panel.value_mode) {
                return None;
            }
            Some(match panel.trace {
                Time | ImpulseResponse => AxisDomain::Time,
                AutoCorrelation | CrossCorrelation => AxisDomain::Lag,
                _ => AxisDomain::Frequency,
            })
        };
        axis_domain(self).is_some_and(|domain| Some(domain) == axis_domain(other))
            && self.axis_unit() == other.axis_unit()
            && self.log_axes()[0] == other.log_axes()[0]
    }

    pub fn axis_unit(&self) -> XAxisUnit {
        if self.host_log || self.channel_plane() || traces::is_nyquist(self.trace, self.value_mode) {
            XAxisUnit::Native
        } else {
            self.x_unit.effective(XAxisUnit::choices(self.trace))
        }
    }

    pub fn log_axes(&self) -> [bool; 2] {
        if self.channel_plane() || traces::is_nyquist(self.trace, self.value_mode) {
            [false; 2]
        } else {
            [self.log_x, self.log_y]
        }
    }

    pub fn ranges(&self) -> vna_formats::project::AxisRanges {
        let x_unit = self.axis_unit();
        transform_ranges([
            self.manual_x.then_some([x_unit.canonical(self.manual_x_min), x_unit.canonical(self.manual_x_max)]),
            self.manual_y.then_some([self.manual_y_min, self.manual_y_max]),
        ], self.log_axes(), true).unwrap_or_default()
    }

    pub fn restore_ranges(&mut self, ranges: vna_formats::project::AxisRanges) {
        self.set_range_fields(ranges);
        self.reset_view_once = true;
        self.apply_bounds_once = true;
    }

    fn for_image_export(&self, axis_labels: Option<[String; 2]>) -> Self {
        let mut panel = self.clone();
        panel.raster_cache = None;
        if let Some(bounds) = self.last_bounds {
            panel.restore_ranges(bounds);
        }
        if let Some([x, y]) = axis_labels {
            panel.labels.x = Some(x);
            panel.labels.y = Some(y);
        }
        panel.inline_legend = false;
        panel.hovered_legend_curve = None;
        panel.painted_legend = None;
        panel.pending_image = None;
        panel.exporting_image = true;
        panel
    }

    pub(crate) fn sync_usb_display_range(
        &mut self,
        requested: Option<(&str, UsbAxisRange)>,
        channels: &[String],
        visible: &[bool],
    ) {
        let range = requested.and_then(|(name, range)| {
            if self.trace != TraceKind::Time || self.log_axes()[1] { return None; }
            let index = channels.iter().position(|channel| channel == name)?;
            let shown = self.channel_selection.as_ref().map_or_else(
                || visible.get(index).copied().unwrap_or(true),
                |selected| selected.iter().any(|channel| channel == name),
            );
            let hidden = self.styles.get(&format!("live_{index}")).is_some_and(|style| style.hidden);
            (shown && !hidden).then_some(range)
        });
        if self.usb_axis_range != range {
            self.usb_axis_range = range;
            let y = match range {
                Some(UsbAxisRange::Fixed(bounds)) => Some(bounds),
                _ => None,
            };
            self.restore_ranges([self.ranges()[0], y]);
        }
    }

    fn set_range_fields(&mut self, ranges: vna_formats::project::AxisRanges) {
        self.range_draft = None;
        let [x, y] = transform_ranges(ranges, self.log_axes(), false).unwrap_or_default();
        self.manual_x = x.is_some();
        self.manual_y = y.is_some();
        if let Some([min, max]) = x {
            let unit = self.axis_unit();
            (self.manual_x_min, self.manual_x_max) = (unit.display(min), unit.display(max));
        }
        if let Some([min, max]) = y {
            (self.manual_y_min, self.manual_y_max) = (min, max);
        }
    }

    pub fn change_view(&mut self, ranges: vna_formats::project::AxisRanges) {
        let previous = self.ranges();
        self.record_previous(previous, ranges);
        self.restore_ranges(ranges);
    }

    fn restore_zoom(&mut self) {
        if let Some(ranges) = self.history.previous.pop() {
            self.history.next.push(self.ranges());
            self.restore_ranges(ranges);
        } else {
            self.restore_ranges([None; 2]);
        }
    }

    pub fn data_tips_active(&self) -> bool {
        self.annotation_pick
    }

    pub fn toggle_data_tips(&mut self, active: bool) {
        if self.annotation_pick == active {
            return;
        }
        self.annotation_pick = active;
        self.set_tracking(!active);
        if active {
            self.marker_pick = MarkerPickMode::None;
        }
    }

    pub(crate) fn set_tracking(&mut self, active: bool) {
        if self.tracking != active {
            self.tracking = active;
            self.restore_cursor(None);
        }
    }

    pub(crate) fn interaction_mode(&self) -> (bool, bool) {
        (self.annotation_pick, self.tracking)
    }

    pub(crate) fn set_interaction_mode(&mut self, (tips, tracking): (bool, bool)) {
        self.toggle_data_tips(tips);
        self.set_tracking(tracking);
    }

    pub(crate) fn share_analysis_interaction(&mut self, mode: &AnalysisPlotMode) {
        if self.analysis_interaction.as_ref().is_some_and(|current| Arc::ptr_eq(&current.0, &mode.0)) {
            return;
        }
        self.analysis_interaction = Some(mode.clone());
        self.analysis_mode_revision = None;
        self.sync_analysis_interaction();
    }

    pub(crate) fn sync_analysis_interaction(&mut self) -> bool {
        if let Some(mode) = &self.analysis_interaction {
            let (mode, revision) = mode.get();
            if self.analysis_mode_revision != Some(revision) {
                self.analysis_mode_revision = Some(revision);
                self.restore_cursor(None);
                self.set_interaction_mode((
                    mode == analysis_mode::Mode::Annotation,
                    mode == analysis_mode::Mode::Cursor,
                ));
                return true;
            }
        }
        false
    }

    pub(crate) fn share_diagnostic_export_focus(&mut self, focus: &PlotExportFocus) {
        self.diagnostic_export_focus = Some(focus.clone());
    }

    fn export_focus(&self) -> Option<&PlotExportFocus> {
        self.analysis_interaction.as_ref().map(|mode| &mode.1)
            .or(self.diagnostic_export_focus.as_ref())
    }

    pub(crate) fn choose_for_analysis(&self) {
        if let Some(focus) = self.export_focus() {
            focus.choose(Some(self.analysis_detached_id.map_or(
                AnalysisPlotTarget::Panel(self.id), AnalysisPlotTarget::Detached,
            )));
        }
    }

    fn apply_analysis_plot_action(&mut self, ctx: &egui::Context, action: analysis_mode::Action) {
        let Some(shared) = &self.analysis_interaction else { return };
        if shared.apply(action) {
            self.sync_analysis_interaction();
            repaint_plot_viewports(ctx);
        }
    }

    fn record_previous(&mut self, previous: vna_formats::project::AxisRanges, ranges: vna_formats::project::AxisRanges) {
        if previous != ranges {
            self.history.previous.push(previous);
            if self.history.previous.len() > vna_formats::project::VIEW_HISTORY_LIMIT {
                self.history.previous.remove(0);
            }
            self.history.next.clear();
        }
    }

    fn render_view_history(&mut self, ui: &mut egui::Ui) {
        if ui.add_enabled(!self.history.previous.is_empty(), egui::Button::new("上一视图")).clicked() {
            if let Some(ranges) = self.history.previous.pop() {
                self.history.next.push(self.ranges());
                self.restore_ranges(ranges);
            }
            ui.close_menu();
        }
        if ui.add_enabled(!self.history.next.is_empty(), egui::Button::new("下一视图")).clicked() {
            if let Some(ranges) = self.history.next.pop() {
                self.history.previous.push(self.ranges());
                self.restore_ranges(ranges);
            }
            ui.close_menu();
        }
    }

    fn pick_marker(&mut self, mode: MarkerPickMode) {
        self.marker_follows_cursor = false;
        self.marker_pick = if self.marker_pick == mode { MarkerPickMode::None } else { mode };
        self.annotation_pick = false;
    }

    pub(crate) fn clear_markers(&mut self) {
        self.marker_a = None;
        self.marker_b = None;
        self.marker_pick = MarkerPickMode::None;
        self.marker_follows_cursor = false;
        self.marker_drag = None;
    }

    fn drag_marker(
        &mut self, ui: &egui::Ui, plot: &egui::Response, transform: &PlotTransform,
        series: &[DisplaySeries], log_x: bool,
    ) -> bool {
        let primary = egui::PointerButton::Primary;
        if plot.drag_started_by(primary) {
            let frame = transform.frame();
            let press = ui.input(|input| input.pointer.press_origin()).filter(|press| frame.contains(*press));
            self.marker_drag = press.and_then(|press| {
                // B is drawn over A when both lines are at the same X.
                [self.marker_a, self.marker_b].into_iter().enumerate().rev()
                    .filter_map(|(index, marker)| {
                        let x = marker_x(marker?, log_x)?;
                        let pixel = transform.position_from_point_x(x);
                        let offset = pixel - press.x;
                        (offset.abs() <= 2. && (frame.left()..=frame.right()).contains(&pixel))
                            .then_some(MarkerDrag { index, offset })
                    })
                    .min_by(|a, b| a.offset.abs().total_cmp(&b.offset.abs()))
            });
        }
        let Some(drag) = self.marker_drag else { return false; };
        let stopped = plot.drag_stopped_by(primary);
        if plot.dragged_by(primary) || stopped {
            if let Some((curve, pointer)) =
                self.selected_curve(series).zip(ui.input(|input| input.pointer.latest_pos()))
            {
                let x = transform.value_from_position(pointer + egui::vec2(drag.offset, 0.)).x;
                let target = if log_x { 10_f64.powf(x) } else { x };
                let snapped = marker::snap_by_x(&curve.x, &curve.y, target);
                if let Some(point) = snapped.filter(|&point| marker_x(point, log_x).is_some()) {
                    *[&mut self.marker_a, &mut self.marker_b][drag.index] = Some(point);
                    ui.ctx().request_repaint();
                }
            }
        }
        if stopped || !ui.input(|input| input.pointer.primary_down()) {
            self.marker_drag = None;
        }
        true
    }

    pub(crate) fn cursor_mark_active(&self) -> bool {
        self.marker_follows_cursor
    }

    pub(crate) fn toggle_cursor_mark(
        &mut self, snapshot: &Snapshot, visible: &[bool], dark: bool, status: &mut Option<String>,
    ) {
        if self.marker_follows_cursor {
            self.clear_markers();
            *status = Some("上图标记已清除".into());
            return;
        }
        let series = self.series(snapshot, PlotSlot::Upper, visible, dark);
        let Some(curve) = self.selected_curve(&series.0) else {
            *status = Some("上图没有可标记的曲线".into());
            return;
        };
        let unit = self.axis_unit();
        let existing_x = self.cursor.map(|x| unit.display(x));
        let coordinates = if let Some(x) = existing_x {
            marker::snap_by_x(&curve.x, &curve.y, x)
        } else {
            curve.x.first().zip(curve.y.first()).map(|(&x, &y)| [x, y])
        };
        let Some([x, y]) = coordinates.filter(|[x, y]| x.is_finite() && y.is_finite()) else {
            *status = Some("上图没有可标记的数据点".into());
            return;
        };
        self.marker_pick = MarkerPickMode::None;
        self.marker_follows_cursor = true;
        self.marker_a = Some([x, y]);
        self.marker_b = Some([x, y]);
        if existing_x.is_none() && !self.annotation_pick {
            self.tracking = true;
            self.cursor = Some(unit.canonical(x));
            self.cursor_sample = Some((curve.key.clone(), 0));
            self.selected_curve = Some(curve.key.clone());
        }
        *status = Some("上图标记已设置".into());
    }

    fn series(&mut self, snapshot: &Snapshot, slot: PlotSlot, channels: &[bool], dark: bool) -> Arc<PlotSeries> {
        if let Some(frozen) = self.frozen_series.as_ref()
            .filter(|_| self.interpolation_steps.is_none() && !self.cleared && self.removed_curves.is_empty())
        {
            return Arc::clone(frozen);
        }
        let key = PlotKey {
            revision: self.mimo.as_ref().map_or(snapshot.revision, |_| 0),
            trace: self.trace, mode: self.value_mode, unit: self.axis_unit(),
            analysis_scale: self.analysis_scale,
            analysis_psd_from_time: self.workbench_psd_source(),
            workbench_coherence: self.uses_workbench_coherence(),
            log_subplots: self.log_subplots,
            analysis_channels: self.analysis_channels.clone(),
            integration: self.integration_index, channels: channels.to_vec(),
            channel_selection: self.channel_selection.clone(), x_channel: self.xy_channel,
            x_mode: self.xy_x_mode, channel_plane: self.channel_plane(), stored: self.show_vna_spectra,
            reference: self.vna_reference.clone(), correction: self.legacy_window_correction,
            original_units: self.legacy_display_units, vc: self.show_vc, dark,
            palette_revision: theme::trace_palette_revision(),
            cleared: self.cleared, interpolation_steps: self.interpolation_steps.clone(),
        };
        if let Some((cached, series)) = &self.cache {
            if *cached == key { return Arc::clone(series); }
            if self.source_delete_pending_replot {
                // Only a display change or a new plot replaces the already-rendered samples.
                let mut displayed = cached.clone();
                displayed.revision = key.revision;
                displayed.analysis_channels.clone_from(&key.analysis_channels);
                if displayed == key {
                    return Arc::clone(series);
                }
            }
        }
        self.source_delete_pending_replot = false;
        let mut series = if self.cleared {
            (Vec::new(), String::new(), String::new(), Vec::new())
        } else {
            self.series_with_held(snapshot, slot, channels, dark)
        };
        series.0.retain(|item| item.is_reference || !self.removed_curves.contains(&item.key));
        if let Some(steps) = self.interpolation_steps.as_ref().filter(|_| !self.cleared) {
            for item in series.0.iter_mut().filter(|item| !item.is_reference && !item.key.starts_with("held/")) {
                for step in steps.iter().filter(|step| step.applies_to(&item.key)) {
                    let label = step.psd_labels.get(&item.key).map_or(item.label.as_str(), String::as_str);
                    if let Ok((x, y)) = self.interpolate_curve_named(item, step.grid, step.log_y, label) {
                        (item.x, item.y) = (x, y);
                    }
                }
            }
        }
        let series = Arc::new(series);
        self.cache = Some((key, Arc::clone(&series)));
        series
    }

    pub(crate) fn install_mimo(&mut self, data: &Arc<PlotData>) {
        if self.mimo.as_ref().is_some_and(|current| Arc::ptr_eq(current, data)) {
            return;
        }
        let mode = data.options.mode;
        self.trace = match mode {
            ResultMode::Psd => TraceKind::Psd,
            ResultMode::Cumulative => TraceKind::Cumulative,
            ResultMode::Foundation => TraceKind::ThirdOctave,
            ResultMode::Time => TraceKind::Time,
        };
        self.title = mode.title();
        self.labels = PlotLabels::default();
        [self.log_x, self.log_y] = mode.axes().1;
        self.cleared = false;
        self.styles.clear();
        self.removed_curves.clear();
        self.reset_curve_view();
        self.mimo = Some(Arc::clone(data));
        self.cache = None;
        self.draw_cache = None;
        self.legend_samples = None;
    }

    pub(crate) fn new_workspace_result() -> Self {
        let mut panel = Self::new("ws-conversion", "换算图窗", TraceKind::Psd);
        panel.workspace_result_axis = true;
        panel.value_mode = ValueMode::PowerPerHz;
        panel
    }

    pub(crate) fn install_workspace_preview(
        &mut self, document: &Arc<vna_core::workspace::Document>, ids: &[u64], empty_trace: TraceKind,
    ) {
        if self.workspace_preview.as_ref().is_some_and(|(current, selection)| {
            Arc::ptr_eq(current, document) && selection == ids && (!ids.is_empty() || self.trace == empty_trace)
        }) {
            return;
        }
        let mut traces = ids.iter().filter_map(|id| document.curves.iter().find(|curve| curve.id == *id))
            .map(|curve| curve.trace);
        let trace = traces.next().unwrap_or(empty_trace);
        let mixed = traces.any(|other| is_time_trace(other) != is_time_trace(trace));
        let same_curves = self.workspace_preview.as_ref().is_some_and(|(previous, selection)| {
            selection == ids && ids.iter().all(|id| {
                let old = previous.curves.iter().find(|curve| curve.id == *id);
                let new = document.curves.iter().find(|curve| curve.id == *id);
                old.zip(new).is_some_and(|(old, new)| {
                    old.trace == new.trace && old.unit == new.unit && old.name == new.name
                })
            })
        });
        if !same_curves || self.trace != trace || self.workspace_axis_mixed != mixed {
            self.trace = trace;
            self.workspace_axis_mixed = mixed;
            self.log_x = !mixed && !is_time_trace(trace);
            self.log_y = self.log_x && matches!(trace, TraceKind::Psd | TraceKind::ThirdOctave);
            self.value_mode = match trace {
                TraceKind::Psd if self.workspace_result_axis => ValueMode::PowerPerHz,
                TraceKind::Frf => ValueMode::Db,
                _ => ValueMode::Linear,
            };
            self.cleared = false;
            self.labels = PlotLabels::default();
            self.styles.retain(|key, _| key.starts_with("held/"));
            self.removed_curves.retain(|key| key.starts_with("held/"));
            self.reset_curve_view();
        } else {
            self.interpolation_steps = None;
        }
        self.workspace_preview = Some((Arc::clone(document), ids.to_vec()));
        self.cache = None;
        self.draw_cache = None;
        self.legend_samples = None;
    }

    pub(crate) fn set_workspace_overlays(
        &mut self, sources: &[u64], display: MimoDisplay, time_psd: Option<&Arc<BTreeMap<u64, TimePsd>>>,
    ) {
        let same_psd = match (&self.workspace_time_psd, time_psd) {
            (Some(current), Some(next)) => Arc::ptr_eq(current, next),
            (None, None) => true,
            _ => false,
        };
        if self.workspace_source_ids != sources || self.workspace_reference_display != Some(display) || !same_psd {
            self.workspace_source_ids = sources.to_vec();
            self.workspace_reference_display = Some(display);
            self.workspace_time_psd = time_psd.cloned();
            self.cache = None;
            self.draw_cache = None;
            self.legend_samples = None;
        }
    }

    pub fn clear_curves(&mut self) {
        self.cleared = true;
        self.labels.title = None;
        self.label_editor = None;
        if self.foundation_plot {
            self.frozen_series = None;
        }
        self.overlays.clear();
        self.discard_held_curves();
        self.styles.clear();
        self.removed_curves.clear();
        self.cache = None;
        self.draw_cache = None;
        self.raster_cache = None;
        self.reset_curve_view();
    }

    fn discard_held_curves(&mut self) {
        if self.held_curves.is_empty() { return; }
        self.held_curves.clear();
        self.styles.retain(|key, _| !key.starts_with("held/"));
        self.removed_curves.retain(|key| !key.starts_with("held/"));
        self.cache = None;
    }

    pub fn replace_trace(&mut self, trace: TraceKind) {
        let mut replacement = Self::new(self.id, self.title, trace);
        replacement.appearance = self.appearance;
        replacement.analysis_scale = self.analysis_scale;
        replacement.analysis_psd_from_time = self.analysis_psd_from_time;
        replacement.analysis_channels = self.analysis_channels.clone();
        replacement.held_curves = std::mem::take(&mut self.held_curves);
        replacement.styles = std::mem::take(&mut self.styles);
        replacement.styles.retain(|key, _| key.starts_with("held/"));
        replacement.removed_curves = std::mem::take(&mut self.removed_curves);
        replacement.removed_curves.retain(|key| key.starts_with("held/"));
        replacement.set_interaction_mode(self.interaction_mode());
        replacement.analysis_interaction = self.analysis_interaction.clone();
        replacement.diagnostic_export_focus = self.diagnostic_export_focus.clone();
        replacement.analysis_detached_id = self.analysis_detached_id;
        replacement.analysis_mode_revision = self.analysis_mode_revision;
        replacement.allow_curve_removal = self.allow_curve_removal;
        replacement.detached = std::mem::take(&mut self.detached);
        *self = replacement;
    }

    pub fn before_replot(&mut self, keep_existing: bool, was_log: bool) -> vna_core::Result<()> {
        self.source_delete_pending_replot = false;
        self.labels = PlotLabels::default();
        self.removed_curves.retain(|key| key.starts_with("held/"));
        if !keep_existing {
            self.discard_held_curves();
        } else if !self.cleared && !was_log {
            self.capture_current_curves()?;
        }
        self.interpolation_steps = None;
        self.interpolation_draft = None;
        self.cache = None;
        Ok(())
    }

    pub(crate) fn retain_displayed_after_source_delete(&mut self) {
        self.source_delete_pending_replot = self.cache.is_some();
    }

    pub(crate) fn source_delete_pending_replot(&self) -> bool {
        self.source_delete_pending_replot
    }

    pub(crate) fn before_workspace_power_replot(&mut self, hold: bool, dark: bool) -> vna_core::Result<()> {
        let hold = hold && self.trace == TraceKind::Psd && self.workspace_preview.is_some();
        if hold && !self.cleared {
            self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        }
        self.before_replot(hold, false)
    }

    fn capture_current_curves(&mut self) -> vna_core::Result<()> {
        use vna_formats::project::{HELD_CURVES_LIMIT, HELD_POINTS_LIMIT};

        let Some((key, series)) = self.cache.take() else { return Ok(()); };
        let display = PowerDisplay { mode: key.mode, integration_index: if matches!(key.trace,
            TraceKind::Fft | TraceKind::Frf | TraceKind::CrossSpectrum) { key.integration } else { 1 }, ..Default::default() };
        let xy_axis = if key.channel_plane {
            series.3.get(key.x_channel).map(|name| (name.clone(), key.x_mode))
        } else {
            None
        };
        let incoming: Vec<_> = series.0.iter().filter(|curve| !curve.is_reference && !curve.key.starts_with("held/")
            && curve.x.len() >= 2 && !self.styles.get(&curve.key).is_some_and(|style| style.hidden)
            && curve.x.iter().zip(&curve.y).any(|(x, y)| x.is_finite() && y.is_finite())).collect();
        if self.held_curves.len() + incoming.len() > HELD_CURVES_LIMIT
            || self.held_curves.iter().map(|curve| curve.x.len()).sum::<usize>()
                + incoming.iter().map(|curve| curve.x.len()).sum::<usize>() > HELD_POINTS_LIMIT {
            return Err(vna_core::Error::Invalid("保持曲线已达上限，请关闭保持后重新绘图".into()));
        }
        let visible_held = series.0.iter().filter(|curve| curve.key.starts_with("held/")).count();
        let captures = incoming.into_iter().enumerate().map(|(offset, curve)| {
            let style = self.styles.get(&curve.key);
            let name = self.curve_label(curve).to_owned();
            let mut capture = Capture::from_display(key.trace, &display, name, visible_held + offset,
                curve.x.iter().map(|&x| key.unit.canonical(x)).collect(), &curve.y, xy_axis.clone())?;
            if let Some((document, _)) = &self.workspace_preview {
                capture.physical_unit = curve.key.strip_prefix("ws#").and_then(|id| id.parse::<u64>().ok())
                    .and_then(|id| document.curves.iter().find(|source| source.id == id))
                    .map(|source| source.unit.clone());
            }
            let style = style.cloned().map(|mut style| { style.alias.clear(); style });
            Ok((Arc::new(capture), style, &curve.key))
        }).collect::<vna_core::Result<Vec<_>>>()?;
        for (capture, style, key) in captures {
            if let Some(current) = self.styles.get_mut(key) { current.alias.clear(); }
            if let Some(style) = style { self.styles.insert(format!("held/{}", self.held_curves.len()), style); }
            self.held_curves.push(capture);
        }
        Ok(())
    }

    fn series_with_held(&self, snapshot: &Snapshot, slot: PlotSlot, channels: &[bool], dark: bool) -> PlotSeries {
        let (mut current, x_label, y_label, names) = collect_series(snapshot, self, slot, channels, dark);
        let log = snapshot.plot_log(slot);
        if self.held_curves.is_empty() || log.is_some() { return (current, x_label, y_label, names); }
        let unit = self.axis_unit();
        let xy_axis = self.overlay_axis(&names);
        let mut held: Vec<_> = self.held_curves.iter().enumerate().filter(|(_, curve)| {
            curve.trace == self.trace && curve.mode == self.value_mode
                && curve.integration_index == self.effective_integration() && curve.xy_axis == xy_axis
        }).map(|(index, capture)| {
            let mut curve = capture.curve();
            curve.x.iter_mut().for_each(|x| *x = unit.display(*x));
            DisplaySeries { key: format!("held/{index}"), label: capture.name.clone(), x: curve.x, y: curve.y,
                color: theme::trace_color(capture.color, dark), palette_slot: Some(capture.color),
                stroke: StrokeKind::Solid, width: 1.7, is_reference: false }
        }).collect();
        if !held.is_empty() {
            let mut used_slots = std::collections::HashSet::new();
            for capture in self.held_curves.iter().filter(|curve| {
                curve.trace == self.trace && curve.mode == self.value_mode
                    && curve.integration_index == self.effective_integration() && curve.xy_axis == xy_axis
            }) {
                used_slots.insert(capture.color);
            }
            let mut labels: BTreeSet<_> = held.iter().map(|curve| self.curve_label(curve).to_owned()).collect();
            for (index, curve) in current.iter_mut().filter(|curve| !curve.is_reference).enumerate() {
                curve.label = curve_names::unique_label(&curve.label, &labels);
                labels.insert(self.curve_label(curve).to_owned());
                let preferred = held.len() + index;
                let slot_idx = if used_slots.insert(preferred) {
                    preferred
                } else {
                    (0..).find(|candidate| used_slots.insert(*candidate)).unwrap_or(preferred)
                };
                curve.color = theme::trace_color(slot_idx, dark);
                curve.palette_slot = Some(slot_idx);
            }
        }
        held.extend(current);
        (held, x_label, y_label, names)
    }

    pub fn reset_curve_view(&mut self) {
        self.interpolation_steps = None;
        self.interpolation_draft = None;
        self.annotations.clear();
        self.selected_curve = None;
        self.curve_rename = None;
        self.restore_cursor(None);
        self.clear_markers();
        self.history = Default::default();
        self.restore_ranges([None, None]);
    }

    pub(crate) fn restore_cursor(&mut self, cursor: Option<f64>) {
        self.cursor = cursor;
        self.cursor_sample = None;
        self.recording_cursor = None;
        self.interpolated_cursor_curve = None;
    }

    fn cursor_y(&self, series: &[DisplaySeries], unit: XAxisUnit, canonical_x: f64) -> Option<f64> {
        if let Some((key, index)) = &self.cursor_sample {
            let curve = series.iter().find(|curve| curve.key == *key && !self.curve_hidden(curve))?;
            if let Some(sample) = &self.recording_cursor {
                return (sample.time == canonical_x).then_some(sample.value);
            }
            let x = unit.canonical(*curve.x.get(*index)?);
            if x != canonical_x { return None; }
            return curve.y.get(*index).copied().filter(|y| y.is_finite());
        }
        let key = self.interpolated_cursor_curve.as_deref()?;
        let curve = series.iter().find(|curve| curve.key == key && !self.curve_hidden(curve))?;
        curve.x.iter().zip(&curve.y).find_map(|(&x, &y)| {
            (unit.canonical(x) == canonical_x && y.is_finite()).then_some(y)
        })
    }

    pub(crate) fn cursor_for_project(&self) -> Option<f64> {
        if let Some(shared) = &self.analysis_interaction {
            let (mode, revision) = shared.get();
            if mode != analysis_mode::Mode::Cursor || self.analysis_mode_revision != Some(revision) {
                return None;
            }
        }
        self.cursor
    }

    pub(crate) fn selected_curve_key(&self) -> Option<&str> {
        self.selected_curve.as_deref()
    }

    fn style_for(&mut self, curve: &DisplaySeries) -> &mut CurveStyleOverride {
        let uses_frozen_palette = self.frozen_series.is_some() && curve.palette_slot.is_some();
        self.styles.entry(curve.key.clone()).or_insert_with(|| CurveStyleOverride {
            color: (!uses_frozen_palette).then_some(curve.color),
            width: curve.width,
            stroke: curve.stroke,
            ..Default::default()
        })
    }

    fn selected_curve<'a>(&self, series: &'a [DisplaySeries]) -> Option<&'a DisplaySeries> {
        let mut visible = series.iter().filter(|curve| !curve.is_reference && !self.curve_hidden(curve)
            && !self.removed_curves.contains(&curve.key));
        visible.clone().find(|curve| self.selected_curve.as_deref() == Some(curve.key.as_str()))
            .or_else(|| visible.next())
    }

    fn context_curve<'a>(&self, series: &'a [DisplaySeries]) -> Option<&'a DisplaySeries> {
        let mut visible = series.iter().filter(|curve| !self.curve_hidden(curve));
        visible.clone().find(|curve| self.selected_curve.as_deref() == Some(curve.key.as_str()))
            .or_else(|| visible.next())
    }

    fn curve_hidden(&self, curve: &DisplaySeries) -> bool {
        self.styles.get(&curve.key).is_some_and(|style| style.hidden)
    }

    fn remove_curve(&mut self, curve: &DisplaySeries, series: &[DisplaySeries]) {
        if curve.is_reference || self.removed_curves.len() >= MAX_WORKSPACE_CURVES {
            return;
        }
        self.removed_curves.insert(curve.key.clone());
        self.styles.remove(&curve.key);
        self.annotations.retain(|annotation| annotation.curve_key.as_deref() != Some(curve.key.as_str()));
        self.skip_unusable_selection(series);
        self.cache = None;
    }

    fn curve_label<'a>(&'a self, curve: &'a DisplaySeries) -> &'a str {
        self.styles.get(&curve.key).map(|style| style.alias.trim())
            .filter(|label| !label.is_empty()).unwrap_or(&curve.label)
    }

    fn rename_curve(&mut self, curve: &DisplaySeries, name: &str, series: &[DisplaySeries]) -> vna_core::Result<()> {
        let name = name.trim();
        if !vna_formats::project::valid_curve_label(name) {
            return Err(vna_core::Error::Invalid("请输入有效的非空图例名称".into()));
        }
        if name == self.curve_label(curve) {
            return Ok(());
        }
        if series.iter().any(|other| other.key != curve.key && self.curve_label(other) == name)
            || self.styles.iter().any(|(key, style)| *key != curve.key && style.alias == name) {
            return Err(vna_core::Error::Invalid(format!("图例名称“{name}”已存在")));
        }
        let style = self.style_for(curve);
        style.alias = if name == curve.label { String::new() } else { name.to_owned() };
        Ok(())
    }

    fn skip_unusable_selection(&mut self, series: &[DisplaySeries]) {
        self.selected_curve = self.selected_curve(series).map(|curve| curve.key.clone());
    }

    fn start_curve_rename(&mut self, curve: &DisplaySeries) {
        self.curve_rename = Some(CurveRename {
            key: curve.key.clone(), draft: self.curve_label(curve).to_owned(), error: None,
        });
    }

    fn interpolation_is_time(&self) -> bool {
        is_time_trace(self.trace)
    }

    fn interpolate_curve(&self, curve: &DisplaySeries, grid: PlotGrid, log_y: bool) -> vna_core::Result<(Vec<f64>, Vec<f64>)> {
        self.interpolate_curve_named(curve, grid, log_y, self.curve_label(curve))
    }

    fn synthesis_source(&self, key: &str) -> Option<&TimePsd> {
        if self.frozen_series.is_some() {
            return None;
        }
        if let Some(data) = &self.mimo {
            return data.curves.get(key.parse::<usize>().ok()?)?.time_psd();
        }
        let id = key.strip_prefix("ws#")?.parse().ok()?;
        self.workspace_time_psd.as_ref()?.get(&id)
    }

    fn interpolate_curve_named(
        &self, curve: &DisplaySeries, grid: PlotGrid, log_y: bool, seed_label: &str,
    ) -> vna_core::Result<(Vec<f64>, Vec<f64>)> {
        let frequency = matches!(grid, PlotGrid::Frequency { .. });
        if self.channel_plane() || traces::is_nyquist(self.trace, self.value_mode)
            || frequency == self.interpolation_is_time() {
            return Err(vna_core::Error::Invalid("当前横轴与插值方式不匹配".into()));
        }
        if let Some(resynthesized) = self.synthesis_source(&curve.key)
            .and_then(|psd| psd.resynthesize(seed_label, grid))
        {
            let mut curve = resynthesized?;
            let unit = self.axis_unit();
            curve.x.iter_mut().for_each(|x| *x = unit.display(*x));
            return Ok((curve.x, curve.y));
        }
        let unit = self.axis_unit();
        let source: Vec<_> = curve.x.iter().map(|&value| unit.canonical(value)).collect();
        let (mut x, y) = resample::interpolate_display(&source, &curve.y, grid, log_y)?;
        x.iter_mut().for_each(|value| *value = unit.display(*value));
        Ok((x, y))
    }

    fn apply_interpolation(&mut self, series: &[DisplaySeries], grid: PlotGrid) -> vna_core::Result<usize> {
        grid.validate()?;
        if matches!(grid, PlotGrid::Frequency { .. }) && !self.log_axes()[0] {
            return Err(vna_core::Error::Invalid("当前图窗不是频域曲线，无法按 Hz 插值".into()));
        }
        let mut count = 0;
        let mut curve_keys = BTreeSet::new();
        let mut psd_labels = BTreeMap::new();
        let log_y = self.log_axes()[1];
        let mut held = self.held_curves.clone();
        let mut first_error = None;
        for item in series.iter().filter(|item| !item.is_reference && !self.curve_hidden(item)) {
            let result = self.interpolate_curve(item, grid, log_y).and_then(|(mut x, y)| {
                if let Some(index) = item.key.strip_prefix("held/").and_then(|index| index.parse::<usize>().ok())
                    .filter(|&index| index < held.len())
                {
                    let unit = self.axis_unit();
                    x.iter_mut().for_each(|value| *value = unit.canonical(*value));
                    let source = held[index].as_ref();
                    let capture = Capture {
                        x, y: y.into_iter().map(Some).collect(), name: source.name.clone(),
                        xy_axis: source.xy_axis.clone(), trace: source.trace, mode: source.mode,
                        integration_index: source.integration_index, color: source.color,
                        physical_unit: source.physical_unit.clone(),
                    };
                    capture.validate()?;
                    held[index] = Arc::new(capture);
                } else {
                    if self.synthesis_source(&item.key).is_some() {
                        psd_labels.insert(item.key.clone(), self.curve_label(item).to_owned());
                    }
                    curve_keys.insert(item.key.clone());
                }
                Ok(())
            });
            match result {
                Ok(()) => count += 1,
                Err(error) if first_error.is_none() => first_error = Some(error),
                Err(_) => {}
            }
        }
        if count == 0 {
            return Err(first_error.unwrap_or_else(|| vna_core::Error::Invalid("当前图窗没有可插值曲线".into())));
        }
        if held.iter().map(|capture| capture.x.len()).sum::<usize>() > vna_formats::project::HELD_POINTS_LIMIT {
            return Err(vna_core::Error::Invalid("插值后的保持曲线超出点数上限，请增大步长或减少数据点数".into()));
        }
        if !curve_keys.is_empty() {
            Arc::make_mut(self.interpolation_steps.get_or_insert_with(Arc::default)).push(PlotInterpolation {
                grid, log_y, curve_keys: Some(curve_keys), psd_labels,
            });
        }
        if let Some((key, _)) = self.cursor_sample.take() {
            self.interpolated_cursor_curve = Some(key);
        }
        self.annotations.clear();
        self.restore_ranges([None, None]);
        self.held_curves = held;
        self.cache = None;
        Ok(count)
    }

    pub(crate) fn restore_interpolation(&mut self, view: &PlotView) {
        self.interpolation_steps = view.interpolation_steps.clone().or_else(|| {
            let last = view.interpolation?;
            let previous = view.previous_interpolations.iter().flat_map(|grids| grids.iter());
            Some(Arc::new(previous.copied().chain([last]).map(|grid| PlotInterpolation {
                grid, log_y: view.log_axes[1], curve_keys: None, psd_labels: BTreeMap::new(),
            }).collect()))
        });
    }

    pub(crate) fn save_interpolation(&self, view: &mut PlotView) {
        view.interpolation = None;
        view.previous_interpolations = None;
        view.interpolation_steps.clone_from(&self.interpolation_steps);
    }

    fn last_interpolation(&self) -> Option<PlotGrid> {
        self.interpolation_steps.as_ref()?.last().map(|step| step.grid)
    }

    pub(crate) fn interpolation_defaults(&self) -> InterpolationDefaults {
        self.analysis_interaction.as_ref().map_or(self.local_interpolation_defaults, |mode| {
            mode.0.lock().unwrap_or_else(|error| error.into_inner()).interpolation_defaults
        })
    }

    pub(crate) fn restore_interpolation_defaults(&mut self, saved: InterpolationDefaults) {
        self.update_interpolation_defaults(|defaults| defaults.restore(saved));
    }

    fn update_interpolation_defaults(&mut self, update: impl FnOnce(&mut InterpolationDefaults)) {
        if let Some(mode) = &self.analysis_interaction {
            update(&mut mode.0.lock().unwrap_or_else(|error| error.into_inner()).interpolation_defaults);
        } else {
            update(&mut self.local_interpolation_defaults);
        }
    }

    fn open_interpolation(&mut self, series: &[DisplaySeries]) {
        let time = self.interpolation_is_time();
        let unit = self.axis_unit();
        let curves = series.iter().filter(|item| !item.is_reference && !self.curve_hidden(item))
            .map(|curve| (curve.x.as_slice(), curve.y.as_slice()));
        self.interpolation_draft = Some(resample::suggest_display_grid(
            curves, time, self.interpolation_defaults(), |x| unit.canonical(x),
        ));
        self.interpolation_just_opened = true;
    }

    fn render_interpolation(&mut self, ctx: &egui::Context) -> Option<PlotGrid> {
        let mut grid = self.interpolation_draft?;
        let time = !matches!(grid, PlotGrid::Frequency { .. });
        if time != self.interpolation_is_time() {
            self.interpolation_draft = None;
            return None;
        }
        let mut open = true;
        let (mut accept, mut cancel) = (false, false);
        let id = egui::Id::new((self.id, "interpolation"));
        let popup_open = ctx.memory(|memory| memory.any_popup_open());
        let just_opened = std::mem::take(&mut self.interpolation_just_opened);
        let (enter, escape) = ctx.input(|input| (
            input.key_pressed(egui::Key::Enter), input.key_pressed(egui::Key::Escape),
        ));
        theme::modal_backdrop(ctx, id);
        let center = ctx.screen_rect().center();
        theme::dialog_window(ctx, if time { "时域曲线插值" } else { "曲线插值" })
            .id(id)
            .default_pos(center - egui::vec2(150., 60.))
            .max_width(340.)
            .movable(true)
            .open(&mut open).resizable(false)
            .show(ctx, |ui| {
                egui::Grid::new(id.with("fields")).show(ui, |ui| {
                    if let PlotGrid::Frequency { step_hz } = &mut grid {
                        ui.label("频率分辨率");
                        ui.add(interpolation_value(step_hz, " Hz"));
                        ui.end_row();
                    } else {
                        grid = render_time_interpolation(ui, id, grid);
                    }
                });
                ui.horizontal(|ui| {
                    accept = ui.button("确定").clicked();
                    cancel = ui.button("取消").clicked();
                });
            });
        let any_popup = popup_open || ctx.memory(|memory| memory.any_popup_open());
        let default_keys_enabled = !just_opened && !any_popup;
        let cancel = cancel || !open || (escape && default_keys_enabled);
        let accept = accept || (enter && default_keys_enabled);
        self.interpolation_draft = (!cancel && !accept).then_some(grid);
        if accept && !cancel && grid.validate().is_ok() {
            self.update_interpolation_defaults(|defaults| defaults.remember(grid));
        }
        (accept && !cancel).then_some(grid)
    }

    fn draw_points(&mut self, series: &Arc<PlotSeries>, logs: [bool; 2]) -> Arc<DrawPoints> {
        let area_fill = self.show_area_fill && matches!(self.trace, TraceKind::Psd | TraceKind::Autospectrum | TraceKind::Fft)
            || self.show_area_fill && self.trace == TraceKind::Frf && self.value_mode == ValueMode::Db && !logs[1];
        let raster = series.0.iter().map(|curve| curve.x.len()).sum::<usize>() > 65_536
            && !area_fill
            && !(self.foundation_plot && self.trace == TraceKind::ThirdOctave)
            && series.0.iter().all(|curve| {
                self.styles.get(&curve.key).map_or(curve.stroke, |style| style.stroke) == StrokeKind::Solid
            });
        if let Some((source, previous_logs, previous_raster, points)) = &self.draw_cache {
            if Arc::ptr_eq(source, series) && *previous_logs == logs && *previous_raster == raster {
                return Arc::clone(points);
            }
        }
        let points = Arc::new(if raster {
            DrawPoints::Raster(Arc::new(series.0.iter()
                .map(|curve| plot_lines::CurveBounds::new(&curve.x, &curve.y, logs)).collect()))
        } else {
            self.raster_cache = None;
            DrawPoints::Vector(series.0.iter().map(|curve| draw_segments(&curve.x, &curve.y, logs)).collect())
        });
        self.draw_cache = Some((Arc::clone(series), logs, raster, Arc::clone(&points)));
        points
    }

    fn series_extents(
        &mut self, series: &Arc<PlotSeries>, logs: [bool; 2], visible_x: analysis_range::Extent,
    ) -> [analysis_range::Extent; 2] {
        if !self.series_extents.as_ref().is_some_and(|(source, scales, range, _)| {
            Arc::ptr_eq(source, series) && *scales == logs && *range == visible_x
        }) {
            let extents = series.0.iter().map(|curve| {
                let y = curve.x.iter().zip(&curve.y)
                    .filter(|&(&x, _)| visible_x.map_or(true, |[lo, hi]| {
                        (!logs[0] || x > 0.) && (lo..=hi).contains(&x)
                    }))
                    .map(|(_, &y)| y);
                [analysis_range::extent(curve.x.iter().copied(), logs[0]), analysis_range::extent(y, logs[1])]
            }).collect();
            self.series_extents = Some((series.clone(), logs, visible_x, extents));
        }
        let mut combined = [None; 2];
        if let Some((_, _, _, extents)) = &self.series_extents {
            for (curve, extents) in series.0.iter().zip(extents) {
                if !self.curve_hidden(curve) {
                    combined = std::array::from_fn(|axis| analysis_range::merge(combined[axis], extents[axis]));
                }
            }
        }
        combined
    }

    fn legend_corner(
        &mut self, series: &Arc<PlotSeries>, logs: [bool; 2], bounds: &PlotBounds,
        channels: &[String], label_lengths: impl Iterator<Item = usize>,
    ) -> legend_placement::Corner {
        let fresh = self.legend_samples.as_ref().is_some_and(|(source, scales, _)| {
            Arc::ptr_eq(source, series) && *scales == logs
        });
        if !fresh {
            let samples = series.0.iter().map(|curve| legend_placement::samples(&curve.x, &curve.y, logs)).collect();
            self.legend_samples = Some((series.clone(), logs, samples));
        }
        let data = self.legend_samples.iter().flat_map(|(_, _, samples)| {
            series.0.iter().zip(samples).filter(|(curve, _)| !self.curve_hidden(curve))
                .flat_map(|(_, samples)| samples.iter().copied())
        });
        let unit = self.axis_unit();
        let overlays = self.visible_overlays(channels).flat_map(|overlay| {
            let mut curve = overlay.curve();
            curve.x.iter_mut().for_each(|value| *value = unit.display(*value));
            legend_placement::samples(&curve.x, &curve.y, logs)
        });
        legend_placement::least_occupied(data.chain(overlays), bounds.min(), bounds.max(), label_lengths)
    }

    fn overlay_axis(&self, channels: &[String]) -> Option<(String, ValueMode)> {
        if !self.channel_plane() { return None; }
        channels.get(self.xy_channel).map(|channel| (channel.clone(), self.xy_x_mode))
    }

    fn effective_integration(&self) -> usize {
        if self.supports_integration() { self.integration_index } else { 1 }
    }

    fn supports_integration(&self) -> bool {
        matches!(self.trace, TraceKind::Fft | TraceKind::Frf | TraceKind::CrossSpectrum)
    }

    fn visible_overlays<'a>(&'a self, channels: &[String]) -> impl Iterator<Item = &'a vna_core::overlays::Capture> {
        let axis = self.overlay_axis(channels);
        self.overlays.iter().filter(move |item| !self.cleared && self.show_overlays && item.trace == self.trace
            && item.mode == self.value_mode && item.integration_index == self.effective_integration()
            && item.xy_axis == axis)
    }

    pub(crate) fn smoke_report(&self, channels: &[String]) -> serde_json::Value {
        let series = self.frozen_series.as_ref().or_else(|| self.cache.as_ref().map(|(_, series)| series))
            .map(|series| &series.0);
        let visible = series.into_iter().flatten().filter(|item| {
            !item.is_reference && !self.styles.get(&item.key).is_some_and(|style| style.hidden)
        });
        let plane_preview = if self.channel_plane() {
            visible.clone().next().map(|item| {
                [&item.x[..item.x.len().min(4)], &item.y[..item.y.len().min(4)]]
            })
        } else {
            None
        };
        let rect_to_array = |rect: egui::Rect| [rect.left(), rect.top(), rect.right(), rect.bottom()];
        serde_json::json!({
            "value_mode": self.value_mode,
            "log_axes": self.log_axes(),
            "integration": self.integration_index,
            "x_channel": self.channel_plane().then(|| channels.get(self.xy_channel)).flatten(),
            "plane_x_mode": self.channel_plane().then_some(self.xy_x_mode),
            "plane_preview": plane_preview,
            "x_unit": self.axis_unit(),
            "tracking": self.tracking,
            "appearance": self.appearance,
            "cursor": self.cursor,
            "ranges": transform_ranges(self.ranges(), self.log_axes(), false),
            "drawn_ranges": self.last_bounds.and_then(|bounds| transform_ranges(bounds, self.log_axes(), false)),
            "history_counts": [self.history.previous.len(), self.history.next.len()],
            "uses_vna_spectra": self.show_vna_spectra,
            "vna_reference": self.vna_reference,
            "window_correction": self.legacy_window_correction,
            "curve_styles": self.styles.len(),
            "cleared": self.cleared,
            "interpolation": self.last_interpolation(),
            "held_curves": self.held_curves.len(),
            "overlays": self.overlays.len(),
            "visible_overlays": self.visible_overlays(channels).count(),
            "vc": vna_core::vc::LEVELS.into_iter().zip(self.show_vc)
                .filter_map(|(level, enabled)| enabled.then_some(level)).collect::<Vec<_>>(),
            "annotation_count": self.annotations.len(),
            "series_labels": visible.clone().map(|item| self.curve_label(item)).collect::<Vec<_>>(),
            "series_points": visible.map(|item| item.x.len()).collect::<Vec<_>>(),
            "plot_rect": self.painted_plot.map(|(rect, _)| rect_to_array(rect)),
            "data_rect": self.data_rect.map(rect_to_array),
        })
    }

    #[cfg(test)]
    pub(crate) fn drawn_bounds(&self) -> vna_formats::project::AxisRanges {
        self.last_bounds.unwrap_or_default()
    }

    pub fn restore_styles(&mut self, view: &vna_formats::project::PlotView, dark: bool) {
        use vna_formats::project::StrokePattern;
        self.removed_curves.clone_from(&view.removed_curves);
        self.cache = None;
        for (key, style) in &view.curve_styles {
            let entry = self.styles.entry(key.clone()).or_default();
            entry.color = Some(style.color_rgba.map_or_else(
                || theme::trace_color(style.palette_index as usize, dark),
                |[r, g, b, a]| Color32::from_rgba_unmultiplied(r, g, b, a),
            ));
            entry.width = style.width_hundredths.map_or(f32::from(style.width), |value| f32::from(value) / 100.);
            entry.stroke = match style.pattern {
                StrokePattern::Solid => StrokeKind::Solid,
                StrokePattern::Dash => StrokeKind::Dashed,
                StrokePattern::Dot => StrokeKind::Dotted,
            };
        }
        for (key, label) in &view.curve_presentation {
            let entry = self.styles.entry(key.clone()).or_default();
            entry.alias = label.label.clone().unwrap_or_default();
            entry.hidden = label.hidden;
        }
    }

    pub fn save_styles(&self, view: &mut vna_formats::project::PlotView) {
        use vna_formats::project::{CurvePresentation, CurveStyle, StrokePattern};
        view.curve_styles.clear();
        view.curve_presentation.clear();
        view.removed_curves.clone_from(&self.removed_curves);
        for (key, style) in &self.styles {
            let label = style.alias.trim();
            let pattern = match style.stroke {
                StrokeKind::Solid => StrokePattern::Solid,
                StrokeKind::Dashed => StrokePattern::Dash,
                StrokeKind::Dotted => StrokePattern::Dot,
            };
            view.curve_styles.insert(key.clone(), CurveStyle {
                palette_index: 0,
                width: style.width.round().clamp(1., 4.) as u8,
                pattern,
                color_rgba: style.color.map(|color| color.to_srgba_unmultiplied()),
                width_hundredths: Some((style.width.clamp(0.5, 5.) * 100.).round() as u16),
            });
            if style.hidden || !label.is_empty() {
                view.curve_presentation.insert(key.clone(), CurvePresentation {
                    label: (!label.is_empty()).then(|| label.to_owned()),
                    hidden: style.hidden,
                });
            }
        }
    }
}

pub fn transform_ranges(
    ranges: vna_formats::project::AxisRanges, logarithmic: [bool; 2], to_axis: bool,
) -> Option<vna_formats::project::AxisRanges> {
    let mut converted = ranges;
    for (range, log) in converted.iter_mut().zip(logarithmic) {
        if let Some(values) = range {
            if log {
                for value in values.iter_mut() {
                    *value = if to_axis { value.log10() } else { 10_f64.powf(*value) };
                }
            }
            if !values.iter().all(|value| value.is_finite()) || values[0] >= values[1] {
                return None;
            }
        }
    }
    Some(converted)
}

#[derive(Clone)]
pub struct DisplaySeries {
    pub key: String,
    pub label: String,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    pub color: Color32,
    pub(crate) palette_slot: Option<usize>,
    pub stroke: StrokeKind,
    pub width: f32,
    pub is_reference: bool,
}

fn curve_color(panel: &PlotPanelState, curve: &DisplaySeries, dark: bool) -> Color32 {
    panel.styles.get(&curve.key).and_then(|style| style.color).unwrap_or_else(|| {
        if panel.frozen_series.is_some() {
            if let Some(slot) = curve.palette_slot {
                return theme::trace_color(slot, dark);
            }
        }
        curve.color
    })
}

fn trace_stroke(panel: &PlotPanelState, curve: &DisplaySeries, dark: bool) -> egui::Stroke {
    let style = panel.styles.get(&curve.key);
    let color = curve_color(panel, curve, dark);
    let width = style.map_or(curve.width, |item| item.width);
    if curve.is_reference {
        return egui::Stroke::new(width, color);
    }
    let is_hovered = panel.hovered_legend_curve.as_deref() == Some(curve.key.as_str());
    let width = if is_hovered { width + 0.25 } else { width };
    let alpha = if is_hovered { 255 } else { TRACE_CURVE_ALPHA };
    let color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
    egui::Stroke::new(width, color)
}

pub fn format_eng(v: f64) -> String {
    if !v.is_finite() {
        return "NaN".into();
    }
    let a = v.abs();
    if a == 0.0 {
        "0".into()
    } else if !(1e-3..1e5).contains(&a) {
        format!("{v:.3e}")
    } else if a >= 100.0 {
        format!("{v:.2}")
    } else if a >= 1.0 {
        format!("{v:.3}")
    } else {
        format!("{v:.4}")
    }
}

/// Preserve every valid sample in order and split the line at missing or unplottable values.
pub fn draw_segments(x: &[f64], y: &[f64], logs: [bool; 2]) -> Vec<Vec<[f64; 2]>> {
    let mut segments = Vec::new();
    let mut run = Vec::new();
    for (&x, &y) in x.iter().zip(y) {
        if let Some(point) = plot_lines::project([x, y], logs) {
            run.push(point);
        } else if !run.is_empty() {
            segments.push(std::mem::take(&mut run));
        }
    }
    if !run.is_empty() {
        segments.push(run);
    }
    segments
}

fn workspace_curve_series(curve: &WorkspaceCurve, panel: &PlotPanelState, color: Color32) -> DisplaySeries {
    workspace_series_scaled(curve, panel, color, 1.)
}

fn workspace_series_scaled(curve: &WorkspaceCurve, panel: &PlotPanelState, color: Color32, gain: f64) -> DisplaySeries {
    workspace_series_with_storage(curve, panel, color, gain, panel.show_vna_spectra)
}

fn workspace_series_with_storage(curve: &WorkspaceCurve, panel: &PlotPanelState, color: Color32, gain: f64,
    stored: bool) -> DisplaySeries {
    let display = PowerDisplay {
        mode: panel.value_mode,
        integration_index: panel.integration_index,
        ..Default::default()
    };
    let x_unit = panel.axis_unit();
    let key = format!("ws#{}", curve.id);
    let (mut data, unit) = if stored {
        (
            vna_ui::plot_data::stored_curve_scaled(curve, &display, panel.legacy_window_correction, panel.legacy_display_units, gain),
            vna_ui::plot_data::archived_unit(curve, panel.legacy_display_units),
        )
    } else {
        (vna_ui::plot_data::workspace_curve_scaled(curve, &display, gain), curve.unit.as_str())
    };
    if !traces::is_xy_plane(curve.trace, panel.value_mode) {
        data.x.iter_mut().for_each(|x| *x = x_unit.display(*x));
    }
    DisplaySeries {
        key,
        label: if unit.is_empty() || curve.name.ends_with(&format!("[{unit}]")) {
            curve.name.clone()
        } else {
            format!("{} [{unit}]", curve.name)
        },
        x: data.x,
        y: data.y,
        color,
        palette_slot: None,
        stroke: StrokeKind::Solid,
        width: TRACE_CURVE_WIDTH,
        is_reference: false,
    }
}

pub fn has_vna_spectra(snapshot: &Snapshot) -> bool {
    snapshot.datasets.iter().any(|entry| Some(entry.id) == snapshot.active_dataset
        && (entry.recorded_vna.is_some() || !entry.vna_curves.is_empty()))
}

pub(crate) fn channels_for_plot<'a>(snapshot: &'a Snapshot, panel: &PlotPanelState) -> &'a [String] {
    if panel.show_vna_spectra && archived_trace(panel.trace) {
        if let Some(entry) = snapshot.datasets.iter().find(|entry| Some(entry.id) == snapshot.active_dataset) {
            return entry.archived_channels();
        }
    }
    &snapshot.channels
}

fn archived_trace(trace: TraceKind) -> bool {
    matches!(trace, TraceKind::Psd | TraceKind::Autospectrum | TraceKind::Fft | TraceKind::Frf
        | TraceKind::Coherence | TraceKind::CrossSpectrum | TraceKind::AutoCorrelation
        | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse)
}

impl PlotPanelState {
    pub(crate) fn host_log() -> Self {
        let mut panel = Self::new("host-log", "日志 / 传感器", TraceKind::Time);
        panel.host_log = true;
        panel.labels.title = Some(panel.title.to_owned());
        panel
    }

    pub(crate) fn host_frequency() -> Self {
        let mut panel = Self::new("host-frequency", "频率响应", TraceKind::Frf);
        panel.labels.title = Some(panel.title.to_owned());
        panel
    }

    pub(crate) fn update_diagnostic_curves(
        &mut self, curves: Vec<DisplaySeries>, axes: [&str; 2], point_series: &'static str,
    ) {
        let [x, y] = axes;
        self.frozen_series = Some(Arc::new((curves, x.into(), y.into(), Vec::new())));
        self.diagnostic_points = Some(point_series);
        self.cache = None;
        self.draw_cache = None;
        self.legend_samples = None;
        self.series_extents = None;
    }

    pub(crate) fn set_diagnostic_frequency(&mut self, frequency: Option<f64>) {
        self.diagnostic_frequency = frequency.filter(|x| x.is_finite() && *x > 0.);
    }

    pub(crate) fn set_host_frequency_series(
        &mut self, incoming: Vec<DisplaySeries>, axes: [String; 2], title: String,
        subplots: bool, hold: bool, dark: bool,
    ) -> vna_core::Result<()> {
        self.set_diagnostic_series(incoming, axes, title, [true, false], subplots, hold, dark)
    }

    pub(crate) fn set_diagnostic_series(
        &mut self, incoming: Vec<DisplaySeries>, axes: [String; 2], title: String,
        logs: [bool; 2], subplots: bool, hold: bool, dark: bool,
    ) -> vna_core::Result<()> {
        use vna_formats::project::{HELD_CURVES_LIMIT, HELD_POINTS_LIMIT};

        let previous = self.frozen_series.as_deref().filter(|_| hold && !self.cleared);
        let prior = previous.into_iter().flat_map(|series| &series.0);
        let point_count = prior.clone().chain(&incoming).map(|curve| curve.x.len()).sum::<usize>();
        if (hold && prior.clone().count() + incoming.len() > HELD_CURVES_LIMIT) || point_count > HELD_POINTS_LIMIT {
            return Err(vna_core::Error::Invalid("频响绘图达到曲线或点数上限，请减少选中的文件或关闭保持曲线".into()));
        }
        let mut series: Vec<_> = prior.filter(|curve| {
            !self.curve_hidden(curve) && !self.removed_curves.contains(&curve.key)
        }).cloned().collect();
        let mut names = series.iter().map(|curve| curve.label.clone()).collect::<BTreeSet<_>>();
        for mut curve in incoming {
            if names.contains(&curve.label) {
                let base = &curve.label;
                if let Some(name) = (2..).map(|index| format!("{base} ({index})")).find(|name| !names.contains(name)) {
                    curve.label = name;
                }
            }
            names.insert(curve.label.clone());
            series.push(curve);
        }
        let mut used_colors = std::collections::HashSet::new();
        for (index, curve) in series.iter_mut().enumerate() {
            curve.key = format!("host-frequency/{index}");
            let preferred = if self.diagnostic_export_focus.is_some() {
                theme::trace_color_index(&curve.label)
            } else {
                index
            };
            let color_index = if used_colors.insert(preferred) {
                preferred
            } else {
                (0..).find(|candidate| used_colors.insert(*candidate)).unwrap_or(index)
            };
            curve.color = theme::trace_color(color_index, dark);
            curve.palette_slot = (!curve.is_reference).then_some(color_index);
            curve.width = TRACE_CURVE_WIDTH;
        }
        let [x, mut y] = axes;
        if subplots {
            let count = series.len();
            for (index, curve) in series.iter_mut().enumerate() {
                crate::log_subplot::scale_band(&mut curve.y, (count - index) as f64 - 0.5);
            }
            y = "Subplots".into();
        }
        self.frozen_series = Some(Arc::new((series, x, y, Vec::new())));
        self.styles.clear();
        self.removed_curves.clear();
        self.reset_curve_view();
        self.labels = PlotLabels { title: Some(title), ..Default::default() };
        self.log_x = logs[0];
        self.log_y = logs[1] && !subplots;
        self.log_subplots = subplots;
        self.cleared = false;
        self.cache = None;
        self.draw_cache = None;
        self.legend_samples = None;
        Ok(())
    }

    fn uses_workbench_coherence(&self) -> bool {
        self.trace == TraceKind::Coherence
            && self.analysis_psd_from_time.is_some()
            && !self.show_vna_spectra
            && !self.legacy_display_units
    }

    fn workbench_psd_source(&self) -> Option<bool> {
        if !self.legacy_display_units && matches!(self.trace, TraceKind::Psd | TraceKind::Cumulative) {
            self.analysis_psd_from_time
        } else {
            None
        }
    }
}

pub(crate) fn channel_label<'a>(snapshot: &'a Snapshot, name: &'a str) -> &'a str {
    snapshot.session.ai_channels.iter().find(|channel| channel.name == name)
        .map_or(name, vna_core::ChannelConfig::display_name)
}

fn strip_unit_suffix(raw: &str) -> std::borrow::Cow<'_, str> {
    let (head, tail) = match raw.rfind('#') {
        Some(pos) if pos + 1 < raw.len() && raw[pos + 1..].chars().all(|c| c.is_ascii_digit()) => {
            (&raw[..pos], &raw[pos..])
        }
        _ => (raw, ""),
    };
    if let Some(open) = head.rfind(" [") {
        if head.ends_with(']') {
            let trimmed = head[..open].trim_end();
            return if tail.is_empty() {
                std::borrow::Cow::Borrowed(trimmed)
            } else {
                std::borrow::Cow::Owned(format!("{trimmed}{tail}"))
            };
        }
    }
    std::borrow::Cow::Borrowed(raw)
}

fn normalize_channel_legend_name(raw: &str) -> std::borrow::Cow<'_, str> {
    let stripped = strip_unit_suffix(raw);
    let s = stripped.trim();
    let lower = s.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("ch") {
        let num = rest.trim();
        if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
            return std::borrow::Cow::Owned(format!("ch{num}"));
        }
    }
    let tail = lower.rsplit('/').next().unwrap_or(&lower);
    if let Some(rest) = tail.strip_prefix("ai") {
        if let Ok(idx) = rest.parse::<usize>() {
            return std::borrow::Cow::Owned(format!("ch{}", idx + 1));
        }
    }
    stripped
}

fn curve_legend_label(
    styles: &BTreeMap<String, CurveStyleOverride>,
    snapshot: &Snapshot,
    curve: &DisplaySeries,
    acquisition: bool,
) -> String {
    if let Some(alias) = styles.get(&curve.key).map(|s| s.alias.trim()).filter(|a| !a.is_empty()) {
        return alias.to_owned();
    }
    let raw = if acquisition {
        acquisition_series_channel(snapshot, curve)
            .map_or(curve.label.as_str(), |name| channel_label(snapshot, name))
    } else {
        curve.label.as_str()
    };
    normalize_channel_legend_name(raw).into_owned()
}

impl PlotPanelState {
    fn legend_display_label(&self, snapshot: &Snapshot, curve: &DisplaySeries, acquisition: bool) -> String {
        curve_legend_label(&self.styles, snapshot, curve, acquisition)
    }
}

pub fn collect_series(
    snapshot: &Snapshot,
    panel: &PlotPanelState,
    slot: PlotSlot,
    visible_channels: &[bool],
    dark: bool,
) -> (Vec<DisplaySeries>, String, String, Vec<String>) {
    if let Some(frozen) = &panel.frozen_series {
        return frozen.as_ref().clone();
    }
    if panel.host_log {
        let mut used_colors = BTreeSet::new();
        let palette_len = theme::LIGHT_TRACE_COLORS.len();
        let mut series: Vec<_> = snapshot.log_page.iter().flat_map(|plot| &plot.curves).enumerate()
            .map(|(index, curve)| {
                let preferred = theme::trace_color_index(&curve.data.name) % palette_len;
                let color = if used_colors.insert(preferred) {
                    preferred
                } else {
                    (0..).find(|candidate| used_colors.insert(*candidate)).unwrap_or(index)
                };
                let mut series = workspace_curve_series(&curve.data, panel, theme::trace_color(color, dark));
                series.palette_slot = Some(color);
                series.key = index.to_string();
                series.label.clone_from(&curve.data.name);
                series.x.clone_from_slice(curve.data.data.axis());
                series
            }).filter(|curve| curve.x.iter().zip(&curve.y).any(|(x, y)| x.is_finite() && y.is_finite())).collect();
        let mut label = series.first().map_or_else(|| "数值".into(), |curve| curve.label.clone());
        if panel.log_subplots {
            let count = series.len();
            for (index, item) in series.iter_mut().enumerate() {
                crate::log_subplot::scale_band(&mut item.y, (count - index) as f64 - 0.5);
            }
            label = "Subplots".into();
        }
        return (series, "样本序号".into(), label, Vec::new());
    }
    if let Some((document, ids)) = &panel.workspace_preview {
        let curves: Vec<_> = ids.iter().filter_map(|id| document.curves.iter().find(|curve| curve.id == *id)).collect();
        let common_unit = curves.first().map_or("", |curve| curve.unit.as_str());
        let sources: Vec<_> = panel.workspace_source_ids.iter()
            .filter_map(|id| document.curves.iter().find(|curve| curve.id == *id)).collect();
        let mixed_units = curves.iter().chain(&sources).any(|curve| curve.unit != common_unit);
        let y_label = if panel.trace == TraceKind::Frf && panel.value_mode == ValueMode::Db {
            "Trans (dB)"
        } else if !mixed_units {
            if common_unit.is_empty() { "幅值" } else { common_unit }
        } else {
            "按图例所列单位"
        };
        let x_label = if panel.workspace_axis_mixed {
            "横轴"
        } else if panel.interpolation_is_time() {
            "Time (s)"
        } else if panel.trace == TraceKind::ThirdOctave {
            "Third-octave center frequency (Hz)"
        } else {
            "Frequency (Hz)"
        };
        let make_series = |curve: &WorkspaceCurve, index| {
            let mut item = workspace_curve_series(curve, panel, theme::trace_color(index, dark));
            item.palette_slot = Some(index);
            if panel.workspace_result_axis && !mixed_units {
                item.label.clone_from(&curve.name);
            }
            if curve.trace == TraceKind::Time && !curve.name.ends_with(" | PSD合成")
                && curve.provenance.metadata.get("synthetic").is_some_and(|value| value == true) {
                item.label.push_str(" | PSD合成");
            }
            item
        };
        let mut series: Vec<_> = curves.into_iter().enumerate().map(|(index, curve)| make_series(curve, index)).collect();
        for curve in sources {
            let mut item = make_series(curve, series.len());
            item.stroke = StrokeKind::Dashed;
            item.width = 1.15;
            series.push(item);
        }
        if let Some(display) = panel.workspace_reference_display {
            append_workspace_vc(&mut series, panel, display);
        }
        return (series, x_label.into(), y_label.into(), Vec::new());
    }
    if let Some(data) = &panel.mimo {
        let palette = Palette::of(dark);
        let x_unit = panel.axis_unit();
        let unit = data.curves.first().map_or("", |curve| curve.unit.as_str());
        let mixed = data.curves.iter().any(|curve| curve.unit != unit);
        let series = data.curves.iter().enumerate().map(|(index, curve)| DisplaySeries {
            key: index.to_string(),
            label: if mixed { format!("{} [{}]", curve.label, curve.unit) } else { curve.label.clone() },
            x: curve.data.x.iter().map(|&value| x_unit.display(value)).collect(),
            y: curve.data.y.clone(),
            color: if curve.reference { palette.warning } else { theme::trace_color(index, dark) },
            palette_slot: (!curve.reference).then_some(index),
            stroke: if curve.reference { StrokeKind::Dashed } else { StrokeKind::Solid },
            width: TRACE_CURVE_WIDTH,
            is_reference: false,
        }).collect();
        let y_label = if mixed { "按图例所列单位" } else { unit };
        let x_label = x_unit.symbol().unwrap_or(data.options.mode.axes().0);
        return (series, x_label.into(), y_label.into(), Vec::new());
    }
    let active = snapshot.datasets.iter().find(|entry| Some(entry.id) == snapshot.active_dataset);
    let assigned = snapshot.plot_curves(slot);
    let workspace_override = (!panel.show_vna_spectra || panel.workbench_psd_source().is_some())
        && assigned.iter().any(|id| {
        snapshot.workspace.curves.iter().any(|curve| {
            curve.id == *id && curve.trace == panel.trace
                && !active.is_some_and(|entry| entry.owns_archive_curve(curve))
        })
    });
    if let Some(keys) = panel.analysis_channels.as_deref().filter(|_| {
        snapshot.plot_log(slot).is_none() && !workspace_override
    }) {
        let rows = crate::analysis_series::rows(&snapshot.datasets);
        if panel.trace == TraceKind::Frf {
            if let Some(transfer) = selected_transfer_series(snapshot, panel, keys, &rows, dark) {
                return transfer;
            }
        }
        let chosen = keys.iter().collect::<std::collections::HashSet<_>>();
        let selected_order: Vec<&crate::analysis_series::Row> = rows
            .iter()
            .filter(|row| chosen.contains(&row.key))
            .collect();
        let mut combined = (Vec::new(), String::new(), String::new(), channels_for_plot(snapshot, panel).to_vec());
        let mut fallback_color_index = 0;
        let mut used_slots = std::collections::HashSet::new();
        for entry in &snapshot.datasets {
            let labels: BTreeMap<_, _> = rows.iter()
                .filter(|row| row.key.dataset == entry.id && chosen.contains(&row.key))
                .map(|row| (row.key.channel.as_str(), row.label.as_str())).collect();
            if labels.is_empty() { continue; }
            let (curves, x, y, _) = collect_source_series(snapshot, panel, slot, visible_channels, dark, Some((entry, &labels)));
            if combined.0.is_empty() {
                combined.1 = x;
                combined.2 = y;
            }
            for mut curve in curves {
                if curve.is_reference && combined.0.iter().any(|previous: &DisplaySeries| previous.key == curve.key) {
                    continue;
                }
                if !curve.is_reference {
                    let channel_name = curve.key.strip_prefix("ch/")
                        .or_else(|| curve.key.strip_prefix("xy/"))
                        .or_else(|| {
                            curve.key.strip_prefix("ws#")
                                .and_then(|id| id.parse::<u64>().ok())
                                .and_then(|id| snapshot.workspace.curves.iter().find(|c| c.id == id))
                                .and_then(|c| c.provenance.metadata.get("vna_channel"))
                                .and_then(serde_json::Value::as_str)
                        });
                    let preferred = channel_name
                        .and_then(|ch| {
                            selected_order.iter().position(|row| row.key.dataset == entry.id && row.key.channel == ch)
                        })
                        .unwrap_or(fallback_color_index);
                    let slot_idx = if used_slots.insert(preferred) {
                        preferred
                    } else {
                        (0..).find(|candidate| used_slots.insert(*candidate)).unwrap_or(fallback_color_index)
                    };
                    curve.key = format!("data#{}/{}", entry.id, curve.key);
                    curve.color = theme::trace_color(slot_idx, dark);
                    curve.palette_slot = Some(slot_idx);
                    fallback_color_index += 1;
                }
                combined.0.push(curve);
            }
        }
        return combined;
    }
    collect_source_series(snapshot, panel, slot, visible_channels, dark, None)
}

fn is_time_trace(trace: TraceKind) -> bool {
    matches!(trace, TraceKind::Time | TraceKind::ImpulseResponse |
        TraceKind::AutoCorrelation | TraceKind::CrossCorrelation)
}

fn selected_transfer_series(
    snapshot: &Snapshot, panel: &PlotPanelState, keys: &[AnalysisChannelKey],
    rows: &[crate::analysis_series::Row], dark: bool,
) -> Option<PlotSeries> {
    let input = snapshot.selected_transfer_input(keys)?;
    let (x_label, y_label) = match panel.value_mode {
        ValueMode::Nyquist => ("实部 (Real)", "虚部 (Imag)"),
        mode => {
            let unit = match mode {
                ValueMode::Db | ValueMode::DbPerSqrtHz => "幅值 (dB)",
                ValueMode::Phase | ValueMode::PhaseU => "相位 (°)",
                _ => "幅值",
            };
            (panel.axis_unit().symbol().unwrap_or("频率 (Hz)"), unit)
        }
    };
    let series = |curves| (curves, x_label.into(), y_label.into(), channels_for_plot(snapshot, panel).to_vec());
    let Some(result) = snapshot.selected_transfer(&input) else {
        // Keep the current FRF slot empty until the selected pair has either succeeded or fallen back.
        return Some(series(Vec::new()));
    };
    let spectrum = result?;
    let [reference, response] = &spectrum.keys;
    if panel.channel_selection.as_ref().is_some_and(|names| !names.contains(&response.channel)) { return None; }
    let label = |key: &AnalysisChannelKey| rows.iter().find(|row| row.key == *key).map(|row| row.label.as_str());
    let label = format!("{} / {}", label(response)?, label(reference)?);
    let chosen: std::collections::HashSet<_> = keys.iter().collect();
    let response_slot = rows
        .iter()
        .filter(|row| chosen.contains(&row.key))
        .position(|row| &row.key == response)
        .unwrap_or(0);
    let display = PowerDisplay { mode: panel.value_mode, integration_index: panel.integration_index, ..Default::default() };
    let samples = spectrum.values.iter().map(|sample| *sample * panel.analysis_scale).collect::<Vec<_>>();
    let vna_core::ground::RealCurve { mut x, y } =
        traces::spectral_curve(TraceKind::Frf, &spectrum.frequencies, &samples, &display);
    if !traces::is_nyquist(TraceKind::Frf, panel.value_mode) {
        x.iter_mut().for_each(|value| *value = panel.axis_unit().display(*value));
    }
    let key = format!("paired/{}/{}->{}/{}", reference.dataset, reference.channel, response.dataset, response.channel);
    Some(series(vec![DisplaySeries { key, label, x, y, color: theme::trace_color(response_slot, dark),
        palette_slot: Some(response_slot), stroke: StrokeKind::Solid,
        width: TRACE_CURVE_WIDTH, is_reference: false }]))
}

fn collect_source_series(
    snapshot: &Snapshot, panel: &PlotPanelState, slot: PlotSlot, visible_channels: &[bool], dark: bool,
    source: Option<(&DatasetEntry, &BTreeMap<&str, &str>)>,
) -> PlotSeries {
    let mut series = Vec::new();
    let mut available_channels = Vec::new();
    let x_unit = panel.axis_unit();
    let entry = source.map(|(entry, _)| entry)
        .or_else(|| snapshot.datasets.iter().find(|entry| Some(entry.id) == snapshot.active_dataset));
    let workbench_psd = panel.workbench_psd_source();
    let workbench_coherence = panel.uses_workbench_coherence();
    let workbench_transfer = panel.trace == TraceKind::Frf
        && panel.analysis_psd_from_time.is_some()
        && !panel.show_vna_spectra
        && !panel.legacy_display_units
        && panel.value_mode == ValueMode::Db
        && traces::integration_order(panel.integration_index) == 0;
    let selected_archive = panel.trace == TraceKind::Frf
        && source.is_some_and(|(entry, _)| snapshot.has_archived_transfer(entry));
    let stored = workbench_psd.is_none() && !workbench_coherence && (panel.show_vna_spectra || selected_archive
        || source.is_some_and(|(entry, _)| entry.analysis.is_none()));
    let plot_channels = source.map_or_else(|| channels_for_plot(snapshot, panel), |(entry, _)| {
        if stored && archived_trace(panel.trace) { entry.archived_channels() } else { &entry.dataset.channel_names }
    });
    let source_channels = source.map_or(snapshot.channels.as_slice(), |(entry, _)| &entry.dataset.channel_names);
    let label_for = |name: &str| -> String {
        if let Some((entry, labels)) = source {
            labels.get(name).map_or_else(|| entry.channel_label(name).to_owned(), |label| (*label).to_owned())
        } else {
            channel_label(snapshot, name).to_owned()
        }
    };
    let mut x_label = if panel.channel_plane() {
        plot_channels.get(panel.xy_channel).map_or_else(|| "X 通道".into(), |name| label_for(name))
    } else if panel.trace == TraceKind::Xy {
        "X".into()
    } else if traces::is_nyquist(panel.trace, panel.value_mode) {
        "实部 (Real)".to_string()
    } else if let Some(sym) = x_unit.symbol() {
        sym.to_string()
    } else if matches!(
        panel.trace,
        TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse
    ) {
        "时间 (s)".to_string()
    } else {
        "频率 (Hz)".to_string()
    };
    let mut y_label = if traces::is_nyquist(panel.trace, panel.value_mode) {
        "虚部 (Imag)".to_string()
    } else if matches!(panel.value_mode, ValueMode::Db | ValueMode::DbPerSqrtHz) {
        "幅值 (dB)".to_string()
    } else if matches!(panel.value_mode, ValueMode::Phase | ValueMode::PhaseU) {
        "相位 (°)".to_string()
    } else {
        match panel.trace {
            TraceKind::Coherence => "相干性".into(),
            TraceKind::ThirdOctave => "速度 (um/s)".into(),
            TraceKind::DynamicStiffness => "动刚度 (N/m)".into(),
            _ => "幅值".into(),
        }
    };

    let visible = |index: usize, channel: &str| {
        let local = panel.channel_selection.as_ref().map(|names| names.iter().any(|name| name == channel));
        match source {
            Some((_, labels)) => labels.contains_key(channel) && local.unwrap_or(true),
            None => local.unwrap_or_else(|| visible_channels.get(index).copied().unwrap_or(true)),
        }
    };
    let display = PowerDisplay { mode: panel.value_mode, integration_index: panel.integration_index, ..Default::default() };
    let ws_ids = if source.is_some() { &[][..] } else { snapshot.plot_curves(slot) };
    let gains = entry.filter(|entry| selected_archive || !entry.vna_curves.is_empty()
        || !entry.archived_spectra.is_empty()).map(vna_ui::plot_data::ArchivedGains::new);
    let gain = |curve: &WorkspaceCurve| {
        gains.as_ref().map_or(1., |gains| gains.curve(curve)) * curve.trace.analysis_gain(panel.analysis_scale)
    };
    let archived_series = |curve: &WorkspaceCurve, color| {
        let mut item = workspace_series_with_storage(curve, panel, color, gain(curve), stored);
        let metadata = &curve.provenance.metadata;
        if let Some(response) = metadata.get("vna_channel").and_then(serde_json::Value::as_str) {
            let reference = metadata.get("vna_reference").and_then(serde_json::Value::as_str);
            let response_label = label_for(response);
            let reference_label = reference.map(label_for);
            if source.is_some() {
                item.label = response_label;
            } else if response_label != response || reference_label.as_deref() != reference {
                let label = reference_label.map_or_else(|| response_label.clone(), |name| format!("{name} → {response_label}"));
                let trace = ALL_TRACES.iter().find(|(kind, _)| *kind == curve.trace).map_or("", |(_, label)| *label);
                let unit = vna_ui::plot_data::archived_unit(curve, panel.show_vna_spectra && panel.legacy_display_units);
                item.label = if unit.is_empty() { format!("{label} · {trace}") } else { format!("{label} · {trace} [{unit}]") };
            }
        }
        item
    };
    if let Some(entry) = entry.filter(|entry| stored && archived_trace(panel.trace)
        && (selected_archive || !entry.vna_curves.is_empty())) {
        let mut selected_workbench_archive = false;
        let archive = |kind| snapshot.workspace.curves.iter()
            .filter(move |curve| curve.trace == kind && (entry.vna_curves.contains(&curve.id)
                || selected_archive && entry.owns_archive_curve(curve)));
        let x_fft = if panel.channel_plane() {
            plot_channels.get(panel.xy_channel).and_then(|name| archive(TraceKind::Fft).find(|curve| {
                curve.provenance.metadata.get("vna_channel").and_then(serde_json::Value::as_str) == Some(name)
            }))
        } else { None };
        for curve in archive(panel.trace) {
            let metadata = &curve.provenance.metadata;
            let Some(channel) = metadata.get("vna_channel").and_then(serde_json::Value::as_str) else { continue };
            let Some(index) = plot_channels.iter().position(|name| name == channel) else { continue };
            let reference = metadata.get("vna_reference").and_then(serde_json::Value::as_str);
            let shown = if source.is_some() {
                visible(index, channel)
            } else {
                panel.channel_selection.as_ref().map_or_else(
                || source_channels.iter().position(|name| name == channel)
                    .map_or(true, |index| visible(index, channel)),
                |names| names.iter().any(|name| name == channel))
            };
            if !shown || reference.is_some_and(|name| {
                panel.vna_reference.as_deref().is_some_and(|expected| name != expected)
            }) { continue; }
            let mut item = archived_series(curve, theme::trace_color(index, dark));
            if workbench_transfer {
                selected_workbench_archive = true;
                let scale = gain(curve);
                (item.x, item.y) = item.x.into_iter().zip(item.y).enumerate()
                    .filter_map(|(index, (x, y))| {
                        let nonzero = match &curve.data {
                            CurveData::Complex { y, .. } => y.get(index).copied().flatten()
                                .is_some_and(|value| {
                                    let magnitude = (value * scale).norm();
                                    magnitude.is_finite() && magnitude > 0.
                                }),
                            CurveData::Real { .. } => true,
                        };
                        (x.is_finite() && x > 0. && y.is_finite() && nonzero).then_some((x, y))
                    })
                    .unzip();
                if item.x.len() < 2 { continue; }
            }
            if panel.channel_plane() {
                let Some(x_curve) = x_fft else { continue };
                let (CurveData::Complex { x: frequencies, y: samples }, CurveData::Complex { x: x_axis, y: x_samples }) =
                    (&curve.data, &x_curve.data) else { continue };
                let count = x_axis.len().min(frequencies.len());
                if x_axis[..count] != frequencies[..count] { continue; }
                let bins = |samples: &[Option<num_complex::Complex64>]| samples.iter().map(|sample| {
                    sample.unwrap_or(num_complex::Complex64::new(f64::NAN, f64::NAN))
                }).collect::<Vec<_>>();
                let x_factor = vna_ui::plot_data::archived_scale(x_curve, panel.legacy_display_units)
                    * gain(x_curve);
                let y_factor = vna_ui::plot_data::archived_scale(curve, panel.legacy_display_units)
                    * vna_ui::plot_data::archived_fft_gain(curve, panel.legacy_window_correction.unwrap_or(false))
                    * gain(curve);
                let projected = traces::paired_fft_curve(&bins(x_samples), &bins(samples), &frequencies[..count],
                    x_factor, y_factor, panel.xy_x_mode, &display);
                (item.x, item.y) = (projected.x, projected.y);
            }
            series.push(item);
        }
        if !selected_archive || selected_workbench_archive || !series.is_empty() || entry.analysis.is_none() {
            return (series, x_label, y_label, plot_channels.to_vec());
        }
    }

    // Workspace and log curves override ordinary data after they are assigned to this slot.
    if !ws_ids.is_empty() && (!panel.show_vna_spectra || workbench_psd.is_some()) {
        for (idx, id) in ws_ids.iter().enumerate() {
            if let Some(curve) = snapshot.workspace.curves.iter().find(|c| c.id == *id && c.trace == panel.trace) {
                if (workbench_psd.is_some() || workbench_coherence)
                    && entry.is_some_and(|entry| entry.owns_archive_curve(curve))
                {
                    continue;
                }
                let color = theme::trace_color(idx, dark);
                if panel.assigned_xy && panel.trace == TraceKind::Xy && series.is_empty() {
                    if let Some(label) = curve.provenance.metadata.get("axis_label").and_then(serde_json::Value::as_str) {
                        x_label = label.into();
                    }
                }
                series.push(if entry.is_some_and(|entry| entry.vna_curves.contains(id)) {
                    archived_series(curve, color)
                } else {
                    workspace_curve_series(curve, panel, color)
                });
            }
        }
        if !series.is_empty() {
            return (series, x_label, y_label, available_channels);
        }
    }

    // 2) Log plot if assigned to this slot
    let log_plot = snapshot.plot_log(slot).filter(|_| source.is_none());
    if let Some(log) = log_plot {
        let sample_axis = snapshot.workspace.log_sources.get(&log.source).is_some_and(|source| source.sample_axis);
        for (idx, curve) in log.curves.iter().enumerate() {
            let mut item = workspace_curve_series(curve, panel, theme::trace_color(idx, dark));
            if sample_axis {
                item.x.clone_from_slice(curve.data.axis());
            }
            series.push(item);
        }
        let axis = if sample_axis { "样本序号" } else { "记录时间" };
        return (series, axis.into(), y_label, available_channels);
    }

    if let Some(entry) = entry.filter(|entry| panel.trace == TraceKind::Time
        && entry.dataset.metadata.contains_key("modal_session_source"))
    {
        for curve in snapshot.workspace.curves.iter().filter(|curve| {
            curve.trace == TraceKind::Time && entry.vna_curves.contains(&curve.id)
        }) {
            let Some(channel) = curve.provenance.metadata["vna_channel"].as_str() else { continue; };
            let Some(index) = entry.archived_channels().iter().position(|name| name == channel) else { continue; };
            if visible(index, channel) {
                series.push(archived_series(curve, theme::trace_color(index, dark)));
            }
        }
    }

    let analysis = source.map_or(snapshot.analysis.as_deref(), |(entry, _)| entry.analysis.as_deref());
    let recording_pending = entry.zip(analysis).is_some_and(|(entry, result)| {
        entry.requires_recording_spectra(&result.options) && result.recording_spectrum.is_none()
    });
    if let Some(entry) = entry.filter(|_| workbench_coherence) {
        let channels = &entry.dataset.channel_names;
        let reference_index = analysis.map_or(0, |result| {
            if result.options.method == vna_core::analysis::SpectralMethod::Workbench {
                0
            } else {
                result.options.reference_channel
            }
        });
        if let Some(reference) = channels.get(reference_index) {
            use crate::workbench_coherence::coherence_points;
            for (index, channel) in channels.iter().enumerate() {
                if index == reference_index || !visible(index, channel) {
                    continue;
                }
                let archive = snapshot.workspace.curves.iter().find(|curve| {
                    let metadata = &curve.provenance.metadata;
                    curve.trace == TraceKind::Coherence && entry.owns_archive_curve(curve)
                        && metadata.get("vna_channel").and_then(serde_json::Value::as_str) == Some(channel)
                        && metadata.get("vna_reference").and_then(serde_json::Value::as_str) == Some(reference)
                });
                let (key, points) = if let Some(curve) = archive {
                    let CurveData::Real { x, y } = &curve.data else { continue; };
                    (format!("ws#{}", curve.id), coherence_points(x, y.iter().copied()))
                } else {
                    if recording_pending { continue; }
                    let Some((result, values)) = analysis.and_then(|result| {
                        result.channels.get(index).map(|values| (result, values))
                    }) else { continue; };
                    let y = values.workbench_coherence.as_deref().unwrap_or(&values.coherence);
                    let key = if source.is_some() { format!("ch/{channel}") } else { format!("ch_{index}") };
                    (key, coherence_points(&result.frequencies, y.iter().copied().map(Some)))
                };
                let Some((x, y)) = points else {
                    continue;
                };
                series.push(DisplaySeries {
                    key, label: label_for(channel),
                    x: x.into_iter().map(|value| x_unit.display(value)).collect(), y,
                    color: theme::trace_color(index, dark), stroke: StrokeKind::Solid,
                    palette_slot: Some(index),
                    width: TRACE_CURVE_WIDTH, is_reference: false,
                });
            }
        }
        return (series, x_label, y_label, channels.clone());
    }
    let mut archived_channels = BTreeSet::new();
    if let Some(entry) = entry.filter(|_| workbench_psd == Some(false)) {
        for (index, channel) in entry.archived_channels().iter().enumerate() {
            let display_index = source_channels.iter().position(|name| name == channel).unwrap_or(index);
            if !visible(display_index, channel) { continue; }
            let archive = snapshot.workspace.curves.iter().find(|curve| {
                curve.trace == TraceKind::Psd && entry.owns_archive_curve(curve)
                    && curve.provenance.metadata.get("vna_channel").and_then(serde_json::Value::as_str)
                        == Some(channel.as_str())
            });
            let Some(curve) = archive else { continue; };
            archived_channels.insert(channel.as_str());
            if let Some(item) = workbench_psd_series(curve, entry, channel, label_for(channel),
                panel, gain(curve), theme::trace_color(display_index, dark))
            {
                series.push(item);
            }
        }
        available_channels = entry.archived_channels().to_vec();
    }

    // 3) Offline analysis result (VIanalysis)
    if let Some(analysis) = analysis {
        available_channels = analysis.channels.iter().map(|c| c.name.clone()).collect();
        if recording_pending && panel.trace != TraceKind::Time && panel.trace != TraceKind::Xy {
            return (series, x_label, y_label, available_channels);
        }
        if let Some(spectrum) = &analysis.recording_spectrum {
            let coarse = spectrum.fft_grid_size as u64 != spectrum.sample_count;
            if coarse && !panel.channel_plane() && !traces::is_nyquist(panel.trace, panel.value_mode)
                && (panel.trace == TraceKind::Fft || analysis.options.method == vna_core::analysis::SpectralMethod::Periodogram
                    && !is_time_trace(panel.trace))
            {
                let spacing = analysis.sample_rate / spectrum.fft_grid_size as f64;
                x_label = format!("{x_label} · 全选区频率网格 Δf={spacing:.6} Hz");
            }
            if coarse && matches!(panel.trace, TraceKind::AutoCorrelation | TraceKind::CrossCorrelation) {
                y_label = "按频谱估计的相关".into();
            }
        }
        if panel.channel_plane() {
            let x_ch = panel.xy_channel.min(analysis.channels.len().saturating_sub(1));
            if let Some(base) = analysis.channels.get(x_ch) {
                x_label = format!("{} [{}]", label_for(&base.name), base.unit);
                for (i, ch) in analysis.channels.iter().enumerate() {
                    if (panel.trace == TraceKind::Xy && i == x_ch) || !visible(i, &ch.name) {
                        continue;
                    }
                    let curve = if panel.fft_channel_plane && panel.trace == TraceKind::Fft {
                        traces::paired_fft_curve(&base.fft, &ch.fft, &analysis.fft_frequencies,
                            panel.analysis_scale, panel.analysis_scale, panel.xy_x_mode, &display)
                    } else {
                        traces::paired_time_curve(&base.time, &ch.time, panel.analysis_scale, panel.analysis_scale,
                            panel.xy_x_mode, panel.value_mode)
                    };
                    series.push(DisplaySeries {
                        key: if source.is_some() { format!("xy/{}", ch.name) } else { format!("xy_{i}") },
                        label: format!("{} vs {}", label_for(&ch.name), label_for(&base.name)),
                        x: curve.x,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        palette_slot: Some(i),
                        stroke: StrokeKind::Solid,
                        width: TRACE_CURVE_WIDTH,
                        is_reference: false,
                    });
                }
            }
        } else {
            let mut units = analysis.channels.iter().enumerate()
                .filter(|(index, channel)| visible(*index, &channel.name))
                .map(|(_, channel)| channel.unit.as_str());
            if let Some(unit) = units.next().filter(|unit| !unit.is_empty()) {
                if units.all(|other| other == unit) && y_label == "幅值" {
                    y_label = match panel.trace {
                        TraceKind::Psd => format!("({unit})²/Hz"),
                        TraceKind::Autospectrum => format!("({unit})²"),
                        TraceKind::Time => unit.into(),
                        _ => y_label,
                    };
                }
            }
            for (i, ch) in analysis.channels.iter().enumerate() {
                if !visible(i, &ch.name) || archived_channels.contains(ch.name.as_str())
                    || (workbench_transfer || source.is_some() && panel.trace == TraceKind::Frf)
                        && i == analysis.options.reference_channel
                {
                    continue;
                }
                let label = label_for(&ch.name);
                if let Ok(mut curve) = analysis.curve_scaled(i, panel.trace, &display, panel.analysis_scale) {
                    if workbench_psd.is_some() && panel.trace == TraceKind::Psd {
                        (curve.x, curve.y) = curve.x.into_iter().zip(curve.y).zip(analysis.psd_density(i).unwrap_or(&[]))
                            .filter_map(|((x, y), power)| (x > 0. && *power > 0. && y.is_finite()).then_some((x, y)))
                            .unzip();
                    }
                    if workbench_transfer {
                        (curve.x, curve.y) = curve.x.into_iter().zip(curve.y).zip(&ch.frf)
                            .filter_map(|((x, y), transfer)| {
                                let magnitude = (transfer * panel.analysis_scale).norm();
                                (x.is_finite() && x > 0. && y.is_finite()
                                    && magnitude.is_finite() && magnitude > 0.).then_some((x, y))
                            })
                            .unzip();
                    }
                    if (workbench_psd.is_some() || workbench_transfer) && curve.x.len().min(curve.y.len()) < 2 {
                        continue;
                    }
                    let label = if traces::is_nyquist(panel.trace, panel.value_mode) {
                        format!("{label} (Nyquist)")
                    } else {
                        curve.x.iter_mut().for_each(|x| *x = x_unit.display(*x));
                        if source.is_some() || ch.unit.is_empty() { label } else { format!("{label} [{}]", ch.unit) }
                    };
                    series.push(DisplaySeries {
                        key: if source.is_some() { format!("ch/{}", ch.name) } else { format!("ch_{i}") },
                        label,
                        x: curve.x,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        palette_slot: Some(i),
                        stroke: StrokeKind::Solid,
                        width: TRACE_CURVE_WIDTH,
                        is_reference: false,
                    });
                }
            }
        }
    } else if let Some(meas) = snapshot.measurement.as_ref().filter(|_| source.is_none() && workbench_psd.is_none()) {
        // 4) Live acquisition / measurement (PythonVNATest)
        available_channels = meas.channel_names.clone();

        if panel.channel_plane() && !available_channels.is_empty() {
            let x_ch = panel.xy_channel.min(available_channels.len() - 1);
            let x_name = snapshot.channels.get(x_ch).cloned().unwrap_or_else(|| format!("ch{x_ch}"));
            x_label = x_name.clone();
            for i in 0..available_channels.len() {
                let name = snapshot.channels.get(i).cloned().unwrap_or_else(|| format!("ch{i}"));
                if (panel.trace == TraceKind::Xy && i == x_ch) || !visible(i, &name) {
                    continue;
                }
                let scale = |index: usize| snapshot.session.ai_channels.iter()
                    .find(|channel| snapshot.channels.get(index) == Some(&channel.name))
                    .map_or(1., |channel| channel.eu_per_volt());
                let curve = if panel.trace == TraceKind::Fft {
                    let (Some(x), Some(y)) = (meas.fft.get(x_ch), meas.fft.get(i)) else { continue };
                    traces::paired_fft_curve(x, y, &meas.frequencies, scale(x_ch), scale(i), panel.xy_x_mode, &display)
                } else {
                    let (Some(x), Some(y)) = (snapshot.time.get(x_ch), snapshot.time.get(i)) else { continue };
                    traces::paired_time_curve(x, y, scale(x_ch), scale(i), panel.xy_x_mode, panel.value_mode)
                };
                series.push(DisplaySeries {
                    key: format!("xy_{i}"),
                    label: format!("{name} vs {x_name}"),
                    x: curve.x,
                    y: curve.y,
                    color: theme::trace_color(i, dark),
                    palette_slot: Some(i),
                    stroke: StrokeKind::Solid,
                    width: TRACE_CURVE_WIDTH,
                    is_reference: false,
                });
            }
        } else {
            let kind = panel.trace;
            let paired_channels = is_acquisition_pair(kind).then(|| acquisition_trace_channels(snapshot, panel));
            for (i, name) in meas.channel_names.iter().enumerate() {
                if !visible(i, name) || paired_channels.as_ref().is_some_and(|channels| !channels.contains(&name.as_str())) {
                    continue;
                }
                let ch_cfg = snapshot.session.ai_channels.iter().find(|channel| channel.name == *name);
                let unit = ch_cfg.map_or("V", |c| c.engineering_unit.as_str());
                let label_name = ch_cfg.map_or(name.as_str(), |c| c.display_name());
                let reference_unit = snapshot.session.ai_channels.iter()
                    .find(|config| config.name == snapshot.session.acquisition.reference_channel)
                    .map_or("V", |config| config.engineering_unit.as_str());
                let unit = match panel.trace {
                    TraceKind::Psd => vna_core::units::density(unit),
                    TraceKind::Autospectrum | TraceKind::AutoCorrelation => vna_core::units::squared(unit),
                    TraceKind::CrossSpectrum => format!("{unit}·{reference_unit}/Hz"),
                    TraceKind::CrossCorrelation => format!("{unit}·{reference_unit}"),
                    TraceKind::Frf | TraceKind::ImpulseResponse => format!("{unit}/{reference_unit}"),
                    TraceKind::Coherence => String::new(),
                    TraceKind::ThirdOctave => "µm/s".into(),
                    TraceKind::DynamicStiffness => "N/m".into(),
                    _ => unit.into(),
                };
                let label = if unit.is_empty() { label_name.to_owned() } else { format!("{label_name} [{unit}]") };
                let mut curve = vna_ui::plot_data::live_curve(snapshot, i, panel.trace, &display);
                if curve.x.is_empty() { continue; }
                curve.x.iter_mut().for_each(|x| *x = x_unit.display(*x));
                series.push(DisplaySeries {
                    key: format!("live_{i}"), label, x: curve.x, y: curve.y,
                    color: theme::trace_color(i, dark), stroke: StrokeKind::Solid,
                    palette_slot: Some(i),
                    width: TRACE_CURVE_WIDTH, is_reference: false,
                });
            }
        }
    }

    // 5) VC A-F Reference lines on ThirdOctave plots
    if panel.trace == TraceKind::ThirdOctave {
        for (idx, level) in vc::LEVELS.iter().enumerate() {
            if panel.show_vc[idx] {
                let curve = level.velocity();
                series.push(DisplaySeries {
                    key: format!("vc_{idx}"),
                    label: level.name().to_string(),
                    x: curve.x.iter().map(|&f| x_unit.display(f)).collect(),
                    y: curve.y,
                    color: theme::vc_color(idx),
                    palette_slot: None,
                    stroke: StrokeKind::Dashed,
                    width: 1.5,
                    is_reference: true,
                });
            }
        }
    }

    (series, x_label, y_label, available_channels)
}

fn workbench_psd_series(
    curve: &WorkspaceCurve, entry: &DatasetEntry, channel: &str, label: String,
    panel: &PlotPanelState, gain: f64, color: Color32,
) -> Option<DisplaySeries> {
    let CurveData::Real { x, y } = &curve.data else { return None; };
    let unit = entry.dataset.channel_names.iter().position(|name| name == channel)
        .and_then(|index| entry.options.calibrations.get(index).map(|config| config.unit.as_str())
            .or_else(|| entry.dataset.units.get(index).map(String::as_str)))
        .unwrap_or("");
    let physical = vna_core::units::physical(unit);
    let conversion = vna_core::units::Conversion::new(&physical, entry.options.quantity);
    let highpass = entry.options.conversion_highpass_hz();
    let points = x.iter().copied().zip(y).filter_map(|(frequency, power)| {
        let power = (*power)? * gain;
        (frequency.is_finite() && frequency > 0. && power.is_finite() && power > 0.)
            .then_some((frequency, power))
    });
    if points.clone().take(2).count() < 2 { return None; }
    let (mut x, mut y): (Vec<_>, Vec<_>) = points.filter_map(|(frequency, power)| {
        let converted = power * conversion.power_gain(frequency, highpass);
        (converted.is_finite() && converted > 0.).then_some((frequency, converted))
    }).unzip();
    if panel.trace == TraceKind::Cumulative {
        let cumulative = vna_core::ground::cumulative(&x, &y);
        (x, y) = (cumulative.x, cumulative.y);
    } else {
        let mode = match panel.value_mode {
            ValueMode::Power => ValueMode::PowerPerHz,
            ValueMode::Linear => ValueMode::LinearPerSqrtHz,
            ValueMode::Db => ValueMode::DbPerSqrtHz,
            mode => mode,
        };
        let display = PowerDisplay { mode, integration_index: panel.integration_index, ..Default::default() };
        y = traces::power_display(&x, &y, &display);
    }
    if x.len().min(y.len()) < 2 { return None; }
    x.iter_mut().for_each(|value| *value = panel.axis_unit().display(*value));
    Some(DisplaySeries {
        key: format!("ws#{}", curve.id), label, x, y, color,
        palette_slot: None,
        stroke: StrokeKind::Solid, width: TRACE_CURVE_WIDTH, is_reference: false,
    })
}

fn append_workspace_vc(series: &mut Vec<DisplaySeries>, panel: &PlotPanelState, display: MimoDisplay) {
    let mode = match panel.trace {
        TraceKind::Psd => PsdResult::Psd,
        TraceKind::Cumulative => PsdResult::Cumulative,
        TraceKind::ThirdOctave => PsdResult::Foundation,
        _ => return,
    };
    for (index, level) in vc::LEVELS.into_iter().enumerate().filter(|(index, _)| panel.show_vc[*index]) {
        if let Some(curve) = level.workspace_reference(mode, display.quantity, display.highpass) {
            let unit = panel.axis_unit();
            series.push(DisplaySeries {
                key: format!("vc_{index}"), label: level.name().into(),
                x: curve.x.into_iter().map(|f| unit.display(f)).collect(), y: curve.y,
                color: theme::vc_color(index), stroke: StrokeKind::Dashed, width: 1.6, is_reference: true,
                palette_slot: None,
            });
        }
    }
}

type LogTime<'a> = (&'a vna_core::logs::Source, &'a vna_core::logs::Options);
type HostLogTime<'a> = (LogTime<'a>, &'a [f64]);
type HostLogPlot<'a> = (&'a vna_ui::host_logs::Plot, &'a vna_core::workspace::Document);

enum CsvLogTime<'a> {
    Shared(LogTime<'a>),
    PerCurve(&'a vna_ui::host_logs::Plot, &'a vna_core::workspace::Document),
}

fn host_log_time<'a>(
    plot: &'a vna_ui::host_logs::Plot, document: &'a vna_core::workspace::Document, key: &str,
) -> Option<HostLogTime<'a>> {
    let curve = plot.curves.get(key.parse::<usize>().ok()?)?;
    let source = document.log_sources.get(&curve.selection.0)?;
    (!source.raw_time_text.is_empty()).then_some(((source, &curve.selection.1), curve.data.data.axis()))
}

fn host_log_timestamp(((source, options), axis): HostLogTime<'_>, x: f64) -> Option<&str> {
    let row = crate::log_subplot::sample_row(axis, x)?;
    vna_core::logs::selection_timestamp(source, options, row)
}

fn host_log_readout((plot, document): HostLogPlot<'_>, key: Option<&str>, x: f64, y: f64) -> String {
    let mut label = analysis_values(x, y);
    if let Some(time) = key.and_then(|key| host_log_time(plot, document, key))
        .and_then(|source| host_log_timestamp(source, x))
        .map(str::trim)
        .filter(|time| !time.is_empty())
    {
        label.push_str(&format!("\n时间 {time}"));
    }
    label
}

fn csv_samples<'a>(x: &'a [f64], y: &'a [f64], skip_gaps: bool) -> impl Iterator<Item = (f64, f64)> + 'a {
    x.iter().copied().zip(y.iter().copied())
        .filter(move |(x, y)| !skip_gaps || (x.is_finite() && y.is_finite()))
}

fn write_series_csv(
    output: impl std::io::Write,
    series: &[DisplaySeries],
    styles: &BTreeMap<String, CurveStyleOverride>,
    x_label: &str,
    log: Option<CsvLogTime<'_>>,
    overlays: impl Iterator<Item = (String, vna_core::ground::RealCurve)>,
) -> vna_core::Result<()> {
    use vna_formats::format_error;
    let overlays: Vec<_> = overlays.collect();
    let visible: Vec<_> = series.iter().filter_map(|curve| {
        let style = styles.get(&curve.key);
        if curve.is_reference || style.is_some_and(|style| style.hidden) || curve.x.is_empty() || curve.y.is_empty() {
            return None;
        }
        let name = style.map(|style| style.alias.trim()).filter(|alias| !alias.is_empty()).unwrap_or(&curve.label);
        let time = match log {
            Some(CsvLogTime::PerCurve(plot, document)) => host_log_time(plot, document, &curve.key),
            _ => None,
        };
        Some((name, curve.x.as_slice(), curve.y.as_slice(), time))
    }).chain(overlays.iter().map(|(name, curve)| (name.as_str(), curve.x.as_slice(), curve.y.as_slice(), None))).collect();
    if visible.is_empty() {
        return Err(vna_core::Error::Invalid("当前图窗没有可导出的可见曲线".into()));
    }
    let skip_gaps = matches!(log, Some(CsvLogTime::PerCurve(..)));
    let mut writer = csv::Writer::from_writer(output);
    let mut header = Vec::new();
    let log = match log {
        Some(CsvLogTime::Shared((source, options))) if !source.raw_time_text.is_empty() => Some((source, options)),
        _ => None,
    };
    if log.is_some() {
        header.push("source_timestamp".into());
    }
    for (name, _, _, time) in &visible {
        if time.is_some() {
            header.push(format!("{name}_source_timestamp"));
        }
        header.push(format!("{name}_x ({x_label})"));
        header.push(format!("{name}_y"));
    }
    writer.write_record(&header).map_err(format_error)?;
    let max_len = visible.iter().map(|(_, x, y, _)| x.len().min(y.len())).max().unwrap_or(0);
    let mut samples: Vec<_> = visible.iter().map(|(_, x, y, _)| csv_samples(x, y, skip_gaps).peekable()).collect();
    let mut record = csv::StringRecord::new();
    for row in 0..max_len {
        if !samples.iter_mut().any(|curve| curve.peek().is_some()) {
            break;
        }
        record.clear();
        if let Some((source, options)) = log {
            record.push_field(vna_core::logs::selection_timestamp(source, options, row).unwrap_or_default());
        }
        for ((_, _, _, time), curve) in visible.iter().zip(&mut samples) {
            let sample = curve.next();
            if let Some(time) = time {
                let value = sample.and_then(|(x, _)| host_log_timestamp(*time, x));
                record.push_field(value.unwrap_or_default());
            }
            for value in [sample.map(|(x, _)| x), sample.map(|(_, y)| y)] {
                if let Some(value) = value.filter(|value| value.is_finite()) {
                    record.push_field(&value.to_string());
                } else {
                    record.push_field("");
                }
            }
        }
        writer.write_record(&record).map_err(format_error)?;
    }
    writer.flush()?;
    Ok(())
}

impl PlotPanelState {
    fn paired_export_curves<'a>(&'a self, series: &'a [DisplaySeries])
        -> impl Iterator<Item = vna_formats::processing_export::PlotCurve<'a>> + 'a
    {
        series.iter().filter(|curve| !curve.is_reference && !self.curve_hidden(curve))
            .map(|curve| vna_formats::processing_export::PlotCurve {
                label: self.curve_label(curve), x: &curve.x, y: &curve.y,
            })
    }

    fn analysis_export_kind(&self, snapshot: &Snapshot, slot: PlotSlot) -> Option<&'static str> {
        if self.channel_plane() || snapshot.plot_log(slot).is_some() {
            return None;
        }
        match (self.trace, self.value_mode) {
            (TraceKind::Time, _) => Some("time"),
            (TraceKind::Psd, ValueMode::Power | ValueMode::PowerPerHz) => Some("psd"),
            (TraceKind::Cumulative, _) => Some("cumulative"),
            (TraceKind::Frf, ValueMode::Db) => Some("transfer"),
            (TraceKind::Coherence, _) => Some("coherence"),
            (TraceKind::Xy, _) => Some("xy"),
            _ => None,
        }
    }

    pub(crate) fn export_analysis_csv(
        &mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], dark: bool, status: &mut Option<String>,
    ) {
        if !self.has_visible_curves(snapshot, slot, visible, dark) {
            *status = Some("No curves in selected plot for export".into());
            return;
        }
        if self.foundation_plot {
            self.export_csv(snapshot, slot, visible, dark, status);
            return;
        }
        let Some(kind) = self.analysis_export_kind(snapshot, slot) else {
            self.export_csv(snapshot, slot, visible, dark, status);
            return;
        };
        let cached = self.series(snapshot, slot, visible, dark);
        if self.paired_export_curves(&cached.0).next().is_none() {
            *status = Some("当前图窗没有可导出的可见曲线".into());
            return;
        }
        let title = self.visible_title();
        let name = format!("analysis_{}.csv", vna_formats::processing_export::stem("{name}", title, ""));
        let Some(path) = self.choose_analysis_export_file(&name) else { return; };
        *status = Some(match self.write_analysis_plot(&path, &cached.0, kind) {
            Ok(()) => format!("已导出曲线：{}", path.display()),
            Err(error) => format!("导出失败：{error}"),
        });
    }

    fn choose_analysis_export_file(&self, name: &str) -> Option<PathBuf> {
        self.choose_analysis_export_path(|directory| {
            crate::dialogs::save_file_in("导出当前图窗数据", name, "csv",
                &[("CSV (*.csv)", "*.csv"), ("DAT (*.dat)", "*.dat")], directory)
        })
    }

    fn choose_analysis_export_path(
        &self, select: impl FnOnce(Option<&Path>) -> Option<PathBuf>,
    ) -> Option<PathBuf> {
        let directory = self.analysis_interaction.as_ref().and_then(AnalysisPlotMode::data_directory);
        let path = select(directory.as_deref())?;
        if let (Some(mode), Some(parent)) = (&self.analysis_interaction, path.parent()) {
            mode.remember_directory(parent);
        }
        Some(path)
    }

    fn write_analysis_plot(&self, path: &std::path::Path, series: &[DisplaySeries], kind: &str) -> vna_core::Result<()> {
        let bom = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("csv"));
        vna_formats::session::atomic_write(path, |file| {
            vna_formats::processing_export::write_paired_plot(
                file, self.visible_title(), kind, bom, self.axis_unit(), self.paired_export_curves(series),
            )
        })
    }

    pub(crate) fn write_host_frequency_csv(
        &mut self, output: impl std::io::Write, dark: bool,
    ) -> vna_core::Result<()> {
        let series = self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        self.write_host_plot_csv(output, &series.0)
    }

    fn write_host_plot_csv(
        &self, output: impl std::io::Write, series: &[DisplaySeries],
    ) -> vna_core::Result<()> {
        let curves: Vec<_> = series.iter().filter(|curve| !self.curve_hidden(curve)).collect();
        if curves.is_empty() {
            return Err(vna_core::Error::Invalid("当前图窗没有可导出的可见曲线".into()));
        }
        let mut writer = csv::WriterBuilder::new().terminator(csv::Terminator::CRLF).from_writer(output);
        writer.write_record(curves.iter().flat_map(|curve| {
            let label = self.curve_label(curve);
            [format!("{label}_X"), format!("{label}_Y")]
        })).map_err(vna_formats::format_error)?;
        // Host log CSVs pack valid X/Y pairs per channel. The plot keeps gaps in their source positions.
        let mut samples: Vec<_> = curves.iter()
            .map(|curve| csv_samples(&curve.x, &curve.y, self.host_log).peekable()).collect();
        while samples.iter_mut().any(|curve| curve.peek().is_some()) {
            writer.write_record(samples.iter_mut().flat_map(|curve| {
                if let Some((x, y)) = curve.next() {
                    [x.to_string(), y.to_string()]
                } else {
                    [String::new(), String::new()]
                }
            })).map_err(vna_formats::format_error)?;
        }
        writer.flush()?;
        Ok(())
    }

    pub(crate) fn write_host_log_with_timestamps(
        &mut self, snapshot: &Snapshot, dark: bool, output: impl std::io::Write,
    ) -> vna_core::Result<()> {
        let series = self.series(snapshot, PlotSlot::Upper, &[], dark);
        let log = snapshot.log_page.as_deref().map(|plot| CsvLogTime::PerCurve(plot, &snapshot.workspace));
        write_series_csv(output, &series.0, &self.styles, &series.1, log, std::iter::empty())
    }

    pub(crate) fn write_csv(&mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], dark: bool,
        output: impl std::io::Write) -> vna_core::Result<()> {
        if self.foundation_plot {
            return self.write_foundation_curves(output, true, dark);
        }
        let cached = self.series(snapshot, slot, visible, dark);
        let (series, x_label, _, channels) = cached.as_ref();
        if self.host_log {
            return self.write_host_plot_csv(output, series);
        }
        let log = snapshot.plot_log(slot).and_then(|plot| {
            snapshot.workspace.log_sources.get(&plot.source)
                .map(|source| CsvLogTime::Shared((source, &plot.options)))
        });
        let axis_unit = self.axis_unit();
        let overlays = self.visible_overlays(channels).map(|overlay| {
            let mut data = overlay.curve();
            data.x.iter_mut().for_each(|x| *x = axis_unit.display(*x));
            (format!("[叠加] {}", overlay.name), data)
        });
        write_series_csv(output, series, &self.styles, x_label, log, overlays)
    }

    pub(crate) fn export_csv(&mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], dark: bool,
        status: &mut Option<String>) {
        if self.foundation_plot {
            let title = vna_formats::processing_export::header(self.visible_title()).to_lowercase();
            let name = format!("analysis_{title}.csv");
            let Some(path) = self.choose_analysis_export_file(&name) else { return; };
            let bom = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("csv"));
            *status = Some(match vna_formats::session::atomic_write(&path, |file| {
                self.write_foundation_curves(file, bom, dark)
            }) {
                Ok(()) => format!("已导出曲线：{}", path.display()),
                Err(error) => format!("导出失败：{error}"),
            });
            return;
        }
        if let Some(data) = &self.mimo {
            let name = match data.options.mode {
                ResultMode::Psd => "analysis_psd.csv",
                ResultMode::Cumulative => "analysis_cumpsd.csv",
                ResultMode::Foundation => "analysis_foundation.csv",
                ResultMode::Time => "analysis_time.csv",
            };
            let Some(path) = crate::dialogs::save_file("导出当前图窗数据", name, "csv",
                &[("CSV (*.csv)", "*.csv"), ("DAT (*.dat)", "*.dat")]) else { return; };
            *status = Some(match self.write_mimo_curves(&path, dark) {
                Ok(()) => format!("已导出耦合结果曲线：{}", path.display()),
                Err(error) => format!("导出失败：{error}"),
            });
            return;
        }
        let (title, name) = if self.host_log {
            ("导出当前上位机数据图", "vibration_plot.csv")
        } else {
            ("导出当前图窗曲线 CSV", "plot_curves.csv")
        };
        let Some(path) = crate::dialogs::save_file(title, name, "csv", crate::dialogs::CSV_FILTERS) else {
            return;
        };
        *status = Some(match vna_formats::session::atomic_write(&path, |file| {
            self.write_csv(snapshot, slot, visible, dark, file)
        }) {
            Ok(()) => format!("已导出曲线 CSV：{}", path.display()),
            Err(error) => format!("导出失败：{error}"),
        });
    }

    fn write_foundation_curves(&mut self, output: impl std::io::Write, bom: bool, dark: bool) -> vna_core::Result<()> {
        let cached = self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        vna_formats::processing_export::write_paired_plot(
            output, self.visible_title(), "unknown", bom, XAxisUnit::Native, self.paired_export_curves(&cached.0),
        )
    }

    fn write_mimo_curves(&mut self, path: &std::path::Path, dark: bool) -> vna_core::Result<()> {
        let cached = self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        let data = self.mimo.as_ref().ok_or_else(|| vna_core::Error::Invalid("当前没有耦合结果".into()))?;
        let curves: Vec<_> = cached.0.iter().filter(|curve| !self.curve_hidden(curve))
            .filter_map(|curve| {
                let original = data.curves.get(curve.key.parse::<usize>().ok()?)?;
                let alias = self.styles.get(&curve.key).map(|style| style.alias.trim());
                let label = alias.filter(|label| !label.is_empty()).unwrap_or(&original.label);
                Some(mimo_display::ExportCurve { label, unit: &original.unit, x: &curve.x, y: &curve.y })
            }).collect();
        mimo_display::write_curves(path, data.options.mode, &curves, self.axis_unit(), &Default::default())
    }
}

fn curve_drawn(curve: &DisplaySeries, styles: &BTreeMap<String, CurveStyleOverride>, solo: Option<&str>) -> bool {
    !styles.get(&curve.key).is_some_and(|style| style.hidden)
        && solo.map_or(true, |key| curve.is_reference || curve.key == key)
}

fn nearest_point_on_curve<'a>(
    curve: &'a DisplaySeries,
    pointer: egui::Pos2,
    transform: &PlotTransform,
    log_axes: [bool; 2],
) -> Option<(&'a DisplaySeries, usize, [f64; 2])> {
    let target = transform.value_from_position(pointer);
    let scale = transform.dpos_dvalue();
    let bounds = transform.bounds();
    let lower = bounds.min();
    let upper = bounds.max();
    let mut best = None;
    for (index, (&x, &y)) in curve.x.iter().zip(&curve.y).enumerate() {
        let Some([plotted_x, plotted_y]) = plot_lines::project([x, y], log_axes) else { continue };
        if !(lower[0]..=upper[0]).contains(&plotted_x)
            || !(lower[1]..=upper[1]).contains(&plotted_y)
        {
            continue;
        }
        let dx = (plotted_x - target.x) * scale[0];
        let dy = (plotted_y - target.y) * scale[1];
        let distance_squared = dx * dx + dy * dy;
        if best.map_or(true, |(previous, _, _)| distance_squared < previous) {
            best = Some((distance_squared, index, [x, y]));
        }
    }
    best.map(|(_, index, point)| (curve, index, point))
}

fn nearest_point_on_series<'a>(
    series: &'a [DisplaySeries],
    styles: &BTreeMap<String, CurveStyleOverride>,
    solo: Option<&str>,
    pointer: egui::Pos2,
    transform: &PlotTransform,
    log_axes: [bool; 2],
) -> Option<(&'a DisplaySeries, usize, [f64; 2])> {
    let target = transform.value_from_position(pointer);
    let scale = transform.dpos_dvalue();
    let bounds = transform.bounds();
    let lower = bounds.min();
    let upper = bounds.max();
    let mut best = None;
    for curve in series {
        if curve.is_reference || !curve_drawn(curve, styles, solo) {
            continue;
        }
        for (index, (&x, &y)) in curve.x.iter().zip(&curve.y).enumerate() {
            let Some([plotted_x, plotted_y]) = plot_lines::project([x, y], log_axes) else { continue };
            if !(lower[0]..=upper[0]).contains(&plotted_x)
                || !(lower[1]..=upper[1]).contains(&plotted_y)
            {
                continue;
            }
            let dx = (plotted_x - target.x) * scale[0];
            let dy = (plotted_y - target.y) * scale[1];
            let distance_squared = dx * dx + dy * dy;
            if best.map_or(true, |(previous, _, _, _)| distance_squared < previous) {
                best = Some((distance_squared, curve, index, [x, y]));
            }
        }
    }
    best.map(|(_, curve, index, point)| (curve, index, point))
}

fn analysis_plot_pick<'a>(
    series: &'a [DisplaySeries], styles: &BTreeMap<String, CurveStyleOverride>,
    pointer: egui::Pos2, transform: &PlotTransform, log_axes: [bool; 2],
    active: Option<&str>, solo: Option<&str>, ordered_log: bool,
) -> Option<(&'a DisplaySeries, usize, [f64; 2])> {
    let target = transform.value_from_position(pointer);
    let target = [target.x, target.y];
    let bounds = transform.bounds();
    let search = analysis_snap::Search {
        target: std::array::from_fn(|axis| if log_axes[axis] { 10_f64.powf(target[axis]) } else { target[axis] }),
        spans: [bounds.width(), bounds.height()],
        log_axes,
    };
    let visible = || series.iter().filter(|curve| !curve.is_reference && curve_drawn(curve, styles, solo));
    let curve = if let Some(active) = active {
        visible().find(|curve| curve.key == active)?
    } else {
        visible().filter_map(|curve| {
            let score = if ordered_log {
                search.ordered_trace_score(&curve.x, &curve.y)
            } else {
                search.trace_score(&curve.x, &curve.y)
            };
            score.map(|score| (score, curve))
        })
            .min_by(|a, b| a.0.total_cmp(&b.0))?.1
    };
    // Host-log X coordinates are sample indices in source order, including gaps in Y.
    let (index, point) = if ordered_log {
        search.ordered_finite_point(&curve.x, &curve.y)
    } else {
        search.point(&curve.x, &curve.y)
    }?;
    Some((curve, index, point))
}

#[derive(Clone, Copy)]
struct StackedLanes<'a> {
    indices: &'a [usize],
    peaks: &'a [f64],
}

impl<'a> StackedLanes<'a> {
    fn map_lane_y(&self, position: usize, raw_y: f64) -> f64 {
        let lane = (self.indices.len() - 1 - position) as f64;
        lane + 0.5 + raw_y * (0.42 / self.peaks[position])
    }

    fn map_y(&self, series: &[DisplaySeries], curve_key: Option<&str>, raw_y: f64) -> Option<f64> {
        let pos = curve_key
            .and_then(|key| {
                self.indices
                    .iter()
                    .position(|&idx| series.get(idx).is_some_and(|c| c.key == key))
            })
            .unwrap_or(0);
        self.peaks.get(pos).map(|_| self.map_lane_y(pos, raw_y))
    }

    fn lane_curve_at(&self, plot_y: f64) -> Option<usize> {
        let count = self.indices.len();
        if count == 0 {
            return None;
        }
        let lane = (plot_y.floor() as isize).clamp(0, count as isize - 1) as usize;
        let pos = count - 1 - lane;
        self.indices.get(pos).copied()
    }
}

fn nearest_sample_by_x(curve: &DisplaySeries, target_x: f64, log_x: bool) -> Option<(usize, [f64; 2])> {
    let n = curve.x.len().min(curve.y.len());
    if n == 0 || !target_x.is_finite() || (log_x && target_x <= 0.) {
        return None;
    }
    let monotonic = n >= 2
        && curve.x[0].is_finite()
        && curve.x[n - 1].is_finite()
        && curve.x[0] <= curve.x[n - 1];
    let distance = |x: f64| if log_x { (x.log10() - target_x.log10()).abs() } else { (x - target_x).abs() };
    let valid = |x: f64, y: f64| x.is_finite() && y.is_finite() && (!log_x || x > 0.);
    if monotonic {
        let pos = curve.x[..n].partition_point(|&x| x < target_x);
        let lo = pos.saturating_sub(2);
        let hi = (pos + 1).min(n - 1);
        let mut best: Option<(f64, usize, [f64; 2])> = None;
        for idx in lo..=hi {
            let x = curve.x[idx];
            let y = curve.y[idx];
            if valid(x, y) {
                let d = distance(x);
                if best.map_or(true, |(bd, _, _)| d < bd) {
                    best = Some((d, idx, [x, y]));
                }
            }
        }
        if let Some((_, idx, pt)) = best {
            return Some((idx, pt));
        }
    }
    let mut best: Option<(f64, usize, [f64; 2])> = None;
    for idx in 0..n {
        let x = curve.x[idx];
        let y = curve.y[idx];
        if valid(x, y) {
            let d = distance(x);
            if best.map_or(true, |(bd, _, _)| d < bd) {
                best = Some((d, idx, [x, y]));
            }
        }
    }
    best.map(|(_, idx, pt)| (idx, pt))
}

fn stacked_time_pick<'a>(
    series: &'a [DisplaySeries],
    stacked: StackedLanes<'_>,
    pointer: egui::Pos2,
    transform: &PlotTransform,
    log_x: bool,
) -> Option<(&'a DisplaySeries, usize, [f64; 2])> {
    let target = transform.value_from_position(pointer);
    let series_idx = stacked.lane_curve_at(target.y)?;
    let curve = series.get(series_idx)?;
    let target_x = if log_x { 10_f64.powf(target.x) } else { target.x };
    let (idx, pt) = nearest_sample_by_x(curve, target_x, log_x)?;
    Some((curve, idx, pt))
}

fn marker_x(point: [f64; 2], log_x: bool) -> Option<f64> {
    let x = if log_x { point[0].log10() } else { point[0] };
    x.is_finite().then_some(x)
}

fn paint_markers(
    ui: &egui::Ui, panel: &mut PlotPanelState, transform: &PlotTransform, palette: Palette,
    [log_x, log_y]: [bool; 2], series: &[DisplaySeries],
) {
    let (a_color, b_color) = if palette.dark {
        (Color32::from_rgb(226, 168, 74), Color32::from_rgb(58, 180, 196))
    } else {
        (Color32::from_rgb(201, 133, 31), Color32::from_rgb(15, 107, 120))
    };
    let mut lines = Vec::new();
    let mut dots = Vec::new();
    let mut labels = Vec::new();
    let follows_cursor = panel.marker_follows_cursor;
    let selected = panel.selected_curve(series);
    for (point, name, color, anchor) in [
        (&mut panel.marker_a, "A", a_color, egui::Align2::RIGHT_BOTTOM),
        (&mut panel.marker_b, "B", b_color, egui::Align2::LEFT_BOTTOM),
    ] {
        let Some(point) = point.as_mut() else { continue; };
        if follows_cursor {
            let Some(sample) = selected.and_then(|curve| marker::snap_by_x(&curve.x, &curve.y, point[0]))
            else { continue; };
            *point = sample;
        }
        let Some(x) = marker_x(*point, log_x) else { continue; };
        VLine::new(x).color(color).width(1.2).shapes(ui, transform, &mut lines);
        let value = point[1];
        let y = if log_y { value.log10() } else { value };
        if !y.is_finite() {
            continue;
        }
        Points::new(vec![[x, y]]).radius(6.0).color(color).shapes(ui, transform, &mut dots);
        if follows_cursor {
            use vna_core::units::format_significant;
            Text::new(PlotPoint::new(x, y),
                format!("{name}\nX={}\nY={}", format_significant(point[0], 6), format_significant(value, 6)))
                .color(color).anchor(anchor).shapes(ui, transform, &mut labels);
        }
    }
    ui.painter().with_clip_rect(transform.frame().intersect(ui.clip_rect()))
        .extend(lines.into_iter().chain(dots).chain(labels));
}

impl PlotPanelState {
    fn detached_copy(&self, slot: PlotSlot) -> Self {
        let mut panel = self.clone();
        panel.raster_cache = None;
        panel.id = match slot {
            PlotSlot::Upper => "upper-detached",
            PlotSlot::Lower => "lower-detached",
            PlotSlot::Third => "third-detached",
        };
        panel.detached.clear();
        panel.painted_plot = None;
        panel.data_rect = None;
        panel.painted_legend = None;
        panel.label_editor = None;
        panel.workspace_transform = None;
        panel.pending_image = None;
        panel.interpolation_draft = None;
        panel.marker_pick = MarkerPickMode::None;
        panel.marker_follows_cursor = false;
        panel.curve_manager_open = false;
        panel.curve_manager_selection = None;
        panel.curve_rename = None;
        panel.drag_origin = None;
        panel.box_zoom_origin = None;
        panel.restore_cursor(None);
        panel.last_bounds = None;
        panel.restore_ranges(self.ranges());
        panel
    }

    fn open_detached(&mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], axes: Option<[String; 2]>) {
        self.choose_for_analysis();
        let mut copy = self.detached_copy(slot);
        let [x, y] = axes.unwrap_or_else(|| {
            let series = self.series(snapshot, slot, visible, false);
            [self.labels.x.clone().unwrap_or_else(|| series.1.clone()),
                self.labels.y.clone().unwrap_or_else(|| series.2.clone())]
        });
        copy.initialize_analysis_window(&x, &y);
        self.push_detached(copy, snapshot.clone(), visible, false);
    }

    fn initialize_analysis_window(&mut self, x: &str, y: &str) {
        self.appearance = PlotAppearance { legend_size: self.appearance.legend_size, ..Default::default() };
        self.selected_curve = None;
        let [title, x, y] = detached_view::window_labels(self.visible_title(), x, y);
        self.labels = PlotLabels { title: Some(title.into()), x: Some(x.into()), y: Some(y.into()) };
    }

    fn push_detached(&mut self, mut panel: Self, snapshot: Snapshot, visible: &[bool], diagnostic: bool) {
        static NEXT_WINDOW: AtomicUsize = AtomicUsize::new(0);
        let sequence = NEXT_WINDOW.fetch_add(1, Ordering::Relaxed);
        let viewport = egui::ViewportId::from_hash_of(("analysis-detached", sequence));
        panel.analysis_detached_id = Some(viewport);
        self.detached.push(Arc::new(Mutex::new(DetachedPlot {
            viewport,
            title: panel.visible_title().to_owned(),
            diagnostic,
            panel,
            lower: None,
            snapshot,
            visible_channels: visible.to_vec(),
            recording: None,
            closed: false,
            status: None,
        })));
    }

    pub(crate) fn open_acquisition_window(
        &mut self, lower: &Self, snapshot: &Snapshot, visible: &[bool], dark: bool,
    ) -> Option<egui::ViewportId> {
        if !self.has_visible_curves(snapshot, PlotSlot::Upper, visible, dark)
            && !lower.has_visible_curves(snapshot, PlotSlot::Lower, visible, dark) {
            return None;
        }
        let mut panel = self.detached_copy(PlotSlot::Upper);
        let mut lower = lower.detached_copy(PlotSlot::Lower);
        panel.title = "Top";
        lower.title = "Bottom";
        panel.overlays.clear();
        lower.overlays.clear();
        panel.set_interaction_mode((false, false));
        lower.set_interaction_mode((false, false));
        let viewport = egui::ViewportId::from_hash_of("acquisition-detached");
        let mut refreshed = DetachedPlot {
            viewport,
            title: "Current Plot Window".to_owned(),
            diagnostic: false,
            panel, lower: Some(lower), snapshot: snapshot.clone(),
            visible_channels: visible.to_vec(), recording: None, closed: false, status: None,
        };
        if let Some(window) = self.detached.first() {
            let mut window = window.lock().unwrap_or_else(|error| error.into_inner());
            if !window.closed {
                let DetachedPlot { panel, lower, .. } = &mut *window;
                let tips = panel.data_tips_active();
                for (new, previous) in std::iter::once((&mut refreshed.panel, panel))
                    .chain(refreshed.lower.iter_mut().zip(lower.iter_mut()))
                {
                    new.toggle_data_tips(tips);
                    if new.trace == previous.trace && new.value_mode == previous.value_mode
                        && new.log_axes() == previous.log_axes()
                    {
                        new.annotations = std::mem::take(&mut previous.annotations);
                        new.history = std::mem::take(&mut previous.history);
                        new.restore_ranges(previous.ranges());
                    }
                }
            }
            *window = refreshed;
        } else {
            self.detached.push(Arc::new(Mutex::new(refreshed)));
        }
        Some(viewport)
    }

    fn has_visible_curves(&self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], dark: bool) -> bool {
        let is_visible = |curve: &DisplaySeries| !self.removed_curves.contains(&curve.key) && !self.curve_hidden(curve);
        if self.cleared {
            return false;
        }
        if let Some((_, series)) = self.cache.as_ref().filter(|_| self.source_delete_pending_replot) {
            return series.0.iter().any(is_visible);
        }
        self.series_with_held(snapshot, slot, visible, dark).0.iter().any(is_visible)
    }

    pub(crate) fn capture_plot_overlay(
        &mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], dark: bool,
        status: &mut Option<String>,
    ) {
        let series = self.series(snapshot, slot, visible, dark);
        self.capture_overlay(&series.0, &series.3, status);
    }

    fn capture_overlay(&mut self, series: &[DisplaySeries], channels: &[String], status: &mut Option<String>) {
        let mut store = vna_core::overlays::Store::default();
        store.slots[0] = std::mem::take(&mut self.overlays);
        let display = PowerDisplay {
            mode: self.value_mode, integration_index: self.effective_integration(), ..Default::default()
        };
        let unit = self.axis_unit();
        let axis = self.overlay_axis(channels);
        for (index, curve) in series.iter().enumerate() {
            if curve.is_reference || self.styles.get(&curve.key).is_some_and(|style| style.hidden) {
                continue;
            }
            let data = vna_core::ground::RealCurve {
                x: curve.x.iter().map(|&value| unit.canonical(value)).collect(),
                y: curve.y.clone(),
            };
            let label = self.styles.get(&curve.key).map(|style| style.alias.trim())
                .filter(|alias| !alias.is_empty()).unwrap_or(&curve.label).to_owned();
            if let Err(error) = store.capture_in_view(0, self.trace, &display, label, index, &data, axis.clone()) {
                *status = Some(error.to_string());
            }
        }
        self.overlays = std::mem::take(&mut store.slots[0]);
        self.show_overlays = store.enabled;
    }
}

pub const ACQUISITION_AXIS_STRIP_WIDTH: f32 = 136.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlotChrome {
    Standard,
    LeftAxisSidebar,
    AcquisitionCanvasOnly,
    AnalysisHeaderBar,
    EmptyAnalysisHeaderBar,
    Workspace { title_in_toolbar: bool },
    Diagnostic,
    DetachedAnalysis,
    DetachedDiagnostic,
    DetachedAcquisition,
}

impl PlotChrome {
    fn is_main_analysis(self) -> bool {
        matches!(self, Self::AnalysisHeaderBar | Self::EmptyAnalysisHeaderBar)
    }

    fn context(self) -> Option<context::ContextKind> {
        use context::ContextKind;
        match self {
            Self::LeftAxisSidebar | Self::AcquisitionCanvasOnly => Some(ContextKind::Acquisition),
            Self::DetachedAcquisition => Some(ContextKind::DetachedAcquisition),
            Self::AnalysisHeaderBar | Self::EmptyAnalysisHeaderBar | Self::DetachedAnalysis
            | Self::Workspace { .. } => Some(ContextKind::Analysis),
            Self::Diagnostic | Self::DetachedDiagnostic => Some(ContextKind::Diagnostic),
            Self::Standard => None,
        }
    }
}

pub(crate) enum WorkspacePlotAction {
    Open,
    Interpolate,
    Export,
}

pub(crate) fn workspace_plot_buttons(
    ui: &mut egui::Ui, enabled: bool, allow_interpolation: bool, allow_export: bool, compact: bool,
) -> Option<WorkspacePlotAction> {
    if compact {
        let menu = ui.menu_button("...", |ui| {
            let action = workspace_plot_action_buttons(ui, enabled, allow_interpolation, allow_export);
            if action.is_some() {
                ui.close_menu();
            }
            action
        });
        menu.response.on_hover_text("图窗、插值、导出数据");
        menu.inner.flatten()
    } else {
        workspace_plot_action_buttons(ui, enabled, allow_interpolation, allow_export)
    }
}

fn workspace_plot_action_buttons(
    ui: &mut egui::Ui, enabled: bool, allow_interpolation: bool, allow_export: bool,
) -> Option<WorkspacePlotAction> {
    let mut action = None;
    for (label, command) in [
        ("图窗", WorkspacePlotAction::Open),
        ("插值", WorkspacePlotAction::Interpolate),
        ("导出数据", WorkspacePlotAction::Export),
    ] {
        let enabled = enabled && match command {
            WorkspacePlotAction::Open => true,
            WorkspacePlotAction::Interpolate => allow_interpolation,
            WorkspacePlotAction::Export => allow_export,
        };
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            action = Some(command);
        }
    }
    action
}

impl PlotPanelState {
    pub(crate) fn detached_recording_source(&self, viewport: egui::ViewportId)
        -> Option<(std::path::PathBuf, Option<std::ops::Range<u64>>)>
    {
        self.with_detached_analysis(viewport, |window| {
            window.recording.as_ref().map(|recording| {
                let (path, range) = recording.export_source(window.panel.selected_curve.as_deref());
                (path.to_path_buf(), range)
            })
        }).flatten()
    }

    pub(crate) fn take_detached_recording_export(&self)
        -> Option<(std::path::PathBuf, Option<std::ops::Range<u64>>)>
    {
        self.detached.iter().find_map(|handle| {
            let mut window = handle.lock().unwrap_or_else(|error| error.into_inner());
            let recording = window.recording.as_mut()?;
            recording.take_export()
        })
    }

    pub(crate) fn export_detached_analysis(
        &mut self, viewport: egui::ViewportId, slot: PlotSlot, dark: bool, status: &mut Option<String>,
    ) -> bool {
        self.with_detached_analysis(viewport, |window| {
            let DetachedPlot { panel, snapshot, visible_channels, .. } = window;
            panel.export_analysis_csv(snapshot, slot, visible_channels, dark, status);
        }).is_some()
    }

    fn with_detached_analysis<T>(&self, viewport: egui::ViewportId, use_window: impl FnOnce(&mut DetachedPlot) -> T) -> Option<T> {
        let mut window = self.detached.iter()
            .map(|handle| handle.lock().unwrap_or_else(|error| error.into_inner()))
            .find(|window| window.viewport == viewport && !window.closed)?;
        Some(use_window(&mut window))
    }

    pub(crate) fn foundation_has_data(&self) -> bool {
        !self.cleared && self.frozen_series.as_ref().is_some_and(|series| {
            series.0.iter().any(|curve| !self.removed_curves.contains(&curve.key) && !self.curve_hidden(curve))
        })
    }

    pub(crate) fn install_foundation_series(
        &mut self, curves: &[WorkspaceCurve], references: Vec<(String, vna_core::ground::RealCurve)>,
        dark: bool, keep_existing: bool,
    ) -> vna_core::Result<()> {
        use vna_formats::project::{HELD_CURVES_LIMIT, HELD_POINTS_LIMIT};

        let (x, y) = match self.trace {
            TraceKind::ThirdOctave => ("Third-octave center frequency (Hz)", "RMS velocity (um/s)"),
            TraceKind::DynamicStiffness => ("Frequency (Hz)", "Magnitude (N/m)"),
            _ => ("Frequency (Hz)", "Coherence"),
        };
        let mut incoming = curves.iter().enumerate().map(|(index, curve)| {
            let mut series = workspace_curve_series(curve, self, theme::trace_color(index, dark));
            series.palette_slot = Some(index);
            series.label = curve.provenance.metadata.get("foundation_display_label")
                .and_then(serde_json::Value::as_str).unwrap_or(&curve.name).into();
            let (frequency, values) = series.x.into_iter().zip(series.y)
                .filter(|(frequency, _)| *frequency > 0.).unzip();
            series.x = frequency;
            series.y = values;
            series
        }).collect::<Vec<_>>();
        incoming.extend(references.into_iter().map(|(name, curve)| {
            let (color, width) = vc::LEVELS.iter().position(|level| level.name() == name)
                .map_or((Color32::from_rgb(0xd7, 0x26, 0x3d), 1.2), |index| (theme::vc_color(index), 1.8));
            DisplaySeries { key: String::new(), label: name, x: curve.x, y: curve.y,
                color, palette_slot: None, stroke: StrokeKind::Dashed, width, is_reference: true }
        }));
        if let Some(previous) = self.frozen_series.as_ref().filter(|_| keep_existing && !self.cleared) {
            if previous.0.len() + incoming.len() > HELD_CURVES_LIMIT
                || previous.0.iter().chain(&incoming).map(|curve| curve.x.len()).sum::<usize>() > HELD_POINTS_LIMIT
            {
                return Err(vna_core::Error::Invalid("保持曲线已达上限，请关闭保持后重新绘图".into()));
            }
        } else {
            self.frozen_series = None;
            self.styles.clear();
            self.removed_curves.clear();
            self.reset_curve_view();
        }
        let base = self.frozen_series.get_or_insert_with(|| Arc::new((Vec::new(), x.into(), y.into(), Vec::new())));
        let series = &mut Arc::make_mut(base).0;
        let mut labels = series.iter().filter(|curve| !self.removed_curves.contains(&curve.key))
            .map(|curve| self.styles.get(&curve.key).map(|style| style.alias.trim())
                .filter(|label| !label.is_empty()).unwrap_or(&curve.label).to_owned())
            .collect::<BTreeSet<_>>();
        let mut next_color_slot = series.iter().filter(|curve| !curve.is_reference).count();
        for mut curve in incoming {
            if keep_existing {
                curve.label = curve_names::unique_label(&curve.label, &labels);
                labels.insert(curve.label.clone());
                if !curve.is_reference {
                    curve.color = theme::trace_color(next_color_slot, dark);
                    curve.palette_slot = Some(next_color_slot);
                    next_color_slot += 1;
                }
            }
            curve.key = format!("foundation/{}", series.len());
            series.push(curve);
        }
        self.foundation_plot = true;
        self.labels = PlotLabels::default();
        self.log_x = true;
        self.log_y = self.trace != TraceKind::Coherence;
        self.cleared = false;
        self.restore_ranges([None, (self.trace == TraceKind::Coherence).then_some([0., 1.])]);
        self.cache = None;
        self.draw_cache = None;
        self.legend_samples = None;
        Ok(())
    }

    pub(crate) fn workspace_transform(&self) -> Option<&PlotTransform> {
        self.workspace_transform.as_ref()
    }

    pub(crate) fn active_workspace_curve(&self, ids: &[u64]) -> Option<u64> {
        let visible = |key: &str| {
            !self.removed_curves.contains(key) && !self.styles.get(key).is_some_and(|style| style.hidden)
        };
        self.selected_curve.as_deref().filter(|key| visible(key))
            .and_then(|key| key.strip_prefix("ws#")?.parse().ok())
            .filter(|id| ids.contains(id))
            .or_else(|| ids.iter().copied().find(|id| visible(&format!("ws#{id}"))))
    }

    pub(crate) fn workspace_power_curves(&mut self, dark: bool) -> Vec<(WorkspacePowerSource, String)> {
        if self.cleared || self.trace != TraceKind::Psd || self.workspace_preview.is_none() {
            return Vec::new();
        }
        let series = self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        series.0.iter().filter_map(|curve| {
            let id = self.workspace_power_id(curve)?;
            Some((id, self.curve_label(curve).into()))
        }).collect()
    }

    fn workspace_power_id(&self, curve: &DisplaySeries) -> Option<WorkspacePowerSource> {
        if curve.is_reference || self.curve_hidden(curve) || self.removed_curves.contains(&curve.key) {
            return None;
        }
        if let Some(index) = curve.key.strip_prefix("held/").and_then(|index| index.parse::<usize>().ok()) {
            return self.held_curves.get(index)?.physical_unit.as_ref().map(|_| WorkspacePowerSource::HeldResult(index));
        }
        let id = curve.key.strip_prefix("ws#")?.parse().ok()?;
        let (document, _) = self.workspace_preview.as_ref()?;
        document.curves.iter().find(|curve| curve.id == id && curve.trace == TraceKind::Psd)
            .map(|_| WorkspacePowerSource::CurrentResult(id))
    }

    pub(crate) fn workspace_power_curve(&mut self, key: WorkspacePowerSource, dark: bool) -> Option<WorkspaceCurve> {
        if self.cleared || self.trace != TraceKind::Psd {
            return None;
        }
        let series = self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        let curve = series.0.iter().find(|curve| self.workspace_power_id(curve) == Some(key))?;
        let (id, unit, provenance, clipped) = match key {
            WorkspacePowerSource::CurrentResult(id) => {
                let source = self.workspace_preview.as_ref()?.0.curves.iter().find(|curve| curve.id == id)?;
                let provenance = source.provenance.clone();
                (id, source.unit.clone(), provenance, source.nonpositive_clipped)
            }
            WorkspacePowerSource::HeldResult(index) => {
                let capture = self.held_curves.get(index)?;
                (0, capture.physical_unit.clone()?, Default::default(), false)
            }
            _ => return None,
        };
        Some(WorkspaceCurve {
            name: self.curve_label(curve).into(),
            data: vna_core::workspace::CurveData::real(vna_core::ground::RealCurve {
                x: curve.x.clone(), y: curve.y.clone(),
            }),
            id,
            trace: TraceKind::Psd,
            unit,
            provenance,
            nonpositive_clipped: clipped,
        })
    }

    pub(crate) fn has_workspace_psd(&self) -> bool {
        !self.cleared && self.trace == TraceKind::Psd
            && self.workspace_preview.as_ref().is_some_and(|(_, ids)| !ids.is_empty() || !self.held_curves.is_empty())
    }

    pub(crate) fn visible_workspace_psd(&mut self, dark: bool) -> Vec<vna_ui::workspace_display::VisiblePsd> {
        if !self.has_workspace_psd() {
            return Vec::new();
        }
        let series = self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        series.0.iter().filter_map(|curve| {
            let unit = match self.workspace_power_id(curve)? {
                WorkspacePowerSource::CurrentResult(id) => self.workspace_preview.as_ref()?.0.curves.iter()
                    .find(|source| source.id == id)?.unit.clone(),
                WorkspacePowerSource::HeldResult(index) => self.held_curves.get(index)?.physical_unit.clone()?,
                _ => return None,
            };
            Some(vna_ui::workspace_display::VisiblePsd {
                name: self.curve_label(curve).to_owned(),
                unit,
                samples: vna_core::ground::RealCurve { x: curve.x.clone(), y: curve.y.clone() },
            })
        }).collect()
    }

    pub(crate) fn workspace_can_interpolate(&self) -> bool {
        !self.workspace_axis_mixed && self.trace != TraceKind::Xy && !self.channel_plane()
    }

    pub(crate) fn apply_workspace_plot_action(&mut self, action: WorkspacePlotAction, dark: bool, status: &mut Option<String>) {
        match action {
            WorkspacePlotAction::Open => self.open_workspace_window(dark),
            WorkspacePlotAction::Interpolate => self.start_workspace_interpolation(dark),
            WorkspacePlotAction::Export => self.export_csv(&Snapshot::default(), PlotSlot::Upper, &[], dark, status),
        }
    }

    pub(crate) fn render_workspace_plot(
        &mut self, ui: &mut egui::Ui, p: Palette, height: f32, status: &mut Option<String>,
        title_in_toolbar: bool,
    ) {
        self.workspace_transform = None;
        render_plot(ui, self, &Snapshot::default(), PlotSlot::Upper, &[], p, height,
            None, status, false, PlotChrome::Workspace { title_in_toolbar });
    }

    pub(crate) fn render_diagnostic_plot(
        &mut self, ui: &mut egui::Ui, p: Palette, height: f32, status: &mut Option<String>,
    ) -> egui::Response {
        render_plot(ui, self, &Snapshot::default(), PlotSlot::Upper, &[], p, height,
            None, status, false, PlotChrome::Diagnostic)
    }

    pub(crate) fn render_log_page_plot(
        &mut self, ui: &mut egui::Ui, snapshot: &Snapshot, p: Palette, height: f32,
        status: &mut Option<String>,
    ) {
        render_plot(ui, self, snapshot, PlotSlot::Upper, &[], p, height,
            None, status, false, PlotChrome::Diagnostic);
    }

    pub(crate) fn open_workspace_window(&mut self, dark: bool) {
        self.choose_for_analysis();
        self.open_frozen_window(dark, false);
    }

    pub(crate) fn open_diagnostic_window(&mut self, dark: bool) {
        self.open_frozen_window(dark, true);
    }

    fn open_frozen_window(&mut self, dark: bool, diagnostic: bool) {
        let snapshot = Snapshot::default();
        let mut panel = self.detached_copy(PlotSlot::Upper);
        panel.frozen_series = Some(self.series(&snapshot, PlotSlot::Upper, &[], dark));
        if let Some((_, x, y, _)) = panel.frozen_series.as_deref().filter(|_| !diagnostic) {
            let x = self.labels.x.as_deref().unwrap_or(x).to_owned();
            let y = self.labels.y.as_deref().unwrap_or(y).to_owned();
            panel.initialize_analysis_window(&x, &y);
        }
        panel.workspace_preview = None;
        panel.workspace_time_psd = None;
        panel.interpolation_steps = None;
        panel.cache = None;
        panel.draw_cache = None;
        panel.legend_samples = None;
        self.push_detached(panel, snapshot, &[], diagnostic);
    }

    pub(crate) fn start_workspace_interpolation(&mut self, dark: bool) {
        let series = self.series(&Snapshot::default(), PlotSlot::Upper, &[], dark);
        self.open_interpolation(&series.0);
    }
}

#[allow(dead_code)]
pub fn render_plot_panel(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    height: f32,
    link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>,
) {
    render_plot(ui, panel, snapshot, slot, visible_channels, p, height, link_x_group, status_toast, true, PlotChrome::Standard);
}

pub fn render_plot_panel_with_axis_strip(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    height: f32,
    link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>,
) -> bool {
    let response = render_plot(ui, panel, snapshot, slot, visible_channels, p, height,
        link_x_group, status_toast, true, PlotChrome::LeftAxisSidebar);
    response.contains_pointer() && ui.input(|input| input.pointer.any_pressed())
}

pub fn render_plot_panel_acquisition_canvas(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    height: f32,
    link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>,
) -> bool {
    let response = render_plot(ui, panel, snapshot, slot, visible_channels, p, height,
        link_x_group, status_toast, true, PlotChrome::AcquisitionCanvasOnly);
    response.contains_pointer() && ui.input(|input| input.pointer.any_pressed())
}

pub fn render_acquisition_axis_strip(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    strip_width: f32,
    strip_height: f32,
) -> bool {
    let log_plot = snapshot.plot_log(slot);
    let (rect, strip_resp) = ui.allocate_exact_size(egui::vec2(strip_width, strip_height), egui::Sense::hover());
    let mut controls_ui = ui.child_ui(rect.shrink(2.), egui::Layout::top_down(egui::Align::Min));
    controls_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
    let ui = &mut controls_ui;
    let compact = strip_height < 285.;
    ui.spacing_mut().item_spacing = egui::vec2(2., if compact { 2. } else { 4. });
    ui.spacing_mut().button_padding = egui::vec2(4., if compact { 2. } else { 3. });
    ui.spacing_mut().interact_size.y = if compact { 20. } else { 23. };
    let font = theme::plot_font(ui.ctx(), 9);
    ui.style_mut().text_styles.insert(egui::TextStyle::Button, font);
    let panel_id = panel.id;
    let mut controls = |ui: &mut egui::Ui| {
        let panel_heading = match slot {
            PlotSlot::Upper => "Upper",
            PlotSlot::Lower => "Lower",
            PlotSlot::Third => "Transfer",
        };
        let (heading, _) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), if compact { 15. } else { 18. }), egui::Sense::hover());
        ui.painter().text(heading.center(), egui::Align2::CENTER_CENTER, panel_heading,
            theme::plot_font(ui.ctx(), 10), p.accent);
        let inner_w = ui.available_width();
        let combo_w = (inner_w - 20.).max(40.);
        ui.horizontal(|ui| {
            acquisition_axis_control_label(ui, "x:", 18., p);
            egui::ComboBox::from_id_source((panel.id, "xlog"))
                .width(combo_w)
                .selected_text(if panel.log_x { "log" } else { "linear" })
                .show_ui(ui, |ui| {
                    if ui.selectable_value(&mut panel.log_x, false, "linear").changed() {
                        panel.reset_view_once = true;
                    }
                    if ui.selectable_value(&mut panel.log_x, true, "log").changed() {
                        panel.reset_view_once = true;
                    }
                });
        });
        ui.horizontal(|ui| {
            acquisition_axis_control_label(ui, "y:", 18., p);
            render_acquisition_trace_combo(ui, panel, snapshot, combo_w, log_plot.is_none());
        });
        render_acquisition_mode_combo(ui, panel, inner_w);
        let active_width = (inner_w - 40.).max(40.);
        ui.horizontal(|ui| {
            if panel.channel_plane() {
                acquisition_axis_control_label(ui, "X", 38., p);
                let ch_list = channels_for_plot(snapshot, panel);
                let active_name = ch_list.get(panel.xy_channel)
                    .or_else(|| ch_list.first()).map_or("--", String::as_str);
                egui::ComboBox::from_id_source((panel.id, "active_ch"))
                    .width(active_width)
                    .selected_text(acquisition_combo_text(ui, active_name, active_width))
                    .show_ui(ui, |ui| {
                        for (idx, name) in ch_list.iter().enumerate() {
                            ui.selectable_value(&mut panel.xy_channel, idx, name);
                        }
                    });
            } else {
                acquisition_axis_control_label(ui, "active", 38., p);
                let series = panel.series(snapshot, slot, visible_channels, p.dark);
                render_active_acquisition_curve(ui, panel, snapshot, &series.0, active_width);
            }
        });
        render_plot_channel_selector(ui, panel, snapshot, visible_channels, p);
    };
    if compact {
        egui::ScrollArea::vertical().id_source((panel_id, "compact-axis-controls"))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .max_height(ui.available_height())
            .auto_shrink([false, false])
            .show(ui, controls);
    } else {
        controls(ui);
    }
    strip_resp.contains_pointer() && ui.input(|input| input.pointer.any_pressed())
}

pub fn render_plot_panel_analysis_style(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    height: f32,
    link_x_group: Option<egui::Id>,
    empty_stack: bool,
    status_toast: &mut Option<String>,
) -> bool {
    let chrome = if empty_stack { PlotChrome::EmptyAnalysisHeaderBar } else { PlotChrome::AnalysisHeaderBar };
    let response = render_plot_with_collapse(ui, panel, snapshot, slot, visible_channels, p, height,
        link_x_group, status_toast, true, chrome, None, None);
    response.contains_pointer() && ui.input(|input| {
        input.pointer.any_pressed()
    })
}

pub fn render_plot_panel_analysis_collapsible(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    height: f32,
    link_x_group: Option<egui::Id>,
    empty_stack: bool,
    expanded: &mut bool,
    can_collapse: bool,
    status_toast: &mut Option<String>,
) -> bool {
    let chrome = if empty_stack { PlotChrome::EmptyAnalysisHeaderBar } else { PlotChrome::AnalysisHeaderBar };
    let response = render_plot_with_collapse(ui, panel, snapshot, slot, visible_channels, p, height,
        link_x_group, status_toast, true, chrome, Some((expanded, can_collapse)), None);
    response.contains_pointer() && ui.input(|input| {
        input.pointer.any_pressed()
    })
}

pub(crate) fn render_recording_analysis_panel(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, slot: PlotSlot,
    visible_channels: &[bool], p: Palette, height: f32, status_toast: &mut Option<String>,
    collapse: Option<(&mut bool, bool)>, link_x_group: Option<egui::Id>,
    recording: &mut crate::recording_plot::RecordingPlot,
) -> bool {
    let response = render_plot_with_collapse(ui, panel, snapshot, slot, visible_channels, p, height,
        link_x_group, status_toast, true, PlotChrome::AnalysisHeaderBar, collapse, Some(recording));
    let active = response.contains_pointer() && ui.input(|input| input.pointer.any_pressed());
    if active { panel.choose_for_analysis(); }
    active
}

impl PlotPanelState {
    pub(crate) fn can_use_empty_axes(
        &mut self, snapshot: &Snapshot, slot: PlotSlot, channels: &[bool], dark: bool,
    ) -> bool {
        self.labels.x.is_none() && self.labels.y.is_none() && self.ranges() == [None, None]
            && self.visible_overlays(channels_for_plot(snapshot, self)).next().is_none()
            && self.series(snapshot, slot, channels, dark).0.is_empty()
    }

    pub(crate) fn close_detached(&mut self) {
        for handle in &self.detached {
            let detached = handle.lock().unwrap_or_else(|error| error.into_inner());
            detached.forget_export_target();
        }
        self.detached.clear();
    }

    pub fn render_detached(&mut self, context: &egui::Context, slot: PlotSlot, p: Palette, status_toast: &mut Option<String>) {
        self.detached.retain(|handle| {
            let mut detached = handle.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(message) = detached.status.take() { *status_toast = Some(message); }
            if detached.closed {
                detached.forget_export_target();
                return false;
            }
            if detached.panel.sync_analysis_interaction() {
                context.request_repaint_of(detached.viewport);
            }
            true
        });
        for handle in &self.detached {
            show_detached_window(context, Arc::clone(handle), slot, p);
        }
    }
}

impl DetachedPlot {
    fn forget_export_target(&self) {
        if let Some(focus) = self.panel.export_focus() {
            focus.forget_detached(self.viewport);
        }
    }
}

fn show_detached_window(context: &egui::Context, handle: Arc<Mutex<DetachedPlot>>, slot: PlotSlot, p: Palette) {
        let (id, title, size) = {
            let detached = handle.lock().unwrap_or_else(|error| error.into_inner());
            let size = if detached.lower.is_some() {
                [900., 700.]
            } else if detached.diagnostic {
                [920., 620.]
            } else {
                [900., 560.]
            };
            (detached.viewport, detached.title.clone(), size)
        };
        context.show_viewport_deferred(
            id,
            egui::ViewportBuilder::default().with_title(title.clone())
                .with_inner_size(size).with_min_inner_size([330., 250.]),
            move |ctx, class| {
                let mut detached = handle.lock().unwrap_or_else(|error| error.into_inner());
                let DetachedPlot { panel, lower, snapshot, visible_channels, recording, closed, status, diagnostic, .. } = &mut *detached;
                if let Some(error) = recording.as_ref().and_then(|source| source.opening_error()) {
                    *status = Some(format!("读取完整记录失败，显示已载入区间：{error}"));
                    *recording = None;
                }
                if *closed { return; }
                let mut contents = |ui: &mut egui::Ui| {
                    ui.push_id(id, |ui| {
                        if let Some(lower) = lower {
                            render_acquisition_window(ui, [panel, lower], snapshot, visible_channels, p, status);
                        } else {
                            render_plot_with_collapse(ui, panel, snapshot, slot, visible_channels,
                                p, ui.available_height(), None, status, false,
                                if *diagnostic { PlotChrome::DetachedDiagnostic } else { PlotChrome::DetachedAnalysis },
                                None, recording.as_mut());
                        }
                    });
                };
                if class == egui::ViewportClass::Embedded {
                    let mut open = true;
                    egui::Window::new(&title).id(egui::Id::new(id))
                        .open(&mut open).default_size(size).show(ctx, &mut contents);
                    *closed = !open;
                } else {
                    *closed = ctx.input(|input| input.viewport().close_requested());
                    if !*closed { egui::CentralPanel::default().show(ctx, &mut contents); }
                }
                if *closed || status.is_some() || recording.as_ref().is_some_and(|source| source.export_requested()) {
                    ctx.request_repaint_of(egui::ViewportId::ROOT);
                }
            },
        );
}

impl PlotPanelState {
    fn detached_title(&self) -> &'static str {
        if self.mimo.is_some() || self.frozen_series.is_some() || self.workspace_preview.is_some() { self.title }
        else { analysis_trace_name(self.trace).unwrap_or("Analysis Plot") }
    }

    fn visible_title(&self) -> &str {
        self.labels.title.as_deref().unwrap_or_else(|| self.detached_title())
    }
}

fn render_acquisition_window(
    ui: &mut egui::Ui, mut panels: [&mut PlotPanelState; 2], snapshot: &Snapshot,
    visible_channels: &[bool], p: Palette, status: &mut Option<String>,
) {
    ui.horizontal(|ui| {
        let tips = panels.iter().any(|panel| panel.data_tips_active());
        if ui.selectable_label(tips, "数据标注").clicked() {
            for panel in panels.iter_mut() { panel.toggle_data_tips(!tips); }
        }
        if ui.add_enabled(panels.iter().any(|panel| !panel.annotations.is_empty()),
            egui::Button::new("清除标注")).clicked() {
            for panel in panels.iter_mut() { panel.annotations.clear(); }
        }
        if ui.button("自动范围").clicked() {
            for panel in panels.iter_mut() { panel.change_view([None; 2]); }
        }
    });
    let height = (ui.available_height() - ui.spacing().item_spacing.y) / 2.;
    for (index, slot) in [PlotSlot::Upper, PlotSlot::Lower].into_iter().enumerate() {
        let panel = &mut panels[index];
        let tips = panel.data_tips_active();
        render_plot(ui, panel, snapshot, slot, visible_channels, p, height, None, status, false,
            PlotChrome::DetachedAcquisition);
        let updated = panel.data_tips_active();
        if tips != updated { panels[1 - index].toggle_data_tips(updated); }
    }
}

fn acquisition_window_title(panel: &PlotPanelState) -> String {
    let trace = match panel.trace {
        TraceKind::Time => "y(t)",
        TraceKind::Autospectrum => "aspec",
        TraceKind::Psd => "PSD",
        TraceKind::Fft => "fft",
        TraceKind::Frf => "xfer",
        TraceKind::CrossSpectrum => "cspec",
        TraceKind::Coherence => "coh",
        TraceKind::AutoCorrelation => "acor",
        TraceKind::CrossCorrelation => "ccor",
        TraceKind::ImpulseResponse => "impulse",
        TraceKind::Cumulative => "CumPSD",
        TraceKind::ThirdOctave => "地基振动",
        TraceKind::DynamicStiffness => "动刚度",
        TraceKind::Xy => "XY",
    };
    let mode = acquisition_axis::value_label(panel.trace, panel.value_mode,
        panel.acquisition_value_log.unwrap_or(panel.log_y));
    format!("{} - {trace} / {mode}", panel.title)
}

fn acquisition_axis_titles(snapshot: &Snapshot, panel: &PlotPanelState, slot: PlotSlot) -> Option<[String; 2]> {
    use vna_core::units::physical;

    if snapshot.plot_log(slot).is_some() || panel.channel_plane() || panel.trace == TraceKind::Psd {
        return None;
    }
    let session = &snapshot.session;
    let archived = panel.show_vna_spectra && archived_trace(panel.trace)
        && snapshot.datasets.iter().any(|entry| Some(entry.id) == snapshot.active_dataset && !entry.vna_curves.is_empty());
    let analysis = snapshot.analysis.as_ref().filter(|_| !archived);
    let reference_name = analysis.and_then(|result| result.channels.get(result.options.reference_channel))
        .map(|source| source.name.as_str())
        .or(panel.vna_reference.as_deref().filter(|_| archived))
        .unwrap_or(&session.acquisition.reference_channel);
    let calibration = |channel: &vna_core::ChannelConfig| {
        let unit = channel.engineering_unit.trim();
        if let Some(source) = analysis.and_then(|result| result.channels.iter().find(|source| source.name == channel.name)) {
            (source.unit.clone(), 1.)
        } else if archived && !panel.legacy_display_units {
            let source = physical(unit);
            (source.unit, channel.db_reference * source.scale)
        } else {
            (unit.to_owned(), channel.db_reference)
        }
    };
    let log = panel.acquisition_value_log.unwrap_or(panel.log_y);
    let mut labels = acquisition_axis::session_axis_labels(session, panel.trace, panel.value_mode, log,
        reference_name, calibration)?;
    if let Some(unit) = panel.axis_unit().symbol() {
        labels[0] = unit.into();
    }
    Some(labels)
}

fn analysis_trace_name(kind: TraceKind) -> Option<&'static str> {
    analysis_main_controls::trace_name(kind)
}

fn change_plot_trace(panel: &mut PlotPanelState, snapshot: &Snapshot, kind: TraceKind, analysis: bool) {
    let previous_axis = channels_for_plot(snapshot, panel).get(panel.xy_channel);
    panel.trace = kind;
    panel.xy_channel = channels_for_plot(snapshot, panel).iter()
        .position(|name| Some(name) == previous_axis).unwrap_or(0);
    panel.log_y = matches!(kind, TraceKind::Psd | TraceKind::ThirdOctave | TraceKind::DynamicStiffness);
    panel.value_mode = match kind {
        TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse => ValueMode::Real,
        TraceKind::Psd | TraceKind::Autospectrum => ValueMode::Power,
        TraceKind::Frf if analysis => ValueMode::Db,
        _ => ValueMode::Linear,
    };
    if analysis {
        panel.log_x = matches!(kind, TraceKind::Psd | TraceKind::Cumulative
            | TraceKind::Frf | TraceKind::Coherence);
    }
    panel.styles.retain(|key, _| key.starts_with("held/"));
    panel.removed_curves.retain(|key| key.starts_with("held/"));
    panel.reset_curve_view();
}

fn render_trace_combo(ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot,
    width: f32, enabled: bool, analysis: bool, common_only: bool) {
    let assigned_xy = panel.assigned_xy;
    let label = |kind, fallback| if kind == TraceKind::Xy && assigned_xy {
        ASSIGNED_XY_LABEL
    } else if analysis {
        analysis_trace_name(kind).unwrap_or(fallback)
    } else {
        fallback
    };
    let trace_name = ALL_TRACES
        .iter()
        .find(|(k, _)| *k == panel.trace)
        .map_or("时域波形", |&(kind, name)| label(kind, name));
    ui.add_enabled_ui(enabled, |ui| {
        let selected_text = if common_only && width < 90. {
            egui::WidgetText::from(acquisition_combo_text(ui, trace_name, width))
        } else {
            egui::WidgetText::from(trace_name)
        };
        let combo = egui::ComboBox::from_id_source((panel.id, "trace"))
            .selected_text(selected_text)
            .width(width)
            .height((ui.ctx().screen_rect().height() * 0.55).max(220.0))
            .show_ui(ui, |ui| {
                let choices = if common_only { analysis_main_controls::TRACES } else { ALL_TRACES };
                for &(kind, name) in choices {
                    if ui.selectable_label(panel.trace == kind, label(kind, name)).clicked() {
                        if panel.trace != kind {
                            change_plot_trace(panel, snapshot, kind, analysis);
                        }
                        ui.close_menu();
                    }
                }
            });
        if common_only && analysis {
            combo.response.on_hover_text("切换当前图窗常用曲线类型；更多高级图像可在「帮助 → 显示设置 → 高级图像」打开");
        }
    });
}

fn render_mode_combo(ui: &mut egui::Ui, panel: &mut PlotPanelState, width: f32) {
    let mode_name = VALUE_MODES
        .iter()
        .find(|(m, _)| *m == panel.value_mode)
        .map_or("线性", |(_, l)| *l);
    egui::ComboBox::from_id_source((panel.id, "mode"))
        .selected_text(mode_name)
        .width(width)
        .show_ui(ui, |ui| {
            for &(m, label) in VALUE_MODES {
                if ui.selectable_value(&mut panel.value_mode, m, label).changed() {
                    panel.reset_view_once = true;
                }
            }
        });
}

fn render_acquisition_trace_combo(ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot,
    width: f32, enabled: bool) {
    use acquisition_options::{ADVANCED, COMMON};

    let advanced = ADVANCED.iter().find(|option| option.trace == panel.trace);
    let label = COMMON.iter().find(|option| option.trace == panel.trace)
        .or(advanced).map(|option| option.label)
        .unwrap_or(if panel.trace == TraceKind::Xy { "XY" } else { "PSD" });
    ui.add_enabled_ui(enabled, |ui| {
        egui::ComboBox::from_id_source((panel.id, "trace"))
            .selected_text(acquisition_combo_text(ui, label, width))
            .width(width)
            .height((ui.ctx().screen_rect().height() * 0.85).max(420.0))
            .show_ui(ui, |ui| {
                for option in COMMON.iter().chain(advanced) {
                    if ui.selectable_label(panel.trace == option.trace, option.label).clicked()
                        && panel.trace != option.trace {
                        panel.select_acquisition_trace(option, snapshot);
                    }
                }
            });
    });
}

fn render_acquisition_mode_combo(ui: &mut egui::Ui, panel: &mut PlotPanelState, width: f32) {
    let options = acquisition_options::modes(panel.trace);
    if options.is_empty() {
        render_mode_combo(ui, panel, width);
        return;
    }
    let mode = if panel.value_mode == ValueMode::Raw
        && matches!(panel.trace, TraceKind::Time | TraceKind::AutoCorrelation
            | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse)
    {
        ValueMode::Real
    } else if panel.value_mode == ValueMode::Linear && panel.trace != TraceKind::Autospectrum {
        ValueMode::Mag
    } else {
        panel.value_mode
    };
    let log_y = panel.acquisition_value_log.unwrap_or(panel.log_y);
    let selected = options.iter().find(|&&(_, value, log)| value == mode && log == log_y)
        .or_else(|| options.iter().find(|&&(_, value, _)| value == mode));
    let label = selected.map_or("原存档模式", |&(label, _, _)| label);
    egui::ComboBox::from_id_source((panel.id, "mode"))
        .selected_text(acquisition_combo_text(ui, label, width))
        .width(width)
        .height((ui.ctx().screen_rect().height() * 0.85).max(360.0))
        .show_ui(ui, |ui| {
            for &(label, mode, log_y) in options {
                let current = selected.is_some_and(|option| option.0 == label);
                if ui.selectable_label(current, label).clicked() && !current {
                    panel.select_acquisition_mode(mode, log_y);
                }
            }
        });
}

fn render_xunit_combo(ui: &mut egui::Ui, panel: &mut PlotPanelState, is_sample_axis: bool, width: f32) {
    let choices = if panel.channel_plane() || is_sample_axis {
        &[][..]
    } else {
        XAxisUnit::choices(panel.trace)
    };
    if !choices.is_empty() {
        let effective = panel.x_unit.effective(choices);
        let cur_label = choices.iter().find(|(u, _)| *u == effective).map_or("s", |(_, l)| *l);
        egui::ComboBox::from_id_source((panel.id, "xunit"))
            .selected_text(cur_label)
            .width(width)
            .show_ui(ui, |ui| {
                for &(u, label) in choices {
                    let previous = panel.ranges();
                    let old_unit = panel.axis_unit();
                    if ui.selectable_value(&mut panel.x_unit, u, label).changed() {
                        let new_unit = panel.axis_unit();
                        for marker in [&mut panel.marker_a, &mut panel.marker_b].into_iter().flatten() {
                            marker[0] = new_unit.display(old_unit.canonical(marker[0]));
                        }
                        panel.restore_ranges(previous);
                    }
                }
            });
    }
}

fn is_acquisition_pair(trace: TraceKind) -> bool {
    matches!(trace, TraceKind::Frf | TraceKind::Coherence | TraceKind::DynamicStiffness
        | TraceKind::CrossSpectrum | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse)
}

pub(crate) fn acquisition_follows_visible_x(trace: TraceKind, mode: Option<ValueMode>) -> bool {
    matches!(trace, TraceKind::Time | TraceKind::Autospectrum)
        || (trace == TraceKind::Frf && mode == Some(ValueMode::Db))
}

fn acquisition_trace_channels<'a>(snapshot: &'a Snapshot, panel: &PlotPanelState) -> Vec<&'a str> {
    let data = channels_for_plot(snapshot, panel);
    let configured = data.is_empty() && snapshot.dataset.is_none();
    let mut channels: Vec<_> = if configured {
        snapshot.session.ai_channels.iter().filter(|channel| channel.enabled)
            .map(|channel| channel.name.as_str()).collect()
    } else {
        data.iter().map(String::as_str).collect()
    };
    if is_acquisition_pair(panel.trace) && (configured || snapshot.dataset.is_none()) {
        let acquisition = &snapshot.session.acquisition;
        let reference = channels.iter().copied().find(|&channel| channel == acquisition.reference_channel)
            .or_else(|| channels.first().copied());
        channels.retain(|&channel| Some(channel) != reference);
        if channels.iter().any(|&name| acquisition.response_channels.iter().any(|c| c == name)) {
            channels.retain(|&name| acquisition.response_channels.iter().any(|c| c == name));
        }
    }
    channels
}

fn render_plot_channel_selector(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    visible_channels: &[bool],
    p: Palette,
) {
    let channels = acquisition_trace_channels(snapshot, panel);
    ui.label(egui::RichText::new("通道选择").strong().color(p.text));
    theme::white_list_frame(p).show(ui, |ui| {
        ui.set_min_width(ui.available_width().max(48.0));
        if channels.is_empty() {
            ui.label(egui::RichText::new("暂无通道").size(11.0).color(p.muted_text));
            return;
        }
        let spacing = ui.spacing();
        let row_height = spacing.interact_size.y.max(
            ui.text_style_height(&egui::TextStyle::Button).max(spacing.icon_width) + 2.0 * spacing.button_padding.y,
        ) + spacing.item_spacing.y;
        egui::ScrollArea::vertical()
            .id_source((panel.id, "acquisition-channels"))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .max_height((4.0 * row_height).min(ui.available_height()).max(1.0))
            .auto_shrink([false, true])
            .show(ui, |ui| for (idx, &name) in channels.iter().enumerate() {
            let mut selected = panel.channel_selection.as_ref().map_or_else(
                || snapshot.channels.iter().position(|channel| channel == name)
                    .and_then(|index| visible_channels.get(index)).copied().unwrap_or(true),
                |selection| selection.iter().any(|channel| channel == name),
            );
            let label = format!("{}  {}", idx + 1, channel_label(snapshot, name));
            let (row, response) = ui.allocate_exact_size(
                egui::vec2(ui.available_width(), ui.spacing().interact_size.y), egui::Sense::click());
            let indicator = egui::Rect::from_center_size(
                egui::pos2(row.left() + 7., row.center().y), egui::Vec2::splat(13.));
            ui.painter().rect(indicator, 2., if selected { p.success } else { p.control_bg },
                egui::Stroke::new(1., if response.hovered() { p.accent } else { p.border }));
            ui.painter().with_clip_rect(row).text(row.left_center() + egui::vec2(19., 0.),
                egui::Align2::LEFT_CENTER, &label, theme::plot_font(ui.ctx(), 9), p.text);
            response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Checkbox, selected, &label));
            if response.on_hover_text(&label).clicked() {
                selected = !selected;
                let selection = panel.channel_selection.get_or_insert_with(|| {
                    channels.iter().copied().filter(|channel| snapshot.channels.iter().position(|n| n == *channel)
                        .and_then(|index| visible_channels.get(index)).copied().unwrap_or(true))
                        .map(str::to_owned).collect()
                });
                selection.retain(|channel| channel != name);
                if selected {
                    selection.push(name.to_owned());
                }
            }
        });
    });
}

fn acquisition_curve_label<'a>(
    panel: &'a PlotPanelState, snapshot: &'a Snapshot, curve: &'a DisplaySeries,
) -> &'a str {
    let label = panel.curve_label(curve);
    if label != curve.label {
        return label;
    }
    acquisition_series_channel(snapshot, curve).map_or_else(
        || label.split_once(" [").map_or(label, |(name, _)| name),
        |channel| channel_label(snapshot, channel),
    )
}

fn acquisition_series_channel<'a>(snapshot: &'a Snapshot, curve: &DisplaySeries) -> Option<&'a str> {
    if let Some(id) = curve.key.strip_prefix("ws#").and_then(|id| id.parse::<u64>().ok()) {
        snapshot.workspace.curves.iter().find(|source| source.id == id)
            .and_then(|source| source.provenance.metadata.get("vna_channel"))
            .and_then(serde_json::Value::as_str)
    } else {
        curve.key.strip_prefix("live_").or_else(|| curve.key.strip_prefix("ch_"))
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| snapshot.channels.get(index)).map(String::as_str)
    }
}

fn render_active_acquisition_curve(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, series: &[DisplaySeries], width: f32,
) {
    let active = panel.selected_curve(series);
    let active_label = active.map_or("--", |curve| acquisition_curve_label(panel, snapshot, curve));
    let mut selected = active.map(|curve| curve.key.clone());
    egui::ComboBox::from_id_source((panel.id, "active_trace"))
        .width(width)
        .selected_text(acquisition_combo_text(ui, active_label, width))
        .show_ui(ui, |ui| {
            for curve in series.iter().filter(|curve| !curve.is_reference && !panel.curve_hidden(curve)) {
                let label = acquisition_curve_label(panel, snapshot, curve);
                if ui.selectable_label(selected.as_deref() == Some(curve.key.as_str()), label).clicked() {
                    selected = Some(curve.key.clone());
                }
            }
        }).response.on_hover_text(active_label);
    panel.selected_curve = selected;
}

fn acquisition_combo_text(ui: &egui::Ui, label: &str, width: f32) -> Arc<egui::Galley> {
    let spacing = ui.spacing();
    let width = (width - 2. * spacing.button_padding.x - spacing.icon_width - spacing.icon_spacing).max(1.);
    let mut text = egui::text::LayoutJob::simple(label.to_owned(),
        egui::TextStyle::Button.resolve(ui.style()), Color32::PLACEHOLDER, width);
    text.wrap = egui::text::TextWrapping::truncate_at_width(width);
    ui.fonts(|fonts| fonts.layout_job(text))
}

fn acquisition_axis_control_label(ui: &mut egui::Ui, label: &str, width: f32, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, ui.spacing().interact_size.y), egui::Sense::hover());
    ui.painter().rect_filled(rect, 3., p.cell_bg);
    ui.painter().text(rect.left_center() + egui::vec2(5., 0.), egui::Align2::LEFT_CENTER,
        label, theme::plot_font(ui.ctx(), 8), p.text);
}

fn render_plot_data_source_menu(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    visible_channels: &[bool],
) {
    if panel.trace == TraceKind::Fft && ui.checkbox(&mut panel.fft_channel_plane, "FFT 通道平面").changed() {
        panel.reset_view_once = true;
    }
    if panel.workbench_psd_source().is_none() && archived_trace(panel.trace) && has_vna_spectra(snapshot) {
        let previous_axis = channels_for_plot(snapshot, panel).get(panel.xy_channel);
        if ui.checkbox(&mut panel.show_vna_spectra, "VNA 存档谱").changed() {
            panel.reset_view_once = true;
            panel.xy_channel = channels_for_plot(snapshot, panel).iter()
                .position(|name| Some(name) == previous_axis).unwrap_or(0);
            if !panel.show_vna_spectra { panel.channel_selection = None; }
        }
        if panel.show_vna_spectra {
            ui.checkbox(&mut panel.legacy_display_units, "原存档工程单位");
            let mut corrected = panel.legacy_window_correction.unwrap_or(false);
            if ui.checkbox(&mut corrected, "窗修正").changed() {
                panel.legacy_window_correction = Some(corrected);
            }
            ui.menu_button("参考通道", |ui| {
                ui.selectable_value(&mut panel.vna_reference, None, "全部");
                for name in channels_for_plot(snapshot, panel) {
                    ui.selectable_value(&mut panel.vna_reference, Some(name.clone()), name);
                }
            });
            ui.menu_button("存档通道", |ui| {
                let channels = channels_for_plot(snapshot, panel);
                for name in channels {
                    let mut selected = panel.channel_selection.as_ref().map_or_else(
                        || snapshot.channels.iter().position(|channel| channel == name)
                            .and_then(|index| visible_channels.get(index)).copied().unwrap_or(true),
                        |selection| selection.contains(name));
                    if ui.checkbox(&mut selected, name).changed() {
                        let selection = panel.channel_selection.get_or_insert_with(|| {
                            channels.iter().filter(|channel| snapshot.channels.iter().position(|name| name == *channel)
                                .and_then(|index| visible_channels.get(index)).copied().unwrap_or(true))
                                .cloned().collect()
                        });
                        selection.retain(|channel| channel != name);
                        if selected { selection.push(name.clone()); }
                    }
                }
            });
        }
    }
    if panel.channel_plane() {
        let channels = channels_for_plot(snapshot, panel);
        if !channels.is_empty() {
            ui.menu_button("X 通道", |ui| {
                for (index, name) in channels.iter().enumerate() {
                    if ui.selectable_value(&mut panel.xy_channel, index, name).changed() {
                        panel.reset_view_once = true;
                    }
                }
            });
            ui.menu_button("X 分量", |ui| {
                for (value, label) in [(ValueMode::Real, "实部"), (ValueMode::Mag, "幅值"), (ValueMode::Imag, "虚部")] {
                    if ui.selectable_value(&mut panel.xy_x_mode, value, label).changed() {
                        panel.reset_view_once = true;
                    }
                }
            });
        }
    }
}

fn render_range_controls(ui: &mut egui::Ui, panel: &mut PlotPanelState, status_toast: &mut Option<String>) {
    let mut draft = panel.range_draft.unwrap_or((
        panel.manual_x, [panel.manual_x_min, panel.manual_x_max],
        panel.manual_y, [panel.manual_y_min, panel.manual_y_max],
    ));
    ui.checkbox(&mut draft.0, "手动横轴范围");
    ui.horizontal(|ui| {
        ui.add_enabled(draft.0, egui::DragValue::new(&mut draft.1[0]).prefix("X起 "));
        ui.add_enabled(draft.0, egui::DragValue::new(&mut draft.1[1]).prefix("X止 "));
    });
    ui.checkbox(&mut draft.2, "手动纵轴范围");
    ui.horizontal(|ui| {
        ui.add_enabled(draft.2, egui::DragValue::new(&mut draft.3[0]).prefix("Y起 "));
        ui.add_enabled(draft.2, egui::DragValue::new(&mut draft.3[1]).prefix("Y止 "));
    });
    panel.range_draft = Some(draft);
    ui.horizontal(|ui| {
        if ui.button("应用范围").clicked() {
            let unit = panel.axis_unit();
            let ranges = [draft.0.then_some(draft.1.map(|x| unit.canonical(x))), draft.2.then_some(draft.3)];
            if let Some(ranges) = transform_ranges(ranges, panel.log_axes(), true) {
                panel.change_view(ranges);
                ui.close_menu();
            } else {
                *status_toast = Some("轴范围必须递增，对数轴仅接受正值。".into());
            }
        }
        if ui.button("恢复自动").clicked() {
            panel.change_view([None, None]);
            ui.close_menu();
        }
        panel.render_view_history(ui);
    });
}

fn apply_wheel_zoom(plot: &mut egui_plot::PlotUi, pointer: egui::Pos2, angle: f64) -> [bool; 2] {
    let canvas = plot.response().rect;
    let axes = if canvas.contains(pointer) {
        [plot.response().hovered(); 2]
    } else {
        // The bottom axis spans the canvas width and the left axis spans its height.
        [pointer.x >= canvas.left() && pointer.y > canvas.bottom(),
         pointer.x < canvas.left() && pointer.y <= canvas.bottom()]
    };
    let [x, y] = wheel::span_scales(angle, axes).map(|scale| scale.recip() as f32);
    let axes = [x != 1., y != 1.];
    if axes == [false; 2] || ![x, y].into_iter().all(|factor| factor.is_finite() && factor > 0.) {
        return [false; 2];
    }

    let transform = PlotTransform::new(canvas, plot.plot_bounds(), false, false);
    let anchor = transform.value_from_position(pointer);
    let anchor = PlotPoint::new(
        if axes[0] { anchor.x } else { 0. },
        if axes[1] { anchor.y } else { 0. },
    );
    let auto = plot.auto_bounds();
    plot.zoom_bounds(egui::vec2(x, y), anchor);
    plot.set_auto_bounds(egui::Vec2b::new(auto.x && !axes[0], auto.y && !axes[1]));
    axes
}

pub(crate) const ANALYSIS_PLOT_TOOLBAR_WIDTH: f32 = 228.;

pub(crate) fn wheel_angle(input: &egui::InputState) -> f64 {
    let mut angles = input.events.iter().filter_map(|event| match event {
        egui::Event::MouseWheel { delta, unit, .. } => Some(f64::from(delta.y) * match unit {
            egui::MouseWheelUnit::Line => 120.,
            egui::MouseWheelUnit::Point => 120. / 50.,
            egui::MouseWheelUnit::Page => 120.,
        }),
        _ => None,
    });
    // egui-winit maps one wheel line to 50 scroll points.
    angles.next().map_or(f64::from(input.raw_scroll_delta.y) * (120. / 50.),
        |first| first + angles.sum::<f64>())
}

fn render_plot(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, slot: PlotSlot,
    visible_channels: &[bool], p: Palette, height: f32, link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>, allow_detach: bool, chrome: PlotChrome,
) -> egui::Response {
    render_plot_with_collapse(
        ui, panel, snapshot, slot, visible_channels, p, height,
        link_x_group, status_toast, allow_detach, chrome, None, None,
    )
}

fn render_plot_with_collapse(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, slot: PlotSlot,
    visible_channels: &[bool], p: Palette, height: f32, link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>, allow_detach: bool, chrome: PlotChrome,
    mut collapse: Option<(&mut bool, bool)>,
    mut recording: Option<&mut crate::recording_plot::RecordingPlot>,
) -> egui::Response {
    let main_plot = chrome.is_main_analysis();
    let empty_stack = chrome == PlotChrome::EmptyAnalysisHeaderBar;
    if main_plot || matches!(chrome, PlotChrome::Workspace { .. }) {
        panel.allow_curve_removal = true;
    }
    if !panel.exporting_image {
        panel.sync_analysis_interaction();
    }
    let log_plot = snapshot.plot_log(slot);
    let log_source = log_plot.as_ref().and_then(|log| snapshot.workspace.log_sources.get(&log.source));
    let host_log = snapshot.log_page.as_deref().filter(|_| panel.host_log)
        .map(|plot| (plot, snapshot.workspace.as_ref()));

    let frame = match chrome {
        PlotChrome::LeftAxisSidebar => egui::Frame::none()
            .fill(p.plot_workspace_bg)
            .inner_margin(egui::Margin { left: 2.0, right: 2.0, top: 1.0, bottom: 1.0 }),
        PlotChrome::AcquisitionCanvasOnly => theme::plot_paper_frame(p),
        PlotChrome::AnalysisHeaderBar | PlotChrome::EmptyAnalysisHeaderBar => egui::Frame::none()
            .fill(p.card_bg)
            .stroke(egui::Stroke::new(1.0, p.subtle_border))
            .rounding(egui::Rounding::same(6.0))
            .inner_margin(egui::Margin { left: 6.0, right: 6.0, top: 1.0, bottom: 1.0 }),
        PlotChrome::Workspace { .. } | PlotChrome::Diagnostic => egui::Frame::none()
            .fill(p.card_bg)
            .stroke(egui::Stroke::new(1.0, p.subtle_border))
            .rounding(egui::Rounding::same(8.0))
            .inner_margin(egui::Margin { left: 4.0, right: 4.0, top: 2.0, bottom: 1.0 }),
        PlotChrome::Standard => theme::card_frame(p),
        PlotChrome::DetachedAnalysis | PlotChrome::DetachedDiagnostic | PlotChrome::DetachedAcquisition => egui::Frame::none()
            .fill(p.card_bg)
            .stroke(egui::Stroke::new(1.0, p.subtle_border))
            .rounding(egui::Rounding::same(6.0))
            .inner_margin(egui::Margin::same(4.)),
    };
    let plot_bottom = ui.next_widget_position().y + height - frame.inner_margin.bottom - frame.stroke.width;
    let mut open_detached = false;
    let mut export_csv = false;
    let mut export_log_timestamps = false;
    let mut detached_axes = None;
    let mut export_axes = None;
    let response = frame.show(ui, |ui| {
        if main_plot {
            ui.spacing_mut().item_spacing.y = 1.;
        }
        let total_width = ui.available_width().max(64.0);
        let strip_width = if chrome == PlotChrome::LeftAxisSidebar && total_width >= 260.0 {
            (total_width - 180.0).min(ACQUISITION_AXIS_STRIP_WIDTH)
        } else {
            0.0
        };
        let mut draw_canvas_area = |ui: &mut egui::Ui, panel: &mut PlotPanelState, plot_width: f32| {
        let mut header_legend_rect: Option<egui::Rect> = None;
        let cached = if main_plot {
            let slot_badge = match slot {
                PlotSlot::Upper => "1",
                PlotSlot::Lower => "2",
                PlotSlot::Third => "3",
            };
            let compact = plot_width < 301.;
            let trace_width = if compact { 56. } else { 84. };
            let cached = panel.series(snapshot, slot, visible_channels, p.dark);
            let show_inline_chips = panel.inline_legend
                && panel.appearance.legend_size != LegendSize::Hidden
                && !cached.0.is_empty()
                && cached.0.iter().filter(|c| !panel.curve_hidden(c)).count() <= 4
                && plot_width >= 260.;
            let header_h = 21.0;
            let header_resp = ui.allocate_ui_with_layout(
                egui::vec2(plot_width, header_h),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                ui.set_height(header_h);
                ui.spacing_mut().item_spacing.x = if compact { 4. } else { 5. };
                ui.spacing_mut().interact_size.y = 18.;
                ui.spacing_mut().button_padding = egui::vec2(if compact { 4. } else { 5. }, 0.5);
                if compact {
                    ui.spacing_mut().icon_width = 10.;
                    ui.spacing_mut().icon_spacing = 4.;
                }
                if let Some((open, can_collapse)) = collapse.as_mut() {
                    let allow_toggle = !**open || *can_collapse;
                    let (chev_rect, chev_resp) = ui.allocate_exact_size(
                        egui::vec2(16., 18.),
                        if allow_toggle { egui::Sense::click() } else { egui::Sense::hover() },
                    );
                    if chev_resp.hovered() && allow_toggle {
                        ui.painter().rect_filled(chev_rect, 3.0, p.accent_soft);
                    }
                    let c = chev_rect.center();
                    let tri = if **open {
                        vec![
                            egui::pos2(c.x - 4.0, c.y - 2.0),
                            egui::pos2(c.x + 4.0, c.y - 2.0),
                            egui::pos2(c.x, c.y + 3.0),
                        ]
                    } else {
                        vec![
                            egui::pos2(c.x - 2.0, c.y - 4.0),
                            egui::pos2(c.x + 3.0, c.y),
                            egui::pos2(c.x - 2.0, c.y + 4.0),
                        ]
                    };
                    let tri_col = if allow_toggle { p.accent } else { p.muted_text.gamma_multiply(0.45) };
                    ui.painter().add(egui::Shape::convex_polygon(tri, tri_col, egui::Stroke::NONE));
                    let hint = if !**open {
                        "展开图窗"
                    } else if *can_collapse {
                        "折叠图窗"
                    } else {
                        "至少保留 1 张展开图窗"
                    };
                    let chev_resp = if allow_toggle {
                        chev_resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                    } else {
                        chev_resp
                    }.on_hover_text(hint);
                    if chev_resp.clicked() && allow_toggle {
                        **open = !**open;
                    }
                }
                let (badge_rect, _) = ui.allocate_exact_size(egui::vec2(16., 16.), egui::Sense::hover());
                ui.painter().rect_filled(badge_rect, 4.0, p.accent_soft);
                ui.painter().text(
                    badge_rect.center(),
                    egui::Align2::CENTER_CENTER,
                    slot_badge,
                    egui::FontId::monospace(10.0),
                    p.accent,
                );
                render_trace_combo(ui, panel, snapshot, trace_width, log_plot.is_none(), true, true);
                if show_inline_chips {
                    header_legend_rect = render_inline_legend_chips(
                        ui,
                        panel,
                        snapshot,
                        &cached.0,
                        p,
                        chrome,
                        (plot_width - trace_width - 195.).max(70.),
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 4.;
                    let flat_btn = |text: &str, active: bool| {
                        let label = egui::RichText::new(text)
                            .size(if compact { 11. } else { 11.5 })
                            .color(if active { p.accent } else { p.text });
                        egui::Button::new(label)
                            .fill(if active { p.accent_soft } else { Color32::TRANSPARENT })
                            .stroke(if active {
                                egui::Stroke::new(1.0, p.accent)
                            } else {
                                egui::Stroke::new(1.0, p.subtle_border)
                            })
                            .rounding(egui::Rounding::same(4.0))
                    };
                    if ui.add_sized([if compact { 50. } else { 60. }, 19.], flat_btn("导出数据", false))
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        export_csv = true;
                    }
                    let interp_on = panel.interpolation_steps.is_some();
                    if ui.add_enabled_ui(recording.is_none(), |ui| {
                        ui.add_sized([if compact { 32. } else { 38. }, 19.], flat_btn("插值", interp_on))
                    }).inner
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        let can_interpolate = log_plot.is_none() && panel.workspace_can_interpolate()
                            && !traces::is_nyquist(panel.trace, panel.value_mode)
                            && cached.0.iter().any(|curve| !curve.is_reference && !panel.curve_hidden(curve));
                        if can_interpolate {
                            panel.open_interpolation(&cached.0);
                        } else {
                            *status_toast = Some("当前图窗没有可插值曲线".into());
                        }
                    }
                    if allow_detach
                        && ui.add_sized([if compact { 32. } else { 38. }, 19.], flat_btn("图窗", false))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                    {
                        open_detached = cached.0.iter().any(|curve| !panel.curve_hidden(curve));
                        if !open_detached {
                            panel.choose_for_analysis();
                            *status_toast = Some("Current plot is empty".into());
                        }
                    }
                });
            });
            let is_expanded = collapse.as_ref().map_or(true, |(open, _)| **open);
            if !is_expanded {
                panel.painted_legend = header_legend_rect;
                return;
            }
            let sep_y = header_resp.response.rect.bottom() + 1.0;
            ui.painter().hline(
                header_resp.response.rect.left()..=header_resp.response.rect.right(),
                sep_y,
                egui::Stroke::new(1.0, p.subtle_border),
            );
            cached
        } else {
            if chrome == PlotChrome::Standard {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(panel.title).strong().color(p.accent));
                    ui.separator();
                    render_trace_combo(ui, panel, snapshot, 124.0, log_plot.is_none(), false, false);
                    render_mode_combo(ui, panel, 84.0);
                    render_xunit_combo(ui, panel, log_source.is_some_and(|s| s.sample_axis), 52.0);
                });
            } else if chrome == PlotChrome::DetachedAcquisition {
                ui.vertical_centered(|ui| { ui.label(acquisition_window_title(panel)); });
            }
            panel.series(snapshot, slot, visible_channels, p.dark)
        };
        let (series, x_label, y_label, available_channels) = cached.as_ref();
        let mut recording = recording.as_deref_mut().filter(|source| {
            panel.trace == TraceKind::Time && !panel.cleared && !series.is_empty()
                && series.iter().all(|curve| source.channel(&curve.key, available_channels).is_some())
        });
        if let Some(source) = &mut recording { source.prepare(ui.ctx()); }
        let recording_info = recording.as_ref().and_then(|source| source.info());
        let acquisition_plot = matches!(chrome, PlotChrome::LeftAxisSidebar | PlotChrome::AcquisitionCanvasOnly);
        let acquisition = acquisition_plot || chrome == PlotChrome::DetachedAcquisition;
        if acquisition {
            panel.skip_unusable_selection(series);
        }
        let curve_width_scale = if acquisition && !panel.exporting_image {
            ui.ctx().pixels_per_point().recip()
        } else {
            1.
        };
        let foundation_plot = panel.foundation_plot && matches!(chrome, PlotChrome::Workspace { .. });
        let keep_title_row = foundation_plot;
        let keep_axis_gutters = main_plot || foundation_plot || matches!(chrome, PlotChrome::Workspace { title_in_toolbar: true });
        let empty_diagnostic = chrome == PlotChrome::Diagnostic && series.is_empty()
            && panel.labels.x.is_none() && panel.labels.y.is_none();
        let initial_empty = main_plot && snapshot.dataset.is_none() && series.is_empty()
            && panel.labels.title.is_none() && panel.labels.x.is_none() && panel.labels.y.is_none();
        let analysis_plot = matches!(chrome.context(), Some(context::ContextKind::Analysis | context::ContextKind::Diagnostic));
        let removed_last_curve = series.is_empty() && !panel.removed_curves.is_empty();
        let main_has_custom_title = main_plot && panel.labels.title.is_some();
        let main_no_valid_data = main_plot && series.is_empty() && !initial_empty && !empty_stack
            && !panel.cleared && !removed_last_curve && panel.labels.title.is_none()
            && !panel.visible_title().is_empty();
        let show_title = if main_plot {
            main_has_custom_title
        } else {
            !matches!(chrome, PlotChrome::Workspace { title_in_toolbar: true }) || panel.labels.title.is_some()
        };
        let title_visible = show_title && analysis_plot && !initial_empty
            && (!empty_stack || panel.labels.title.is_some()) && !panel.cleared
            && !removed_last_curve && !panel.visible_title().is_empty();
        let title_size = egui::vec2(plot_width, if main_plot { 18. }
            else { ui.text_style_height(&egui::TextStyle::Body).ceil() });
        if acquisition_plot {
            let show_inline_chips = panel.inline_legend
                && panel.appearance.legend_size != LegendSize::Hidden
                && !series.is_empty()
                && series.iter().filter(|c| !panel.curve_hidden(c)).count() <= 4
                && plot_width >= 200.;
            if show_inline_chips {
                let acq_header_h = 21.0;
                let header_resp = ui.allocate_ui_with_layout(
                    egui::vec2(plot_width, acq_header_h),
                    egui::Layout::left_to_right(egui::Align::Center),
                    |ui| {
                        ui.set_height(acq_header_h);
                        ui.spacing_mut().item_spacing.x = 4.;
                        ui.spacing_mut().interact_size.y = 18.;
                        header_legend_rect = render_inline_legend_chips(
                            ui,
                            panel,
                            snapshot,
                            series,
                            p,
                            chrome,
                            (plot_width - 8.).max(70.),
                        );
                    },
                );
                ui.painter().hline(
                    header_resp.response.rect.left()..=header_resp.response.rect.right(),
                    header_resp.response.rect.bottom() + 1.0,
                    egui::Stroke::new(1.0, p.subtle_border),
                );
            }
        } else if title_visible {
            let title = if empty_diagnostic && panel.labels.title.is_none() {
                panel.title
            } else {
                panel.visible_title()
            };
            let display_title = if main_plot && series.is_empty() && panel.labels.title.is_none() {
                format!("{title} (no valid data)")
            } else {
                title.to_owned()
            };
            let mut text = egui::RichText::new(display_title);
            if matches!(chrome, PlotChrome::Diagnostic | PlotChrome::DetachedDiagnostic) {
                text = text.font(theme::plot_font(ui.ctx(), 11));
            }
            let label = egui::Label::new(text).truncate(true).sense(egui::Sense::click());
            let response = if keep_title_row || main_plot {
                ui.add_sized(title_size, label)
            } else {
                ui.vertical_centered(|ui| ui.add(label)).inner
            };
            if response.on_hover_cursor(egui::CursorIcon::Text).on_hover_text("双击编辑").double_clicked() {
                panel.label_editor = Some(labels::Editor::text(labels::TextTarget::Title, title));
            }
        } else if keep_title_row {
            ui.allocate_space(title_size);
        }

        if chrome == PlotChrome::Standard {
        ui.horizontal_wrapped(|ui| {
            if panel.channel_plane() && !available_channels.is_empty() {
                let x_idx = panel.xy_channel.min(available_channels.len() - 1);
                let name = &available_channels[x_idx];
                let label: String = name.chars().take(12).collect();
                let label = if label.len() < name.len() { format!("{label}…") } else { label };
                let combo = egui::ComboBox::from_id_source((panel.id, "xy_ch"))
                    .selected_text(format!("X: {label}"))
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        for (idx, name) in available_channels.iter().enumerate() {
                            ui.selectable_value(&mut panel.xy_channel, idx, name);
                        }
                    });
                combo.response.on_hover_text(name);
                egui::ComboBox::from_id_source((panel.id, "xy_component"))
                    .selected_text(match panel.xy_x_mode { ValueMode::Mag => "幅值", ValueMode::Imag => "虚部", _ => "实部" })
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        for (value, label) in [(ValueMode::Real, "实部"), (ValueMode::Mag, "幅值"), (ValueMode::Imag, "虚部")] {
                            if ui.selectable_value(&mut panel.xy_x_mode, value, label).changed() {
                                panel.reset_view_once = true;
                            }
                        }
                    });
            }
            ui.menu_button("数据源", |ui| {
                render_plot_data_source_menu(ui, panel, snapshot, visible_channels);
            });
            if strip_width <= 0.0 {
                if panel.supports_integration() {
                    let cur = INTEGRATION_LABELS
                        .get(panel.integration_index.saturating_sub(1))
                        .copied()
                        .unwrap_or("原始");
                    egui::ComboBox::from_id_source((panel.id, "integ"))
                        .selected_text(cur)
                        .width(70.0)
                        .show_ui(ui, |ui| {
                            for (idx, &label) in INTEGRATION_LABELS.iter().enumerate() {
                                ui.selectable_value(&mut panel.integration_index, idx + 1, label);
                            }
                        });
                }

                if ui.selectable_label(panel.log_x, "LogX").clicked() {
                    panel.log_x = !panel.log_x;
                    panel.reset_view_once = true;
                }
                if ui.selectable_label(panel.log_y, "LogY").clicked() {
                    panel.log_y = !panel.log_y;
                    panel.reset_view_once = true;
                }
            }

            // A/B marker buttons
            ui.separator();
            let pick_a = panel.marker_pick == MarkerPickMode::PickA;
            if ui.selectable_label(pick_a, "标 A").on_hover_text("激活后单击图窗放置 A 标记").clicked() {
                panel.pick_marker(MarkerPickMode::PickA);
            }
            let pick_b = panel.marker_pick == MarkerPickMode::PickB;
            if ui.selectable_label(pick_b, "标 B").on_hover_text("激活后单击图窗放置 B 标记").clicked() {
                panel.pick_marker(MarkerPickMode::PickB);
            }
            if panel.marker_a.is_some() || panel.marker_b.is_some() {
                if ui.small_button("清标记").clicked() {
                    panel.clear_markers();
                }
            }
            ui.menu_button("标注", |ui| {
                if ui.selectable_label(panel.annotation_pick, "添加点标注").clicked() {
                    panel.annotation_pick = !panel.annotation_pick;
                    panel.marker_pick = MarkerPickMode::None;
                    ui.close_menu();
                }
                if !panel.annotations.is_empty() {
                    annotation_editor(ui, panel);
                }
            });

            if panel.trace == TraceKind::ThirdOctave {
                ui.menu_button("VC 参考", |ui| {
                    for (idx, level) in vc::LEVELS.iter().enumerate() {
                        ui.checkbox(&mut panel.show_vc[idx], level.name());
                    }
                });
            }

            ui.menu_button("范围", |ui| render_range_controls(ui, panel, status_toast));

            if ui.add_enabled(series.iter().any(|curve| !curve.is_reference), egui::Button::new("曲线样式").small()).clicked() {
                panel.curve_manager_open = true;
            }

            {
                if ui.add_enabled(!panel.cleared, egui::Button::new("导出 CSV").small()).clicked() {
                    export_csv = true;
                }
                ui.menu_button("图窗", |ui| {
                    if allow_detach && ui.button("在独立窗口打开").clicked() {
                        open_detached = true;
                        ui.close_menu();
                    }
                    image_actions(ui, panel);
                });
                if ui.small_button("自适应").on_hover_text("双击图窗也可重置坐标范围").clicked() {
                    panel.change_view([None, None]);
                }
                if !panel.overlays.is_empty() {
                    if ui.small_button("清叠加").clicked() {
                        panel.overlays.clear();
                    }
                    ui.checkbox(&mut panel.show_overlays, format!("叠加({})", panel.overlays.len()));
                }
                if ui.small_button("捕获叠加").on_hover_text("将当前图窗曲线固定为虚线参考对比").clicked() {
                    panel.capture_overlay(series, available_channels, status_toast);
                }
            }
        });
        }

        // A/B marker readout strip (only consumes space when markers exist or picking active)
        if !panel.marker_follows_cursor
            && (panel.marker_a.is_some() || panel.marker_b.is_some() || panel.marker_pick != MarkerPickMode::None)
        {
            ui.horizontal_wrapped(|ui| {
                if panel.marker_pick != MarkerPickMode::None {
                    let msg = if panel.marker_pick == MarkerPickMode::PickA {
                        "单击图窗放置标记 A"
                    } else {
                        "单击图窗放置标记 B"
                    };
                    theme::pill_badge(ui, msg, p.warning, Color32::WHITE);
                }
                if let Some(a) = panel.marker_a {
                    theme::pill_badge(
                        ui,
                        &format!("A: ({}, {})", format_eng(a[0]), format_eng(a[1])),
                        Color32::from_rgb(0xC9, 0x85, 0x1F),
                        Color32::WHITE,
                    );
                }
                if let Some(b) = panel.marker_b {
                    theme::pill_badge(
                        ui,
                        &format!("B: ({}, {})", format_eng(b[0]), format_eng(b[1])),
                        p.accent,
                        Color32::WHITE,
                    );
                }
                if let (Some(a), Some(b)) = (panel.marker_a, panel.marker_b) {
                    let dx = b[0] - a[0];
                    let dy = b[1] - a[1];
                    let ratio_str = if a[1].abs() > 1e-30 {
                        format!(" · B/A={:.3}", b[1] / a[1])
                    } else {
                        String::new()
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "B−A: ΔX={} · ΔY={}{}",
                            format_eng(dx),
                            format_eng(dy),
                            ratio_str
                        ))
                        .font(egui::FontId::monospace(11.5))
                        .color(p.text),
                    );
                }
            });
        }

        if !acquisition_plot && !main_plot && chrome != PlotChrome::Diagnostic {
            ui.add_space(4.0);
        }

        let [log_x, log_y] = if empty_stack { [false; 2] } else { panel.log_axes() };
        let draw = if recording_info.is_some() {
            Arc::new(DrawPoints::Vector(Vec::new()))
        } else {
            panel.draw_points(&cached, [log_x, log_y])
        };
        let mut axis_labels = if acquisition {
            acquisition_axis_titles(snapshot, panel, slot)
        } else {
            None
        }.unwrap_or_else(|| [x_label.clone(), y_label.clone()]);
        if recording_info.is_some() { axis_labels[1] = "V".into(); }
        if initial_empty || empty_diagnostic || empty_stack {
            axis_labels = Default::default();
        } else if main_plot && log_plot.is_none() && !panel.channel_plane()
            && !traces::is_nyquist(panel.trace, panel.value_mode)
        {
            if panel.axis_unit() == XAxisUnit::Native {
                if let Some(label) = analysis_main_controls::x_label(panel.trace) {
                    axis_labels[0] = label.into();
                }
            }
            if panel.trace == TraceKind::Time && matches!(panel.value_mode, ValueMode::Real | ValueMode::Linear) {
                if let Some(label) = analysis_main_controls::time_y_label(&axis_labels[1]) {
                    axis_labels[1] = label.into();
                }
            }
            if matches!((panel.trace, panel.value_mode), (TraceKind::Frf, ValueMode::Db)
                | (TraceKind::Coherence, ValueMode::Linear))
            {
                if let Some(label) = analysis_main_controls::spectral_y_label(panel.trace) {
                    axis_labels[1] = label.into();
                }
            }
        }
        for (label, custom) in axis_labels.iter_mut().zip([&panel.labels.x, &panel.labels.y]) {
            if let Some(custom) = custom { label.clone_from(custom); }
        }
        if open_detached { detached_axes = Some(axis_labels.clone()); }
        let [xl, yl] = axis_labels.clone();
        let axis_unit = if log_source.is_some_and(|source| source.sample_axis) { XAxisUnit::Native }
            else { panel.axis_unit() };

        let record_axes = crate::recording_raster::Axes { x_scale: axis_unit.display(1.), logs: [log_x, log_y] };
        let plot_height = (plot_bottom - ui.next_widget_position().y).max(64.0);
        let tracking = panel.tracking && !panel.annotation_pick && chrome != PlotChrome::DetachedAcquisition;
        let pointer_in_legend = panel.painted_legend.take().is_some_and(|rect| ui.rect_contains_pointer(rect));
        let legend_hover = analysis_plot && pointer_in_legend;
        if legend_hover && panel.label_editor.is_none() {
            ui.input_mut(|input| labels::scroll_legend(input, &mut panel.appearance.legend_size));
        }
        let original_wheel = chrome.context().is_some();
        let wheel_angle = if original_wheel && !legend_hover && panel.label_editor.is_none() {
            ui.input(wheel_angle)
        } else {
            0.
        };
        let visible_time_indices: Vec<usize> = if panel.time_stacked && panel.trace == TraceKind::Time
            && !log_y && !panel.log_subplots && host_log.is_none()
        {
            series
                .iter()
                .enumerate()
                .filter(|(_, c)| !c.is_reference && !panel.curve_hidden(c))
                .map(|(i, _)| i)
                .collect()
        } else {
            Vec::new()
        };
        let time_stacked_active = visible_time_indices.len() >= 2;
        let time_lane_peaks: Vec<f64> = if time_stacked_active {
            visible_time_indices
                .iter()
                .map(|&idx| {
                    if let Some(extent) = recording_info.as_ref().and_then(|info| {
                        let channel = recording.as_ref()?.channel(&series[idx].key, available_channels)?;
                        info.extents.get(channel)
                    }) {
                        return extent.low.abs().max(extent.high.abs()).max(1e-30);
                    }
                    series[idx]
                        .y
                        .iter()
                        .copied()
                        .filter(|v| v.is_finite())
                        .fold(0.0_f64, |acc, v| acc.max(v.abs()))
                        .max(1e-30)
                })
                .collect()
        } else {
            Vec::new()
        };
        let subplot_labels = panel.log_subplots.then(|| {
            series.iter().rev().map(|curve| curve.label.clone()).collect::<Vec<_>>()
        });
        let subplot_count = if time_stacked_active {
            Some(visible_time_indices.len())
        } else {
            subplot_labels.as_ref().map(Vec::len)
        };
        let diagnostic_subplots = panel.log_subplots
            && matches!(chrome, PlotChrome::Diagnostic | PlotChrome::DetachedDiagnostic);
        let (subplot_labels, subplot_axis_digits) = if diagnostic_subplots {
            let font = egui::TextStyle::Body.resolve(ui.style());
            let limit = plot_width * 0.42;
            let (labels, width) = ui.fonts(|fonts| {
                use egui::text::{LayoutJob, TextWrapping};
                let mut labels = subplot_labels.unwrap_or_default();
                let mut width = 0.0_f32;
                for label in &mut labels {
                    let mut job = LayoutJob::simple(
                        label.clone(), font.clone(), Color32::PLACEHOLDER, limit,
                    );
                    job.wrap = TextWrapping::truncate_at_width(limit);
                    let galley = fonts.layout_job(job);
                    width = width.max(galley.size().x);
                    if galley.elided {
                        let mut displayed = String::new();
                        if let Some(row) = galley.rows.first() {
                            displayed.extend(row.glyphs.iter().map(|glyph| glyph.chr));
                        }
                        *label = displayed;
                    }
                }
                (labels, width)
            });
            // egui_plot reserves 12 points per digit and 12 for a nonempty title.
            (Some(labels), ((width + 8.) / 12.).ceil() as usize)
        } else {
            (subplot_labels, 5)
        };
        let diagnostic = matches!(chrome, PlotChrome::Diagnostic | PlotChrome::DetachedDiagnostic);
        let vertical_labels = if foundation_plot {
            grid_view::VerticalLabels::InsetWithClearance
        } else if main_plot || empty_diagnostic {
            grid_view::VerticalLabels::InsetReference
        } else if (diagnostic && !diagnostic_subplots) || acquisition {
            grid_view::VerticalLabels::Reference
        } else {
            grid_view::VerticalLabels::Default
        };
        let y_spacer = grid_view::axis_spacer(ui, false, log_y, vertical_labels, 0.);
        let y_axis = if time_stacked_active {
            AxisHints::new_y().max_digits(2)
        } else if subplot_count.is_some() {
            AxisHints::new_y().max_digits(subplot_axis_digits)
        } else if acquisition_plot {
            AxisHints::new_y().max_digits(4).label_spacing(0.0..=1.0)
        } else {
            AxisHints::new_y().label_spacing(0.0..=1.0)
        };
        // egui_plot reserves three lines for an X title. The main workbench uses one title line.
        let narrow_workspace = matches!(chrome, PlotChrome::Workspace { title_in_toolbar: true })
            && plot_width < 160.;
        let fit_numeric_axis = !empty_stack && !empty_diagnostic && subplot_count.is_none()
            && (main_plot || matches!(chrome, PlotChrome::Workspace { .. } | PlotChrome::DetachedAnalysis)
                || diagnostic || acquisition_plot || chrome == PlotChrome::DetachedAcquisition);
        let numeric_axis = fit_numeric_axis.then(|| {
            let plot = ui.id().with(panel.id);
            let group = if main_plot {
                egui::Id::new("main-analysis-axis-width")
            } else if acquisition_plot {
                egui::Id::new("main-acquisition-axis-width")
            } else if foundation_plot {
                egui::Id::new("ground-vibration-axis-width")
            } else if matches!(chrome, PlotChrome::Workspace { title_in_toolbar: true }) {
                egui::Id::new("conversion-axis-width")
            } else {
                plot
            };
            let title = if panel.appearance.show_axis_labels && !narrow_workspace {
                axis_labels[1].as_str()
            } else {
                ""
            };
            grid_view::NumericAxis::new(ui, group, plot, title)
        });
        let compact_axes = main_plot || acquisition || foundation_plot || narrow_workspace
            || (diagnostic && !diagnostic_subplots);
        let x_title_height = if compact_axes && !empty_diagnostic && !empty_stack
            && (panel.appearance.show_axis_labels || keep_axis_gutters)
        {
            if main_plot { 7. } else { 9. }
        } else {
            0.
        };
        let mut plot = Plot::new(panel.id)
            .width(plot_width)
            .height(plot_height - x_title_height)
            .allow_drag(false)
            .allow_boxed_zoom(false)
            .allow_scroll(!original_wheel)
            .allow_zoom(!empty_stack && !legend_hover && wheel_angle == 0.)
            .show_x(tracking && chrome == PlotChrome::Standard)
            .show_y(tracking && chrome == PlotChrome::Standard)
            .show_background(false)
            .show_grid(false)
            .grid_spacing(egui::Rangef::new(grid_view::GRID_METRIC_STEP, 300.))
            .custom_x_axes(vec![AxisHints::new_x().label_spacing(0.0..=1.0)])
            .custom_y_axes(vec![y_axis])
            .x_grid_spacer(grid_view::axis_spacer(
                ui, true, log_x, grid_view::VerticalLabels::Default, if acquisition { 2. } else { 0. },
            ))
            .y_grid_spacer(move |input| {
                if let Some(count) = subplot_count {
                    (0..count).map(|index| egui_plot::GridMark { value: index as f64 + 0.5, step_size: 1. }).collect()
                } else {
                    y_spacer(input)
                }
            })
            .x_axis_formatter(move |mark, _, _| grid_view::tick_label(mark, true, log_x))
            .y_axis_formatter(move |mark, _, _| {
                if time_stacked_active {
                    String::new()
                } else if let Some(labels) = &subplot_labels {
                    labels.get(mark.value.floor() as usize).cloned().unwrap_or_default()
                } else {
                    grid_view::tick_label(mark, false, log_y)
                }
            })
            .label_formatter(move |name, pt: &PlotPoint| {
                let real_x = if log_x { 10.0_f64.powf(pt.x) } else { pt.x };
                let real_y = if log_y { 10.0_f64.powf(pt.y) } else { pt.y };
                if name.is_empty() {
                    format!("{xl}: {}\n{yl}: {}", format_eng(real_x), format_eng(real_y))
                } else {
                    format!("{name}\n{xl}: {}\n{yl}: {}", format_eng(real_x), format_eng(real_y))
                }
            });
        if let Some(count) = subplot_count.filter(|&count| count > 0) {
            plot = plot.include_y(0.).include_y(count as f64);
        }
        let diagnostic_frequency = panel.diagnostic_frequency
            .and_then(|x| plot_lines::project([axis_unit.display(x), 0.], [log_x, false]))
            .map(|point| point[0]);
        if let Some(x) = diagnostic_frequency {
            plot = plot.include_x(x);
        }
        let analysis_auto_bounded = chrome.context() == Some(context::ContextKind::Analysis)
            || (matches!(chrome, PlotChrome::Diagnostic | PlotChrome::DetachedDiagnostic)
                && !panel.log_subplots);
        if analysis_auto_bounded {
            plot = plot.set_margin_fraction(egui::Vec2::ZERO);
            let logs = [log_x, log_y];
            let extents = if let (Some(source), Some(info)) = (&recording, &recording_info) {
                let x = info.time_extent(log_x).map(|value| axis_unit.display(value));
                let mut y = time_stacked_active.then_some([0., visible_time_indices.len() as f64]);
                if !time_stacked_active {
                    for curve in series.iter().filter(|curve| !panel.curve_hidden(curve)) {
                        let channel = source.channel(&curve.key, available_channels).unwrap();
                        let extent = info.extents[channel];
                        let low = if log_y { extent.positive } else { extent.low };
                        if low.is_finite() { y = analysis_range::merge(y, Some([low, extent.high])); }
                    }
                }
                [Some(x), y]
            } else {
                panel.series_extents(&cached, logs, None)
            };
            let [x_extent, y_extent] = [0, 1].map(|axis| {
                extents[axis].map(|extent| analysis_range::plot_extent(extent, logs[axis], axis))
            });
            if let Some([lo, hi]) = x_extent {
                plot = plot.include_x(lo).include_x(hi);
            }
            if main_plot && panel.trace == TraceKind::Coherence && !log_y {
                // Use the workbench's full coherence scale when Y is in auto mode.
                plot = plot.include_y(0.).include_y(1.)
                    .auto_bounds(egui::Vec2b::new(true, false));
            } else if let Some([lo, hi]) = y_extent {
                plot = plot.include_y(lo).include_y(hi);
            }
        }
        let mut acquisition_y_bounded = false;
        if acquisition && !series.is_empty() && acquisition_follows_visible_x(panel.trace, Some(panel.value_mode)) {
            if matches!(panel.trace, TraceKind::Time | TraceKind::Autospectrum) {
                plot = plot.set_margin_fraction(egui::vec2(0.02, 0.05));
            }
            if panel.manual_x && !panel.manual_y {
                let visible_x = [panel.manual_x_min, panel.manual_x_max];
                let [_, mut extent] = panel.series_extents(&cached, [log_x, log_y], Some(visible_x));
                for overlay in panel.visible_overlays(available_channels) {
                    let values = overlay.x.iter().zip(&overlay.y).filter_map(|(&x, &y)| {
                        (visible_x[0]..=visible_x[1]).contains(&axis_unit.display(x)).then_some(y).flatten()
                    });
                    extent = analysis_range::merge(extent, analysis_range::extent(values, log_y));
                }
                if let Some(extent) = extent {
                    let [lo, hi] = analysis_range::padded_extent(extent, log_y, 0.05);
                    plot = plot.include_y(lo).include_y(hi)
                        .auto_bounds(egui::Vec2b::new(true, false));
                    acquisition_y_bounded = true;
                }
            }
        }
        if empty_diagnostic || empty_stack {
            plot = plot.y_axis_width(2);
            if empty_stack {
                plot = plot.y_axis_label(" ");
            }
            if panel.ranges() == [None, None] {
                plot = plot.include_x(0.).include_x(1.).include_y(0.).include_y(1.);
            }
        } else if let Some(axis) = &numeric_axis {
            if main_plot && series.is_empty() {
                plot = plot.include_y(0.).include_y(1.);
            }
            plot = plot.custom_y_axes(vec![axis.hints(ui,
                move |mark| grid_view::tick_label(mark, false, log_y))]);
            if !compact_axes {
                let label = if panel.appearance.show_axis_labels { axis_labels[0].as_str() }
                    else if keep_axis_gutters { " " } else { "" };
                plot = plot.x_axis_label(label.to_owned());
            }
        } else if compact_axes {
            if main_plot && series.is_empty() {
                plot = plot.include_y(0.).include_y(1.);
            }
            let label = if narrow_workspace {
                ""
            } else if panel.appearance.show_axis_labels && !axis_labels[1].is_empty() {
                axis_labels[1].as_str()
            } else {
                " "
            };
            let digits = if narrow_workspace { 4 } else { 3 };
            plot = plot.y_axis_width(digits).y_axis_label(label);
        } else if keep_axis_gutters {
            // A blank label keeps egui_plot's axis gutter even when the title is hidden.
            let gutter_label = |label: &str| {
                if panel.appearance.show_axis_labels && !label.is_empty() { label.to_owned() }
                else { " ".to_owned() }
            };
            plot = plot.x_axis_label(gutter_label(&axis_labels[0])).y_axis_label(gutter_label(&axis_labels[1]));
        } else if panel.appearance.show_axis_labels {
            plot = plot.x_axis_label(axis_labels[0].clone()).y_axis_label(axis_labels[1].clone());
        }
        if let Some(group) = link_x_group {
            plot = plot.link_axis(group, true, false);
            if tracking && chrome == PlotChrome::Standard { plot = plot.link_cursor(group, true, false); }
        }
        if panel.hovered_legend_curve.is_some() && !time_stacked_active && !analysis_auto_bounded {
            let extents = panel.series_extents(&cached, [log_x, log_y], None);
            if let Some([lo, hi]) = extents[0] {
                let lo = if log_x { lo.log10() } else { lo };
                let hi = if log_x { hi.log10() } else { hi };
                if lo.is_finite() && hi.is_finite() {
                    plot = plot.include_x(lo).include_x(hi);
                }
            }
            if !acquisition_y_bounded {
                if let Some([lo, hi]) = extents[1] {
                    let lo = if log_y { lo.log10() } else { lo };
                    let hi = if log_y { hi.log10() } else { hi };
                    if lo.is_finite() && hi.is_finite() {
                        plot = plot.include_y(lo).include_y(hi);
                    }
                }
            }
        }
        let resetting = panel.reset_view_once;
        if resetting {
            plot = plot.reset();
            panel.reset_view_once = false;
        }

        let current_view = panel.ranges();
        let x_scale = axis_unit.display(1.);
        let plot_rect = egui::Rect::from_min_size(ui.next_widget_position(), egui::vec2(plot_width, plot_height));
        #[cfg(test)]
        crate::app::tests::record_plot_bounds(ui, plot_rect);
        let wheel_pointer = (!empty_stack && !resetting && wheel_angle != 0. && ui.rect_contains_pointer(plot_rect))
            .then(|| ui.input(|input| input.pointer.hover_pos())).flatten();
        let mut wheel_axes = [false; 2];
        let grid_layer = ui.painter().add(egui::Shape::Noop);
        let fill_layer = ui.painter().add(egui::Shape::Noop);
        let waveform_layer = recording.is_some().then(|| ui.painter().add(egui::Shape::Noop));
        let solo = panel.hovered_legend_curve.clone();
        let lane_mapping = |series_idx| {
            if !time_stacked_active { return None; }
            visible_time_indices.iter().position(|&idx| idx == series_idx).map(|pos| {
                let lane = (visible_time_indices.len() - 1 - pos) as f64;
                (lane + 0.5, 0.42 / time_lane_peaks[pos])
            })
        };
        let (recording_traces, recording_colors): (Vec<_>, Vec<_>) = recording.as_ref().map_or_else(Default::default, |source| {
            series.iter().enumerate().filter_map(|(index, curve)| {
                let channel = source.channel(&curve.key, available_channels)?;
                let style = panel.styles.get(&curve.key);
                if time_stacked_active && panel.curve_hidden(curve) { return None; }
                let width = style.map_or(curve.width, |style| style.width);
                let trace = crate::recording_raster::Trace {
                    channel, width: f64::from(width),
                    lane: lane_mapping(index), stroke: style.map_or(curve.stroke, |style| style.stroke),
                };
                let color = curve_drawn(curve, &panel.styles, solo.as_deref())
                    .then(|| trace_stroke(panel, curve, p.dark).color);
                Some((trace, color))
            }).unzip()
        });
        let response = theme::show_plot(ui, plot, |plot_ui| {
            if let Some(count) = subplot_count {
                for index in 1..count {
                    plot_ui.hline(egui_plot::HLine::new(index as f64).color(p.subtle_border)
                        .width(0.8));
                }
                if time_stacked_active {
                    for index in 0..count {
                        plot_ui.hline(
                            egui_plot::HLine::new(index as f64 + 0.5)
                                .color(p.axis.gamma_multiply(0.28))
                                .width(0.7)
                                .style(LineStyle::Dashed { length: 4. }),
                        );
                    }
                }
            }
            if panel.apply_bounds_once {
                let cur = plot_ui.plot_bounds();
                let mut min = cur.min();
                let mut max = cur.max();
                if panel.manual_x && panel.manual_x_max > panel.manual_x_min {
                    min[0] = if log_x && panel.manual_x_min > 0.0 { panel.manual_x_min.log10() } else { panel.manual_x_min };
                    max[0] = if log_x && panel.manual_x_max > 0.0 { panel.manual_x_max.log10() } else { panel.manual_x_max };
                }
                if panel.manual_y && panel.manual_y_max > panel.manual_y_min {
                    min[1] = if log_y && panel.manual_y_min > 0.0 { panel.manual_y_min.log10() } else { panel.manual_y_min };
                    max[1] = if log_y && panel.manual_y_max > 0.0 { panel.manual_y_max.log10() } else { panel.manual_y_max };
                }
                if panel.manual_x || panel.manual_y {
                    plot_ui.set_plot_bounds(PlotBounds::from_min_max(min, max));
                }
                plot_ui.set_auto_bounds(egui::Vec2b::new(!panel.manual_x, !panel.manual_y));
                panel.apply_bounds_once = false;
            }

            if let Some(pointer) = wheel_pointer {
                wheel_axes = apply_wheel_zoom(plot_ui, pointer, wheel_angle);
            }

            if !empty_stack && !resetting && plot_ui.response().dragged_by(egui::PointerButton::Middle) {
                let pointer = plot_ui.response().drag_delta();
                let [x_scale, y_scale] = plot_ui.transform().dvalue_dpos();
                plot_ui.translate_bounds(egui::vec2(
                    (-f64::from(pointer.x) * x_scale) as f32,
                    (-f64::from(pointer.y) * y_scale) as f32,
                ));
            }

            if let DrawPoints::Raster(limits) = draw.as_ref() {
                let visible = series.iter().enumerate().filter(|(_, curve)| {
                    panel.diagnostic_points != Some(curve.key.as_str())
                        && curve_drawn(curve, &panel.styles, solo.as_deref())
                }).map(|(index, curve)| {
                    let mut stroke = trace_stroke(panel, curve, p.dark);
                    stroke.width *= curve_width_scale;
                    plot_lines::RasterTrace { index, stroke, lane: lane_mapping(index) }
                }).collect();
                let cache = panel.raster_cache.get_or_insert_with(Default::default).clone();
                plot_ui.add(plot_lines::RasterPlot {
                    curves: cached.clone(), limits: limits.clone(), visible, logs: [log_x, log_y], cache,
                });
            }
            let vector_segments = match draw.as_ref() {
                DrawPoints::Vector(segments) => segments.as_slice(),
                DrawPoints::Raster(_) => &[],
            };
            for (series_idx, s) in series.iter().enumerate() {
                let style_override = panel.styles.get(&s.key);
                if !curve_drawn(s, &panel.styles, solo.as_deref()) {
                    continue;
                }
                let name = style_override
                    .filter(|st| !st.alias.trim().is_empty())
                    .map_or(s.label.as_str(), |st| st.alias.trim());
                let mut pen = trace_stroke(panel, s, p.dark);
                pen.width *= curve_width_scale;
                let stroke = style_override.map_or(s.stroke, |st| st.stroke);

                if panel.diagnostic_points == Some(s.key.as_str()) {
                    let points: Vec<_> = s.x.iter().zip(&s.y)
                        .filter_map(|(&x, &y)| plot_lines::project([x, y], [log_x, log_y]))
                        .collect();
                    plot_ui.points(Points::new(points).name(name).color(pen.color).radius(4.).filled(false));
                    continue;
                }
                let Some(segments) = vector_segments.get(series_idx) else { continue };
                for segment in segments {
                    let mapped: Vec<[f64; 2]> = if let Some((center, scale)) = lane_mapping(series_idx) {
                        segment.iter().map(|&[x, y]| [x, center + y * scale]).collect()
                    } else {
                        segment.clone()
                    };
                    if mapped.len() == 1 {
                        plot_ui.points(Points::new(mapped).name(name).color(pen.color).radius(pen.width));
                    } else {
                        let octave_points = (panel.foundation_plot && panel.trace == TraceKind::ThirdOctave
                            && !s.is_reference).then(|| mapped.clone());
                        let line = Line::new(PlotPoints::new(mapped)).name(name).stroke(pen);
                        plot_ui.line(match stroke {
                            StrokeKind::Solid => line,
                            StrokeKind::Dashed => line.style(LineStyle::Dashed { length: 8.0 }),
                            StrokeKind::Dotted => line.style(LineStyle::Dotted { spacing: 5.0 }),
                        });
                        if let Some(points) = octave_points {
                            plot_ui.points(Points::new(points).color(pen.color).radius(2.5));
                        }
                    }
                }
            }
            if let Some(x) = diagnostic_frequency {
                plot_ui.vline(VLine::new(x).color(p.danger).name("当前频率"));
            }

            let unit = panel.axis_unit();
            let overlay_meta: Vec<(String, usize, usize, usize)> = panel
                .visible_overlays(available_channels)
                .map(|o| (o.name.clone(), o.x.len(), o.y.len(), o.color))
                .collect();
            if !overlay_meta.is_empty() {
                let key = OverlayDrawKey {
                    signature: overlay_meta.clone(),
                    axis_unit: unit,
                    logs: [log_x, log_y],
                };
                let hit = panel.overlay_draw_cache.as_ref().and_then(|(prev_key, prev_segs)| {
                    (*prev_key == key).then(|| Arc::clone(prev_segs))
                });
                let cached_overlays = if let Some(cached) = hit {
                    cached
                } else {
                    let built: Vec<_> = panel
                        .visible_overlays(available_channels)
                        .map(|overlay| {
                            let mut curve = overlay.curve();
                            curve.x.iter_mut().for_each(|x| *x = unit.display(*x));
                            draw_segments(&curve.x, &curve.y, [log_x, log_y])
                        })
                        .collect();
                    let arc = Arc::new(built);
                    panel.overlay_draw_cache = Some((key, Arc::clone(&arc)));
                    arc
                };
                for ((name, _, _, color_idx), segments) in overlay_meta.iter().zip(cached_overlays.iter()) {
                    let stroke = if acquisition {
                        let mut pen = overlay_paint::stroke(*color_idx, p.dark);
                        pen.width *= curve_width_scale;
                        pen
                    } else {
                        egui::Stroke::new(1.35, theme::trace_color(*color_idx, p.dark).gamma_multiply(0.65))
                    };
                    for points in segments {
                        if acquisition {
                            plot_ui.add(overlay_paint::OverlayLine::new(points.clone(), stroke));
                        } else {
                            plot_ui.line(Line::new(PlotPoints::new(points.clone()))
                                .name(format!("[叠加] {name}"))
                                .stroke(stroke)
                                .style(LineStyle::Dashed { length: 8. }));
                        }
                    }
                }
            }

        });

        if let (Some(source), Some(layer)) = (&mut recording, waveform_layer) {
            let frame = *response.transform.frame();
            let painter = ui.painter().with_clip_rect(frame.intersect(ui.clip_rect()));
            if let Some(image) = source.image(ui.ctx(), &response.transform, painter.clip_rect(),
                record_axes, &recording_traces, &recording_colors)
            {
                painter.set(layer, image);
            }
            if !panel.exporting_image {
                source.update_view(ui.ctx(), &response.transform, record_axes, recording_traces.clone());
                if let Some(status) = source.status() {
                    painter.text(frame.left_top() + egui::vec2(8., 8.), egui::Align2::LEFT_TOP,
                        status, egui::FontId::proportional(11.5), p.muted_text);
                }
            }
        }
        let y_title_rect = numeric_axis.map(|axis| axis.finish(ui, *response.transform.frame(), p.axis));
        let grid_palette = if panel.trace == TraceKind::Psd && chrome.context() == Some(context::ContextKind::Analysis) {
            // The dense logarithmic grid should not tint the plot paper.
            Palette { axis: Color32::from_gray(p.axis.g()), ..p }
        } else {
            p
        };
        grid_view::paint(ui.painter(), grid_layer, &response.transform, [log_x, log_y],
            [panel.appearance.show_grid, panel.appearance.show_grid && subplot_count.is_none()], grid_palette);
        paint_spectral_fills_and_refs(
            ui.painter(),
            fill_layer,
            &response.transform,
            panel,
            series,
            match draw.as_ref() {
                DrawPoints::Vector(points) => points,
                DrawPoints::Raster(_) => &[],
            },
            log_y,
            p,
        );
        if time_stacked_active {
            let clip = response.transform.frame().intersect(ui.clip_rect());
            let painter = ui.painter().with_clip_rect(clip);
            let legend_font = theme::plot_font(ui.ctx(), labels::DEFAULT_LEGEND_POINTS);
            for (pos, &idx) in visible_time_indices.iter().enumerate() {
                let curve = &series[idx];
                let lane_top = (visible_time_indices.len() - pos) as f64;
                let top_y = response.transform.position_from_point_y(lane_top) + 3.0;
                let left_x = response.transform.frame().left() + 6.0;
                let label = panel.legend_display_label(snapshot, curve, acquisition);
                let pen = trace_stroke(panel, curve, p.dark);
                let galley = painter.layout_no_wrap(label, legend_font.clone(), p.text);
                let pad = egui::vec2(5.0, 2.0);
                let swatch_w = 10.0;
                let pill_size = egui::vec2(swatch_w + 5.0 + galley.size().x + pad.x * 2.0, galley.size().y + pad.y * 2.0);
                let pill_rect = egui::Rect::from_min_size(egui::pos2(left_x, top_y), pill_size);
                painter.rect(
                    pill_rect,
                    4.0,
                    p.legend_bg,
                    egui::Stroke::new(0.8, p.legend_border),
                );
                let mid_y = pill_rect.center().y;
                painter.line_segment(
                    [egui::pos2(pill_rect.left() + pad.x, mid_y), egui::pos2(pill_rect.left() + pad.x + swatch_w, mid_y)],
                    egui::Stroke::new(pen.width.max(1.8), pen.color),
                );
                painter.galley(
                    egui::pos2(pill_rect.left() + pad.x + swatch_w + 5.0, pill_rect.top() + pad.y),
                    galley,
                    p.text,
                );
            }
        }
        if panel.host_log && panel.log_subplots {
            let painter = ui.painter().with_clip_rect(response.transform.frame().intersect(ui.clip_rect()));
            for (index, curve) in series.iter().enumerate().filter(|(_, curve)| !panel.curve_hidden(curve)) {
                if let Some(&x) = curve.x.first() {
                    let center = (series.len() - index) as f64 - 0.5;
                    let position = response.transform.position_from_point(&PlotPoint::new(x, center));
                    painter.text(position, egui::Align2::LEFT_CENTER, panel.curve_label(curve),
                        egui::FontId::proportional(11.), curve_color(panel, curve, p.dark));
                }
            }
        }
        panel.painted_plot = Some((plot_rect.intersect(ui.clip_rect()), ui.ctx().pixels_per_point()));
        if matches!(chrome, PlotChrome::Workspace { .. }) {
            panel.workspace_transform = Some(response.transform.clone());
        }
        if tracking && response.response.hovered() {
            let timestamp = log_plot.as_ref().and_then(|log| {
                let source = snapshot.workspace.log_sources.get(&log.source)?;
                let pointer = ui.input(|input| input.pointer.hover_pos())?;
                let displayed = response.transform.value_from_position(pointer).x;
                let real_x = if log_x { 10_f64.powf(displayed) } else { displayed };
                let axis = log.curves.first()?.data.axis();
                vna_core::logs::cursor_timestamp(source, &log.options, axis, axis_unit.canonical(real_x))
            });
            if let Some(timestamp) = timestamp {
                egui::show_tooltip_at_pointer(ui.ctx(), ui.id().with(("log-timestamp", panel.id)), |ui| {
                    ui.label(timestamp);
                });
            }
        }
        let bounds = response.transform.bounds();
        let x_shift = if log_x { x_scale.log10() } else { 0. };
        let canonical_x = |x| if log_x { x - x_shift } else { x / x_scale };
        let ranged = [
            Some([canonical_x(bounds.min()[0]), canonical_x(bounds.max()[0])]),
            Some([bounds.min()[1], bounds.max()[1]]),
        ];
        let previous_bounds = panel.last_bounds.replace(ranged);
        if !resetting && !empty_stack {
            let changed = previous_bounds.is_some_and(|old| old != ranged);
            let wheel_zoomed = wheel_axes.into_iter().any(|zoom| zoom);
            let wheel = wheel_zoomed || (!legend_hover && wheel_angle == 0. && response.response.hovered()
                && ui.input(|input| input.zoom_delta() != 1.
                    || (!original_wheel && input.smooth_scroll_delta != egui::Vec2::ZERO)));
            let middle = egui::PointerButton::Middle;
            let panning = response.response.dragged_by(middle);
            let pan_stopped = response.response.drag_stopped_by(middle);
            if response.response.drag_started_by(middle) {
                panel.drag_origin = Some(current_view);
            }
            if changed && (wheel || panning || pan_stopped) {
                let view = if wheel_zoomed && !panning && !pan_stopped {
                    [0, 1].map(|axis| if wheel_axes[axis] { ranged[axis] } else { current_view[axis] })
                } else {
                    ranged
                };
                if wheel && panel.drag_origin.is_none() {
                    panel.record_previous(current_view, view);
                }
                panel.set_range_fields(view);
            }
            if pan_stopped {
                if let Some(origin) = panel.drag_origin.take() {
                    panel.record_previous(origin, panel.ranges());
                }
            } else if !panning {
                panel.drag_origin = None;
            }
            if response.response.double_clicked() {
                panel.record_previous(current_view, [None, None]);
                panel.set_range_fields([None, None]);
            }
        }

        let frame = *response.transform.frame();
        grid_view::paint_axis_lines(ui.painter(), frame, p.axis);
        if main_no_valid_data && frame.width() > 120. && frame.height() > 28. {
            ui.painter().with_clip_rect(frame).text(
                frame.center(),
                egui::Align2::CENTER_CENTER,
                format!("{} (no valid data)", panel.visible_title()),
                egui::FontId::proportional(11.5),
                p.muted_text,
            );
        } else if initial_empty && slot == PlotSlot::Upper && frame.width() > 260. && frame.height() > 54. {
            ui.painter().with_clip_rect(frame).text(
                frame.center(),
                egui::Align2::CENTER_CENTER,
                "拖拽 VNA / MAT / HDF5 / CSV 文件到此处，或点击左侧「加载文件」",
                egui::FontId::proportional(12.0),
                p.muted_text.gamma_multiply(0.85),
            );
        }
        if x_title_height > 0. && panel.appearance.show_axis_labels {
            let font = theme::plot_font(ui.ctx(), theme::PLOT_AXIS_POINTS);
            let (painter, title_x) = if narrow_workspace {
                let title_rect = egui::Rect::from_min_max(
                    egui::pos2(plot_rect.left(), plot_rect.bottom() - x_title_height),
                    plot_rect.right_bottom(),
                );
                ui.interact(title_rect, ui.id().with((panel.id, "compact-axis-titles")), egui::Sense::hover())
                    .on_hover_text(format!("{}\n{}", axis_labels[0], axis_labels[1]));
                (ui.painter().with_clip_rect(title_rect), plot_rect.center().x)
            } else {
                (ui.painter().clone(), frame.center().x)
            };
            painter.text(egui::pos2(title_x, plot_rect.bottom()),
                egui::Align2::CENTER_BOTTOM, &axis_labels[0], font, p.axis);
        }
        if x_title_height > 0. {
            ui.advance_cursor_after_rect(plot_rect);
        }
        #[cfg(test)]
        crate::app::tests::record_plot_data_bounds(ui, frame);
        panel.data_rect = Some(frame);
        if analysis_plot && panel.appearance.show_axis_labels {
            labels::edit_axis_on_double_click(ui, ui.id().with((panel.id, "axis-label")), plot_rect, frame,
                y_title_rect, axis_labels.each_ref().map(String::as_str), &mut panel.label_editor);
        }
        let secondary = egui::PointerButton::Secondary;
        if !empty_stack && response.response.drag_started_by(secondary) {
            panel.box_zoom_origin = ui.input(|input| input.pointer.press_origin())
                .filter(|origin| frame.contains(*origin));
        }
        let selecting = response.response.dragged_by(secondary);
        let selection_finished = response.response.drag_stopped_by(secondary);
        let mut zoom_preview = None;
        if let Some((origin, end)) = panel.box_zoom_origin.zip(ui.input(|input| input.pointer.latest_pos())) {
            let rect = egui::Rect::from_two_pos(origin, frame.clamp(end));
            if selecting {
                zoom_preview = Some(rect);
            } else if selection_finished && rect.width() >= 2. && rect.height() >= 2. {
                let min = response.transform.value_from_position(rect.left_bottom());
                let max = response.transform.value_from_position(rect.right_top());
                let zoomed = [Some([canonical_x(min.x), canonical_x(max.x)]), Some([min.y, max.y])];
                if transform_ranges(zoomed, [log_x, log_y], false).is_some() {
                    panel.change_view(zoomed);
                    ui.ctx().request_repaint();
                }
            }
        }
        if !selecting {
            panel.box_zoom_origin = None;
        }

        let legend_font = match (chrome.context(), panel.appearance.legend_size) {
            (_, size @ LegendSize::Points(_)) => Some(theme::plot_font(ui.ctx(), labels::legend_points(size))),
            (Some(context::ContextKind::Analysis | context::ContextKind::Diagnostic), LegendSize::Auto) =>
                Some(theme::plot_font(ui.ctx(), labels::DEFAULT_LEGEND_POINTS)),
            (Some(context::ContextKind::Acquisition | context::ContextKind::DetachedAcquisition),
                LegendSize::Auto) => Some(theme::plot_font(ui.ctx(), labels::ACQUISITION_LEGEND_POINTS)),
            (_, size) => legend_text_style(size, plot_width, plot_height).map(|style| style.resolve(ui.style())),
        };
        if let Some(rect) = header_legend_rect {
            panel.painted_legend = Some(rect);
        } else if !time_stacked_active {
            if let Some(font) = legend_font {
                render_plot_legend(ui, panel, snapshot, &cached, &response.transform, font, p, chrome, pointer_in_legend);
            }
        }

        let picking = panel.marker_pick != MarkerPickMode::None || panel.annotation_pick;
        let primary = egui::PointerButton::Primary;
        let dragging_marker = acquisition_plot
            && panel.drag_marker(ui, &response.response, &response.transform, series, log_x);
        let primary_drag = response.response.dragged_by(primary) || response.response.drag_stopped_by(primary);
        let analysis_snap = panel.analysis_interaction.is_some();
        if response.response.clicked() || response.response.secondary_clicked() || (analysis_snap && primary_drag) {
            panel.choose_for_analysis();
        }
        // A short gesture can begin and end before egui promotes it to a drag.
        let quick_drag = if host_log.is_some() && !picking {
            ui.input(|input| {
                let mut end = None;
                for event in &input.events {
                    if let egui::Event::PointerButton { pos, button: egui::PointerButton::Primary,
                        pressed, .. } = event
                    {
                        if *pressed {
                            panel.host_cursor_press = (response.response.contains_pointer()
                                && !legend_hover && frame.contains(*pos)).then_some(*pos);
                            end = None;
                        } else if panel.host_cursor_press.take().is_some_and(|origin| origin.distance(*pos) > 6.) {
                            end = Some(*pos);
                        }
                    } else if matches!(event, egui::Event::PointerGone) {
                        panel.host_cursor_press = None;
                    }
                }
                end
            })
        } else {
            panel.host_cursor_press = None;
            None
        };
        let cursor_drag = !picking && !dragging_marker && (quick_drag.is_some()
            || primary_drag && ui.input(|input| input.pointer.delta() != egui::Vec2::ZERO
                || host_log.is_some() && input.pointer.button_released(primary)));
        let stacked_lanes = time_stacked_active.then_some(StackedLanes {
            indices: &visible_time_indices,
            peaks: &time_lane_peaks,
        });
        let pointer_pick = quick_drag.or_else(|| response.response.interact_pointer_pos())
            .or_else(|| (host_log.is_some() && cursor_drag)
                .then(|| ui.input(|input| input.pointer.latest_pos())).flatten())
            .filter(|pointer| frame.contains(*pointer) && (cursor_drag
                || (response.response.clicked() && !response.response.double_clicked())
                || response.response.secondary_clicked()));
        let shared_revision = panel.analysis_interaction.as_ref().map(|mode| mode.get().1);
        let mut picked_recording = recording.as_mut().and_then(|source| source.poll_pick(ui.ctx()));
        if let (Some(source), Some(pointer)) = (&mut recording, pointer_pick) {
            let active = cursor_drag.then(|| panel.context_curve(series)).flatten()
                .and_then(|curve| source.channel(&curve.key, available_channels));
            let active = stacked_lanes.and_then(|lanes| {
                let y = response.transform.value_from_position(pointer).y;
                let index = lanes.lane_curve_at(y)?;
                source.channel(&series[index].key, available_channels)
            }).or(active);
            let traces = recording_traces.iter().zip(&recording_colors).filter_map(|(trace, color)| {
                (color.is_some() && active.map_or(true, |channel| trace.channel == channel)).then(|| trace.clone())
            }).collect();
            source.request_pick(ui.ctx(), crate::recording_plot::PickTarget::Plot {
                clicked: response.response.clicked(), dragged: cursor_drag, revision: shared_revision,
            }, record_axes, traces, &response.transform, pointer);
        }
        let mut clicked = response.response.clicked();
        let mut dragged = cursor_drag;
        let clicked_point = if let (Some(source), Some((target, sample))) = (&recording, &picked_recording) {
            if let crate::recording_plot::PickTarget::Plot { clicked: was_clicked, dragged: was_dragged, revision } = target {
                clicked = *was_clicked;
                dragged = *was_dragged;
                (*revision == shared_revision).then(|| series.iter().find(|curve| {
                    source.channel(&curve.key, available_channels) == Some(sample.channel)
                        && curve_drawn(curve, &panel.styles, solo.as_deref())
                })).flatten().map(|curve| (curve, sample.index as usize, [axis_unit.display(sample.time), sample.value]))
            } else {
                None
            }
        } else if recording.is_none() {
            pointer_pick.and_then(|pointer| {
                if let Some(stacked) = stacked_lanes {
                    stacked_time_pick(series, stacked, pointer, &response.transform, log_x)
                        .filter(|(curve, _, _)| curve_drawn(curve, &panel.styles, solo.as_deref()))
                } else if analysis_snap || host_log.is_some() {
                    let active = cursor_drag.then(|| {
                        if host_log.is_some() && panel.selected_curve.is_none() {
                            None
                        } else {
                            panel.context_curve(series).map(|curve| curve.key.as_str())
                        }
                    }).flatten();
                    analysis_plot_pick(series, &panel.styles, pointer, &response.transform, [log_x, log_y],
                        active, solo.as_deref(), host_log.is_some())
                } else {
                    nearest_point_on_series(series, &panel.styles, solo.as_deref(), pointer, &response.transform, [log_x, log_y])
                }
            })
        } else {
            None
        };
        if let Some((curve, index, snapped)) = clicked_point {
            panel.selected_curve = Some(curve.key.clone());
            let sample_time = picked_recording.as_ref().map(|(_, sample)| sample.recording_time);
            if !picking && (clicked || dragged) {
                panel.apply_analysis_plot_action(ui.ctx(), analysis_mode::Action::PickPoint);
                if host_log.is_some() {
                    panel.set_tracking(true);
                }
                if tracking || ((panel.analysis_interaction.is_some() || host_log.is_some()) && panel.tracking) {
                    let original = picked_recording.take().map(|(_, sample)| sample);
                    panel.cursor = Some(original.as_ref().map_or(axis_unit.canonical(snapped[0]), |sample| sample.time));
                    panel.cursor_sample = Some((curve.key.clone(), index));
                    panel.recording_cursor = original;
                    panel.interpolated_cursor_curve = None;
                    if panel.marker_follows_cursor {
                        panel.marker_b = Some(snapped);
                    }
                }
            }
            if clicked {
                if panel.annotation_pick && panel.annotations.len() < 1024 {
                    let x = axis_unit.canonical(snapped[0]);
                    panel.annotations.push(Annotation {
                        x, y: snapped[1],
                        recording_time: sample_time.or_else(|| (panel.trace == TraceKind::Time)
                            .then(|| cached_recording_time(snapshot, &curve.key, x)).flatten()),
                        curve_key: Some(curve.key.clone()), ..Default::default()
                    });
                }
                match panel.marker_pick {
                    MarkerPickMode::PickA => panel.marker_a = Some(snapped),
                    MarkerPickMode::PickB => panel.marker_b = Some(snapped),
                    MarkerPickMode::None => {}
                }
                panel.marker_pick = MarkerPickMode::None;
            }
        }
        paint_markers(ui, panel, &response.transform, p, [log_x, log_y], series);
        response.response.context_menu(|ui| {
            if let Some(kind) = chrome.context() {
                render_original_plot_menu(ui, panel, series, chrome, kind);
                if panel.host_log && series.iter().any(|curve| !panel.curve_hidden(curve)
                    && snapshot.log_page.as_deref().is_some_and(|plot| {
                        host_log_time(plot, &snapshot.workspace, &curve.key).is_some()
                    }))
                {
                    ui.separator();
                    if ui.button("导出含时间戳 CSV").clicked() {
                        export_log_timestamps = true;
                        ui.close_menu();
                    }
                }
                return;
            }
            if ui.button("自动范围").clicked() {
                panel.change_view([None, None]);
                ui.close_menu();
            }
            panel.render_view_history(ui);
            ui.separator();
            ui.checkbox(&mut panel.tracking, "游标读数");
            if ui.add_enabled(panel.cursor.is_some(), egui::Button::new("清除固定游标")).clicked() {
                panel.restore_cursor(None);
                ui.close_menu();
            }
            for (label, mode) in [("放置 A 标记", MarkerPickMode::PickA), ("放置 B 标记", MarkerPickMode::PickB)] {
                if ui.add_enabled(!series.is_empty(), egui::Button::new(label)).clicked() {
                    panel.pick_marker(mode);
                    ui.close_menu();
                }
            }
            if ui.add_enabled(!series.is_empty(), egui::Button::new("添加点标注")).clicked() {
                panel.toggle_data_tips(true);
                ui.close_menu();
            }
            if !panel.annotations.is_empty() {
                ui.menu_button("管理标注", |ui| annotation_editor(ui, panel));
            }
            if ui.add_enabled(panel.marker_a.is_some() || panel.marker_b.is_some(), egui::Button::new("清除标记")).clicked() {
                panel.clear_markers();
                ui.close_menu();
            }
            ui.separator();
            curve_commands(ui, panel, series, true);
            ui.menu_button("导出", |ui| {
                if ui.add_enabled(!panel.cleared, egui::Button::new("导出 CSV")).clicked() {
                    export_csv = true;
                    ui.close_menu();
                }
                image_actions(ui, panel);
            });
            render_advanced_plot_menu(ui, panel, snapshot, visible_channels,
                log_source.is_some_and(|s| s.sample_axis), status_toast);
            if ui.button("捕获叠加").clicked() {
                panel.capture_overlay(series, available_channels, status_toast);
                ui.close_menu();
            }
            if !panel.overlays.is_empty() {
                ui.checkbox(&mut panel.show_overlays, format!("显示叠加({})", panel.overlays.len()));
                if ui.button("清除叠加").clicked() {
                    panel.overlays.clear();
                    ui.close_menu();
                }
            }
            if allow_detach && ui.button("在独立窗口打开").clicked() {
                open_detached = true;
                ui.close_menu();
            }
        });
        if !panel.exporting_image {
            let analysis_menu = chrome.context() == Some(context::ContextKind::Analysis);
            render_curve_dialogs(ui, panel, snapshot, series, analysis_menu, p, status_toast);
            labels::render_editor(ui, ui.id().with((panel.id, "label-editor")), &mut panel.label_editor,
                &mut panel.labels);
        }
        if let Some(canonical) = panel.cursor.filter(|_| panel.tracking && !panel.annotation_pick
            && chrome != PlotChrome::DetachedAcquisition)
        {
            let analysis = panel.analysis_interaction.is_some() || host_log.is_some();
            let [r, g, b, _] = p.plot_bg.to_array();
            let colors = analysis_readout::Colors::cursor([r, g, b]);
            let base_line = if analysis { rgb(colors.line) } else { p.accent };
            let cursor_line_color = Color32::from_rgba_unmultiplied(
                base_line.r(), base_line.g(), base_line.b(), 180,
            );
            let x = axis_unit.display(canonical);
            let coordinate = if log_x { x.log10() } else { x };
            let pixel_x = response.transform.position_from_point_x(coordinate);
            if (frame.left()..=frame.right()).contains(&pixel_x) {
                let painter = ui.painter().with_clip_rect(frame);
                painter.line_segment(
                    [egui::pos2(pixel_x, frame.top()), egui::pos2(pixel_x, frame.bottom())],
                    egui::Stroke::new(1.2, cursor_line_color),
                );
                let record_time = (panel.trace == TraceKind::Time).then(|| {
                    panel.recording_cursor.as_ref().filter(|sample| sample.time == canonical)
                        .map(|sample| sample.recording_time)
                        .or_else(|| {
                            let (key, _) = panel.cursor_sample.as_ref()?;
                            cached_recording_time(snapshot, key, canonical)
                        })
                        .map(|time| time.label(canonical))
                }).flatten();
                if let Some(stacked) = stacked_lanes {
                    let mut rows = Vec::with_capacity(stacked.indices.len());
                    for (pos, &idx) in stacked.indices.iter().enumerate() {
                        let Some(curve) = series.get(idx) else { continue };
                        if !curve_drawn(curve, &panel.styles, solo.as_deref()) { continue; }
                        let picked = panel.cursor_sample.as_ref().filter(|(key, _)| *key == curve.key)
                            .and_then(|(_, index)| {
                                let sx = *curve.x.get(*index)?;
                                let sy = *curve.y.get(*index)?;
                                (axis_unit.canonical(sx) == canonical && sy.is_finite()).then_some([sx, sy])
                            });
                        let sample = if let Some(source) = recording.as_ref() {
                            panel.recording_cursor.as_ref().and_then(|sample| {
                                let channel = source.channel(&curve.key, available_channels)?;
                                (sample.time == canonical).then_some(())?;
                                let value = sample.values.get(channel).copied()
                                    .or_else(|| (channel == sample.channel).then_some(sample.value))
                                    .filter(|value| value.is_finite())?;
                                Some([x, value])
                            })
                        } else {
                            picked.or_else(|| nearest_sample_by_x(curve, x, log_x).map(|(_, point)| point))
                        };
                        let Some([sx, sy]) = sample
                        else { continue };
                        let mapped_y = stacked.map_lane_y(pos, sy);
                        let px = if log_x { sx.log10() } else { sx };
                        let pt = response.transform.position_from_point(&PlotPoint::new(px, mapped_y));
                        let col = trace_stroke(panel, curve, p.dark).color;
                        if frame.contains(pt) {
                            draw_target_pin(&painter, pt, col);
                            rows.push((col, panel.legend_display_label(snapshot, curve, acquisition), sx, sy));
                        }
                    }
                    if !rows.is_empty() {
                        draw_stacked_cursor_hud(&painter, frame, pixel_x, x, record_time.as_deref(), &rows, &colors);
                    }
                } else {
                    let cursor_key = panel.cursor_sample.as_ref().map(|(key, _)| key.as_str())
                        .or(panel.interpolated_cursor_curve.as_deref());
                    let cursor_curve = cursor_key.and_then(|key| series.iter().find(|curve| curve.key == key));
                    let y = panel.cursor_y(series, axis_unit, canonical).filter(|_| {
                        cursor_curve.is_some_and(|curve| curve_drawn(curve, &panel.styles, solo.as_deref()))
                    });
                    if let Some((y, [_, plotted_y])) = y.and_then(|y| plot_lines::project([x, y], [log_x, log_y]).map(|point| (y, point))) {
                        let point = response.transform.position_from_point(&PlotPoint::new(coordinate, plotted_y));
                        if frame.contains(point) {
                            let accent_color = cursor_curve
                                .map(|c| trace_stroke(panel, c, p.dark).color)
                                .unwrap_or(base_line);
                            draw_target_pin(&painter, point, accent_color);
                            let text = if let Some(log) = host_log {
                                let key = panel.cursor_sample.as_ref().map(|(key, _)| key.as_str());
                                host_log_readout(log, key, x, y)
                            } else {
                                let mut text = analysis_values(x, y);
                                if let Some(time) = &record_time {
                                    text.push('\n');
                                    text.push_str(time);
                                }
                                text
                            };
                            let galley = painter.layout_no_wrap(text, egui::FontId::monospace(10.5), rgb(colors.text));
                            let size = galley.size() + egui::vec2(14., 6.);
                            let mut origin = analysis_readout_origin(&response.transform, point, [coordinate, plotted_y], size);
                            if host_log.is_some() || record_time.is_some() || !analysis {
                                origin = readout_inside_frame(origin, size, frame);
                            }
                            draw_analysis_readout(&painter, origin, size, galley, &colors, Some(accent_color), 0.9);
                        }
                    }
                }
            }
        }
        if let Some(rect) = zoom_preview {
            let painter = ui.painter().with_clip_rect(frame);
            painter.rect_filled(rect, 2., p.accent.gamma_multiply(0.16));
            painter.rect_stroke(rect, 2., egui::Stroke::new(1.2, p.accent));
        }
        render_annotations(
            ui, panel, snapshot, acquisition, series, &response.transform, axis_unit, [log_x, log_y], p, host_log, stacked_lanes,
            solo.as_deref(),
            recording.map(|source| (source, record_axes, &recording_traces[..], &available_channels[..])),
            picked_recording,
        );
        if panel.pending_image.is_some() {
            export_axes = Some(axis_labels);
        }
        };

        if strip_width > 0.0 {
            let strip_height = (plot_bottom - ui.next_widget_position().y).max(64.0);
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.horizontal_top(|ui| {
                    render_acquisition_axis_strip(
                        ui, panel, snapshot, slot, visible_channels, p, strip_width, strip_height,
                    );
                    let remaining_w = ui.available_width().max(64.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(remaining_w, strip_height),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            theme::plot_paper_frame(p).show(ui, |ui| {
                                let inner_plot_w = ui.available_width().max(64.0);
                                draw_canvas_area(ui, panel, inner_plot_w);
                            });
                        },
                    );
                });
            });
        } else {
            draw_canvas_area(ui, panel, total_width);
        }
    }).response;
    if let Some(grid) = (!panel.exporting_image).then(|| panel.render_interpolation(ui.ctx())).flatten() {
        let current = panel.series(snapshot, slot, visible_channels, p.dark);
        *status_toast = Some(match panel.apply_interpolation(&current.0, grid) {
            Ok(count) => interpolation_status::completed(grid, count),
            Err(error) => error.to_string(),
        });
    }
    if export_csv {
        panel.choose_for_analysis();
        if let Some(source) = recording.as_deref_mut().filter(|_| panel.trace == TraceKind::Time) {
            source.request_export(panel.selected_curve.as_deref());
        } else if main_plot || chrome == PlotChrome::DetachedAnalysis {
            panel.export_analysis_csv(snapshot, slot, visible_channels, p.dark, status_toast);
        } else {
            panel.export_csv(snapshot, slot, visible_channels, p.dark, status_toast);
        }
    }
    if export_log_timestamps {
        if let Some(path) = crate::dialogs::save_file(
            "导出含时间戳的上位机数据", "vibration_plot_timestamps.csv", "csv", crate::dialogs::CSV_FILTERS,
        ) {
            *status_toast = Some(match vna_formats::session::atomic_write(&path, |file| {
                panel.write_host_log_with_timestamps(snapshot, p.dark, file)
            }) {
                Ok(()) => format!("已导出 {}", path.display()),
                Err(error) => format!("导出失败：{error}"),
            });
        }
    }
    if open_detached {
        panel.open_detached(snapshot, slot, visible_channels, detached_axes);
        if let Some(recording) = recording.as_deref().filter(|_| panel.trace == TraceKind::Time) {
            if let Some(window) = panel.detached.last() {
                window.lock().unwrap_or_else(|error| error.into_inner()).recording = Some(recording.clone());
            }
        }
    }
    if let Some(action) = panel.pending_image.take() {
        if let Some((area, _)) = panel.painted_plot {
            let export_chrome = match chrome {
                PlotChrome::LeftAxisSidebar
                | PlotChrome::AcquisitionCanvasOnly
                | PlotChrome::DetachedAcquisition => PlotChrome::AcquisitionCanvasOnly,
                PlotChrome::Diagnostic | PlotChrome::DetachedDiagnostic => PlotChrome::DetachedDiagnostic,
                _ => PlotChrome::DetachedAnalysis,
            };
            let mut export_panel = panel.for_image_export(export_axes);
            let mut export_recording = recording.as_deref().cloned();
            let mut dummy_toast = None;
            let canvas_size = egui::vec2(area.width().max(520.0), area.height().max(300.0));
            image::finish_high_res(action, canvas_size, p.dark, |off_ui| {
                let _ = render_plot_with_collapse(
                    off_ui,
                    &mut export_panel,
                    snapshot,
                    slot,
                    visible_channels,
                    p,
                    canvas_size.y,
                    None,
                    &mut dummy_toast,
                    false,
                    export_chrome,
                    None,
                    export_recording.as_mut(),
                );
            }, status_toast);
        }
    }
    response
}

fn image_actions(ui: &mut egui::Ui, panel: &mut PlotPanelState) {
    let enabled = panel.painted_plot.is_some() && panel.pending_image.is_none();
    let copy = ui.add_enabled(enabled, egui::Button::new("复制图像")).clicked();
    let save = ui.add_enabled(enabled, egui::Button::new("导出 BMP")).clicked();
    let action = if copy {
        Some(image::Action::copy())
    } else if save {
        Some(image::Action::Save)
    } else {
        None
    };
    if let Some(action) = action {
        panel.pending_image = Some(action);
        ui.close_menu();
        ui.ctx().request_repaint();
    }
}

impl PlotPanelState {
    pub(crate) fn render_acquisition_trace_menu(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot) {
        ui.menu_button("高级图像", |ui| {
            for option in acquisition_options::ADVANCED {
                if ui.button(option.label).clicked() {
                    self.select_acquisition_trace(option, snapshot);
                    ui.close_menu();
                }
            }
        });
    }

    pub(crate) fn render_display_settings(
        &mut self, ui: &mut egui::Ui, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool],
        p: Palette, analysis: bool, status: &mut Option<String>,
    ) {
        ui.menu_button(if analysis { "高级图像" } else { "图窗工具" }, |ui| {
            let log = snapshot.plot_log(slot);
            let sample_axis = log.and_then(|plot| snapshot.workspace.log_sources.get(&plot.source))
                .is_some_and(|source| source.sample_axis);
            if analysis {
                ui.add_enabled_ui(log.is_none(), |ui| ui.menu_button("曲线类型", |ui| {
                    for &(kind, fallback) in ALL_TRACES {
                        let label = if kind == TraceKind::Xy && self.assigned_xy {
                            ASSIGNED_XY_LABEL
                        } else {
                            analysis_trace_name(kind).unwrap_or(fallback)
                        };
                        if ui.selectable_label(self.trace == kind, label).clicked() {
                            if self.trace != kind {
                                change_plot_trace(self, snapshot, kind, true);
                            }
                            ui.close_menu();
                        }
                    }
                }));
                ui.horizontal(|ui| {
                    ui.label("数值模式:");
                    render_mode_combo(ui, self, 90.);
                });
                if self.trace == TraceKind::ThirdOctave {
                    ui.menu_button("VC 参考", |ui| {
                        for (index, level) in vc::LEVELS.iter().enumerate() {
                            ui.checkbox(&mut self.show_vc[index], level.name());
                        }
                    });
                }
            } else {
                ui.menu_button("扩展图形", |ui| {
                    for (label, trace) in [("功率谱密度 (PSD)", TraceKind::Psd), ("XY 李萨如", TraceKind::Xy)] {
                        if ui.button(label).clicked() {
                            self.replace_trace(trace);
                            ui.close_menu();
                        }
                    }
                });
                if ui.add_enabled(!self.cleared, egui::Button::new("导出 CSV")).clicked() {
                    self.export_csv(snapshot, slot, visible, p.dark, status);
                    ui.close_menu();
                }
            }
            render_advanced_plot_menu(ui, self, snapshot, visible, sample_axis, status);
            for (label, mode) in [("放置 A 标记", MarkerPickMode::PickA), ("放置 B 标记", MarkerPickMode::PickB)] {
                if ui.button(label).clicked() {
                    self.pick_marker(mode);
                    ui.close_menu();
                }
            }
            if ui.button("清除标记").clicked() {
                self.clear_markers();
                ui.close_menu();
            }
            if !self.annotations.is_empty() {
                ui.menu_button("管理标注", |ui| annotation_editor(ui, self));
            }
            if !analysis && ui.button("管理当前图窗曲线").clicked() {
                self.curve_manager_open = true;
                ui.close_menu();
            }
            if analysis && ui.button("捕获叠加").clicked() {
                self.capture_plot_overlay(snapshot, slot, visible, p.dark, status);
                ui.close_menu();
            }
            if !self.overlays.is_empty() {
                ui.checkbox(&mut self.show_overlays, "显示叠加");
                if ui.button("清除叠加").clicked() {
                    self.overlays.clear();
                    ui.close_menu();
                }
            }
            image_actions(ui, self);
        });
    }
}

fn render_original_plot_menu(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, series: &[DisplaySeries],
    chrome: PlotChrome, kind: context::ContextKind,
) {
    use context::Command;

    let has_data = series.iter().any(|curve| !panel.curve_hidden(curve));
    for &command in context::commands(kind) {
        let label = command.label();
        let close = match command {
            Command::PreviousZoom => {
                let clicked = ui.button(label).clicked();
                if clicked { panel.restore_zoom(); }
                clicked
            }
            Command::AutoRange | Command::AutoScale => {
                let clicked = ui.button(label).clicked();
                if clicked {
                    let fit_y = if chrome.is_main_analysis() && panel.trace == TraceKind::Coherence
                        && !panel.log_axes()[1]
                    {
                        series.iter()
                            .filter(|curve| !panel.curve_hidden(curve))
                            .map(|curve| analysis_range::extent(curve.y.iter().copied(), false))
                            .fold(None, analysis_range::merge)
                            .map(|extent| analysis_range::plot_extent(extent, false, 1))
                    } else {
                        None
                    };
                    panel.change_view([None, fit_y]);
                }
                clicked
            }
            Command::Separator => {
                ui.separator();
                false
            }
            Command::DataTip => {
                let mut active = panel.annotation_pick;
                let changed = ui.add_enabled(kind != context::ContextKind::DetachedAcquisition || has_data,
                    egui::Checkbox::new(&mut active, label)).changed();
                if changed {
                    if panel.analysis_interaction.is_some() {
                        panel.apply_analysis_plot_action(ui.ctx(), analysis_mode::Action::ToggleAnnotation);
                    } else {
                        panel.toggle_data_tips(active);
                    }
                }
                changed
            }
            Command::AcquisitionCursor | Command::AnalysisCursor => {
                let mut tracking = panel.tracking;
                let changed = ui.add_enabled(!panel.annotation_pick,
                    egui::Checkbox::new(&mut tracking, label)).changed();
                if changed {
                    if panel.analysis_interaction.is_some() {
                        panel.apply_analysis_plot_action(ui.ctx(), analysis_mode::Action::ToggleCursor);
                    } else {
                        panel.set_tracking(tracking);
                    }
                }
                changed
            }
            Command::ClearTips => {
                let clicked = ui.add_enabled(kind != context::ContextKind::DetachedAcquisition || !panel.annotations.is_empty(),
                    egui::Button::new(label)).clicked();
                if clicked { panel.annotations.clear(); }
                clicked
            }
            Command::Legend => open_legend_manager(ui, panel, panel.context_curve(series)),
            Command::Delete => {
                let selected = panel.context_curve(series).filter(|curve| !curve.is_reference);
                let clicked = ui.add_enabled(selected.is_some() && panel.removed_curves.len() < MAX_WORKSPACE_CURVES,
                    egui::Button::new(label)).clicked();
                if let Some(curve) = selected.filter(|_| clicked) {
                    panel.remove_curve(curve, series);
                    panel.restore_ranges([None; 2]);
                }
                clicked
            }
            Command::Copy => {
                let clicked = ui.add_enabled(has_data && panel.pending_image.is_none(), egui::Button::new(label)).clicked();
                if clicked {
                    panel.pending_image = Some(image::Action::copy());
                    ui.ctx().request_repaint();
                }
                clicked
            }
        };
        if close { ui.close_menu(); }
    }
    ui.separator();
    if matches!(panel.trace, TraceKind::Psd | TraceKind::Autospectrum | TraceKind::Fft | TraceKind::Frf) {
        if ui.checkbox(&mut panel.show_area_fill, "频谱面积渐变 / 分区着色").changed() {
            ui.close_menu();
        }
    }
    if panel.trace == TraceKind::Time && !panel.log_axes()[1] {
        if ui.checkbox(&mut panel.time_stacked, "时域多通道分轨显示").changed() {
            panel.reset_view_once = true;
            ui.close_menu();
        }
    }
    if matches!(
        chrome,
        PlotChrome::AnalysisHeaderBar
            | PlotChrome::EmptyAnalysisHeaderBar
            | PlotChrome::LeftAxisSidebar
            | PlotChrome::AcquisitionCanvasOnly
    ) {
        if ui.checkbox(&mut panel.inline_legend, "顶栏内联图例").changed() {
            ui.close_menu();
        }
    }
}

fn legend_text_style(size: LegendSize, width: f32, height: f32) -> Option<egui::TextStyle> {
    match size {
        LegendSize::Auto => (width >= 560.0 && height >= 180.0).then_some(egui::TextStyle::Body),
        LegendSize::Hidden => None,
        LegendSize::Small => Some(egui::TextStyle::Small),
        LegendSize::Normal => Some(egui::TextStyle::Body),
        LegendSize::Large => Some(egui::TextStyle::Heading),
        LegendSize::Points(_) => None,
    }
}

fn curve_commands(ui: &mut egui::Ui, panel: &mut PlotPanelState, series: &[DisplaySeries], allow_hide: bool) {
    let selected = panel.selected_curve(series);
    if open_legend_manager(ui, panel, selected) {
        ui.close_menu();
    }
    if allow_hide && ui.add_enabled(selected.is_some(), egui::Button::new("隐藏当前曲线")).clicked() {
        if let Some(curve) = selected {
            panel.style_for(curve).hidden = true;
            panel.skip_unusable_selection(series);
        }
        ui.close_menu();
    }
    if panel.allow_curve_removal && ui.add_enabled(selected.is_some() && panel.removed_curves.len() < MAX_WORKSPACE_CURVES,
        egui::Button::new("删除当前曲线")).clicked() {
        if let Some(curve) = selected {
            panel.remove_curve(curve, series);
        }
        ui.close_menu();
        ui.ctx().request_repaint();
    }
}

fn open_legend_manager(ui: &mut egui::Ui, panel: &mut PlotPanelState, selected: Option<&DisplaySeries>) -> bool {
    if !ui.button(context::Command::Legend.label()).clicked() {
        return false;
    }
    panel.curve_manager_open = true;
    panel.curve_rename = None;
    if let Some(curve) = selected {
        panel.start_curve_rename(curve);
    }
    true
}

fn render_legend_controls(ui: &mut egui::Ui, panel: &mut PlotPanelState, series: &[DisplaySeries]) {
    ui.horizontal(|ui| {
        ui.label("图例字号");
        let mut points = labels::legend_points(panel.appearance.legend_size);
        if ui.add(egui::DragValue::new(&mut points)
            .clamp_range(vna_formats::project::LEGEND_POINT_RANGE).suffix(" pt")).changed()
        {
            panel.appearance.legend_size = LegendSize::Points(points);
        }
        if ui.button("自动").clicked() {
            panel.appearance.legend_size = LegendSize::Auto;
        }
        if ui.button("隐藏").clicked() {
            panel.appearance.legend_size = LegendSize::Hidden;
        }
    });
    let curve = panel.curve_rename.as_ref()
        .and_then(|draft| series.iter().find(|curve| curve.key == draft.key))
        .or_else(|| panel.context_curve(series)).or_else(|| series.first());
    if let Some(curve) = curve {
        let mut draft = panel.curve_rename.take().filter(|draft| draft.key == curve.key)
            .unwrap_or_else(|| CurveRename {
                key: curve.key.clone(), draft: panel.curve_label(curve).to_owned(), error: None,
            });
        ui.horizontal(|ui| {
            ui.label("图例名称");
            let field = ui.add(egui::TextEdit::singleline(&mut draft.draft)
                .desired_width(225.).char_limit(512));
            if field.changed() {
                draft.error = None;
            }
            if ui.button("应用名称").clicked()
                || (field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)))
            {
                draft.error = match panel.rename_curve(curve, &draft.draft, series) {
                    Ok(()) => {
                        draft.draft = panel.curve_label(curve).to_owned();
                        None
                    }
                    Err(error) => {
                        field.request_focus();
                        Some(error.to_string())
                    }
                };
            }
        });
        if let Some(error) = &draft.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }
        panel.curve_rename = Some(draft);
    } else {
        panel.curve_rename = None;
    }
    ui.separator();
}

fn repaint_plot_viewports(ctx: &egui::Context) {
    ctx.request_repaint();
    ctx.request_repaint_of(egui::ViewportId::ROOT);
    let viewports = ctx.input(|input| input.raw.viewports.keys().copied().collect::<Vec<_>>());
    for viewport in viewports {
        ctx.request_repaint_of(viewport);
    }
}

fn curve_color_slot(curve: &DisplaySeries, fallback_index: usize, dark: bool) -> usize {
    if let Some(slot) = curve.palette_slot {
        return slot;
    }
    if let Some(idx) = curve.key.strip_prefix("live_")
        .or_else(|| curve.key.strip_prefix("ch_"))
        .or_else(|| curve.key.strip_prefix("xy_"))
        .and_then(|s| s.parse::<usize>().ok())
    {
        return idx % theme::LIGHT_TRACE_COLORS.len();
    }
    if let Some(slot) = theme::trace_slot_for_color(curve.color, dark) {
        return slot;
    }
    fallback_index % theme::LIGHT_TRACE_COLORS.len()
}

fn set_curve_color(panel: &mut PlotPanelState, curve: &DisplaySeries, index: usize, dark: bool, color: Color32) {
    theme::set_trace_color(curve_color_slot(curve, index, dark), dark, color);
    if let Some(style) = panel.styles.get_mut(&curve.key) {
        style.color = None;
    }
}

fn render_curve_color_picker(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, curve: &DisplaySeries, index: usize, dark: bool,
) {
    let active_color = curve_color(panel, curve, dark);
    let mut rgb = [active_color.r(), active_color.g(), active_color.b()];
    if ui.color_edit_button_srgb(&mut rgb)
        .on_hover_text("修改通道颜色（自动同步到所有图窗并持久保存）")
        .changed()
    {
        set_curve_color(panel, curve, index, dark, Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
        repaint_plot_viewports(ui.ctx());
    }
}

fn reset_curve_colors(panel: &mut PlotPanelState, dark: bool) {
    theme::reset_trace_colors(dark);
    for style in panel.styles.values_mut() {
        style.color = None;
    }
}

fn render_analysis_curve_manager(
    ui: &egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    series: &[DisplaySeries],
    p: Palette,
    status: &mut Option<String>,
) {
    use crate::workspace_target_selection::TargetKey;

    let key = |curve: &DisplaySeries| egui::Id::new(&curve.key).value();
    let table: Vec<_> = series.iter().map(key).collect();
    let available: Vec<_> = series.iter().filter(|item| !item.is_reference).map(key).collect();
    let id = ui.id().with((panel.id, "analysis-curve-manager"));
    let focus = id.with("table");
    let ctx = ui.ctx();
    if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        panel.curve_manager_open = false;
        panel.curve_manager_selection = None;
        panel.curve_rename = None;
        return;
    }
    let just_opened = panel.curve_manager_selection.is_none();
    let mut selection = panel.curve_manager_selection.take().unwrap_or_default();
    selection.retain(&available);
    if just_opened {
        let curve = panel.curve_rename.as_ref().and_then(|draft| series.iter().find(|item| item.key == draft.key))
            .filter(|item| !item.is_reference).or_else(|| series.iter().find(|item| !item.is_reference));
        if let Some(item) = curve {
            selection.focus_row(key(item));
        }
    }
    theme::modal_backdrop(ctx, id);
    let mut open = true;
    let mut table_enabled = false;
    let close = theme::dialog_window(ctx, context::Command::Legend.label()).id(id).open(&mut open)
        .default_width(590.).show(ctx, |ui| {
            table_enabled = ui.is_enabled();
            if just_opened && table_enabled {
                ui.memory_mut(|memory| memory.request_focus(focus));
            }
            const TABLE_HEIGHT: f32 = 267.;
            const ROW_SPACING: f32 = 5.;
            const COLOR_COL_W: f32 = 44.;
            const COLUMNS: [(&str, f32); 3] = [("曲线", 225.), ("类型", 120.), ("来源", 105.)];
            let row_height = ui.spacing().interact_size.y.max(25.);
            let focused = ui.memory(|memory| memory.has_focus(focus));
            let mut scroll_to = None;
            if focused {
                ui.memory_mut(|memory| memory.set_focus_lock_filter(focus, egui::EventFilter {
                    horizontal_arrows: true, vertical_arrows: true, ..Default::default()
                }));
                let before = selection.current(&available);
                let page = ((TABLE_HEIGHT / (row_height + ROW_SPACING)) as usize).max(1);
                ui.input_mut(|input| input.events.retain(|event| {
                    let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { return true };
                    if modifiers.alt { return true; }
                    if matches!(key, egui::Key::PageUp | egui::Key::PageDown) {
                        selection.page(&available, &table, *key == egui::Key::PageDown, page,
                            modifiers.command, modifiers.shift);
                        return false;
                    }
                    let action = match key {
                        egui::Key::ArrowUp => TargetKey::Up,
                        egui::Key::ArrowDown => TargetKey::Down,
                        egui::Key::Home => TargetKey::Home,
                        egui::Key::End => TargetKey::End,
                        egui::Key::Space => TargetKey::Space,
                        egui::Key::A if modifiers.command && !modifiers.shift => TargetKey::All,
                        _ => return true,
                    };
                    selection.key(&available, action, page, modifiers.command, modifiers.shift);
                    false
                }));
                scroll_to = selection.current(&available).filter(|current| Some(*current) != before);
                if let Some(item) = scroll_to.and_then(|row| series.iter().find(|item| key(item) == row)) {
                    panel.start_curve_rename(item);
                }
            }
            render_legend_controls(ui, panel, series);
            let current = selection.current(&available);
            let header_resp = ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.;
                ui.add_sized([COLOR_COL_W, row_height], egui::Label::new(egui::RichText::new("颜色").strong()));
                for (label, width) in COLUMNS {
                    ui.add_sized([width, row_height], egui::Label::new(egui::RichText::new(label).strong()));
                }
            }).response;
            ui.painter().hline(
                header_resp.rect.x_range(),
                header_resp.rect.bottom(),
                egui::Stroke::new(1.0, p.border),
            );
            egui::Frame::none()
                .stroke(egui::Stroke::new(1.0, p.subtle_border))
                .rounding(egui::Rounding::same(4.0))
                .inner_margin(egui::Margin::symmetric(4.0, 2.0))
                .show(ui, |ui| {
                egui::ScrollArea::vertical().max_height(TABLE_HEIGHT).animated(false).show(ui, |ui| {
                    ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
                    let mut non_ref_idx = 0usize;
                    egui::Grid::new("analysis-curve-rows").striped(true).num_columns(4)
                        .spacing([8., ROW_SPACING]).show(ui, |ui| {
                        for (row_idx, item) in series.iter().enumerate() {
                            let item_id = key(item);
                            let selected = selection.selected().contains(&item_id);
                            let (kind, source) = if item.is_reference {
                                ("参考线", "参考标准")
                            } else {
                                (if panel.foundation_plot { "数据" } else { panel.detached_title() }, "当前图窗数据")
                            };
                            let mut row = egui::Rect::NOTHING;
                            let mut clicked = false;
                            let mut pressed = false;
                            if item.is_reference {
                                let (swatch, _) = ui.allocate_exact_size(egui::vec2(COLOR_COL_W, row_height), egui::Sense::hover());
                                ui.painter().line_segment(
                                    [egui::pos2(swatch.left() + 8., swatch.center().y), egui::pos2(swatch.right() - 8., swatch.center().y)],
                                    egui::Stroke::new(2.0, item.color),
                                );
                                row = row.union(swatch);
                            } else {
                                ui.push_id(("curve_color", &item.key), |ui| {
                                    let cell = ui.allocate_ui_with_layout(
                                        egui::vec2(COLOR_COL_W, row_height),
                                        egui::Layout::centered_and_justified(egui::Direction::LeftToRight),
                                        |ui| {
                                            render_curve_color_picker(ui, panel, item, non_ref_idx, p.dark);
                                        },
                                    );
                                    row = row.union(cell.response.rect);
                                });
                                non_ref_idx += 1;
                            }
                            let display_name = panel.legend_display_label(snapshot, item, false);
                            for (column, (label, (_, width))) in
                                [display_name.as_str(), kind, source].into_iter().zip(COLUMNS).enumerate()
                            {
                                let mut text = egui::text::LayoutJob::simple(label.to_owned(),
                                    egui::TextStyle::Button.resolve(ui.style()), ui.visuals().text_color(),
                                    width - 2. * ui.spacing().button_padding.x);
                                text.wrap.max_rows = 1;
                                text.wrap.break_anywhere = true;
                                let sense = egui::Sense { focusable: false, ..egui::Sense::click() };
                                let button = egui::Button::new(text).selected(selected)
                                    .min_size(egui::vec2(width, row_height)).sense(sense);
                                let response = ui.add_enabled(!item.is_reference || column == 0, button).on_hover_text(label);
                                row = row.union(response.rect);
                                clicked |= response.clicked();
                                pressed |= response.is_pointer_button_down_on();
                            }
                            if row_idx + 1 < series.len() {
                                ui.painter().hline(
                                    row.x_range(),
                                    row.bottom() + ROW_SPACING * 0.5,
                                    egui::Stroke::new(0.7, p.subtle_border),
                                );
                            }
                            if focused && current == Some(item_id) {
                                ui.painter().rect_stroke(row.shrink(1.), 0., ui.visuals().selection.stroke);
                            }
                            if scroll_to == Some(item_id) && !ui.clip_rect().contains_rect(row) {
                                ui.scroll_to_rect(row, None);
                            }
                            if pressed || clicked {
                                ui.memory_mut(|memory| {
                                    if !memory.has_focus(focus) {
                                        memory.request_focus(focus);
                                    }
                                });
                            }
                            if clicked {
                                let modifiers = ui.input(|input| input.modifiers);
                                selection.click(&available, item_id, modifiers.command, modifiers.shift);
                                panel.start_curve_rename(item);
                            }
                            ui.end_row();
                        }
                    });
                });
            });
            let mut close = false;
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.button("全选").clicked() {
                    selection.replace(available.clone());
                }
                if ui.button("全不选").clicked() {
                    selection.replace(Vec::new());
                }
                let has_custom = theme::has_custom_trace_colors(p.dark)
                    || panel.styles.values().any(|s| s.color.is_some());
                if ui.add_enabled(has_custom, egui::Button::new("恢复默认颜色"))
                    .on_hover_text("将当前主题下的所有曲线颜色恢复为默认配色")
                    .clicked()
                {
                    reset_curve_colors(panel, p.dark);
                    *status = Some("已恢复默认曲线颜色".into());
                    repaint_plot_viewports(ui.ctx());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.button("关闭").clicked();
                    let selected = selection.selected();
                    let removals: Vec<_> = series.iter().filter(|item| !item.is_reference && selected.contains(&key(item))).collect();
                    if ui.button("删除选中").clicked() {
                        let before = panel.removed_curves.len();
                        for item in removals {
                            panel.remove_curve(item, series);
                        }
                        let removed = panel.removed_curves.len() - before;
                        if removed == 0 {
                            *status = Some("未选择可删除的数据曲线".into());
                        } else {
                            *status = Some(format!("已从当前图窗删除 {removed} 条曲线"));
                            panel.restore_ranges([None; 2]);
                            close = true;
                        }
                    }
                });
            });
            close
        }).and_then(|result| result.inner).unwrap_or(false);
    panel.curve_manager_open = open && !close;
    if !panel.curve_manager_open {
        panel.curve_rename = None;
    }
    panel.curve_manager_selection = (panel.curve_manager_open && table_enabled).then_some(selection);
}

fn render_curve_dialogs(
    ui: &egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    series: &[DisplaySeries],
    analysis: bool,
    p: Palette,
    status: &mut Option<String>,
) {
    if panel.curve_manager_open && analysis {
        render_analysis_curve_manager(ui, panel, snapshot, series, p, status);
    } else if panel.curve_manager_open {
        let id = ui.id().with((panel.id, "curve-manager"));
        let mut open = true;
        theme::modal_backdrop(ui.ctx(), id);
        let close = theme::dialog_window(ui.ctx(), context::Command::Legend.label()).id(id).open(&mut open)
            .default_width(430.).show(ui.ctx(), |ui| {
                render_legend_controls(ui, panel, series);
                let mut close = ui.input(|input| input.key_pressed(egui::Key::Escape));
                ui.horizontal_wrapped(|ui| {
                    let show_all = ui.button("恢复全部").clicked();
                    let hide_all = ui.button("隐藏全部").clicked();
                    if show_all || hide_all {
                        for curve in series.iter().filter(|curve| !curve.is_reference) {
                            if panel.curve_hidden(curve) != hide_all {
                                panel.style_for(curve).hidden = hide_all;
                            }
                        }
                    }
                    if ui.button("恢复默认颜色").clicked() {
                        reset_curve_colors(panel, p.dark);
                        repaint_plot_viewports(ui.ctx());
                    }
                    if ui.button("重置样式").clicked() {
                        panel.styles.clear();
                        panel.curve_rename = None;
                    }
                    close |= ui.button("关闭").clicked();
                });
                egui::ScrollArea::vertical().max_height(246.).show(ui, |ui| {
                    for (idx, curve) in series.iter().filter(|curve| !curve.is_reference).enumerate() {
                        ui.push_id(&curve.key, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let mut visible = !panel.curve_hidden(curve);
                                if ui.checkbox(&mut visible, "").on_hover_text("显示曲线").changed() {
                                    panel.style_for(curve).hidden = !visible;
                                }
                                render_curve_color_picker(ui, panel, curve, idx, p.dark);
                                let mut width = panel.styles.get(&curve.key).map_or(curve.width, |style| style.width);
                                if ui.add(egui::DragValue::new(&mut width).speed(0.1).clamp_range(0.5..=5.0).suffix("px")).changed() {
                                    panel.style_for(curve).width = width;
                                }
                                let mut stroke = panel.styles.get(&curve.key).map_or(curve.stroke, |style| style.stroke);
                                let label = match stroke { StrokeKind::Solid => "实线", StrokeKind::Dashed => "虚线", StrokeKind::Dotted => "点线" };
                                egui::ComboBox::from_id_source("stroke").width(56.).selected_text(label).show_ui(ui, |ui| {
                                    ui.selectable_value(&mut stroke, StrokeKind::Solid, "实线");
                                    ui.selectable_value(&mut stroke, StrokeKind::Dashed, "虚线");
                                    ui.selectable_value(&mut stroke, StrokeKind::Dotted, "点线");
                                });
                                if stroke != panel.styles.get(&curve.key).map_or(curve.stroke, |style| style.stroke) {
                                    panel.style_for(curve).stroke = stroke;
                                }
                                let response = ui.add(egui::Label::new(panel.curve_label(curve)).sense(egui::Sense::click()));
                                if response.clicked() {
                                    panel.selected_curve = Some(curve.key.clone());
                                    panel.start_curve_rename(curve);
                                }
                            });
                        });
                    }
                });
                close
            }).and_then(|result| result.inner).unwrap_or(false);
        panel.curve_manager_open = open && !close;
        if !panel.curve_manager_open {
            panel.curve_rename = None;
        }
        panel.skip_unusable_selection(series);
    }
    if panel.curve_manager_open {
        return;
    }
    if let Some(mut rename) = panel.curve_rename.take() {
        let Some(curve) = series.iter().find(|curve| curve.key == rename.key) else { return; };
        let mut open = true;
        let mut finished = false;
        let center = ui.ctx().screen_rect().center();
        theme::dialog_window(ui.ctx(), "重命名图例")
            .id(ui.id().with((panel.id, "curve-rename")))
            .open(&mut open)
            .resizable(false)
            .movable(true)
            .default_pos(center - egui::vec2(145., 55.))
            .default_width(290.)
            .max_width(320.)
            .show(ui.ctx(), |ui| {
                let field = ui.add(egui::TextEdit::singleline(&mut rename.draft).desired_width(260.).char_limit(512));
                if !field.has_focus() && ui.memory(|memory| memory.focused().is_none()) { field.request_focus(); }
                if field.changed() { rename.error = None; }
                ui.horizontal(|ui| {
                    let enter = field.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if ui.button("确定").clicked() || enter {
                        match panel.rename_curve(curve, &rename.draft, series) {
                            Ok(()) => finished = true,
                            Err(error) => {
                                rename.error = Some(error.to_string());
                                field.request_focus();
                            }
                        }
                    }
                    finished |= ui.button("取消").clicked() || ui.input(|input| input.key_pressed(egui::Key::Escape));
                });
                if let Some(error) = &rename.error {
                    ui.colored_label(ui.visuals().error_fg_color, error);
                }
            });
        if open && !finished {
            panel.curve_rename = Some(rename);
        }
    }
}

fn render_plot_legend(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, plot_series: &Arc<PlotSeries>,
    transform: &PlotTransform, font: egui::FontId, p: Palette, chrome: PlotChrome, pointer_in_legend: bool,
) {
    use legend_placement::Corner;
    let (series, _, _, channels) = plot_series.as_ref();
    let frame = *transform.frame();
    let detached_acquisition = chrome == PlotChrome::DetachedAcquisition;
    let analysis = matches!(chrome.context(), Some(context::ContextKind::Analysis | context::ContextKind::Diagnostic));
    let acquisition = matches!(chrome.context(),
        Some(context::ContextKind::Acquisition | context::ContextKind::DetachedAcquisition));
    let width_scale = if acquisition && !panel.exporting_image {
        ui.ctx().pixels_per_point().recip()
    } else {
        1.
    };
    let data = series.iter().filter(|curve| !panel.curve_hidden(curve)).map(|curve| {
        let label = panel.legend_display_label(snapshot, curve, acquisition);
        let stroke_kind = panel.styles.get(&curve.key).map_or(curve.stroke, |s| s.stroke);
        ((analysis || !curve.is_reference).then_some(curve), label, trace_stroke(panel, curve, p.dark), stroke_kind)
    });
    let overlays = panel.visible_overlays(channels).filter(|_| !acquisition).map(|overlay| {
        let color = theme::trace_color(overlay.color, p.dark).gamma_multiply(0.65);
        (None, format!("[叠加] {}", overlay.name), egui::Stroke::new(1.35, color), StrokeKind::Dashed)
    });
    let markers = [
        (panel.marker_a.map(|point| point[0]), "标记 A", Color32::from_rgb(201, 133, 31)),
        (panel.marker_b.map(|point| point[0]), "标记 B", p.accent),
        (panel.diagnostic_frequency, "当前频率", p.danger),
    ]
        .into_iter().filter(|_| !acquisition)
        .filter_map(|(value, label, color)| value.map(|_| (None, label.to_owned(), egui::Stroke::new(2., color), StrokeKind::Solid)));
    let rows: Vec<_> = data.chain(overlays).chain(markers).collect();
    if rows.is_empty() || frame.width() < 90. || frame.height() < 42. {
        panel.hovered_legend_curve = None;
        panel.last_legend_corner = None;
        return;
    }
    let pad = if acquisition { 3. } else { 4.5 };
    let inset = pad + 4.0;
    let max_inner_width = (frame.width() - 2.0 * inset).max(36.0);
    let max_inner_height = (frame.height() * 0.53).max(24.0).min((frame.height() - 2.0 * inset).max(18.0));
    let label_width = rows.iter().map(|(_, label, _, _)| ui.painter().layout_no_wrap(label.clone(), font.clone(), p.text).size().x)
        .fold(0., f32::max);
    let spacing = 4.;
    let columns = if acquisition {
        ((max_inner_width + spacing) / (label_width + 26. + spacing)).floor().clamp(1., 4.) as usize
    } else {
        1
    }.min(rows.len());
    let gaps = (columns - 1) as f32 * spacing;
    let row_height = ui.fonts(|fonts| fonts.row_height(&font)).max(if acquisition { 14. } else { 10. });
    let row_count = (rows.len() + columns - 1) / columns;
    let natural_height = row_count as f32 * row_height + row_count.saturating_sub(1) as f32 * ui.spacing().item_spacing.y;
    let needs_scroll = natural_height > max_inner_height + 0.5;
    let scrollbar_reserve = if needs_scroll { 12.0 } else { 0.0 };
    let available_items_width = (max_inner_width - scrollbar_reserve).max(36.0);
    let raw_item_width = if acquisition {
        (label_width + 26.).min((available_items_width - gaps) / columns as f32)
    } else {
        let cap = (frame.width() * 0.46).max(65.).min(available_items_width - 27.);
        label_width.min(cap.max(16.)) + 27.
    };
    let item_width = raw_item_width.min(((available_items_width - gaps) / columns as f32).max(24.0)).max(24.0);
    let content_width = (columns as f32 * item_width + gaps).min(available_items_width);
    let box_width = (content_width + scrollbar_reserve).min(max_inner_width);
    let visible_height = natural_height.min(max_inner_height);
    let corner = if panel.hovered_legend_curve.is_some() || pointer_in_legend {
        panel.last_legend_corner.unwrap_or_else(|| {
            let computed = panel.legend_corner(plot_series, panel.log_axes(), transform.bounds(), channels,
                rows.iter().map(|(_, label, _, _)| label.chars().count()));
            panel.last_legend_corner = Some(computed);
            computed
        })
    } else {
        let computed = panel.legend_corner(plot_series, panel.log_axes(), transform.bounds(), channels,
            rows.iter().map(|(_, label, _, _)| label.chars().count()));
        panel.last_legend_corner = Some(computed);
        computed
    };
    let x = match corner {
        Corner::TopLeft | Corner::BottomLeft => frame.left() + inset,
        Corner::TopRight | Corner::BottomRight => (frame.right() - box_width - inset).max(frame.left() + inset),
    };
    let y = match corner {
        Corner::TopLeft | Corner::TopRight => frame.top() + inset,
        Corner::BottomLeft | Corner::BottomRight => (frame.bottom() - visible_height - inset).max(frame.top() + inset),
    };
    let origin = egui::pos2(x, y);
    let area = egui::Rect::from_min_size(origin, egui::vec2(box_width, visible_height));
    let mut legend = ui.child_ui_with_id_source(area, egui::Layout::top_down(egui::Align::Min), (panel.id, "legend"));
    legend.set_clip_rect(frame.shrink(1.0).intersect(ui.clip_rect()));
    let background = legend.painter().add(egui::Shape::Noop);
    let mut next_hovered: Option<String> = None;
    let response = egui::ScrollArea::vertical()
        .max_height(visible_height)
        .max_width(box_width)
        .auto_shrink([true, true])
        .show(&mut legend, |ui| {
        ui.set_width(content_width);
        ui.spacing_mut().interact_size.y = row_height;
        for row in rows.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                for &(curve, ref label, pen, stroke_kind) in row {
                    ui.push_id(curve.map_or(label.as_str(), |item| item.key.as_str()), |ui| {
                        let item_ui = ui.allocate_ui(egui::vec2(item_width, row_height), |ui| {
                            let swatch_width = if acquisition { 18. } else { 12. };
                            let (swatch, swatch_resp) = ui.allocate_exact_size(egui::vec2(swatch_width, 10.), egui::Sense::hover());
                            let pen = if acquisition { egui::Stroke::new(pen.width.max(2.) * width_scale, pen.color) } else { pen };
                            let y = swatch.center().y;
                            match stroke_kind {
                                StrokeKind::Solid => {
                                    ui.painter().line_segment([swatch.left_center(), swatch.right_center()], pen);
                                }
                                StrokeKind::Dashed => {
                                    let mid = swatch.center().x;
                                    ui.painter().line_segment([egui::pos2(swatch.left(), y), egui::pos2(mid - 1.2, y)], pen);
                                    ui.painter().line_segment([egui::pos2(mid + 1.2, y), egui::pos2(swatch.right(), y)], pen);
                                }
                                StrokeKind::Dotted => {
                                    let r = (pen.width * 0.65).clamp(1.0, 1.8);
                                    for t in [0.15_f32, 0.5, 0.85] {
                                        let cx = egui::lerp(swatch.left()..=swatch.right(), t);
                                        ui.painter().circle_filled(egui::pos2(cx, y), r, pen.color);
                                    }
                                }
                            }
                            let selected = curve.is_some_and(|item| panel.selected_curve.as_deref() == Some(item.key.as_str()));
                            let hovered_other = panel.hovered_legend_curve.as_deref().is_some_and(|h| {
                                curve.is_some_and(|item| item.key != h)
                            });
                            let label_color = if selected {
                                p.accent
                            } else if hovered_other {
                                p.muted_text.gamma_multiply(0.65)
                            } else {
                                p.text
                            };
                            let text = egui::RichText::new(label).font(font.clone()).color(label_color);
                            let sense = if detached_acquisition { egui::Sense::hover() } else { egui::Sense::click() };
                            let response = ui.add(egui::Label::new(text).truncate(true).sense(sense))
                                .on_hover_text(label);
                            if let Some(curve) = curve.filter(|_| !detached_acquisition) {
                                if response.clicked() || response.secondary_clicked() {
                                    panel.selected_curve = Some(curve.key.clone());
                                }
                                if response.double_clicked() {
                                    panel.start_curve_rename(curve);
                                }
                                response.context_menu(|ui| {
                                    if let Some(kind) = chrome.context() {
                                        render_original_plot_menu(ui, panel, series, chrome, kind);
                                    } else {
                                        curve_commands(ui, panel, series, true);
                                    }
                                });
                            }
                            (swatch_resp.hovered() || response.hovered(), response.rect.union(swatch))
                        });
                        if let Some(curve) = curve.filter(|_| !detached_acquisition) {
                            let (item_hovered, union_rect) = item_ui.inner;
                            if item_hovered || ui.rect_contains_pointer(union_rect) {
                                next_hovered = Some(curve.key.clone());
                            }
                        }
                    });
                }
            });
        }
    });
    if panel.hovered_legend_curve != next_hovered {
        panel.hovered_legend_curve = next_hovered;
        ui.ctx().request_repaint();
    }
    let size = egui::vec2(
        response.inner_rect.width().min(box_width),
        response.content_size.y.min(visible_height),
    );
    let background_rect = egui::Rect::from_min_size(response.inner_rect.min, size)
        .expand(pad)
        .intersect(frame.shrink(1.0));
    panel.painted_legend = Some(background_rect.intersect(ui.clip_rect()));
    let rounding = if acquisition { 0. } else { 5. };
    legend.painter().set(background, egui::Shape::rect_filled(background_rect, rounding, p.legend_bg));
    legend.painter().rect_stroke(background_rect, rounding, egui::Stroke::new(0.8 * width_scale, p.legend_border));
}

fn render_inline_legend_chips(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    series: &[DisplaySeries],
    p: Palette,
    chrome: PlotChrome,
    max_width: f32,
) -> Option<egui::Rect> {
    let items: Vec<&DisplaySeries> = series
        .iter()
        .filter(|curve| !panel.curve_hidden(curve))
        .collect();
    if items.is_empty() {
        return None;
    }
    let acquisition = matches!(
        chrome.context(),
        Some(context::ContextKind::Acquisition | context::ContextKind::DetachedAcquisition)
    );
    let font = match panel.appearance.legend_size {
        size @ LegendSize::Points(_) => theme::plot_font(ui.ctx(), labels::legend_points(size)),
        _ if matches!(chrome, PlotChrome::LeftAxisSidebar | PlotChrome::AcquisitionCanvasOnly) => {
            theme::plot_font(ui.ctx(), labels::ACQUISITION_LEGEND_POINTS)
        }
        _ => theme::plot_font(ui.ctx(), labels::DEFAULT_LEGEND_POINTS),
    };
    let mut next_hovered: Option<String> = None;
    let mut total_rect: Option<egui::Rect> = None;
    let chip_chrome_w = 24.0_f32;
    let per_chip_text_max = ((max_width - (items.len().saturating_sub(1) as f32) * 4.0)
        / items.len() as f32
        - chip_chrome_w)
        .clamp(16.0, 140.0);
    let inner_resp = ui.allocate_ui_with_layout(
        egui::vec2(max_width, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
        ui.set_clip_rect(ui.available_rect_before_wrap().intersect(ui.clip_rect()));
        ui.spacing_mut().item_spacing.x = 4.0;
        for curve in items {
            let pen = trace_stroke(panel, curve, p.dark);
            let label = panel.legend_display_label(snapshot, curve, acquisition);
            let selected = panel.selected_curve.as_deref() == Some(curve.key.as_str());
            let hovered_prev = panel.hovered_legend_curve.as_deref() == Some(curve.key.as_str());
            let frame = egui::Frame::none()
                .fill(if selected || hovered_prev { p.accent_soft } else { p.plot_bg })
                .stroke(egui::Stroke::new(
                    1.0,
                    if selected { p.accent } else { p.subtle_border },
                ))
                .rounding(egui::Rounding::same(10.0))
                .inner_margin(egui::Margin::symmetric(5.0, 1.0));
            let chip = frame.show(ui, |ui| {
                ui.set_max_width(per_chip_text_max + 11.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let (dot_rect, _) = ui.allocate_exact_size(egui::vec2(7.0, 7.0), egui::Sense::hover());
                    ui.painter().circle_filled(dot_rect.center(), 3.3, pen.color);
                    let text = egui::RichText::new(&label)
                        .font(font.clone())
                        .color(if selected { p.accent } else { p.text });
                    ui.add(egui::Label::new(text).truncate(true).sense(egui::Sense::click()))
                        .on_hover_text(&label)
                })
                .inner
            });
            let resp = chip.inner.union(chip.response.interact(egui::Sense::click()))
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if resp.hovered() {
                next_hovered = Some(curve.key.clone());
            }
            if resp.clicked() || resp.secondary_clicked() {
                panel.selected_curve = Some(curve.key.clone());
            }
            if resp.double_clicked() {
                panel.start_curve_rename(curve);
            }
            resp.context_menu(|ui| {
                if let Some(kind) = chrome.context() {
                    render_original_plot_menu(ui, panel, series, chrome, kind);
                } else {
                    curve_commands(ui, panel, series, true);
                }
            });
            total_rect = Some(match total_rect {
                Some(acc) => acc.union(chip.response.rect),
                None => chip.response.rect,
            });
        }
    });
    if panel.hovered_legend_curve != next_hovered {
        panel.hovered_legend_curve = next_hovered;
        ui.ctx().request_repaint();
    }
    total_rect.or(Some(inner_resp.response.rect))
}

fn paint_spectral_fills_and_refs(
    painter: &egui::Painter,
    slot: egui::layers::ShapeIdx,
    transform: &PlotTransform,
    panel: &PlotPanelState,
    series: &[DisplaySeries],
    draw: &[Vec<Vec<[f64; 2]>>],
    log_y: bool,
    p: Palette,
) {
    let frame = *transform.frame();
    if !frame.is_positive() {
        return;
    }
    let mut shapes: Vec<egui::Shape> = Vec::new();
    let visible_non_ref = series
        .iter()
        .filter(|s| !s.is_reference && !panel.curve_hidden(s))
        .count();

    // 1. PSD / Autospectrum / FFT subtle vertical gradient fill (auto-limited to <= 2 curves)
    if panel.show_area_fill
        && visible_non_ref > 0
        && visible_non_ref <= 2
        && matches!(panel.trace, TraceKind::Psd | TraceKind::Autospectrum | TraceKind::Fft)
    {
        let base_alpha: u8 = if p.dark { 42 } else { 26 };
        let bottom_y = frame.bottom();
        for (s, segments) in series.iter().zip(draw.iter()) {
            if s.is_reference || panel.curve_hidden(s) {
                continue;
            }
            if panel.hovered_legend_curve.as_deref().is_some_and(|h| h != s.key) {
                continue;
            }
            let c = trace_stroke(panel, s, p.dark).color;
            let top_color = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), base_alpha);
            let bot_color = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), 0);
            let mut mesh = egui::Mesh::default();
            for segment in segments {
                if segment.len() < 2 {
                    continue;
                }
                let mut prev: Option<egui::Pos2> = None;
                for &[x, y] in segment {
                    let pt = transform.position_from_point(&PlotPoint::new(x, y));
                    if !pt.x.is_finite() || !pt.y.is_finite() {
                        prev = None;
                        continue;
                    }
                    let clamped_y = pt.y.clamp(frame.top(), bottom_y);
                    let cur = egui::pos2(pt.x, clamped_y);
                    if let Some(p0) = prev {
                        if p0.x.max(cur.x) >= frame.left() && p0.x.min(cur.x) <= frame.right() {
                            let idx = mesh.vertices.len() as u32;
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: p0,
                                uv: egui::epaint::WHITE_UV,
                                color: top_color,
                            });
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: cur,
                                uv: egui::epaint::WHITE_UV,
                                color: top_color,
                            });
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: egui::pos2(cur.x, bottom_y),
                                uv: egui::epaint::WHITE_UV,
                                color: bot_color,
                            });
                            mesh.vertices.push(egui::epaint::Vertex {
                                pos: egui::pos2(p0.x, bottom_y),
                                uv: egui::epaint::WHITE_UV,
                                color: bot_color,
                            });
                            mesh.indices.extend_from_slice(&[idx, idx + 1, idx + 2, idx, idx + 2, idx + 3]);
                        }
                    }
                    prev = Some(cur);
                }
            }
            if !mesh.indices.is_empty() {
                shapes.push(egui::Shape::mesh(mesh));
            }
        }
    }

    // 2. Trans / FRF in dB: crisp 0 dB dashed reference line + subtle amplification (>0) / isolation (<0) tint
    if panel.trace == TraceKind::Frf && panel.value_mode == ValueMode::Db && !log_y {
        let y_zero = transform.position_from_point_y(0.0);
        let y_ref = y_zero.clamp(frame.top(), frame.bottom());
        if panel.show_area_fill && visible_non_ref > 0 && visible_non_ref <= 2 {
            let amp_alpha: u8 = if p.dark { 32 } else { 20 };
            let iso_alpha: u8 = if p.dark { 28 } else { 18 };
            for (s, segments) in series.iter().zip(draw.iter()) {
                if s.is_reference || panel.curve_hidden(s) {
                    continue;
                }
                if panel.hovered_legend_curve.as_deref().is_some_and(|h| h != s.key) {
                    continue;
                }
                let c = trace_stroke(panel, s, p.dark).color;
                let amp_col = Color32::from_rgba_unmultiplied(0xEF, 0x44, 0x44, amp_alpha);
                let iso_col = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), iso_alpha);
                let mut mesh = egui::Mesh::default();
                let mut push_trap = |a: egui::Pos2, b: egui::Pos2, col: Color32| {
                    let idx = mesh.vertices.len() as u32;
                    mesh.vertices.push(egui::epaint::Vertex { pos: a, uv: egui::epaint::WHITE_UV, color: col });
                    mesh.vertices.push(egui::epaint::Vertex { pos: b, uv: egui::epaint::WHITE_UV, color: col });
                    mesh.vertices.push(egui::epaint::Vertex { pos: egui::pos2(b.x, y_ref), uv: egui::epaint::WHITE_UV, color: Color32::TRANSPARENT });
                    mesh.vertices.push(egui::epaint::Vertex { pos: egui::pos2(a.x, y_ref), uv: egui::epaint::WHITE_UV, color: Color32::TRANSPARENT });
                    mesh.indices.extend_from_slice(&[idx, idx + 1, idx + 2, idx, idx + 2, idx + 3]);
                };
                for segment in segments {
                    if segment.len() < 2 {
                        continue;
                    }
                    let mut prev: Option<egui::Pos2> = None;
                    for &[x, y] in segment {
                        let pt = transform.position_from_point(&PlotPoint::new(x, y));
                        if !pt.x.is_finite() || !pt.y.is_finite() {
                            prev = None;
                            continue;
                        }
                        let cur = egui::pos2(pt.x, pt.y.clamp(frame.top(), frame.bottom()));
                        if let Some(p0) = prev {
                            if p0.x.max(cur.x) >= frame.left() && p0.x.min(cur.x) <= frame.right() {
                                let d0 = p0.y - y_ref;
                                let d1 = cur.y - y_ref;
                                if d0 * d1 < 0.0 {
                                    let t = (-d0 / (d1 - d0)).clamp(0.0, 1.0);
                                    let mid = egui::pos2(p0.x + (cur.x - p0.x) * t, y_ref);
                                    push_trap(p0, mid, if d0 < 0.0 { amp_col } else { iso_col });
                                    push_trap(mid, cur, if d1 < 0.0 { amp_col } else { iso_col });
                                } else {
                                    let col = if d0 + d1 < 0.0 { amp_col } else { iso_col };
                                    push_trap(p0, cur, col);
                                }
                            }
                        }
                        prev = Some(cur);
                    }
                }
                if !mesh.indices.is_empty() {
                    shapes.push(egui::Shape::mesh(mesh));
                }
            }
        }
        if frame.y_range().contains(y_zero) {
            let line_col = Color32::from_rgba_unmultiplied(
                p.axis.r(),
                p.axis.g(),
                p.axis.b(),
                if p.dark { 150 } else { 130 },
            );
            let dash = 5.0_f32;
            let gap = 4.0_f32;
            let mut x = frame.left();
            while x < frame.right() {
                let x2 = (x + dash).min(frame.right());
                shapes.push(egui::Shape::line_segment(
                    [egui::pos2(x, y_zero), egui::pos2(x2, y_zero)],
                    egui::Stroke::new(1.0, line_col),
                ));
                x += dash + gap;
            }
            if frame.width() > 140.0 {
                let galley = painter.layout_no_wrap(
                    "0 dB".to_owned(),
                    egui::FontId::monospace(9.5),
                    p.muted_text,
                );
                let tag_pos = egui::pos2(
                    frame.right() - galley.size().x - 5.0,
                    (y_zero - galley.size().y - 2.0).max(frame.top() + 2.0),
                );
                shapes.push(egui::Shape::galley(tag_pos, galley, p.muted_text));
            }
        }
    }

    if !shapes.is_empty() {
        painter.with_clip_rect(frame).set(slot, egui::Shape::Vec(shapes));
    }
}

fn annotation_text(annotation: &Annotation, axis_unit: XAxisUnit) -> String {
    if annotation.name.trim().is_empty() {
        format!("X {}\nY {}", format_eng(axis_unit.display(annotation.x)), format_eng(annotation.y))
    } else {
        annotation.name.clone()
    }
}

fn rgb([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

fn analysis_values(x: f64, y: f64) -> String {
    use vna_core::units::format_significant;
    format!("X {}\nY {}", format_significant(x, 6), format_significant(y, 6))
}

fn analysis_readout_origin(
    transform: &PlotTransform, point: egui::Pos2, values: [f64; 2], size: egui::Vec2,
) -> egui::Pos2 {
    let bounds = transform.bounds();
    let [ax, ay] = analysis_readout::anchor(values, [
        [bounds.min()[0], bounds.max()[0]], [bounds.min()[1], bounds.max()[1]],
    ]);
    point - egui::vec2(ax * size.x, ay * size.y)
}

fn draw_target_pin(painter: &egui::Painter, point: egui::Pos2, color: Color32) {
    painter.circle_filled(point, 4.8, Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 44));
    painter.circle_filled(point, 3.0, Color32::WHITE);
    painter.circle_stroke(point, 3.0, egui::Stroke::new(1.7, color));
}

fn draw_analysis_readout(
    painter: &egui::Painter,
    origin: egui::Pos2,
    size: egui::Vec2,
    galley: Arc<egui::Galley>,
    colors: &analysis_readout::Colors,
    accent: Option<Color32>,
    border: f32,
) {
    let [r, g, b, a] = colors.fill;
    let rect = egui::Rect::from_min_size(origin, size);
    painter.rect_filled(
        rect.translate(egui::vec2(0.0, 2.0)),
        5.0,
        Color32::from_black_alpha(colors.shadow_alpha),
    );
    painter.rect(
        rect,
        5.0,
        Color32::from_rgba_unmultiplied(r, g, b, a),
        egui::Stroke::new(border, rgb(colors.border)),
    );
    let left_pad = if let Some(accent_col) = accent {
        let bar = egui::Rect::from_min_max(
            egui::pos2(rect.left() + 3.0, rect.top() + 3.5),
            egui::pos2(rect.left() + 5.2, rect.bottom() - 3.5),
        );
        painter.rect_filled(bar, 1.2, accent_col);
        8.5
    } else {
        (size.x - galley.size().x) * 0.5
    };
    let text_pos = egui::pos2(rect.left() + left_pad, rect.top() + (size.y - galley.size().y) * 0.5);
    painter.galley(text_pos, galley, rgb(colors.text));
}

fn draw_stacked_cursor_hud(
    painter: &egui::Painter,
    frame: egui::Rect,
    pixel_x: f32,
    x_val: f64,
    record_time: Option<&str>,
    rows: &[(Color32, String, f64, f64)],
    colors: &analysis_readout::Colors,
) {
    use vna_core::units::format_significant;
    let font = egui::FontId::monospace(10.5);
    let label_font = egui::FontId::proportional(10.0);
    let muted = rgb(colors.muted);
    let text_col = rgb(colors.text);

    let mut header = format!("X  {}", format_significant(x_val, 6));
    if let Some(time) = record_time {
        header.push('\n');
        header.push_str(time);
    }
    let header_galley = painter.layout_no_wrap(header, font.clone(), muted);
    let mut name_w = 0.0_f32;
    let mut val_w = 0.0_f32;
    let mut row_galleys = Vec::with_capacity(rows.len());
    for (col, label, sample_x, y_val) in rows {
        let short: String = if label.chars().count() > 14 {
            let mut s: String = label.chars().take(13).collect();
            s.push('…');
            s
        } else {
            label.clone()
        };
        let lg = painter.layout_no_wrap(short, label_font.clone(), text_col);
        let value = if *sample_x == x_val {
            format_significant(*y_val, 5)
        } else {
            format!("{}  X {}", format_significant(*y_val, 5), format_significant(*sample_x, 6))
        };
        let vg = painter.layout_no_wrap(value, font.clone(), text_col);
        name_w = name_w.max(lg.size().x);
        val_w = val_w.max(vg.size().x);
        row_galleys.push((*col, lg, vg));
    }
    let dot_w = 10.0_f32;
    let col_gap = 9.0_f32;
    let pad_x = 8.0_f32;
    let pad_y = 5.0_f32;
    let row_gap = 2.0_f32;
    let inner_w = header_galley.size().x.max(dot_w + name_w + col_gap + val_w);
    let rows_h: f32 = row_galleys
        .iter()
        .map(|(_, lg, vg)| lg.size().y.max(vg.size().y))
        .sum::<f32>()
        + (row_galleys.len().saturating_sub(1) as f32) * row_gap;
    let divider_gap = 5.0_f32;
    let card_size = egui::vec2(
        inner_w + pad_x * 2.0,
        pad_y * 2.0 + header_galley.size().y + divider_gap + rows_h,
    );
    let prefer_right = pixel_x + 12.0 + card_size.x <= frame.right() - 4.0;
    let raw_x = if prefer_right {
        pixel_x + 12.0
    } else {
        pixel_x - 12.0 - card_size.x
    };
    let origin = readout_inside_frame(egui::pos2(raw_x, frame.top() + 6.0), card_size, frame);
    let rect = egui::Rect::from_min_size(origin, card_size);
    let [r, g, b, a] = colors.fill;
    painter.rect_filled(
        rect.translate(egui::vec2(0.0, 2.0)),
        5.0,
        Color32::from_black_alpha(colors.shadow_alpha),
    );
    painter.rect(
        rect,
        5.0,
        Color32::from_rgba_unmultiplied(r, g, b, a),
        egui::Stroke::new(0.9, rgb(colors.border)),
    );

    let mut y = rect.top() + pad_y;
    painter.galley(egui::pos2(rect.left() + pad_x, y), header_galley.clone(), muted);
    y += header_galley.size().y + divider_gap * 0.5;
    painter.hline(
        (rect.left() + pad_x)..=(rect.right() - pad_x),
        y,
        egui::Stroke::new(0.7, Color32::from_rgba_unmultiplied(muted.r(), muted.g(), muted.b(), 72)),
    );
    y += divider_gap * 0.5;
    for (col, lg, vg) in row_galleys {
        let rh = lg.size().y.max(vg.size().y);
        let cy = y + rh * 0.5;
        painter.circle_filled(egui::pos2(rect.left() + pad_x + 3.0, cy), 2.8, col);
        painter.galley(
            egui::pos2(rect.left() + pad_x + dot_w, y + (rh - lg.size().y) * 0.5),
            lg,
            text_col,
        );
        let vx = rect.right() - pad_x - vg.size().x;
        painter.galley(
            egui::pos2(vx, y + (rh - vg.size().y) * 0.5),
            vg,
            text_col,
        );
        y += rh + row_gap;
    }
}

fn readout_inside_frame(origin: egui::Pos2, size: egui::Vec2, frame: egui::Rect) -> egui::Pos2 {
    let frame = frame.shrink(1.);
    let max_origin = (frame.max - size).max(frame.min);
    origin.clamp(frame.min, max_origin)
}

fn cached_recording_time(
    snapshot: &Snapshot, key: &str, time: f64,
) -> Option<vna_formats::recording::RecordingTime> {
    let dataset = if let Some(key) = key.strip_prefix("data#") {
        let (id, channel) = key.split_once("/ch/")?;
        let id = id.parse::<u64>().ok()?;
        &snapshot.datasets.iter().find(|entry| entry.id == id && entry.dataset.channel_names.iter()
            .any(|name| name == channel))?.dataset
    } else {
        key.strip_prefix("ch_")?.parse::<usize>().ok()?;
        snapshot.dataset.as_ref()?
    };
    let position = ((time - dataset.time_origin_seconds()) * dataset.sample_rate).round();
    let count = dataset.values.first()?.len();
    if !position.is_finite() || position < 0. || position >= count as f64 {
        return None;
    }
    vna_formats::recording::sample_recording_time(&dataset.metadata, dataset.sample_rate, position as usize)
}

fn render_annotations(
    ui: &egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, acquisition: bool,
    series: &[DisplaySeries], transform: &PlotTransform,
    axis_unit: XAxisUnit, log_axes: [bool; 2], p: Palette, host_log: Option<HostLogPlot<'_>>,
    stacked: Option<StackedLanes<'_>>,
    solo: Option<&str>,
    mut recording: Option<(&mut crate::recording_plot::RecordingPlot, crate::recording_raster::Axes,
        &[crate::recording_raster::Trace], &[String])>,
    recording_pick: Option<(crate::recording_plot::PickTarget, crate::recording_raster::Sample)>,
) {
    let frame = *transform.frame();
    let clipped = frame.intersect(ui.clip_rect());
    let painter = ui.painter().with_clip_rect(clipped);
    let mut remove = None;
    let mut activated = false;
    let primary = egui::PointerButton::Primary;
    let anchored_readout = panel.analysis_interaction.is_some() || host_log.is_some();
    for (index, annotation) in panel.annotations.iter_mut().enumerate() {
        if let (Some((source, _, _, channels)), Some((crate::recording_plot::PickTarget::Annotation { index: picked }, sample)))
            = (&recording, &recording_pick)
        {
            if *picked == index && annotation.curve_key.as_deref().and_then(|key| source.channel(key, channels)) == Some(sample.channel) {
                annotation.x = sample.time;
                annotation.y = sample.value;
                annotation.recording_time = Some(sample.recording_time);
            }
        }
        let own_curve = annotation.curve_key.as_deref().and_then(|key| {
            series.iter().find(|curve| curve.key == key && !curve.is_reference)
        });
        if own_curve.is_some_and(|curve| !curve_drawn(curve, &panel.styles, solo)) {
            continue;
        }
        let values = [axis_unit.display(annotation.x), annotation.y];
        let mapped_y = if let Some(stacked) = stacked {
            stacked
                .map_y(series, annotation.curve_key.as_deref(), values[1])
                .unwrap_or(values[1])
        } else {
            values[1]
        };
        let Some([x, y]) = plot_lines::project([values[0], mapped_y], log_axes) else { continue };
        let mut anchor = transform.position_from_point(&PlotPoint::new(x, y));
        if !frame.contains(anchor) { continue; }
        let id = ui.id().with((panel.id, "annotation", index));
        let point = egui::Rect::from_center_size(anchor, egui::Vec2::splat(14.));
        let point_response = ui.interact(point.intersect(clipped), id, egui::Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::Grab);
        if point_response.dragged_by(primary) || point_response.drag_stopped_by(primary) {
            let pointer = point_response
                .interact_pointer_pos()
                .or_else(|| ui.input(|input| input.pointer.latest_pos()));
            if let Some((source, axes, traces, channels)) = &mut recording {
                if let Some((pointer, channel)) = pointer.zip(own_curve.and_then(|curve| source.channel(&curve.key, channels))) {
                    let traces = traces.iter().filter(|trace| trace.channel == channel).cloned().collect();
                    source.request_pick(ui.ctx(), crate::recording_plot::PickTarget::Annotation { index },
                        *axes, traces, transform, frame.clamp(pointer));
                }
            } else if let Some((curve, [nx, ny], [px, py])) = pointer.and_then(|pointer| {
                let pointer = frame.clamp(pointer);
                let (curve, _, [nx, ny]) = if let Some(stacked) = stacked {
                    if let Some(own) = own_curve {
                        let target = transform.value_from_position(pointer);
                        let target_x = if log_axes[0] { 10_f64.powf(target.x) } else { target.x };
                        nearest_sample_by_x(own, target_x, log_axes[0]).map(|(idx, pt)| (own, idx, pt))
                    } else {
                        stacked_time_pick(series, stacked, pointer, transform, log_axes[0])
                            .filter(|(curve, _, _)| curve_drawn(curve, &panel.styles, solo))
                    }
                } else if anchored_readout {
                    let active = own_curve.map(|c| c.key.as_str()).or(panel.selected_curve.as_deref());
                    analysis_plot_pick(series, &panel.styles, pointer, transform, log_axes, active, solo, host_log.is_some())
                        .or_else(|| analysis_plot_pick(series, &panel.styles, pointer, transform, log_axes, None, solo, host_log.is_some()))
                } else if let Some(own) = own_curve {
                    nearest_point_on_curve(own, pointer, transform, log_axes)
                } else {
                    nearest_point_on_series(series, &panel.styles, solo, pointer, transform, log_axes)
                }?;
                let py = stacked.and_then(|lanes| lanes.map_y(series, Some(&curve.key), ny)).unwrap_or(ny);
                let position = plot_lines::project([nx, py], log_axes)?;
                Some((curve, [nx, ny], position))
            }) {
                annotation.x = axis_unit.canonical(nx);
                annotation.y = ny;
                annotation.curve_key = Some(curve.key.clone());
                annotation.recording_time = (panel.trace == TraceKind::Time)
                    .then(|| cached_recording_time(snapshot, &curve.key, annotation.x)).flatten();
                anchor = transform.position_from_point(&PlotPoint::new(px, py));
                if !anchored_readout {
                    panel.selected_curve = Some(curve.key.clone());
                }
                ui.ctx().request_repaint();
            }
        }
        let curve_ref = annotation
            .curve_key
            .as_deref()
            .and_then(|key| series.iter().find(|c| c.key == key));
        let curve_color = curve_ref
            .map(|c| {
                let c_base = panel.styles.get(&c.key).and_then(|s| s.color).unwrap_or(c.color);
                Color32::from_rgba_unmultiplied(c_base.r(), c_base.g(), c_base.b(), 255)
            })
            .unwrap_or(p.accent);
        let curve_label = curve_ref.map(|c| {
            curve_legend_label(&panel.styles, snapshot, c, acquisition)
        });
        let [bg_r, bg_g, bg_b, _] = p.plot_bg.to_array();
        let colors = analysis_readout::Colors::annotation([bg_r, bg_g, bg_b]);
        let mut text = if !annotation.name.trim().is_empty() {
            annotation.name.clone()
        } else if let Some(log) = host_log {
            host_log_readout(
                log, annotation.curve_key.as_deref(), axis_unit.display(annotation.x), annotation.y,
            )
        } else if stacked.is_some() {
            let vals = analysis_values(axis_unit.display(annotation.x), annotation.y);
            if let Some(label) = curve_label {
                format!("{label}\n{vals}")
            } else {
                vals
            }
        } else if anchored_readout {
            analysis_values(axis_unit.display(annotation.x), annotation.y)
        } else {
            annotation_text(annotation, axis_unit)
        };
        if let Some(time) = annotation.recording_time.or_else(|| {
            (panel.trace == TraceKind::Time).then(|| {
                cached_recording_time(snapshot, annotation.curve_key.as_deref()?, annotation.x)
            }).flatten()
        }) {
            text.push('\n');
            text.push_str(&time.label(annotation.x));
        }
        let galley = painter.layout(
            text,
            egui::FontId::monospace(10.5),
            rgb(colors.text),
            (frame.width() * 0.55).max(20.),
        );
        let label_size = galley.size() + egui::vec2(14., 6.);
        let quadrant_offset = |quadrant| {
            let [x, y] = analysis_readout::quadrant_anchor(quadrant);
            -egui::vec2(x * label_size.x, y * label_size.y)
        };
        let offset = if let Some(quadrant) = annotation.label_quadrant.filter(|_| anchored_readout) {
            quadrant_offset(quadrant)
        } else if let Some([x, y]) = annotation.label_offset {
            egui::vec2(x, y)
        } else {
            if anchored_readout {
                let value = transform.value_from_position(anchor);
                analysis_readout_origin(transform, anchor, [value.x, value.y], label_size) - anchor
            } else {
                let dx = if anchor.x + label_size.x + 10. > frame.right() { -label_size.x - 10. } else { 10. };
                let dy = if anchor.y - label_size.y - 8. < frame.top() { 8. } else { -label_size.y - 8. };
                egui::vec2(dx, dy)
            }
        };
        let label_bounds = egui::Rect::from_min_max(frame.min, (frame.max - label_size).max(frame.min));
        let mut label_position = label_bounds.clamp(anchor + offset);
        let label_response = ui.interact(egui::Rect::from_min_size(label_position, label_size).intersect(clipped),
            id.with("label"), egui::Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Move);
        let moving_label = label_response.dragged_by(primary)
            || (anchored_readout && label_response.drag_stopped_by(primary));
        if moving_label && anchored_readout {
            if let Some(pointer) = label_response.interact_pointer_pos() {
                let quadrant = [pointer.x >= anchor.x, pointer.y <= anchor.y];
                annotation.label_quadrant = Some(quadrant);
                annotation.label_offset = None;
                label_position = label_bounds.clamp(anchor + quadrant_offset(quadrant));
            }
        } else if moving_label {
            label_position = label_bounds.clamp(label_position + label_response.drag_delta());
            let offset = label_position - anchor;
            let limit = vna_formats::project::ANNOTATION_OFFSET_LIMIT;
            annotation.label_offset = Some([offset.x.clamp(-limit, limit), offset.y.clamp(-limit, limit)]);
        }
        let label = egui::Rect::from_min_size(label_position, label_size);
        if !label.contains(anchor) {
            painter.line_segment(
                [anchor, label.clamp(anchor)],
                egui::Stroke::new(1.0, Color32::from_rgba_unmultiplied(curve_color.r(), curve_color.g(), curve_color.b(), 175)),
            );
        }
        draw_target_pin(&painter, anchor, curve_color);
        draw_analysis_readout(&painter, label.min, label_size, galley, &colors, Some(curve_color), 0.9);
        let interaction = point_response | label_response;
        activated |= interaction.clicked() || interaction.secondary_clicked() || interaction.dragged_by(primary);
        interaction.context_menu(|ui| {
            if ui.button("删除此数据标注").clicked() {
                remove = Some(Some(index));
                ui.close_menu();
            }
            if ui.button("删除全部数据标注").clicked() {
                remove = Some(None);
                ui.close_menu();
            }
        });
    }
    match remove {
        Some(Some(index)) => { panel.annotations.remove(index); }
        Some(None) => panel.annotations.clear(),
        None => {}
    }
    if activated {
        panel.choose_for_analysis();
    }
}

fn render_appearance_menu(ui: &mut egui::Ui, appearance: &mut PlotAppearance) {
    ui.checkbox(&mut appearance.show_grid, "显示网格");
    ui.checkbox(&mut appearance.show_axis_labels, "显示轴标题");
    render_legend_sizes(ui, appearance, "图例大小");
}

fn render_legend_sizes(ui: &mut egui::Ui, appearance: &mut PlotAppearance, label: &str) {
    ui.menu_button(label, |ui| {
        for (size, label) in [
            (LegendSize::Auto, "自动"),
            (LegendSize::Hidden, "隐藏"),
            (LegendSize::Small, "小"),
            (LegendSize::Normal, "中"),
            (LegendSize::Large, "大"),
        ] {
            if ui.selectable_value(&mut appearance.legend_size, size, label).clicked() {
                ui.close_menu();
            }
        }
    });
}

fn render_advanced_plot_menu(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, visible_channels: &[bool],
    sample_axis: bool, status: &mut Option<String>,
) {
    ui.menu_button("数据源与通道平面", |ui| render_plot_data_source_menu(ui, panel, snapshot, visible_channels));
    ui.menu_button("坐标轴与刻度", |ui| {
        if ui.checkbox(&mut panel.log_x, "X 对数轴 (LogX)").changed() { panel.reset_view_once = true; }
        if ui.checkbox(&mut panel.log_y, "Y 对数轴 (LogY)").changed() { panel.reset_view_once = true; }
        ui.horizontal(|ui| {
            ui.label("X 单位:");
            render_xunit_combo(ui, panel, sample_axis, 70.0);
        });
        if panel.supports_integration() {
            let label = INTEGRATION_LABELS.get(panel.integration_index.saturating_sub(1)).copied().unwrap_or("原始");
            ui.horizontal(|ui| {
                ui.label("积分阶次:");
                egui::ComboBox::from_id_source((panel.id, "ctx_integ")).selected_text(label).width(70.0).show_ui(ui, |ui| {
                    for (index, &label) in INTEGRATION_LABELS.iter().enumerate() {
                        ui.selectable_value(&mut panel.integration_index, index + 1, label);
                    }
                });
            });
        }
        ui.separator();
        render_range_controls(ui, panel, status);
    });
    ui.menu_button("显示选项", |ui| render_appearance_menu(ui, &mut panel.appearance));
}

fn annotation_editor(ui: &mut egui::Ui, panel: &mut PlotPanelState) {
    let axis_unit = panel.axis_unit();
    let mut remove = None;
    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
        for (index, annotation) in panel.annotations.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut annotation.name)
                        .desired_width(132.0).char_limit(256).hint_text("使用坐标标签"))
                        .on_hover_text(format!("({}, {})",
                            format_eng(axis_unit.display(annotation.x)), format_eng(annotation.y)));
                    if ui.small_button("删除").clicked() {
                        remove = Some(index);
                    }
                });
            });
        }
    });
    if let Some(index) = remove {
        panel.annotations.remove(index);
    }
    if ui.button("清除全部标注").clicked() {
        panel.annotations.clear();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn mimo_chart_uses_shared_cursor_and_keeps_interpolated_curves_in_detached_window() {
        use num_complex::Complex64;
        use vna_core::{
            coupling::{Direction, Evaluation, InverseVerification, MatrixGroup, Model},
            ground::Quantity,
            mimo::MatrixSpectrum,
        };
        use vna_ui::mimo_display::{MimoDisplay, PlotOptions, ResultScope};

        let spectrum = |power| MatrixSpectrum {
            frequencies: vec![10., 20., 30.],
            values: vec![vec![vec![Complex64::from(power)]]; 3],
        };
        let model = Model {
            format: "pythonvna-native-coupling".into(), version: 2, title: "Result".into(),
            input_names: vec!["X".into()], output_names: vec!["X".into()],
            input_units: vec!["V".into()], output_units: vec!["V".into()],
            source_analysis: None, options: Default::default(), estimate: None,
            imported_transfer: Some(spectrum(1.)), transfer_sources: vec!["test".into()],
            magnitude_only: Vec::new(),
        };
        let result = Arc::new(Evaluation {
            spectrum: spectrum(1.), direction: Some(Direction::Inverse),
            verification: Some(InverseVerification {
                target: spectrum(3.), reconstructed: spectrum(5.),
                regularization_floor: 0., target_psd_adjusted_bins: Some(0),
            }),
            archived_channels: None, psd_sources: Vec::new(),
        });
        let preview = |mode| Arc::new(PlotData::calculate(
            &model, &result, PlotOptions {
                mode, scope: ResultScope::Axis(MatrixGroup::Reconstructed, 0),
                display: MimoDisplay { quantity: Quantity::Original, highpass: None },
            }, &Default::default(),
        ).unwrap());
        let mut panel = PlotPanelState::new("mimo-test", "PSD", TraceKind::Psd);
        panel.install_mimo(&preview(ResultMode::Psd));
        let snapshot = Snapshot::default();
        let ctx = egui::Context::default();
        let palette = Palette::of(false);
        let paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput {
                events, screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| panel.render_workspace_plot(ui, palette, 350., &mut None, false));
            }).shapes
        };
        let shapes = paint(&mut panel, Vec::new());
        assert!(shape_label(&shapes, "X 目标响应").is_some());
        assert!(shape_label(&shapes, "X 重建响应").is_some());
        let pointer = panel.painted_plot.unwrap().0.center();
        let primary = egui::PointerButton::Primary;
        paint(&mut panel, vec![egui::Event::PointerMoved(pointer), pointer_button(pointer, true, primary)]);
        paint(&mut panel, vec![pointer_button(pointer, false, primary)]);
        assert!(panel.cursor.is_some());

        let original = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let grid = PlotGrid::Frequency { step_hz: 5. };
        assert_eq!(panel.apply_interpolation(&original.0, grid).unwrap(), 2);
        panel.open_workspace_window(false);
        let window = panel.detached[0].clone();
        panel.install_mimo(&preview(ResultMode::Time));
        assert_eq!(panel.trace, TraceKind::Time);
        assert_eq!(panel.last_interpolation(), None);
        assert_eq!(panel.cursor, None);

        let mut window = window.lock().unwrap();
        let detached = &mut window.panel;
        assert_eq!(detached.detached_title(), "PSD");
        assert_eq!(detached.cursor, None);
        let frozen = detached.series(&snapshot, PlotSlot::Upper, &[], false);
        assert!(frozen.0.iter().all(|curve| curve.x == [10., 15., 20., 25., 30.]));
        assert_eq!(original.0[0].x, [10., 20., 30.]);

        let file = std::env::temp_dir().join(format!("vna-mimo-chart-{}.csv", std::process::id()));
        detached.write_mimo_curves(&file, false).unwrap();
        let exported = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        assert!(exported.contains("# plot_kind=psd"));
        assert!(exported.contains("X_目标响应 [V^2/Hz]_x"));
        assert!(exported.contains("\n15,"));

        let original = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let grid = PlotGrid::TimePoints { count: 51, duration_s: 2. };
        assert_eq!(panel.apply_interpolation(&original.0, grid).unwrap(), 2);
        let resynthesized = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let target = &resynthesized.0[0];
        assert_eq!(target.x.len(), 51);
        assert_eq!(target.x[50], 2.);
        let variance = target.y.iter().map(|y| y * y).sum::<f64>() / 51.;
        assert!((variance - 60.).abs() < 1e-10, "{variance}");
        panel.rename_curve(target, "改名后的时程", &resynthesized.0).unwrap();
        panel.x_unit = XAxisUnit::Milliseconds;
        let renamed = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(renamed.0[0].x[50], 2000.);
        assert_eq!(renamed.0[0].y, target.y);
        assert_eq!(panel.apply_interpolation(&renamed.0, grid).unwrap(), 2);
        let resynthesized = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let target = &resynthesized.0[0];
        let expected = [0.04152656375522083, 2.28598764116675, -5.275834198148312, 8.158747691257386];
        for (sample, expected) in target.y.iter().zip(expected) {
            assert!((sample - expected).abs() < 1e-10, "{sample} vs {expected}");
        }
        assert_eq!(target.x[50], 2000.);
        panel.write_mimo_curves(&file, false).unwrap();
        let exported = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_file(file).unwrap();
        assert!(exported.contains("改名后的时程 [V]_x"));
        assert!(exported.contains("\n0.04,"));
        panel.x_unit = XAxisUnit::Native;
        let resynthesized = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let target = &resynthesized.0[0];
        assert_eq!(target.x[50], 2.);
        panel.open_workspace_window(false);
        let mut time_window = panel.detached[1].lock().unwrap();
        let extended = PlotGrid::TimePoints { count: 61, duration_s: 3. };
        let (time, values) = time_window.panel.interpolate_curve(target, extended, false).unwrap();
        assert_eq!(time[60], 3.);
        assert_eq!(values[60], target.y[50]);
        assert_eq!(time_window.panel.series(&snapshot, PlotSlot::Upper, &[], false).0[0].y, target.y);
    }

    fn interaction_snapshot() -> Snapshot {
        let mut snapshot = Snapshot::default();
        for (id, name, y) in [(1, "Reference", [0., 1., 0.]), (2, "Response", [2., 3., 2.])] {
            Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
                id, name: name.into(), trace: TraceKind::Time, unit: "V".into(),
                data: CurveData::Real { x: vec![0., 1., 2.], y: y.into_iter().map(Some).collect() },
                provenance: Default::default(), nonpositive_clipped: false,
            });
            snapshot.workspace_upper.push(id);
        }
        snapshot
    }

    #[test]
    fn workspace_power_replot_keeps_displayed_psd_as_a_selectable_source() {
        let mut panel = PlotPanelState::new_workspace_result();
        let result = |id, value| WorkspaceCurve {
            id,
            name: "结果".into(),
            trace: TraceKind::Psd,
            unit: "V^2/Hz".into(),
            data: CurveData::real(vna_core::ground::RealCurve {
                x: vec![10., 30., 40.],
                y: vec![value; 3],
            }),
            provenance: Default::default(),
            nonpositive_clipped: false,
        };
        let document = |curve| Arc::new(vna_core::workspace::Document {
            curves: vec![curve],
            ..Default::default()
        });
        let original = document(result(1, 2.));
        let next = document(result(2, 3.));
        panel.install_workspace_preview(&original, &[1], TraceKind::Psd);
        panel.before_workspace_power_replot(true, false).unwrap();
        panel.install_workspace_preview(&next, &[2], TraceKind::Psd);
        let held = WorkspacePowerSource::HeldResult(0);
        let current = WorkspacePowerSource::CurrentResult(2);
        assert_eq!(panel.workspace_power_curves(false), [(held, "结果".into()), (current, "结果#2".into())]);
        for (source, value) in [(held, 2.), (current, 3.)] {
            let curve = panel.workspace_power_curve(source, false).unwrap();
            assert_eq!(curve.unit, "V^2/Hz");
            assert_eq!(curve.data.as_real().unwrap().y, [value; 3]);
        }

        panel.before_workspace_power_replot(false, false).unwrap();
        assert_eq!(panel.workspace_power_curves(false), [(current, "结果".into())]);
    }

    #[test]
    fn visible_psd_time_reads_interpolated_and_held_traces_without_hidden_or_reference_lines() {
        let mut panel = PlotPanelState::new_workspace_result();
        let result = |id, name: &str, y| WorkspaceCurve {
            id, name: name.into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
            data: CurveData::real(vna_core::ground::RealCurve { x: vec![10., 20., 30.], y }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let original = Arc::new(vna_core::workspace::Document {
            curves: vec![result(1, "保持曲线", vec![1., 2., 3.])], ..Default::default()
        });
        panel.install_workspace_preview(&original, &[1], TraceKind::Psd);
        panel.before_workspace_power_replot(true, false).unwrap();
        let next = Arc::new(vna_core::workspace::Document {
            curves: vec![result(2, "已隐藏", vec![2.; 3]), result(3, "当前曲线", vec![1., 2., 3.])],
            ..Default::default()
        });
        panel.install_workspace_preview(&next, &[2, 3], TraceKind::Psd);
        panel.show_vc[0] = true;
        panel.set_workspace_overlays(&[], MimoDisplay {
            quantity: vna_core::ground::Quantity::Velocity, highpass: None,
        }, None);
        panel.styles.entry("ws#2".into()).or_default().hidden = true;
        let before = panel.series(&Snapshot::default(), PlotSlot::Upper, &[], false);
        assert!(before.0.iter().any(|line| line.is_reference));
        panel.apply_interpolation(&before.0, PlotGrid::Frequency { step_hz: 5. }).unwrap();
        let input = panel.visible_workspace_psd(false);
        assert_eq!(input.iter().map(|curve| curve.name.as_str()).collect::<Vec<_>>(), ["保持曲线", "当前曲线"]);
        assert_eq!(input[0].samples.x, [10., 15., 20., 25., 30.]);
        assert_eq!(input[1].samples.x, [10., 15., 20., 25., 30.]);
        assert_eq!(input[1].samples.y[2], 2.);
        assert_eq!(input[1].unit, "V^2/Hz");
    }

    #[test]
    fn workspace_time_interpolation_resynthesizes_result_and_source_from_psd() {
        use std::time::{Duration, Instant};
        use vna_core::workspace::Provenance;
        use vna_ui::{
            runtime::{Request, Runtime, WorkspaceRequest},
            workspace_display::Options,
        };

        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let frequencies = vec![10., 20., 30.];
        let input = WorkspaceCurve {
            id: 0, name: "输入 PSD".into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
            data: CurveData::Real { x: frequencies.clone(), y: vec![Some(1.); 3] },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let result = WorkspaceCurve {
            name: "换算结果".into(),
            data: CurveData::Real { x: frequencies, y: vec![Some(4.); 3] },
            provenance: Provenance {
                parent_ids: vec![1],
                metadata: [("derivation".into(), serde_json::json!({"input_factor": 2.}))].into(),
                ..Default::default()
            },
            ..input.clone()
        };
        let measured = WorkspaceCurve {
            name: "实测时程".into(), trace: TraceKind::Time, unit: "V".into(),
            data: CurveData::Real { x: vec![0., 0.5, 1.], y: vec![Some(1.), Some(2.), Some(3.)] },
            ..input.clone()
        };
        runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![input, result, measured])));
        let wait = |ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snapshot = runtime.snapshot();
                assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
                if !snapshot.busy && ready(&snapshot) { return snapshot; }
                assert!(Instant::now() < deadline, "{}", snapshot.status);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let source = wait(&|view| view.workspace.curves.len() == 3);
        let options = Options { mode: PsdResult::ApproximateTime, show_sources: true, display: None };
        runtime.request(Request::PreviewWorkspaceResult {
            expected: Arc::clone(&source.workspace), ids: vec![2, 3], options,
        });
        let ready = wait(&|view| view.workspace_result_plot.as_ref()
            .is_some_and(|plot| plot.matches(&source.workspace, &[2, 3], options)));
        let preview = ready.workspace_result_plot.as_ref().unwrap();
        assert_eq!(preview.time_psd.len(), 2);
        assert_eq!(preview.time_psd[&2].spectrum.y, [4.; 3]);
        assert_eq!(preview.time_psd[&preview.sources[0]].spectrum.y, [4.; 3]);

        let mut panel = PlotPanelState::new("synthesis", "换算图窗", TraceKind::Time);
        panel.install_workspace_preview(&preview.document, &preview.visible, TraceKind::Time);
        panel.set_workspace_overlays(&preview.sources, MimoDisplay {
            quantity: vna_core::ground::Quantity::Original, highpass: None,
        }, Some(&preview.time_psd));
        for (count, duration_s) in [(81, 1.), (161, 2.)] {
            let before = panel.series(&ready, PlotSlot::Upper, &[], false);
            assert_eq!(panel.apply_interpolation(&before.0, PlotGrid::TimePoints { count, duration_s }).unwrap(), 3);
            let after = panel.series(&ready, PlotSlot::Upper, &[], false);
            for curve in [&after.0[0], &after.0[2]] {
                assert!(curve.label.contains("PSD合成"));
                assert_eq!(curve.x.len(), count);
                assert_eq!(*curve.x.last().unwrap(), duration_s);
                let variance = curve.y.iter().map(|y| y * y).sum::<f64>() / count as f64;
                assert!((variance - 80.).abs() < 1e-10, "{variance}");
            }
            assert_eq!(after.0[1].y[20], 1.5);
            assert_eq!(*after.0[1].y.last().unwrap(), 3.);
        }
        let before = panel.series(&ready, PlotSlot::Upper, &[], false);
        panel.rename_curve(&before.0[0], "改名后的时程", &before.0).unwrap();
        let renamed = panel.series(&ready, PlotSlot::Upper, &[], true);
        assert_eq!(renamed.0[0].y, before.0[0].y);
        assert_eq!(panel.curve_label(&renamed.0[0]), "改名后的时程");
        let same_grid = PlotGrid::TimePoints { count: 161, duration_s: 2. };
        assert_eq!(panel.apply_interpolation(&renamed.0, same_grid).unwrap(), 3);
        let resynthesized = panel.series(&ready, PlotSlot::Upper, &[], false);
        let expected = [-3.137384213390167, 1.8821801580399375, 3.0371071075773726];
        for (sample, expected) in resynthesized.0[0].y.iter().zip(expected) {
            assert!((sample - expected).abs() < 1e-10, "{sample} vs {expected}");
        }
        let mut saved_view = PlotView::default();
        panel.save_interpolation(&mut saved_view);
        let serialized = serde_json::to_string(&saved_view).unwrap();
        let restored_view = serde_json::from_str(&serialized).unwrap();
        panel.restore_interpolation(&restored_view);
        panel.cache = None;
        assert_eq!(panel.series(&ready, PlotSlot::Upper, &[], false).0[0].y, resynthesized.0[0].y);

        panel.open_workspace_window(false);
        let detached = &mut panel.detached[0].lock().unwrap().panel;
        let frozen = detached.series(&ready, PlotSlot::Upper, &[], false);
        let (_, values) = detached.interpolate_curve(
            &frozen.0[0], PlotGrid::TimePoints { count: 241, duration_s: 3. }, false,
        ).unwrap();
        assert_eq!(values.last(), frozen.0[0].y.last());
    }

    fn pointer_button(pos: egui::Pos2, pressed: bool, button: egui::PointerButton) -> egui::Event {
        egui::Event::PointerButton { pos, pressed, button, modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn updating_workspace_curve_data_keeps_zoom_and_active_curve() {
        let snapshot = interaction_snapshot();
        let ids = [1, 2];
        let mut panel = PlotPanelState::new("workspace_edit", "换算图窗", TraceKind::Time);
        panel.install_workspace_preview(&snapshot.workspace, &ids, TraceKind::Time);
        let zoom = [Some([0.5, 1.5]), Some([1., 3.])];
        panel.change_view(zoom);
        panel.selected_curve = Some("ws#2".into());
        let mut document = snapshot.workspace.clone();
        Arc::make_mut(&mut document).curves[1].data = CurveData::Real {
            x: vec![0., 1., 2.], y: vec![Some(4.); 3],
        };
        panel.install_workspace_preview(&document, &ids, TraceKind::Time);
        assert_eq!(panel.ranges(), zoom);
        assert_eq!(panel.active_workspace_curve(&ids), Some(2));
        assert_eq!(panel.series(&snapshot, PlotSlot::Upper, &[], false).0[1].y, [4.; 3]);

        panel.install_workspace_preview(&document, &[1], TraceKind::Time);
        assert_eq!(panel.ranges(), [None; 2]);
        assert_eq!(panel.active_workspace_curve(&[1]), Some(1));
    }

    #[test]
    fn workspace_vc_uses_display_quantity_and_stays_out_of_detached_csv() {
        use vna_core::{ground::Quantity, workspace::Document};

        let mut document = Document::default();
        document.curves.push(WorkspaceCurve {
            id: 1, name: "Result".into(), trace: TraceKind::Psd, unit: "(um/s)^2/Hz".into(),
            data: CurveData::Real { x: vec![8., 10.], y: vec![Some(3.), Some(6.)] },
            provenance: Default::default(), nonpositive_clipped: false,
        });
        let document = Arc::new(document);
        let snapshot = Snapshot::default();
        let mut panel = PlotPanelState::new("workspace_vc", "换算图窗", TraceKind::Psd);
        panel.show_vc[2] = true;
        panel.install_workspace_preview(&document, &[1], TraceKind::Psd);
        panel.set_workspace_overlays(&[], MimoDisplay { quantity: Quantity::Velocity, highpass: Some(8.) }, None);
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(series.0.len(), 2);
        let reference = &series.0[1];
        assert!(reference.is_reference);
        assert_eq!(reference.label, "VC C");
        assert!(matches!(reference.stroke, StrokeKind::Dashed));
        assert!(reference.x[0] >= 8.);
        assert!(reference.x.last().unwrap() >= &950.);
        panel.open_workspace_window(false);

        panel.install_workspace_preview(&document, &[], TraceKind::Psd);
        assert_eq!(panel.series(&snapshot, PlotSlot::Upper, &[], false).0.len(), 1);
        panel.install_workspace_preview(&document, &[], TraceKind::Time);
        assert_eq!(panel.trace, TraceKind::Time);
        assert_eq!(panel.log_axes(), [false, false]);
        assert!(panel.series(&snapshot, PlotSlot::Upper, &[], false).0.is_empty());

        let mut detached = panel.detached[0].lock().unwrap();
        assert_eq!(detached.panel.series(&snapshot, PlotSlot::Upper, &[], false).0[1].y, reference.y);
        let mut csv = Vec::new();
        detached.panel.write_csv(&snapshot, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.contains("Result"));
        assert!(!csv.contains("VC C"));
    }

    #[test]
    fn analysis_plot_click_identifies_which_curves_to_export() {
        let mut snapshot = interaction_snapshot();
        snapshot.workspace_upper = vec![1];
        snapshot.workspace_lower = vec![2];
        let mut upper = PlotPanelState::new("export_upper", "上图", TraceKind::Time);
        let mut lower = PlotPanelState::new("export_lower", "下图", TraceKind::Time);
        let ctx = egui::Context::default();
        let mut active = PlotSlot::Upper;
        let mut paint = |events| {
            let _ = ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    for (slot, panel) in [(PlotSlot::Upper, &mut upper), (PlotSlot::Lower, &mut lower)] {
                        if render_plot_panel_analysis_style(ui, panel, &snapshot, slot,
                            &[], Palette::of(false), 270., None, false, &mut None) {
                            active = slot;
                        }
                    }
                });
            });
            (active, [upper.painted_plot.unwrap().0.center(), lower.painted_plot.unwrap().0.center()])
        };
        let (initial, [top, bottom]) = paint(vec![]);
        assert_eq!(initial, PlotSlot::Upper);
        let primary = egui::PointerButton::Primary;
        assert_eq!(paint(vec![egui::Event::PointerMoved(bottom), pointer_button(bottom, true, primary)]).0, PlotSlot::Lower);
        paint(vec![pointer_button(bottom, false, primary)]);
        assert_eq!(paint(vec![egui::Event::PointerMoved(top), pointer_button(top, true, primary)]).0, PlotSlot::Upper);
        for (slot, panel, included, excluded) in [
            (PlotSlot::Upper, &mut upper, "Reference", "Response"),
            (PlotSlot::Lower, &mut lower, "Response", "Reference"),
        ] {
            let mut csv = Vec::new();
            panel.write_csv(&snapshot, slot, &[], false, &mut csv).unwrap();
            let header = std::str::from_utf8(&csv).unwrap().lines().next().unwrap();
            assert!(header.contains(included) && !header.contains(excluded), "{header}");
        }
    }

    pub(crate) fn shape_label(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<egui::Pos2> {
        fn find(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.job.text == label => {
                    let center = text.galley.size() * 0.5;
                    Some(text.pos + egui::emath::Rot2::from_angle(text.angle) * center)
                }
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| find(shape, label)),
                _ => None,
            }
        }
        shapes.iter().find_map(|shape| find(&shape.shape, label))
    }

    #[test]
    fn analysis_empty_stack_uses_linear_unit_axes_without_changing_trace_settings() {
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("empty_psd", "下图", TraceKind::Psd);
        panel.log_x = true;
        panel.log_y = true;
        let snapshot = Snapshot::default();
        for _ in 0..2 {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot_panel_analysis_style(ui, &mut panel, &snapshot,
                        PlotSlot::Lower, &[], Palette::of(false), 220., None, true, &mut None);
                });
            });
        }
        assert_eq!(panel.last_bounds, Some([Some([0., 1.]); 2]));
        assert_eq!(panel.log_axes(), [true, true]);
        assert_eq!(panel.ranges(), [None; 2]);
    }

    #[test]
    fn analysis_main_header_uses_original_choices_and_opens_with_the_visible_axes() {
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("analysis_header", "上图", TraceKind::Time);
        let shared = AnalysisPlotMode::default();
        panel.share_analysis_interaction(&shared);
        let mut status = None;
        let mut paint = |panel: &mut PlotPanelState, snapshot: &Snapshot, events| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.set_max_width(427.);
                    render_plot(ui, panel, snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        164., None, &mut status, true, PlotChrome::AnalysisHeaderBar);
                });
            }).shapes
        };
        let mut click = |panel: &mut PlotPanelState, snapshot: &Snapshot, pos| {
            let button = egui::PointerButton::Primary;
            paint(panel, snapshot, vec![egui::Event::PointerMoved(pos), pointer_button(pos, true, button)]);
            paint(panel, snapshot, vec![pointer_button(pos, false, button)]);
            paint(panel, snapshot, vec![])
        };
        let empty = Snapshot::default();
        let initial = click(&mut panel, &empty, egui::pos2(425., 250.));
        assert!(shape_label(&initial, "Time (s)").is_none());
        let header = ["1", "Time", "图窗", "插值", "导出数据"]
            .map(|label| shape_label(&initial, label).unwrap());
        assert!(header.windows(2).all(|pair| pair[0].x < pair[1].x));
        let menu = click(&mut panel, &empty, header[1]);
        let modes = ["PSD", "CumPSD", "Trans", "Coherence"]
            .map(|label| shape_label(&menu, label).unwrap().y);
        assert!(modes.windows(2).all(|pair| pair[0] < pair[1]));
        click(&mut panel, &empty, egui::pos2(425., 250.));
        shared.1.choose(Some(AnalysisPlotTarget::Panel("other_plot")));
        click(&mut panel, &empty, header[2]);
        assert!(panel.detached.is_empty());
        assert!(matches!(shared.target(), Some(AnalysisPlotTarget::Panel("analysis_header"))));

        let mut loaded = interaction_snapshot();
        loaded.revision = 1;
        let drawn = click(&mut panel, &loaded, egui::pos2(425., 250.));
        assert!(shape_label(&drawn, "Time (s)").is_some());
        click(&mut panel, &loaded, header[2]);
        let detached = panel.detached[0].lock().unwrap();
        assert_eq!(status.as_deref(), Some("Current plot is empty"));
        assert_eq!(detached.panel.labels.x.as_deref(), Some("Time (s)"));
        assert_eq!(detached.panel.ranges(), [None; 2]);
    }

    #[test]
    fn narrow_numeric_axes_keep_major_labels_and_omit_horizontal_endpoints() {
        let snapshot = interaction_snapshot();
        for chrome in [
            PlotChrome::LeftAxisSidebar,
            PlotChrome::AnalysisHeaderBar,
            PlotChrome::DetachedAcquisition,
            PlotChrome::DetachedAnalysis,
        ] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("numeric_ticks", "Time", TraceKind::Time);
            panel.restore_ranges([Some([0., 1.]), Some([2., 3.])]);
            let paint = |panel: &mut PlotPanelState| {
                ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(490., 350.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                            310., None, &mut None, false, chrome);
                    });
                }).shapes
            };
            paint(&mut panel);
            let shapes = paint(&mut panel);
            let frame = shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Vec(layers) => match layers.first() {
                        Some(egui::Shape::Rect(background))
                            if background.fill == Palette::of(false).plot_bg =>
                        {
                            Some(background.rect)
                        }
                        _ => None,
                    },
                    _ => None,
                })
                .unwrap();
            for text in ["0.2", "0.4", "0.6", "0.8"] {
                let position = shape_label(&shapes, text).unwrap();
                assert!(position.y >= frame.bottom());
            }
            for text in ["0", "0.0", "0.1", "1.0"] {
                if text == "0.1" && matches!(chrome, PlotChrome::AnalysisHeaderBar | PlotChrome::DetachedAnalysis
                    | PlotChrome::DetachedAcquisition) {
                    continue; // The smaller vertical gutter leaves room for an extra X tick.
                }
                let position = shape_label(&shapes, text);
                assert!(!position.is_some_and(|point| point.y >= frame.bottom()), "{chrome:?}: {text}");
            }
            for (endpoint, interior) in [("2", "2.2"), ("3", "2.8")] {
                if chrome.is_main_analysis() {
                    assert!(shape_label(&shapes, endpoint).is_none());
                    assert!(shape_label(&shapes, interior).is_some_and(|point| point.x < frame.left()));
                } else {
                    assert!(shape_label(&shapes, endpoint).is_some_and(|point| point.x < frame.left()));
                }
            }
        }
    }

    #[test]
    fn narrow_workspace_keeps_half_the_plot_for_data_and_restores_labels_on_resize() {
        let ctx = egui::Context::default();
        let snapshot = interaction_snapshot();
        let mut panel = PlotPanelState::new("workspace-compact-axis", "Time", TraceKind::Time);
        panel.labels.x = Some("Time (s)".into());
        panel.labels.y = Some("Voltage (V)".into());
        let draw = |panel: &mut PlotPanelState, width| {
            ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.allocate_ui(egui::vec2(width, 150.), |ui| {
                        ui.set_width(width);
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                            150., None, &mut None, false, PlotChrome::Workspace { title_in_toolbar: true });
                    });
                });
            }).shapes
        };
        draw(&mut panel, 100.);
        let narrow = draw(&mut panel, 100.);
        assert!(panel.data_rect.unwrap().width() >= 50.);
        assert!(shape_label(&narrow, "Time (s)").is_some());
        assert!(shape_label(&narrow, "Voltage (V)").is_none());
        let wide = draw(&mut panel, 504.);
        assert!(shape_label(&wide, "Voltage (V)").is_some());
    }

    #[test]
    fn paired_workspace_axes_widen_short_ticks_and_make_room_for_long_labels() {
        let snapshot = Snapshot::default();
        let palette = Palette::of(false);
        for (width, height) in [(960., 600.), (1366., 768.)] {
            for scale in [1., 2.] {
                let ctx = egui::Context::default();
                theme::install_cjk_fonts(&ctx);
                let mut upper = PlotPanelState::new("axis-upper", "Transfer", TraceKind::Frf);
                let mut lower = PlotPanelState::new("axis-lower", "Conversion", TraceKind::Psd);
                upper.labels.y = Some("Trans (dB)".into());
                lower.labels.y = Some("Amplitude".into());
                lower.log_y = true;
                let compact_range = Some([-50., 0.]);
                upper.restore_ranges([Some([0., 1.]), compact_range]);
                lower.restore_ranges([Some([0., 1.]), Some([-0.5, 0.5])]);
                let paint = |upper: &mut PlotPanelState, lower: &mut PlotPanelState| {
                    let mut input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO, egui::vec2(width, height),
                        )),
                        ..Default::default()
                    };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                        .native_pixels_per_point = Some(scale);
                    ctx.run(input, |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let pane = egui::Rect::from_min_size(
                                ui.next_widget_position(), egui::vec2(width - 560., 445.),
                            );
                            ui.allocate_ui_at_rect(pane, |ui| {
                                for panel in [upper, lower] {
                                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], palette,
                                        210., None, &mut None, false, PlotChrome::Workspace { title_in_toolbar: true });
                                }
                            });
                            ctx.data_mut(|data| data.insert_temp(egui::Id::new("test-axis-left"), pane.left()));
                        });
                    })
                };
                let check = |upper: &mut PlotPanelState, lower: &mut PlotPanelState, short: bool| {
                    let mut output = paint(upper, lower);
                    for _ in 0..2 {
                        output = paint(upper, lower);
                    }
                    let top = upper.data_rect.unwrap();
                    let bottom = lower.data_rect.unwrap();
                    assert!((top.left() - bottom.left()).abs() <= 1., "{top:?}, {bottom:?}");
                    let title_right = output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == "Trans (dB)" =>
                            Some(text.pos.x + text.galley.mesh_bounds.bottom()),
                        _ => None,
                    }).unwrap();
                    let ticks = output.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.pos.x < top.left()
                            && top.y_range().contains(text.pos.y) && text.galley.job.text.parse::<f64>().is_ok() =>
                            Some((text.galley.job.text.as_str(), shape.shape.visual_bounding_rect())),
                        _ => None,
                    }).collect::<Vec<_>>();
                    assert!(!ticks.is_empty());
                    assert!(ticks.iter().all(|(_, rect)| rect.left() >= title_right + 2.),
                        "{width}x{height} @{scale}: {title_right}, {ticks:?}");
                    let lower_title_right = output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == "Amplitude" =>
                            Some(text.pos.x + text.galley.mesh_bounds.bottom()),
                        _ => None,
                    }).unwrap();
                    assert!(lower_title_right >= bottom.left() - 16. && lower_title_right <= bottom.left() - 4.,
                        "the short lower ticks must keep their title close even when the upper axis expands: {lower_title_right}, {bottom:?}");
                    if short {
                        let left = ctx.data(|data| data.get_temp::<f32>(egui::Id::new("test-axis-left")).unwrap());
                        assert!(top.left() - left <= 44.,
                            "short ticks reserve a wide gutter: {top:?}, {ticks:?}, lower {:?}",
                            lower.last_bounds);
                    } else {
                        assert!(ticks.iter().any(|(text, _)| text.contains('e')), "{ticks:?}");
                    }
                    println!("{width}x{height} @{scale} short={short}: drawing widths {:.1}/{:.1}", top.width(), bottom.width());
                    top.width()
                };
                let short = check(&mut upper, &mut lower, true);
                upper.restore_ranges([Some([0., 1.]), Some([-7e-7, 2e-7])]);
                let long = check(&mut upper, &mut lower, false);
                assert!(long < short);
                upper.restore_ranges([Some([0., 1.]), compact_range]);
                assert!((check(&mut upper, &mut lower, true) - short).abs() <= 1.);
            }
        }
    }

    #[test]
    fn plotted_axis_and_legend_use_reference_font_sizes_at_normal_and_high_dpi() {
        let snapshot = interaction_snapshot();
        for pixels_per_point in [1., 2.] {
            for (chrome, legend_size) in [
                (PlotChrome::LeftAxisSidebar, 11.),
                (PlotChrome::DetachedAcquisition, 11.),
                (PlotChrome::AnalysisHeaderBar, 9.),
                (PlotChrome::DetachedAnalysis, 9.),
            ] {
                let ctx = egui::Context::default();
                theme::install_cjk_fonts(&ctx);
                let mut panel = PlotPanelState::new("font_reference", "Time", TraceKind::Time);
                panel.labels.x = Some("Time (s)".into());
                panel.restore_ranges([Some([0., 1.]), Some([2., 3.])]);
                let paint = |panel: &mut PlotPanelState| {
                    let mut input = egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO, egui::vec2(960., 600.),
                        )),
                        ..Default::default()
                    };
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                        .native_pixels_per_point = Some(pixels_per_point);
                    ctx.run(input, |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            let normal = egui::TextStyle::Body.resolve(ui.style());
                            render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[],
                                Palette::of(false), 350., None, &mut None, false, chrome);
                            assert_eq!(egui::TextStyle::Body.resolve(ui.style()), normal);
                        });
                    }).shapes
                };
                paint(&mut panel);
                let shapes = paint(&mut panel);
                let legend_box = panel.painted_legend.unwrap();
                for (label, size, in_legend) in [("Time (s)", 12., false), ("0.4", 12., false), ("Reference", legend_size, true)] {
                    let font = shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == label
                            && (!in_legend || legend_box.contains(text.pos + text.galley.size() * 0.5)) =>
                            Some(&text.galley.job.sections.first()?.format.font_id),
                        _ => None,
                    }).unwrap_or_else(|| panic!("{chrome:?}, {pixels_per_point}x: missing {label}"));
                    assert_eq!(font.size, size, "{chrome:?}, {pixels_per_point}x, {label}");
                    assert_eq!(font.family, egui::FontFamily::Name("Segoe UI".into()));
                }
            }
        }
    }

    #[test]
    fn log_grid_paints_reference_mantissas_at_normal_and_high_dpi() {
        let snapshot = interaction_snapshot();
        let palette = Palette::of(false);
        for pixels_per_point in [1., 2.] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("log_grid", "Time", TraceKind::Time);
            panel.log_x = true;
            panel.restore_ranges([Some([0., 1.]), Some([-1., 4.])]);
            let paint = |panel: &mut PlotPanelState| {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                    .native_pixels_per_point = Some(pixels_per_point);
                ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], palette,
                            350., None, &mut None, false, PlotChrome::AnalysisHeaderBar);
                    });
                }).shapes
            };
            paint(&mut panel);
            for visible in [true, false] {
                panel.appearance.show_grid = visible;
                let shapes = paint(&mut panel);
                let (canvas, grid) = shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Vec(layers) => match layers.first() {
                        Some(egui::Shape::Rect(background)) if background.fill == palette.plot_bg =>
                            Some((background.rect, layers)),
                        _ => None,
                    },
                    _ => None,
                }).unwrap();
                assert_eq!(panel.painted_plot.unwrap().1, pixels_per_point);
                let vertical: Vec<_> = grid.iter().filter_map(|shape| match shape {
                    egui::Shape::LineSegment { points: [a, b], stroke } if a.x == b.x => {
                        assert_eq!(stroke.width * pixels_per_point, 1.);
                        assert!(stroke.color.a() > 0 && stroke.color.a() <= palette.grid_alpha);
                        Some((a.x - canvas.left()) / canvas.width())
                    }
                    _ => None,
                }).collect();
                assert_eq!(vertical.len(), if visible { 8 } else { 0 });
                for (step, position) in (2..=9).zip(vertical) {
                    assert!((f64::from(position) - f64::from(step).log10()).abs() < 1e-6);
                }
            }
        }
    }

    #[test]
    fn loaded_analysis_psd_keeps_the_light_canvas_and_grid_neutral() {
        let mut snapshot = Snapshot::default();
        Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
            id: 1, name: "Recorded PSD".into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
            data: CurveData::Real {
                x: vec![1., 10., 100., 1000.],
                y: vec![Some(0.000_01), Some(0.001), Some(0.000_1), Some(0.000_01)],
            },
            provenance: Default::default(), nonpositive_clipped: false,
        });
        snapshot.workspace_lower.push(1);
        let palette = Palette::of(false);
        for chrome in [PlotChrome::AnalysisHeaderBar, PlotChrome::DetachedAnalysis] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("psd_canvas", "PSD", TraceKind::Psd);
            panel.log_x = true;
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            };
            let paint = |ctx: &egui::Context, panel: &mut PlotPanelState| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Lower, &[], palette,
                        350., None, &mut None, false, chrome);
                });
            };
            let _ = ctx.run(input.clone(), |ctx| paint(ctx, &mut panel));
            let output = ctx.run(input, |ctx| paint(ctx, &mut panel));
            assert_eq!(panel.series(&snapshot, PlotSlot::Lower, &[], false).0[0].x.len(), 4);
            let grid = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Vec(layers) if matches!(layers.first(),
                    Some(egui::Shape::Rect(canvas)) if canvas.fill == Color32::WHITE) => Some(layers),
                _ => None,
            }).expect("white plot canvas");
            assert!(grid.len() > 20, "loaded PSD should show its logarithmic grid");
            for shape in grid {
                if let egui::Shape::LineSegment { stroke, .. } = shape {
                    let [r, g, b, _] = stroke.color.to_array();
                    assert_eq!([r, g, b], [g; 3], "{chrome:?}: tinted PSD grid");
                }
            }
        }
    }

    #[test]
    fn rendered_legends_avoid_a_dense_corner_in_main_and_detached_plots() {
        let mut snapshot = interaction_snapshot();
        let curves = &mut Arc::make_mut(&mut snapshot.workspace).curves;
        curves[0].data = CurveData::Real { x: vec![0., 1.], y: vec![Some(10.), Some(9.)] };
        snapshot.workspace_upper.truncate(1);

        for chrome in [PlotChrome::LeftAxisSidebar, PlotChrome::AnalysisHeaderBar,
            PlotChrome::DetachedAcquisition, PlotChrome::DetachedAnalysis] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("dense_corner", "Time", TraceKind::Time);
            panel.inline_legend = false;
            panel.restore_ranges([Some([0., 10.]); 2]);
            let palette = Palette::of(true);
            let paint = |panel: &mut PlotPanelState| {
                ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], palette, 350.,
                            None, &mut None, false, chrome);
                    });
                }).shapes
            };
            paint(&mut panel);
            let shapes = paint(&mut panel);
            let frame = panel.painted_plot.unwrap().0;
            let label = shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "Reference" => {
                    let center = text.pos + text.galley.size() * 0.5;
                    frame.contains(center).then_some(center)
                }
                _ => None,
            }).unwrap();
            assert!(frame.contains(label) && label.x > frame.center().x && label.y < frame.center().y);
            assert!(shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Rect(rect) if rect.fill == palette.legend_bg && rect.rect.contains(label)
            )));
            assert!(shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Rect(rect) if rect.stroke == egui::Stroke::new(0.8, palette.legend_border)
                    && rect.rect.contains(label)
            )));
        }
    }

    #[test]
    fn acquisition_trace_and_legend_strokes_keep_their_pixel_width_at_high_dpi() {
        let snapshot = interaction_snapshot();
        let palette = Palette::of(false);
        for scale in [1., 2.] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("cosmetic-pens", "Time", TraceKind::Time);
            panel.inline_legend = false;
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[], palette, 350.,
                        None, &mut None, false, PlotChrome::LeftAxisSidebar);
                });
            });
            let shapes = || output.shapes.iter().flat_map(|clipped| match &clipped.shape {
                egui::Shape::Vec(shapes) => shapes.as_slice(),
                shape => std::slice::from_ref(shape),
            });
            assert!(shapes().any(|shape| matches!(shape,
                egui::Shape::Path(path) if path.stroke.width * scale == TRACE_CURVE_WIDTH
                    && path.stroke.color.a() == TRACE_CURVE_ALPHA
            )));
            assert!(shapes().any(|shape| matches!(shape,
                egui::Shape::Rect(rect) if rect.stroke == egui::Stroke::new(0.8 / scale, palette.legend_border)
                    && rect.rounding == egui::Rounding::ZERO
            )));
        }
    }

    #[test]
    fn high_res_acquisition_image_keeps_zoom_and_scales_curve_strokes() {
        let mut snapshot = interaction_snapshot();
        let workspace = Arc::make_mut(&mut snapshot.workspace);
        workspace.curves[0].data = CurveData::Real {
            x: vec![0.1, 1., 2.],
            y: vec![Some(2.); 3],
        };
        snapshot.workspace_upper.truncate(1);
        let palette = Palette::of(false);
        let canvas_size = egui::vec2(600., 300.);
        for log_axis in [false, true] {
            let mut panel = PlotPanelState::new("export-zoom", "Time", TraceKind::Time);
            panel.log_x = log_axis;
            panel.log_y = log_axis;
            let zoom = transform_ranges([Some([0.4, 1.4]), Some([1.5, 3.])], panel.log_axes(), true).unwrap();
            panel.restore_ranges(zoom);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, canvas_size)),
                ..Default::default()
            };
            let ctx = egui::Context::default();
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[], palette, canvas_size.y,
                        None, &mut None, false, PlotChrome::AcquisitionCanvasOnly);
                });
            });
            let screen_bounds = panel.drawn_bounds();
            assert!(!panel.apply_bounds_once);
            let mut export = panel.for_image_export(None);
            let ([width, height], pixels) = image::render_high_res(canvas_size, false, |ui| {
                render_plot(ui, &mut export, &snapshot, PlotSlot::Upper, &[], palette, canvas_size.y,
                    None, &mut None, false, PlotChrome::AcquisitionCanvasOnly);
            }).unwrap();
            for (expected, actual) in screen_bounds.into_iter().flatten().flatten()
                .zip(export.drawn_bounds().into_iter().flatten().flatten())
            {
                assert!((expected - actual).abs() < 1e-10, "{expected} vs {actual}");
            }
            assert_eq!(panel.drawn_bounds(), screen_bounds);
            let colored_pixels = (0..height as usize).filter(|&y| {
                let offset = (y * width as usize + width as usize / 2) * 4;
                let [blue, _, red, _] = pixels[offset..offset + 4] else { unreachable!() };
                blue.saturating_sub(red) > 100
            }).count();
            assert!(colored_pixels >= 3, "high-res stroke is only {colored_pixels} pixels wide");
        }
    }

    #[test]
    fn plot_wheel_resizes_analysis_legend_or_zooms_about_pointer() {
        let snapshot = interaction_snapshot();
        for chrome in [PlotChrome::AnalysisHeaderBar, PlotChrome::DetachedAnalysis,
            PlotChrome::LeftAxisSidebar, PlotChrome::DetachedAcquisition] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("legend_wheel", "Time", TraceKind::Time);
            panel.restore_ranges([Some([0., 2.]), Some([-2., 2.])]);
            let paint = |panel: &mut PlotPanelState, events| {
                ctx.run(egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false), 350.,
                            None, &mut None, false, chrome);
                    });
                }).shapes
            };
            paint(&mut panel, vec![]);
            let mut shapes = paint(&mut panel, vec![]);
            let bounds = panel.last_bounds.unwrap();
            if chrome.context() == Some(context::ContextKind::Analysis) {
                let legend = shape_label(&shapes, "Reference").unwrap();
                for (delta, modifiers, synthesized, expected) in [
                    (1., egui::Modifiers::NONE, egui::Event::Scroll(egui::vec2(0., 50.)), 8),
                    (1., egui::Modifiers::CTRL, egui::Event::Zoom(1.25), 9),
                    (-2., egui::Modifiers::SHIFT, egui::Event::Scroll(egui::vec2(-100., 0.)), 8),
                ] {
                    shapes = paint(&mut panel, vec![
                        egui::Event::PointerMoved(legend),
                        egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0., delta), modifiers },
                        synthesized,
                    ]);
                    assert_eq!(panel.appearance.legend_size, LegendSize::Points(expected));
                    assert!(shape_label(&shapes, "Reference").is_some());
                    assert_eq!(panel.last_bounds.unwrap(), bounds);
                }
            }
            let frame = panel.data_rect.unwrap();
            let pointer = frame.left_top() + egui::vec2(frame.width() * 0.72, frame.height() * 0.64);
            assert!(!panel.painted_legend.unwrap().contains(pointer));
            paint(&mut panel, vec![egui::Event::PointerMoved(pointer)]);
            assert_eq!(panel.last_bounds.unwrap(), bounds);
            let previous = panel.ranges();
            paint(&mut panel, vec![
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0., 1.), modifiers: egui::Modifiers::NONE,
                },
                egui::Event::Scroll(egui::vec2(0., 50.)),
            ]);
            for ((before, after), position) in bounds.into_iter().zip(panel.last_bounds.unwrap()).zip([0.72, 0.36]) {
                let [min, max] = before.unwrap();
                let [new_min, new_max] = after.unwrap();
                let span = max - min;
                assert!(((new_max - new_min) / span - 0.7430147299885188).abs() < 1e-6, "{chrome:?}");
                assert!((new_min + (new_max - new_min) * position - (min + span * position)).abs() < 1e-6, "{chrome:?}");
            }
            paint(&mut panel, vec![]);
            panel.restore_zoom();
            paint(&mut panel, vec![]);
            assert_eq!(panel.last_bounds.unwrap(), bounds);
            assert_eq!(panel.ranges(), previous);
        }
    }

    #[test]
    fn analysis_label_double_click_edits_the_rendered_axis_without_resetting_zoom() {
        let snapshot = interaction_snapshot();
        for chrome in [PlotChrome::AnalysisHeaderBar, PlotChrome::DetachedAnalysis] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("axis_label_edit", "Time", TraceKind::Time);
            panel.labels.x = Some("Time (seconds)".into());
            panel.labels.y = Some("Amplitude (volts)".into());
            panel.restore_ranges([Some([0.1, 0.9]), Some([-2., 2.])]);
            let time = std::cell::Cell::new(0.);
            let paint = |panel: &mut PlotPanelState, events| {
                time.set(time.get() + 0.016);
                ctx.run(egui::RawInput {
                    events,
                    time: Some(time.get()),
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false), 350.,
                            None, &mut None, false, chrome);
                    });
                }).shapes
            };
            paint(&mut panel, vec![]);
            let ranges = panel.ranges();
            for (label, updated) in [("Time (seconds)", " time"), ("Amplitude (volts)", " amplitude")] {
                time.set(time.get() + 1.);
                let position = shape_label(&paint(&mut panel, vec![]), label).unwrap();
                for _ in 0..2 {
                    let button = egui::PointerButton::Primary;
                    paint(&mut panel, vec![egui::Event::PointerMoved(position), pointer_button(position, true, button)]);
                    paint(&mut panel, vec![pointer_button(position, false, button)]);
                }
                assert!(panel.label_editor.is_some(), "{label}");
                paint(&mut panel, vec![egui::Event::Text(updated.into())]);
                paint(&mut panel, vec![egui::Event::Key {
                    key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
                }]);
                paint(&mut panel, vec![egui::Event::Key {
                    key: egui::Key::Enter, physical_key: None, pressed: false, repeat: false, modifiers: egui::Modifiers::NONE,
                }]);
                let updated = format!("{label}{updated}");
                assert!(shape_label(&paint(&mut panel, vec![]), &updated).is_some(), "{updated}");
                assert_eq!(panel.ranges(), ranges);
            }
        }
    }

    #[test]
    fn wheel_over_axis_ticks_keeps_the_other_axis_in_auto_range() {
        for chrome in [PlotChrome::LeftAxisSidebar, PlotChrome::AnalysisHeaderBar,
            PlotChrome::DetachedAcquisition, PlotChrome::DetachedAnalysis] {
            for axis in 0..2 {
                let ctx = egui::Context::default();
                let mut snapshot = interaction_snapshot();
                let mut panel = PlotPanelState::new("axis_wheel", "Time", TraceKind::Time);
                let paint = |panel: &mut PlotPanelState, snapshot: &Snapshot, events| {
                    ctx.run(egui::RawInput {
                        events,
                        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                        ..Default::default()
                    }, |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            render_plot(ui, panel, snapshot, PlotSlot::Upper, &[], Palette::of(false),
                                350., None, &mut None, false, chrome);
                        });
                    }).shapes
                };
                paint(&mut panel, &snapshot, vec![]);
                paint(&mut panel, &snapshot, vec![]);
                let plot_rect = panel.painted_plot.unwrap().0;
                let canvas = panel.data_rect.unwrap();
                let pointer = if axis == 0 {
                    egui::pos2(canvas.center().x, (canvas.bottom() + plot_rect.bottom()) / 2.)
                } else {
                    egui::pos2((canvas.left() + plot_rect.left()) / 2., canvas.center().y)
                };
                assert!(!canvas.contains(pointer), "{chrome:?}, axis {axis}");
                let before = panel.last_bounds.unwrap();
                paint(&mut panel, &snapshot, vec![
                    egui::Event::PointerMoved(pointer),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Line,
                        delta: egui::vec2(0., 1.),
                        modifiers: egui::Modifiers::NONE,
                    },
                    egui::Event::Scroll(egui::vec2(0., 50.)),
                ]);
                let zoomed = panel.last_bounds.unwrap();
                let [min, max] = before[axis].unwrap();
                let [new_min, new_max] = zoomed[axis].unwrap();
                assert!(((new_max - new_min) / (max - min) - 0.7430147299885188).abs() < 1e-6,
                    "{chrome:?}, axis {axis}");
                assert!((new_min + new_max - min - max).abs() < 1e-6, "{chrome:?}, axis {axis}");
                assert_eq!(zoomed[1 - axis], before[1 - axis]);
                assert_eq!(panel.ranges()[axis], zoomed[axis]);
                assert_eq!(panel.ranges()[1 - axis], None);
                assert_eq!(panel.history.previous, vec![[None; 2]]);

                for curve in &mut Arc::make_mut(&mut snapshot.workspace).curves {
                    if let CurveData::Real { x, y } = &mut curve.data {
                        if axis == 0 {
                            for value in y.iter_mut().flatten() { *value *= 2.; }
                        } else {
                            for value in x { *value *= 2.; }
                        }
                    }
                }
                snapshot.revision += 1;
                paint(&mut panel, &snapshot, vec![]);
                let after_update = panel.last_bounds.unwrap();
                assert_eq!(after_update[axis], zoomed[axis]);
                assert!(after_update[1 - axis].unwrap()[1] > zoomed[1 - axis].unwrap()[1]);

                panel.restore_zoom();
                paint(&mut panel, &snapshot, vec![]);
                assert_eq!(panel.ranges(), [None; 2]);
                assert_eq!(panel.last_bounds.unwrap()[axis], before[axis]);
            }
        }
    }

    #[test]
    fn data_curve_strokes_match_python_defaults_and_keep_custom_styles() {
        let snapshot = interaction_snapshot();
        let mut panel = PlotPanelState::new("pen", "Time", TraceKind::Time);
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let curve = &series.0[0];
        let pen = trace_stroke(&panel, curve, false);
        assert_eq!(pen.width, 1.45);
        assert_eq!(pen.color.a(), 225);
        panel.selected_curve = Some(curve.key.clone());
        assert_eq!(trace_stroke(&panel, curve, false).width, TRACE_CURVE_WIDTH);
        let style = panel.style_for(curve);
        style.width = 3.;
        style.color = Some(Color32::RED);
        panel.selected_curve = None;
        assert_eq!(trace_stroke(&panel, curve, false), egui::Stroke::new(3., Color32::from_rgba_unmultiplied(255, 0, 0, 225)));
    }

    #[test]
    fn tick_labels_match_python_linear_precision_and_log_decades() {
        for (value, step, x, y) in [
            (0., 0.1, "0", "0"),
            (0.25, 0.25, "0.2", "0.25"),
            (-0.001, 0.0001, "-0.0010", "-0.001"),
            (0.00025, 0.0001, "0.00025", "2.500e-4"),
            (1234.5, 100., "1234", "1234.5"),
            (10000., 1000., "10000", "1.000e+4"),
        ] {
            assert_eq!(ticks::x_tick(value, step), x);
            assert_eq!(ticks::y_tick(value), y);
        }
        for (exponent, text) in [
            (-323., ""), (-5., "1e-05"), (-4., "0.0001"), (-3., "0.001"),
            (-2., "0.01"), (-1., "0.1"), (0., "1"), (2_f64.log10(), ""),
            (0.999, ""), (1., "10"), (2., "100"), (3., "1k"), (4., "10k"),
            (5., "100k"), (6., "1M"), (7., "10M"), (11., "100000M"), (12., "1e+06M"),
            (3.9999991, "9.99998k"), (308., "1e+302M"), (309., ""), (f64::NAN, ""),
        ] {
            assert_eq!(ticks::log_tick(exponent), text, "log coordinate {exponent}");
        }
        for (exponent, text) in [
            (-10., "10⁻¹⁰"), (-8., "10⁻⁸"), (-6., "10⁻⁶"), (-4., "10⁻⁴"),
            (-3., "0.001"), (-1., "0.1"), (0., "1"), (3., "1000"),
            (4., "10⁴"), (6., "10⁶"), (2_f64.log10(), ""), (f64::NAN, ""),
        ] {
            assert_eq!(ticks::log_y_tick(exponent), text, "log Y coordinate {exponent}");
        }
    }

    #[test]
    fn spectral_fill_zero_db_and_time_stacked_lanes_render_cleanly() {
        let snapshot = interaction_snapshot();
        let palette = Palette::of(false);

        // 1. Time stacked lanes with 2 curves paints in-lane legend pills without ±peak tags
        let ctx = egui::Context::default();
        let mut time_panel = PlotPanelState::new("stacked_time", "Time", TraceKind::Time);
        time_panel.time_stacked = true;
        let shapes = ctx.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
            ..Default::default()
        }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_plot(ui, &mut time_panel, &snapshot, PlotSlot::Upper, &[], palette, 300.,
                    None, &mut None, false, PlotChrome::AnalysisHeaderBar);
            });
        }).shapes;
        let data_rect = time_panel.data_rect.unwrap();
        assert!(shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.text() == "Reference" && data_rect.contains(t.pos))));
        assert!(!shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.text().starts_with('±'))));

        // 2. Trans dB renders 0 dB reference tag + tint mesh
        let mut trans_panel = PlotPanelState::new("trans_0db", "Trans", TraceKind::Frf);
        trans_panel.value_mode = ValueMode::Db;
        trans_panel.restore_ranges([Some([1., 100.]), Some([-20., 20.])]);
        let shapes = ctx.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
            ..Default::default()
        }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_plot(ui, &mut trans_panel, &snapshot, PlotSlot::Third, &[], palette, 300.,
                    None, &mut None, false, PlotChrome::AnalysisHeaderBar);
            });
        }).shapes;
        let has_zero_db = shapes.iter().any(|s| match &s.shape {
            egui::Shape::Vec(v) => v.iter().any(|inner| matches!(inner, egui::Shape::Text(t) if t.galley.text() == "0 dB")),
            egui::Shape::Text(t) => t.galley.text() == "0 dB",
            _ => false,
        });
        assert!(has_zero_db, "Trans dB plot should paint 0 dB reference tag");
    }

    #[test]
    fn stacked_time_cursor_and_annotations_work_across_all_lanes() {
        let mut snapshot = interaction_snapshot();
        Arc::make_mut(&mut snapshot.workspace).curves[1].data = CurveData::Real {
            x: vec![0.25, 1.25, 2.25],
            y: vec![Some(2.), Some(3.), Some(2.)],
        };
        let palette = Palette::of(false);
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("stacked_multi", "Time", TraceKind::Time);
        panel.time_stacked = true;
        panel.share_analysis_interaction(&AnalysisPlotMode::default());
        panel.restore_ranges([Some([-1., 3.]), None]);
        let time = std::cell::Cell::new(0.0_f64);
        let paint = |panel: &mut PlotPanelState, events| {
            time.set(time.get() + 0.05);
            ctx.run(egui::RawInput {
                events,
                time: Some(time.get()),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], palette, 320.,
                        None, &mut None, false, PlotChrome::AnalysisHeaderBar);
                });
            }).shapes
        };
        paint(&mut panel, vec![]);
        paint(&mut panel, vec![]);
        let frame = panel.data_rect.unwrap();

        // Click in bottom lane (second curve) with cursor tracking -> multi-lane HUD shows both curves
        panel.tracking = true;
        let lane_bottom_pt = egui::pos2(frame.center().x, frame.top() + frame.height() * 0.75);
        let primary = egui::PointerButton::Primary;
        paint(&mut panel, vec![egui::Event::PointerMoved(lane_bottom_pt), pointer_button(lane_bottom_pt, true, primary)]);
        paint(&mut panel, vec![pointer_button(lane_bottom_pt, false, primary)]);
        let shapes = paint(&mut panel, vec![]);
        assert_eq!(panel.cursor, Some(1.25));
        let pin_positions: Vec<_> = shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Circle(circle) if circle.radius == 3.0 && circle.stroke.width == 1.7 => Some(circle.center.x),
            _ => None,
        }).collect();
        for sample_x in [1., 1.25] {
            let expected = frame.left() + frame.width() * ((sample_x + 1.) / 4.);
            assert!(pin_positions.iter().any(|x| (*x - expected).abs() < 1.), "missing pin at the original X {sample_x}");
        }
        let has_x_hdr = shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().starts_with("X  ")));
        assert!(has_x_hdr, "stacked cursor HUD should show X header");

        // Enable annotation_pick and click top lane then bottom lane -> two annotations on two distinct curves
        panel.toggle_data_tips(true);
        time.set(time.get() + 1.0);
        let lane_top_pt = egui::pos2(frame.center().x, frame.top() + frame.height() * 0.25);
        paint(&mut panel, vec![egui::Event::PointerMoved(lane_top_pt), pointer_button(lane_top_pt, true, primary)]);
        paint(&mut panel, vec![pointer_button(lane_top_pt, false, primary)]);
        time.set(time.get() + 1.0);
        paint(&mut panel, vec![egui::Event::PointerMoved(lane_bottom_pt), pointer_button(lane_bottom_pt, true, primary)]);
        paint(&mut panel, vec![pointer_button(lane_bottom_pt, false, primary)]);
        assert_eq!(panel.annotations.len(), 2);
        assert_ne!(panel.annotations[0].curve_key, panel.annotations[1].curve_key,
            "clicking top and bottom lanes should annotate both distinct curves");
        let rendered = paint(&mut panel, vec![]);
        let ann_count = rendered.iter().filter(|s| matches!(&s.shape, egui::Shape::Text(t)
            if t.galley.text().contains("\nX ") && t.galley.text().contains("\nY "))).count();
        assert_eq!(ann_count, 2, "both lane annotations should render on screen");
    }

    #[test]
    fn analysis_and_detached_acquisition_can_place_more_than_one_annotation() {
        let snapshot = interaction_snapshot();
        let left = egui::PointerButton::Primary;
        let right = egui::PointerButton::Secondary;
        for chrome in [PlotChrome::AnalysisHeaderBar, PlotChrome::Workspace { title_in_toolbar: false }, PlotChrome::Diagnostic,
            PlotChrome::DetachedAnalysis, PlotChrome::DetachedDiagnostic, PlotChrome::DetachedAcquisition]
        {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("persistent_data_tips", "Time", TraceKind::Time);
            let mut render = |events| ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        430., None, &mut None, false, chrome);
                });
            }).shapes;
            render(vec![]);
            render(vec![]);
            let at = egui::pos2(360., 245.);
            render(vec![egui::Event::PointerMoved(at), pointer_button(at, true, right)]);
            render(vec![pointer_button(at, false, right)]);
            let menu = render(vec![]);
            let tip = shape_label(&menu, "数据标注").expect("data tip menu");
            assert!(shape_label(&menu, "高级图像").is_none());
            if matches!(chrome, PlotChrome::Diagnostic | PlotChrome::DetachedDiagnostic) {
                let labels = ["返回上一缩放", "自动缩放", "数据标注", "读数游标", "清除数据标注",
                    "管理当前图例", "复制图像"];
                let positions: Vec<_> = labels.iter().map(|label| shape_label(&menu, label).unwrap().y).collect();
                assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
                assert!(shape_label(&menu, "删除当前曲线").is_none());
                assert!(shape_label(&menu, "管理当前图窗曲线").is_none());
            }
            render(vec![egui::Event::PointerMoved(tip), pointer_button(tip, true, left)]);
            render(vec![pointer_button(tip, false, left)]);
            for point in [egui::pos2(290., 130.), egui::pos2(720., 320.)] {
                render(vec![egui::Event::PointerMoved(point), pointer_button(point, true, left)]);
                render(vec![pointer_button(point, false, left)]);
            }
            assert_eq!(panel.interaction_mode(), (true, false), "{chrome:?}");
            assert_eq!(panel.annotations.len(), 2, "{chrome:?}");
            panel.toggle_data_tips(false);
            assert_eq!(panel.interaction_mode(), (false, true));
            assert_eq!(panel.annotations.len(), 2);
        }
    }

    #[test]
    fn shared_plot_menus_have_one_legend_manager_and_no_separate_color_item() {
        let snapshot = interaction_snapshot();
        for chrome in [
            PlotChrome::LeftAxisSidebar,
            PlotChrome::AcquisitionCanvasOnly,
            PlotChrome::DetachedAcquisition,
            PlotChrome::AnalysisHeaderBar,
            PlotChrome::EmptyAnalysisHeaderBar,
            PlotChrome::Workspace { title_in_toolbar: false },
            PlotChrome::DetachedAnalysis,
            PlotChrome::Diagnostic,
            PlotChrome::DetachedDiagnostic,
            PlotChrome::Standard,
        ] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("plot-menu-colors", "Time", TraceKind::Time);
            let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if let Some(kind) = chrome.context() {
                        render_original_plot_menu(ui, &mut panel, &series.0, chrome, kind);
                    } else {
                        curve_commands(ui, &mut panel, &series.0, true);
                    }
                });
            });
            assert!(shape_label(&output.shapes, "管理当前图例").is_some(), "{chrome:?}");
            assert!(shape_label(&output.shapes, "曲线颜色…").is_none(), "{chrome:?}");
        }
    }

    #[test]
    fn diagnostic_palette_edits_repaint_frozen_curves_and_exports() {
        let ctx = egui::Context::default();
        let snapshot = Snapshot::default();
        let mut panel = PlotPanelState::new("diagnostic-palette", "HAC Trans", TraceKind::Frf);
        panel.appearance.legend_size = LegendSize::Hidden;
        let duplicate = Color32::from_rgb(49, 108, 180);
        for slot in [24, 25] {
            theme::set_trace_color(slot, true, duplicate);
        }
        let curves = (0..26).map(|index| DisplaySeries {
            key: String::new(),
            label: format!("Trace {index}"),
            x: vec![1., 2.],
            y: vec![index as f64, index as f64 + 1.],
            color: Color32::WHITE,
            palette_slot: None,
            stroke: StrokeKind::Solid,
            width: 1.,
            is_reference: false,
        }).collect();
        panel.set_diagnostic_series(curves, ["Frequency (Hz)".into(), "dB".into()],
            "HAC Trans".into(), [false; 2], false, false, true).unwrap();
        let plotted = panel.series(&snapshot, PlotSlot::Upper, &[], true);
        let neighbor = &plotted.0[24];
        let target = &plotted.0[25];
        assert_eq!(neighbor.color, target.color);
        panel.open_diagnostic_window(true);
        let detached = Arc::clone(&panel.detached[0]);
        let mut detached = detached.lock().unwrap();
        assert!(Arc::ptr_eq(&plotted, detached.panel.frozen_series.as_ref().unwrap()));
        let draw_has_color = |panel: &mut PlotPanelState, chrome, color: Color32| {
            let output = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640., 480.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(true), 350.,
                        None, &mut None, false, chrome);
                });
            });
            let expected = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), TRACE_CURVE_ALPHA);
            ctx.tessellate(output.shapes, output.pixels_per_point).iter().any(|shape| {
                matches!(&shape.primitive, egui::epaint::Primitive::Mesh(mesh)
                    if mesh.vertices.iter().any(|vertex| vertex.color == expected))
            })
        };

        let first = Color32::from_rgb(230, 19, 146);
        set_curve_color(&mut panel, target, 0, true, first);
        panel.style_for(target).width = 3.;
        assert!(draw_has_color(&mut panel, PlotChrome::Diagnostic, first));
        assert!(draw_has_color(&mut detached.panel, PlotChrome::DetachedDiagnostic, first));
        let second = Color32::from_rgb(23, 214, 118);
        set_curve_color(&mut detached.panel, target, 0, true, second);
        assert!(draw_has_color(&mut panel, PlotChrome::Diagnostic, second));
        let mut export = panel.for_image_export(None);
        assert!(draw_has_color(&mut export, PlotChrome::DetachedDiagnostic, second));
        assert_eq!(curve_color(&panel, neighbor, true), duplicate);
        assert_eq!(curve_color(&panel, target, false), theme::trace_color(25, false));
        assert_eq!(trace_stroke(&panel, target, true).width, 3.);
        assert!(Arc::ptr_eq(&plotted, &panel.series(&snapshot, PlotSlot::Upper, &[], true)));

        reset_curve_colors(&mut panel, true);
        let default = theme::default_trace_color(25, true);
        assert!(draw_has_color(&mut panel, PlotChrome::Diagnostic, default));
        assert!(draw_has_color(&mut detached.panel, PlotChrome::DetachedDiagnostic, default));
        assert_eq!(trace_stroke(&panel, target, true).width, 3.);
    }

    #[test]
    fn plot_context_and_legend_use_the_same_selection_and_visibility() {
        let snapshot = interaction_snapshot();
        let primary = egui::PointerButton::Primary;
        let secondary = egui::PointerButton::Secondary;
        for chrome in [PlotChrome::AnalysisHeaderBar, PlotChrome::LeftAxisSidebar, PlotChrome::Standard] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("curve_interactions", "Time", TraceKind::Time);
            panel.appearance.legend_size = LegendSize::Small;
            let paint = |panel: &mut PlotPanelState, events| {
                ctx.run(egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false), 350.,
                            None, &mut None, chrome != PlotChrome::Standard, chrome);
                    });
                }).shapes
            };
            let manage_action = |popup: &[egui::epaint::ClippedShape]| {
                let legend = shape_label(popup, "管理当前图例").unwrap();
                for label in ["重命名图例", "图例大小…", "管理当前图窗曲线", "曲线颜色…"] {
                    assert!(shape_label(popup, label).is_none(), "{label}");
                }
                legend
            };
            paint(&mut panel, vec![]);
            let legend_label = |shapes: &[egui::epaint::ClippedShape], legend_box: egui::Rect, target: &str| {
                shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == target => {
                        let center = text.pos + text.galley.size() * 0.5;
                        legend_box.contains(center).then_some(center)
                    }
                    _ => None,
                })
            };
            let first = paint(&mut panel, vec![]);
            let label = legend_label(&first, panel.painted_legend.unwrap(), "Response").unwrap();
            let bounds = panel.last_bounds.unwrap();
            for _ in 0..2 {
                paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, primary)]);
                paint(&mut panel, vec![pointer_button(label, false, primary)]);
            }
            assert_eq!(panel.selected_curve.as_deref(), Some("ws#2"));
            assert_eq!(panel.curve_rename.take().unwrap().key, "ws#2");
            assert_eq!(panel.last_bounds.unwrap(), bounds);

            let after = paint(&mut panel, vec![]);
            let label = legend_label(&after, panel.painted_legend.unwrap(), "Response").unwrap();
            paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, secondary)]);
            paint(&mut panel, vec![pointer_button(label, false, secondary)]);
            let popup = paint(&mut panel, vec![]);
            if chrome != PlotChrome::Standard {
                let kind = if chrome == PlotChrome::LeftAxisSidebar { context::ContextKind::Acquisition }
                    else { context::ContextKind::Analysis };
                let expected = context::commands(kind).iter().map(|command| command.label())
                    .filter(|label| !label.is_empty()).collect::<Vec<_>>();
                let ordered = expected.iter().map(|label| shape_label(&popup, label).unwrap().y)
                    .collect::<Vec<_>>();
                assert!(ordered.windows(2).all(|pair| pair[0] < pair[1]));
                for extra in ["高级图像", "导出 CSV", "隐藏当前曲线", "放置 A 标记", "曲线颜色…"] {
                    assert!(shape_label(&popup, extra).is_none(), "{extra}");
                }
                if chrome == PlotChrome::LeftAxisSidebar {
                    let cursor = shape_label(&popup, "游标读数").unwrap();
                    paint(&mut panel, vec![egui::Event::PointerMoved(cursor), pointer_button(cursor, true, primary)]);
                    paint(&mut panel, vec![pointer_button(cursor, false, primary)]);
                    assert!(!panel.tracking);
                    let point = panel.painted_plot.unwrap().0.center_bottom() - egui::vec2(0., 50.);
                    paint(&mut panel, vec![egui::Event::PointerMoved(point), pointer_button(point, true, primary)]);
                    paint(&mut panel, vec![pointer_button(point, false, primary)]);
                    assert!(!panel.tracking);
                    assert!(panel.cursor.is_none());
                    continue;
                }
                let manage = manage_action(&popup);
                paint(&mut panel, vec![egui::Event::PointerMoved(manage), pointer_button(manage, true, primary)]);
                paint(&mut panel, vec![pointer_button(manage, false, primary)]);
                assert!(panel.curve_manager_open);
                paint(&mut panel, vec![]);
                let manager = paint(&mut panel, vec![]);
                for title in ["图例名称", "图例字号", "曲线", "类型", "来源", "全选", "全不选", "删除选中"] {
                    assert!(shape_label(&manager, title).is_some(), "{title}");
                }
                assert!(shape_label(&manager, "隐藏全部").is_none());
                assert_eq!(panel.curve_rename.as_ref().unwrap().key, "ws#2");
                panel.curve_rename.as_mut().unwrap().draft = "改名后的测点".into();
                let apply = shape_label(&manager, "应用名称").unwrap();
                paint(&mut panel, vec![egui::Event::PointerMoved(apply), pointer_button(apply, true, primary)]);
                let manager = paint(&mut panel, vec![pointer_button(apply, false, primary)]);
                assert_eq!(panel.styles["ws#2"].alias, "改名后的测点");
                let automatic = shape_label(&manager, "自动").unwrap();
                paint(&mut panel, vec![egui::Event::PointerMoved(automatic), pointer_button(automatic, true, primary)]);
                paint(&mut panel, vec![pointer_button(automatic, false, primary)]);
                assert_eq!(panel.appearance.legend_size, LegendSize::Auto);
                assert!(panel.curve_manager_open);
                paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, secondary)]);
                paint(&mut panel, vec![pointer_button(label, false, secondary)]);
                let blocked = paint(&mut panel, vec![]);
                assert!(shape_label(&blocked, "图例字号").is_some());
                assert!(shape_label(&blocked, "返回上一缩放").is_none());
                paint(&mut panel, vec![egui::Event::Key {
                    key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
                }]);
                assert!(!panel.curve_manager_open);
                assert!(panel.removed_curves.is_empty());

                panel.appearance.legend_size = LegendSize::Small;
                paint(&mut panel, vec![]);
                paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, secondary)]);
                paint(&mut panel, vec![pointer_button(label, false, secondary)]);
                let popup = paint(&mut panel, vec![]);
                let manage = manage_action(&popup);
                paint(&mut panel, vec![egui::Event::PointerMoved(manage), pointer_button(manage, true, primary)]);
                paint(&mut panel, vec![pointer_button(manage, false, primary)]);
                paint(&mut panel, vec![]);
                let manager = paint(&mut panel, vec![]);
                let all = shape_label(&manager, "全选").unwrap();
                paint(&mut panel, vec![egui::Event::PointerMoved(all), pointer_button(all, true, primary)]);
                let manager = paint(&mut panel, vec![pointer_button(all, false, primary)]);
                let delete = shape_label(&manager, "删除选中").unwrap();
                paint(&mut panel, vec![egui::Event::PointerMoved(delete), pointer_button(delete, true, primary)]);
                paint(&mut panel, vec![pointer_button(delete, false, primary)]);
                assert!(!panel.curve_manager_open);
                assert_eq!(panel.removed_curves.len(), 2);
                assert_eq!(snapshot.workspace.curves.len(), 2);
                continue;
            }
            assert_eq!(shape_label(&popup, "删除当前曲线").is_some(), chrome == PlotChrome::AnalysisHeaderBar,
                "legend menu did not open at {label:?}");
            let hide = shape_label(&popup, "隐藏当前曲线").unwrap();
            paint(&mut panel, vec![egui::Event::PointerMoved(hide), pointer_button(hide, true, primary)]);
            paint(&mut panel, vec![pointer_button(hide, false, primary)]);
            assert!(panel.styles["ws#2"].hidden);
            assert_eq!(panel.selected_curve.as_deref(), Some("ws#1"));

            let mut csv = Vec::new();
            let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
            write_series_csv(&mut csv, &series.0, &panel.styles, "s", None, std::iter::empty()).unwrap();
            let csv = String::from_utf8(csv).unwrap();
            assert!(csv.contains("Reference [V]_y") && !csv.contains("Response"));
            assert!(panel.rename_curve(&series.0[0], "Response [V]", &series.0).is_err());
            assert!(panel.rename_curve(&series.0[0], "  ", &series.0).is_err());
            panel.rename_curve(&series.0[0], "  测点一  ", &series.0).unwrap();
            assert_eq!(panel.curve_label(&series.0[0]), "测点一");
            panel.style_for(&series.0[0]).hidden = true;
            let range = panel.painted_plot.unwrap().0;
            let point = range.center();
            paint(&mut panel, vec![egui::Event::PointerMoved(point), pointer_button(point, true, secondary)]);
            paint(&mut panel, vec![pointer_button(point, false, secondary)]);
            let popup = paint(&mut panel, vec![]);
            let manage = manage_action(&popup);
            paint(&mut panel, vec![egui::Event::PointerMoved(manage), pointer_button(manage, true, primary)]);
            paint(&mut panel, vec![pointer_button(manage, false, primary)]);
            assert!(panel.curve_manager_open);
            paint(&mut panel, vec![]);
            let manager = paint(&mut panel, vec![]);
            let restore = shape_label(&manager, "恢复全部").unwrap();
            paint(&mut panel, vec![egui::Event::PointerMoved(restore), pointer_button(restore, true, primary)]);
            paint(&mut panel, vec![pointer_button(restore, false, primary)]);
            assert!(series.0.iter().all(|item| !panel.curve_hidden(item)));
        }
    }

    fn curve_manager_row_label(shapes: &[egui::epaint::ClippedShape], label: &str) -> egui::Pos2 {
        let header = shape_label(shapes, "曲线").unwrap().y;
        shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => {
                let center = text.pos + text.galley.size() * 0.5;
                (center.y > header && shape.clip_rect.contains(center)).then_some(center)
            }
            _ => None,
        }).unwrap()
    }

    #[test]
    fn analysis_curve_manager_keyboard_selection_preserves_reference_lines() {
        let ctx = egui::Context::default();
        let status = std::cell::RefCell::new(None);
        let mut panel = PlotPanelState::new("curve_table_keys", "Time", TraceKind::Time);
        panel.curve_manager_open = true;
        let curves: Vec<_> = ["a", "VC B", "b", "c", "VC D", "d"].into_iter().map(|name| DisplaySeries {
            key: name.into(), label: name.into(), x: vec![1., 2.], y: vec![1., 2.],
            palette_slot: None,
            color: Color32::BLACK, stroke: StrokeKind::Solid, width: 1.,
            is_reference: name.starts_with("VC "),
        }).collect();
        let paint = |panel: &mut PlotPanelState, events, modifiers| {
            ctx.run(egui::RawInput {
                events, modifiers,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_curve_dialogs(ui, panel, &Snapshot::default(), &curves, true, Palette::of(false), &mut status.borrow_mut());
                });
            }).shapes
        };
        let normal = egui::Modifiers::NONE;
        let control = egui::Modifiers { ctrl: true, command: true, ..normal };
        let shift = egui::Modifiers::SHIFT;
        let press = |panel: &mut PlotPanelState, key, modifiers| {
            paint(panel, vec![egui::Event::Key {
                key, physical_key: Some(key), pressed: true, repeat: false, modifiers,
            }], modifiers)
        };
        let selected = |panel: &PlotPanelState| {
            let ids = panel.curve_manager_selection.as_ref().unwrap().selected();
            curves.iter().filter(|curve| ids.contains(&egui::Id::new(&curve.key).value()))
                .map(|curve| curve.key.as_str()).collect::<Vec<_>>()
        };
        paint(&mut panel, vec![], normal);
        let manager = paint(&mut panel, vec![], normal);
        assert!(selected(&panel).is_empty());
        let delete = shape_label(&manager, "删除选中").unwrap();
        let primary = egui::PointerButton::Primary;
        paint(&mut panel, vec![egui::Event::PointerMoved(delete), pointer_button(delete, true, primary)], normal);
        paint(&mut panel, vec![pointer_button(delete, false, primary)], normal);
        assert!(panel.curve_manager_open);
        assert_eq!(status.borrow().as_deref(), Some("未选择可删除的数据曲线"));
        let first_row = curve_manager_row_label(&manager, "a");
        paint(&mut panel, vec![egui::Event::PointerMoved(first_row), pointer_button(first_row, true, primary)], normal);
        paint(&mut panel, vec![pointer_button(first_row, false, primary)], normal);
        press(&mut panel, egui::Key::ArrowDown, normal);
        assert_eq!(selected(&panel), ["b"]);
        press(&mut panel, egui::Key::ArrowDown, shift);
        assert_eq!(selected(&panel), ["b", "c"]);
        press(&mut panel, egui::Key::ArrowDown, control);
        press(&mut panel, egui::Key::Space, normal);
        assert_eq!(selected(&panel), ["b", "c"]);
        press(&mut panel, egui::Key::Space, control);
        assert_eq!(selected(&panel), ["b", "c", "d"]);
        let manager = press(&mut panel, egui::Key::A, control);
        assert_eq!(selected(&panel), ["a", "b", "c", "d"]);
        let delete = shape_label(&manager, "删除选中").unwrap();
        paint(&mut panel, vec![egui::Event::PointerMoved(delete), pointer_button(delete, true, primary)], normal);
        paint(&mut panel, vec![pointer_button(delete, false, primary)], normal);
        assert!(!panel.curve_manager_open);
        assert_eq!(status.borrow().as_deref(), Some("已从当前图窗删除 4 条曲线"));
        assert_eq!(panel.removed_curves.iter().map(String::as_str).collect::<Vec<_>>(), ["a", "b", "c", "d"]);
    }

    #[test]
    fn analysis_curve_manager_pages_by_table_rows_including_reference_lines() {
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("curve_table_pages", "Time", TraceKind::Time);
        panel.curve_manager_open = true;
        let curves: Vec<_> = (0..36).map(|row| DisplaySeries {
            key: row.to_string(), label: format!("curve-{row}"), x: vec![1., 2.], y: vec![1., 2.],
            palette_slot: None,
            color: Color32::BLACK, stroke: StrokeKind::Solid, width: 1.,
            is_reference: [3, 8, 9, 10, 11, 20, 29, 35].contains(&row),
        }).collect();
        let available: Vec<_> = curves.iter().filter(|curve| !curve.is_reference)
            .map(|curve| egui::Id::new(&curve.key).value()).collect();
        let paint = |panel: &mut PlotPanelState, key: Option<egui::Key>, modifiers| {
            let events = key.map_or_else(Vec::new, |key| vec![egui::Event::Key {
                key, physical_key: Some(key), pressed: true, repeat: false, modifiers,
            }]);
            ctx.run(egui::RawInput {
                events, modifiers,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_curve_dialogs(ui, panel, &Snapshot::default(), &curves, true, Palette::of(false), &mut None);
                });
            }).shapes
        };
        let normal = egui::Modifiers::NONE;
        let shift = egui::Modifiers::SHIFT;
        let control = egui::Modifiers { ctrl: true, command: true, ..normal };
        paint(&mut panel, None, normal);
        paint(&mut panel, None, normal);
        let observe = |panel: &PlotPanelState| {
            let state = panel.curve_manager_selection.as_ref().unwrap();
            let id = |curve: &DisplaySeries| egui::Id::new(&curve.key).value();
            let current = curves.iter().position(|curve| Some(id(curve)) == state.current(&available));
            let selected: Vec<_> = curves.iter().enumerate()
                .filter(|(_, curve)| state.selected().contains(&id(curve)))
                .map(|(index, _)| index).collect();
            (current, selected)
        };
        paint(&mut panel, Some(egui::Key::PageDown), normal);
        assert_eq!(observe(&panel), (Some(7), vec![7]));
        paint(&mut panel, Some(egui::Key::PageDown), shift);
        assert_eq!(observe(&panel), (Some(15), vec![7, 12, 13, 14, 15]));
        let manager = paint(&mut panel, None, normal);
        let header = shape_label(&manager, "曲线").unwrap();
        let focused = curve_manager_row_label(&manager, "curve-15");
        let close = shape_label(&manager, "关闭").unwrap();
        assert!(header.y < focused.y && focused.y < close.y);
        paint(&mut panel, Some(egui::Key::PageUp), control);
        assert_eq!(observe(&panel), (Some(7), vec![7, 12, 13, 14, 15]));
    }

    #[test]
    fn deleting_a_plot_curve_keeps_the_source_and_drops_only_its_annotation() {
        let snapshot = interaction_snapshot();
        let mut panel = PlotPanelState::new("delete_curve", "Time", TraceKind::Time);
        panel.allow_curve_removal = true;
        panel.annotations = vec![
            Annotation { curve_key: Some("ws#1".into()), x: 1., y: 1., ..Default::default() },
            Annotation { curve_key: Some("ws#2".into()), x: 1., y: 3., ..Default::default() },
            Annotation { x: 0., y: 0., ..Default::default() },
        ];
        panel.selected_curve = Some("ws#2".into());
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let selected = panel.selected_curve(&series.0).unwrap();
        panel.remove_curve(selected, &series.0);
        assert_eq!(panel.selected_curve.as_deref(), Some("ws#1"));
        assert_eq!(panel.annotations.len(), 2);
        assert_eq!(panel.annotations[0].curve_key.as_deref(), Some("ws#1"));
        assert!(panel.annotations[1].curve_key.is_none());
        assert_eq!(snapshot.workspace.curves.len(), 2);

        panel.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        let detached_handle = &panel.detached[0];
        let mut detached = detached_handle.lock().unwrap();
        assert!(detached.panel.allow_curve_removal);
        let visible = detached.panel.series(&snapshot, PlotSlot::Upper, &[], false);
        detached.panel.remove_curve(&visible.0[0], &visible.0);
        assert!(detached.panel.series(&snapshot, PlotSlot::Upper, &[], false).0.is_empty());
        drop(detached);

        let mut display = vna_formats::project::Display::default();
        panel.save_styles(&mut display.views[0]);
        display.views[0].annotations = panel.annotations.clone();
        let restored: vna_formats::project::Display =
            serde_json::from_slice(&serde_json::to_vec(&display).unwrap()).unwrap();
        restored.validate().unwrap();
        let mut reopened = PlotPanelState::new("reopened", "Time", TraceKind::Time);
        reopened.restore_styles(&restored.views[0], false);
        let visible = reopened.series(&snapshot, PlotSlot::Upper, &[], false);
        let mut csv = Vec::new();
        write_series_csv(&mut csv, &visible.0, &reopened.styles, "s", None, std::iter::empty()).unwrap();
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.contains("Reference [V]_y") && !csv.contains("Response"));

        reopened.before_replot(false, false).unwrap();
        assert_eq!(reopened.series(&snapshot, PlotSlot::Upper, &[], false).0.len(), 2);
    }

    #[test]
    fn analysis_auto_scale_matches_original_padding_and_hides_empty_title() {
        let ctx = egui::Context::default();
        let snapshot = interaction_snapshot();
        let mut panel = PlotPanelState::new("analysis-auto-range", "Time", TraceKind::Time);
        let paint = |panel: &mut PlotPanelState| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        350., None, &mut None, false, PlotChrome::DetachedAnalysis);
                });
            }).shapes
        };
        let check_bounds = |panel: &PlotPanelState, expected: [[f64; 2]; 2]| {
            for (actual, expected) in panel.last_bounds.unwrap().into_iter().zip(expected) {
                for (actual, expected) in actual.unwrap().into_iter().zip(expected) {
                    assert!((actual - expected).abs() < 1e-7, "{actual} differs from {expected}");
                }
            }
        };
        assert!(shape_label(&paint(&mut panel), "Time").is_some());
        check_bounds(&panel, [[-0.08, 2.08], [-0.24, 3.24]]);
        panel.restore_ranges([Some([0.25, 1.5]), None]);
        paint(&mut panel);
        check_bounds(&panel, [[0.25, 1.5], [-0.24, 3.24]]);

        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        panel.remove_curve(&series.0[1], &series.0);
        panel.restore_ranges([None; 2]);
        paint(&mut panel);
        check_bounds(&panel, [[-0.08, 2.08], [-0.08, 1.08]]);
        panel.remove_curve(&series.0[0], &series.0);
        assert!(shape_label(&paint(&mut panel), "Time").is_none());
        assert_eq!(snapshot.workspace.curves.len(), 2);
    }

    #[test]
    fn diagnostic_subplot_labels_fit_between_title_and_plot_in_a_compact_window() {
        let palette = Palette::of(false);
        let ctx = egui::Context::default();
        let snapshot = Snapshot::default();
        let mut panel = PlotPanelState::new("diagnostic-subplots", "Time", TraceKind::Time);
        let long_label = "a".repeat(200);
        let labels = ["IDE.txt | X_PROX", "IDE-repeat.txt | Y_ACC", long_label.as_str()];
        let curves = labels.into_iter().map(|label| DisplaySeries {
            key: String::new(), label: label.into(), x: vec![1., 2.], y: vec![2., 4.],
            palette_slot: None,
            color: palette.accent, width: 1., stroke: StrokeKind::Solid, is_reference: false,
        }).collect();
        panel.set_diagnostic_series(curves, ["Samples".into(), "Value".into()], "IDE".into(),
            [false; 2], true, false, false).unwrap();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400., 300.))),
            ..Default::default()
        };
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
            .native_pixels_per_point = Some(1.5);
        let shapes = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[], palette,
                    260., None, &mut None, false, PlotChrome::Diagnostic);
            });
        }).shapes;
        let title = shape_label(&shapes, "Subplots").unwrap();
        for label in &labels[..2] {
            let tick = shape_label(&shapes, label).unwrap();
            assert!(tick.x >= title.x + 18., "{label} overlaps the vertical title");
        }
        assert!(shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(text) if text.pos.x < title.x + 150.
                && text.galley.job.text.starts_with("aaaa")
                && text.galley.job.text.ends_with('\u{2026}'))));
    }

    #[test]
    fn diagnostic_window_autoscales_constant_phase_from_full_resolution_data() {
        let palette = Palette::of(false);
        let snapshot = Snapshot::default();
        let x: Vec<_> = (1..=1023).map(|bin| f64::from(bin) / 4.).collect();
        let curve = DisplaySeries {
            key: "sdm-phase".into(), label: "Response / Excitation".into(),
            palette_slot: None,
            y: vec![45.; x.len()], x,
            color: palette.accent, width: 1., stroke: StrokeKind::Solid, is_reference: false,
        };
        let mut source = PlotPanelState::new("sdm-phase-main", "Phase", TraceKind::Frf);
        source.set_diagnostic_series(vec![curve], ["Hz".into(), "deg".into()], "Phase".into(),
            [true, false], false, false, false).unwrap();
        source.restore_ranges([None, Some([-187.2, 187.2])]);
        source.open_diagnostic_window(false);
        assert_eq!(source.detached[0].lock().unwrap().panel.ranges(), [None, Some([-187.2, 187.2])]);
        for [width, height] in [[960, 600], [1366, 768]] {
            let context = egui::Context::default();
            context.set_pixels_per_point(2.);
            let frame = |panel: &mut PlotPanelState, chrome| {
                let _ = context.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO,
                        egui::vec2(width as f32, height as f32))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], palette,
                            400., None, &mut None, false, chrome);
                    });
                });
            };
            source.restore_ranges([None, Some([-187.2, 187.2])]);
            frame(&mut source, PlotChrome::Diagnostic);
            assert_eq!(source.last_bounds.unwrap()[1], Some([-187.2, 187.2]));
            let mut window = source.detached[0].lock().unwrap();
            window.panel.restore_ranges([None, Some([-187.2, 187.2])]);
            frame(&mut window.panel, PlotChrome::DetachedDiagnostic);
            assert_eq!(window.panel.last_bounds.unwrap()[1], Some([-187.2, 187.2]));
            window.panel.restore_ranges([None; 2]);
            frame(&mut window.panel, PlotChrome::DetachedDiagnostic);
            let [[x0, x1], [y0, y1]] = window.panel.last_bounds.unwrap().map(Option::unwrap);
            println!("diagnostic_phase_{width}x{height}={x0:.9},{x1:.9},{y0:.9},{y1:.9}");
            for (actual, expected) in [(x0, -0.7224550166764488), (x1, 2.528210667732684),
                (y0, 42.39), (y1, 47.61)]
            {
                assert!((actual - expected).abs() < 1e-9, "{actual} differs from Qt {expected}");
            }
        }
    }

    #[test]
    fn plot_layers_keep_markers_cursor_and_annotations_above_the_legend() {
        let snapshot = interaction_snapshot();
        let palette = Palette::of(false);
        for chrome in [PlotChrome::LeftAxisSidebar, PlotChrome::AnalysisHeaderBar] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("annotation_layer", "Time", TraceKind::Time);
            panel.inline_legend = false;
            panel.tracking = true;
            panel.cursor = Some(1.);
            panel.marker_a = Some([1., 2.]);
            panel.restore_ranges([Some([0., 3.]), Some([0., 5.])]);
            panel.annotations.push(Annotation { name: "layer-test".into(), x: 1., y: 2., ..Default::default() });
            let paint = |panel: &mut PlotPanelState| {
                ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], palette,
                            350., None, &mut None, false, chrome);
                    });
                }).shapes
            };
            paint(&mut panel);
            let shapes = paint(&mut panel);
            let legend = shapes.iter().position(|shape| matches!(&shape.shape,
                egui::Shape::Rect(rect) if rect.fill == palette.legend_bg)).unwrap();
            let cursor_col = Color32::from_rgba_unmultiplied(
                palette.accent.r(), palette.accent.g(), palette.accent.b(), 180,
            );
            let cursor = shapes.iter().position(|shape| matches!(&shape.shape,
                egui::Shape::LineSegment { stroke, .. } if *stroke == egui::Stroke::new(1.2, cursor_col))).unwrap();
            let marker = shapes.iter().position(|shape| matches!(&shape.shape,
                egui::Shape::Path(path) if path.stroke == egui::Stroke::new(1.2, Color32::from_rgb(201, 133, 31)))).unwrap();
            let annotation = shapes.iter().position(|shape| matches!(&shape.shape,
                egui::Shape::Text(text) if text.galley.job.text.contains("layer-test"))).unwrap();
            assert!(legend < marker && marker < cursor && cursor < annotation, "{chrome:?}");
            if chrome == PlotChrome::LeftAxisSidebar {
                assert!(shape_label(&shapes, "标记 A").is_none());
            }
        }
    }

    #[test]
    fn host_log_readouts_match_qt() {
        fn readout(shapes: &[egui::epaint::ClippedShape]) -> Option<&str> {
            fn find(shape: &egui::Shape) -> Option<&str> {
                match shape {
                    egui::Shape::Text(text) if text.galley.job.text.starts_with("X ")
                        && text.galley.job.text.contains("\nY ") => Some(&text.galley.job.text),
                    egui::Shape::Vec(shapes) => shapes.iter().find_map(find),
                    _ => None,
                }
            }
            shapes.iter().find_map(|shape| find(&shape.shape))
        }

        let requested = std::env::var("VNA_HOST_LOG_TIP_CASE").ok();
        let wide = std::env::var_os("VNA_HOST_LOG_TIP_WIDE").is_some();
        let size = if wide { egui::vec2(1366., 768.) } else { egui::vec2(960., 600.) };
        for row in include_str!("../../../docs/parity-evidence/host-log-data-tip/cases.jsonl").lines() {
            let record: serde_json::Value = serde_json::from_str(row).unwrap();
            let case = record["args"][0].as_u64().unwrap();
            let function = record["fn"].as_str().unwrap();
            let key = format!("{function}_{case}");
            if requested.as_ref().is_some_and(|value| *value != key) { continue; }
            let cursor = function == "host_log_cursor";
            let step = case % 5;
            let mut snapshot = Snapshot::default();
            let document = Arc::make_mut(&mut snapshot.workspace);
            let mut curves = Vec::new();
            for (name, times, values) in [
                ("first", ["", "08:00:02", "08:00:03", "08:00:04", ""],
                    [Some(1.), None, Some(3.125), Some(4.)]),
                ("second", ["", "09:00:02", "09:00:03", "09:00:04", "09:00:05"],
                    [Some(101.), Some(102.), Some(103.), Some(104.)]),
            ] {
                if name == "second" && case == 9 { break; }
                document.log_sources.insert(name.into(), vna_core::logs::Source {
                    file_name: format!("{name}.csv"), headers: vec!["Value".into()], groups: vec![],
                    raw_time_text: times.map(String::from).to_vec(), rows: 5, sample_axis: true,
                });
                curves.push(vna_ui::host_logs::Curve {
                    data: Arc::new(WorkspaceCurve {
                        id: curves.len() as u64 + 1, name: name.into(), trace: TraceKind::Time, unit: String::new(),
                        data: CurveData::Real { x: vec![2., 3., 4., 5.], y: values.to_vec() },
                        provenance: Default::default(), nonpositive_clipped: false,
                    }),
                    selection: Arc::new((name.into(), vna_core::logs::Options {
                        start: 2, ..Default::default()
                    })),
                });
            }
            snapshot.log_page = Some(Arc::new(vna_ui::host_logs::Plot { curves, files: vec![] }));
            let mut panel = PlotPanelState::host_log();
            panel.log_subplots = case >= 5;
            panel.appearance.legend_size = LegendSize::Hidden;
            if case == 4 {
                panel.styles.entry("1".into()).or_default().hidden = true;
            }
            if cursor {
                panel.set_tracking(false);
            } else {
                panel.toggle_data_tips(true);
            }
            let y_max = if panel.log_subplots { 2.5 } else { 110. };
            panel.change_view([Some([1., 6.]), Some([0., y_max])]);
            let series = collect_series(&snapshot, &panel, PlotSlot::Upper, &[], false).0;
            let ctx = egui::Context::default();
            let transform = std::cell::Cell::new(None);
            let paint = |panel: &mut PlotPanelState, events| {
                let mut input = egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
                    Some(if wide { 2. } else { 1. });
                ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let plot_id = ui.id().with("child").with(egui::Id::new(panel.id));
                        panel.render_log_page_plot(ui, &snapshot, Palette::of(false), 520., &mut None);
                        transform.set(egui_plot::PlotMemory::load(ctx, plot_id).map(|memory| memory.transform()));
                    });
                }).shapes
            };
            let locate = |x, y| {
                transform.get().expect("rendered plot transform").position_from_point(&PlotPoint::new(x, y))
            };
            let visible_y = |curve: usize, index| {
                series[curve].y.iter().copied().filter(|y| y.is_finite()).nth(index).unwrap()
            };
            paint(&mut panel, vec![]);
            assert!(readout(&paint(&mut panel, vec![])).is_none());
            let (curve, x, index) = match step {
                2 => (1, 2., 0),
                3 => (0, 3., 1),
                _ => (0, 2., 0),
            };
            let primary = egui::PointerButton::Primary;
            let click = locate(x, visible_y(curve, index));
            let hover = paint(&mut panel, vec![egui::Event::PointerMoved(click)]);
            assert!(readout(&hover).is_none());
            paint(&mut panel, vec![pointer_button(click, true, primary)]);
            let shapes = paint(&mut panel, vec![pointer_button(click, false, primary)]);
            if cursor {
                assert!(panel.tracking && panel.cursor.is_some(), "{key}");
                let [r, g, b, _] = Palette::of(false).plot_bg.to_array();
                let colors = analysis_readout::Colors::cursor([r, g, b]);
                let line_col = Color32::from_rgba_unmultiplied(colors.line[0], colors.line[1], colors.line[2], 180);
                let line_stroke = egui::Stroke::new(1.2, line_col);
                assert_eq!(shapes.iter().filter(|shape| matches!(
                    &shape.shape, egui::Shape::LineSegment { stroke: actual, .. } if *actual == line_stroke
                )).count(), 1, "{key}");
                assert!(shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Circle(circle) if (circle.radius - 3.0).abs() < 0.01 && (circle.stroke.width - 1.7).abs() < 0.01
                )), "{key}: expected target pin");
            } else {
                assert_eq!(panel.annotations.len(), 1, "{key}");
            }
            let mut labels = vec![readout(&shapes).expect("initial readout").to_owned()];
            if matches!(step, 1 | 2 | 4) {
                panel.change_view([Some([1.5, 5.5]), Some([0., y_max])]);
                paint(&mut panel, vec![]);
                let origin = if cursor {
                    let x = panel.cursor.unwrap();
                    locate(x, panel.cursor_y(&series, XAxisUnit::Native, x).unwrap())
                } else {
                    let tip = &panel.annotations[0];
                    locate(tip.x, tip.y)
                };
                let target = match step {
                    1 => locate(5., visible_y(1, 3)),
                    _ => locate(4., visible_y(0, 1)),
                };
                paint(&mut panel, vec![egui::Event::PointerMoved(origin), pointer_button(origin, true, primary)]);
                let during_drag = paint(&mut panel, vec![egui::Event::PointerMoved(target)]);
                let shapes = paint(&mut panel, vec![pointer_button(target, false, primary)]);
                let label = readout(&shapes).expect("readout after drag").to_owned();
                assert_eq!(readout(&during_drag), Some(label.as_str()), "{key}");
                labels.push(label);
                if cursor && step == 1 {
                    let shapes = paint(&mut panel, vec![
                        egui::Event::PointerMoved(target),
                        pointer_button(target, true, primary),
                        egui::Event::PointerMoved(origin),
                        pointer_button(origin, false, primary),
                    ]);
                    assert_eq!(readout(&shapes), Some(labels[0].as_str()), "{key}: same-frame drag");
                    paint(&mut panel, vec![pointer_button(origin, true, primary)]);
                    let shapes = paint(&mut panel, vec![
                        egui::Event::PointerMoved(target),
                        pointer_button(target, false, primary),
                    ]);
                    assert_eq!(readout(&shapes), Some(labels[1].as_str()), "{key}: move and release together");
                }
            }
            if cursor {
                panel.set_tracking(false);
                assert!(readout(&paint(&mut panel, vec![])).is_none(), "{key}");
            }
            let result = serde_json::to_string(&labels).unwrap();
            println!("{key}={result}");
            assert_eq!(result, record["ok"].as_str().unwrap(), "{key}");
        }
    }

    #[test]
    fn dense_host_log_cursor_and_annotation_use_the_same_original_sample_in_both_windows() {
        let mut y = vec![Some(0.); 70_000];
        y[34_999] = None;
        y[35_001..35_004].copy_from_slice(&[Some(4.), Some(-1.), Some(-4.)]);
        let mut snapshot = Snapshot::default();
        snapshot.log_page = Some(Arc::new(vna_ui::host_logs::Plot {
            curves: vec![vna_ui::host_logs::Curve {
                data: Arc::new(WorkspaceCurve {
                    id: 1, name: "sensor".into(), trace: TraceKind::Time, unit: "V".into(),
                    data: CurveData::Real { x: (0..70_000).map(f64::from).collect(), y },
                    provenance: Default::default(), nonpositive_clipped: false,
                }),
                selection: Arc::new(("sensor".into(), Default::default())),
            }],
            files: vec![],
        }));
        for (chrome, width) in [(PlotChrome::Diagnostic, 960.), (PlotChrome::DetachedDiagnostic, 740.)] {
            let mut panel = PlotPanelState::host_log();
            panel.x_unit = XAxisUnit::Milliseconds;
            panel.appearance.legend_size = LegendSize::Hidden;
            panel.styles.entry("0".into()).or_default().color = Some(Color32::BLUE);
            panel.restore_ranges([Some([35_000., 35_008.]), Some([-5., 5.])]);
            let ctx = egui::Context::default();
            let time = std::cell::Cell::new(0.0);
            let transform = std::cell::Cell::new(None);
            let paint = |panel: &mut PlotPanelState, events| {
                time.set(time.get() + 0.5);
                ctx.run(egui::RawInput {
                    events,
                    time: Some(time.get()),
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let id = ui.id().with("child").with(egui::Id::new(panel.id));
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                            520., None, &mut None, false, chrome);
                        transform.set(egui_plot::PlotMemory::load(ctx, id).map(|memory| memory.transform()));
                    });
                }).shapes
            };
            paint(&mut panel, vec![]);
            paint(&mut panel, vec![]);
            assert!(panel.raster_cache.is_some());
            let sample = transform.get().unwrap().position_from_point(&PlotPoint::new(35_002., -1.));
            let primary = egui::PointerButton::Primary;
            for data_tip in [false, true] {
                panel.toggle_data_tips(data_tip);
                paint(&mut panel, vec![egui::Event::PointerMoved(sample), pointer_button(sample, true, primary)]);
                let shapes = paint(&mut panel, vec![pointer_button(sample, false, primary)]);
                assert!(shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Circle(pin)
                    if pin.radius == 3. && pin.stroke.width == 1.7 && pin.center.distance(sample) < 0.1)));
                if data_tip {
                    assert_eq!((panel.annotations[0].x, panel.annotations[0].y), (35_002., -1.));
                } else {
                    assert_eq!(panel.cursor, Some(35_002.));
                    assert_eq!(panel.cursor_sample, Some(("0".into(), 35_002)));
                }
            }
            if chrome == PlotChrome::Diagnostic {
                let mut export = panel.for_image_export(None);
                let (_, pixels) = image::render_high_res(egui::vec2(width, 600.), false, |ui| {
                    render_plot(ui, &mut export, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        520., None, &mut None, false, chrome);
                }).unwrap();
                assert!(pixels.chunks_exact(4).filter(|pixel| pixel[0].saturating_sub(pixel[2]) > 100).count() > 1_000);
            }
        }
    }

    #[test]
    fn host_log_readout_fits_near_plot_edges_at_both_window_sizes() {
        let size = egui::vec2(145., 48.);
        for width in [340., 746.] {
            let frame = egui::Rect::from_min_size(egui::pos2(612., 130.), egui::vec2(width, 385.));
            for origin in [frame.left_top() - egui::vec2(12., 4.), frame.right_bottom() - egui::vec2(104., 20.)] {
                let rect = egui::Rect::from_min_size(readout_inside_frame(origin, size, frame), size);
                assert!(frame.contains_rect(rect));
            }
        }
    }

    #[test]
    fn annotation_drag_moves_anchor_and_label_independently() {
        let snapshot = interaction_snapshot();
        let mut panel = PlotPanelState::new("annotation_drag", "Time", TraceKind::Time);
        panel.x_unit = XAxisUnit::Milliseconds;
        panel.annotations.push(Annotation { x: 1., y: 1., ..Default::default() });
        let ctx = egui::Context::default();
        let primary = egui::PointerButton::Primary;
        let transform = PlotTransform::new(
            egui::Rect::from_min_max(egui::pos2(20., 20.), egui::pos2(700., 400.)),
            PlotBounds::from_min_max([-100., -1.], [2100., 4.]), false, false,
        );
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_annotations(ui, panel, &snapshot, false, &series.0, &transform, XAxisUnit::Milliseconds, [false, false], Palette::of(false), None, None, None, None, None);
                });
            }).shapes
        };
        paint(&mut panel, vec![]);
        let original = transform.position_from_point(&PlotPoint::new(1000., 1.));
        let target = transform.position_from_point(&PlotPoint::new(2000., 2.));
        paint(&mut panel, vec![egui::Event::PointerMoved(original), pointer_button(original, true, primary)]);
        paint(&mut panel, vec![egui::Event::PointerMoved(target)]);
        paint(&mut panel, vec![pointer_button(target, false, primary)]);
        assert_eq!((panel.annotations[0].x, panel.annotations[0].y), (2., 2.));
        let rendered = paint(&mut panel, vec![]);
        let text = annotation_text(&panel.annotations[0], XAxisUnit::Milliseconds);
        let label = shape_label(&rendered, &text).unwrap();
        let moved = label + egui::vec2(-50., -35.);
        paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, primary)]);
        paint(&mut panel, vec![egui::Event::PointerMoved(moved)]);
        paint(&mut panel, vec![pointer_button(moved, false, primary)]);
        assert_eq!((panel.annotations[0].x, panel.annotations[0].y), (2., 2.));
        assert!(panel.annotations[0].label_offset.is_some());
        let stored = serde_json::to_string(&panel.annotations[0]).unwrap();
        let restored: Annotation = serde_json::from_str(&stored).unwrap();
        assert_eq!(restored.label_offset, panel.annotations[0].label_offset);
        assert_eq!(restored.curve_key.as_deref(), Some("ws#2"));
        let legacy: Annotation = serde_json::from_str(r#"{"name":"probe","x":1,"y":6}"#).unwrap();
        assert_eq!(legacy.label_offset, None);
        assert_eq!(legacy.curve_key, None);
        assert_eq!(legacy.label_quadrant, None);
    }

    #[test]
    fn analysis_annotation_label_moves_between_quadrants_and_reopens() {
        let snapshot = interaction_snapshot();
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("analysis-label", "Time", TraceKind::Time);
        panel.share_analysis_interaction(&AnalysisPlotMode::default());
        panel.annotations.push(Annotation { x: 1., y: 1., ..Default::default() });
        let transform = PlotTransform::new(
            egui::Rect::from_min_max(egui::pos2(20., 20.), egui::pos2(700., 400.)),
            PlotBounds::from_min_max([-1., -2.], [3., 4.]), false, false,
        );
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_annotations(ui, panel, &snapshot, false, &series.0, &transform, XAxisUnit::Native, [false; 2], Palette::of(false), None, None, None, None, None);
                });
            }).shapes
        };
        paint(&mut panel, vec![]);
        let initial = paint(&mut panel, vec![]);
        let label = shape_label(&initial, "X 1\nY 1").unwrap();
        let point = transform.position_from_point(&PlotPoint::new(1., 1.));
        let target = point + egui::vec2(-80., 50.);
        let primary = egui::PointerButton::Primary;
        paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, primary)]);
        paint(&mut panel, vec![egui::Event::PointerMoved(target)]);
        paint(&mut panel, vec![pointer_button(target, false, primary)]);
        assert_eq!(panel.annotations[0].label_quadrant, Some([false, false]));
        assert_eq!(panel.annotations[0].label_offset, None);
        assert_eq!((panel.annotations[0].x, panel.annotations[0].y), (1., 1.));
        let json = serde_json::to_vec(&panel.annotations).unwrap();
        panel.annotations = serde_json::from_slice(&json).unwrap();
        let restored = paint(&mut panel, vec![]);
        let label = shape_label(&restored, "X 1\nY 1").unwrap();
        assert!(label.x < point.x && label.y > point.y);
    }

    #[test]
    fn plot_interpolation_recomputes_from_source_and_clear_keeps_workspace_data() {
        let mut snapshot = Snapshot::default();
        Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
            id: 1, name: "Time".into(), trace: TraceKind::Time, unit: "V".into(),
            data: CurveData::Real { x: vec![0., 1., 2.], y: vec![Some(0.), Some(1.), Some(0.)] },
            provenance: Default::default(), nonpositive_clipped: false,
        });
        snapshot.workspace_upper.push(1);
        let mut panel = PlotPanelState::new("resample_test", "Time", TraceKind::Time);
        panel.x_unit = XAxisUnit::Milliseconds;
        let original = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let grid = PlotGrid::TimePoints { count: 5, duration_s: 2. };
        assert_eq!(panel.apply_interpolation(&original.0, grid).unwrap(), 1);
        let resampled = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(resampled.0[0].x, [0., 500., 1000., 1500., 2000.]);
        assert_eq!(resampled.0[0].y, [0., 0.5, 1., 0.5, 0.]);
        assert_eq!(snapshot.workspace.curves[0].data.axis(), &[0., 1., 2.]);

        let coarse = PlotGrid::TimePoints { count: 2, duration_s: 2. };
        assert_eq!(panel.apply_interpolation(&resampled.0, coarse).unwrap(), 1);
        let resampled = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(panel.apply_interpolation(&resampled.0, grid).unwrap(), 1);
        let twice = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(twice.0[0].y, [0.; 5]);

        let mut display = vna_formats::project::Display::default();
        panel.save_interpolation(&mut display.views[0]);
        let restored: vna_formats::project::Display =
            serde_json::from_slice(&serde_json::to_vec(&display).unwrap()).unwrap();
        restored.validate().unwrap();
        let mut reopened = PlotPanelState::new("restored_interpolation", "Time", TraceKind::Time);
        reopened.restore_interpolation(&restored.views[0]);
        assert_eq!(reopened.series(&snapshot, PlotSlot::Upper, &[], false).0[0].y, [0.; 5]);

        let old_view = PlotView {
            interpolation: Some(grid),
            previous_interpolations: Some(Arc::new(vec![coarse])),
            ..Default::default()
        };
        reopened.restore_interpolation(&old_view);
        assert_eq!(reopened.series(&snapshot, PlotSlot::Upper, &[], false).0[0].y, [0.; 5]);

        panel.reset_curve_view();
        assert_eq!(panel.series(&snapshot, PlotSlot::Upper, &[], false).0[0].x, original.0[0].x);
        panel.marker_a = Some([1000., 1.]);
        panel.clear_curves();
        assert!(panel.series(&snapshot, PlotSlot::Upper, &[], false).0.is_empty());
        assert!(panel.marker_a.is_none());
        panel.cleared = false;
        assert_eq!(panel.series(&snapshot, PlotSlot::Upper, &[], false).0[0].x, original.0[0].x);
    }

    #[test]
    fn held_interpolation_survives_replot_export_and_project_restore() {
        let snapshot = interaction_snapshot();
        let mut panel = PlotPanelState::new("held-interpolation", "Time", TraceKind::Time);
        panel.x_unit = XAxisUnit::Milliseconds;
        let original = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let coarse = PlotGrid::TimePoints { count: 2, duration_s: 2. };
        panel.apply_interpolation(&original.0, coarse).unwrap();
        panel.series(&snapshot, PlotSlot::Upper, &[], false);
        panel.before_replot(true, false).unwrap();
        let curves = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let labels: Vec<_> = curves.0.iter().map(|curve| curve.label.as_str()).collect();
        assert_eq!(labels, ["Reference [V]", "Response [V]", "Reference [V]#2", "Response [V]#2"]);
        assert_eq!(curves.0[0].x, [0., 2000.]);
        assert_eq!(curves.0[2].x, [0., 1000., 2000.]);
        let fine = PlotGrid::TimePoints { count: 5, duration_s: 2. };
        assert_eq!(panel.apply_interpolation(&curves.0, fine).unwrap(), 4);
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(series.0[0].y, [0.; 5]);
        assert_eq!(series.0[2].y, [0., 0.5, 1., 0.5, 0.]);
        let mut csv = Vec::new();
        vna_formats::processing_export::write_paired_plot(
            &mut csv, "Time", "time", false, panel.axis_unit(), panel.paired_export_curves(&series.0),
        ).unwrap();
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.lines().any(|line| line.starts_with("0.5,0,0.5,2,0.5,0.5,0.5,2.5")));

        panel.before_replot(true, false).unwrap();
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(series.0[0].x.len(), 5);
        assert_eq!(series.0[2].x.len(), 5);
        assert_eq!(series.0[4].x.len(), 3);
        assert_eq!(series.0[4].label, "Reference [V]#3");

        let mut view = vna_formats::project::Display::default();
        view.views[0].held_curves.clone_from(&panel.held_curves);
        let saved: vna_formats::project::Display =
            serde_json::from_slice(&serde_json::to_vec(&view).unwrap()).unwrap();
        saved.validate().unwrap();
        let mut reopened = PlotPanelState::new("restored-held-interpolation", "Time", TraceKind::Time);
        reopened.held_curves.clone_from(&saved.views[0].held_curves);
        let series = reopened.series(&Snapshot::default(), PlotSlot::Upper, &[], false);
        assert_eq!(series.0[0].x, [0., 0.5, 1., 1.5, 2.]);
        assert_eq!(series.0[2].y, [0., 0.5, 1., 0.5, 0.]);
        reopened.open_interpolation(&series.0);
        assert_eq!(reopened.interpolation_draft, Some(PlotGrid::TimeStep { step_s: 0.5, duration_s: 2. }));
        assert_eq!(reopened.apply_interpolation(&series.0, coarse).unwrap(), 4);
        assert!(reopened.last_interpolation().is_none());
        assert_eq!(reopened.held_curves[2].x, [0., 2.]);
    }

    #[test]
    fn displayed_interpolation_sorts_points_and_reconstructs_gaps_like_the_original() {
        let panel = PlotPanelState::new("interpolate-missing", "Time", TraceKind::Time);
        let series = DisplaySeries {
            key: "measurement".into(),
            palette_slot: None,
            label: "Measurement".into(),
            x: vec![2., 0., 3., 1., 1., 4.],
            y: vec![4., 0., f64::NAN, 2., 9., 8.],
            color: Color32::WHITE,
            stroke: StrokeKind::Solid,
            width: 1.,
            is_reference: false,
        };
        let grid = PlotGrid::TimeStep { step_s: 1., duration_s: 5. };
        let (x, y) = panel.interpolate_curve(&series, grid, false).unwrap();
        assert_eq!(x, [0., 1., 2., 3., 4., 5.]);
        assert_eq!(y, [0., 2., 4., 6., 8., 8.]);
        assert!(series.y[2].is_nan());
    }

    #[test]
    fn analysis_exports_roundtrip_using_the_original_import_rules() {
        use std::sync::atomic::AtomicBool;
        use vna_formats::external_import::{self, AnalysisKind, Options};

        let directory = std::env::temp_dir().join(format!("vna-plot-roundtrip-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let snapshot = Snapshot::default();
        let options = Options { analysis_kind: Some(AnalysisKind::Auto), ..Default::default() };
        let cancel = AtomicBool::new(false);
        for (index, (trace, mode, logs, x, y)) in [
            (TraceKind::Frf, ValueMode::Db, [true, false], [0., 10., 100., 1000.], [-20., 0., f64::NAN, 20.]),
            (TraceKind::Psd, ValueMode::Power, [false, true], [0., 10., 100., 1000.], [1., 4., 9., 16.]),
            (TraceKind::Time, ValueMode::Real, [false, false], [0., 0.1, 0.2, 0.3], [-1., 2., 0., 3.]),
        ].into_iter().enumerate() {
            let mut main = PlotPanelState::new("roundtrip", "Roundtrip", trace);
            main.value_mode = mode;
            [main.log_x, main.log_y] = logs;
            main.open_detached(&snapshot, PlotSlot::Lower, &[], None);
            let detached = main.detached[0].lock().unwrap();
            let curves: Vec<_> = (0..2).map(|curve| DisplaySeries {
                key: curve.to_string(), label: "Response".into(), x: x.to_vec(), y: y.to_vec(),
                color: Color32::WHITE, palette_slot: None, stroke: StrokeKind::Solid, width: 1., is_reference: false,
            }).collect();
            for (panel, extension) in [(&main, "csv"), (&detached.panel, "dat")] {
                let path = directory.join(format!("plot-{index}.{extension}"));
                let kind = panel.analysis_export_kind(&snapshot, PlotSlot::Lower).unwrap();
                panel.write_analysis_plot(&path, &curves, kind).unwrap();
                let text = std::fs::read_to_string(&path).unwrap();
                assert!(!text.contains("# log_x=") && !text.contains("# log_y="));
                let imported = external_import::load(&path, &options, &cancel).unwrap();
                assert_eq!(imported.curves.len(), 2);
                for curve in imported.curves {
                    assert_eq!(curve.trace, trace);
                    let (axis, values): (&[f64], &[f64]) = match trace {
                        TraceKind::Frf => (&[10., 1000.], &[0., 20.]),
                        TraceKind::Psd => (&x[1..], &y[1..]),
                        _ => (&x, &y),
                    };
                    assert_eq!(curve.data.axis(), axis);
                    let rendered = vna_ui::plot_data::workspace_curve(&curve, &PowerDisplay { mode, ..Default::default() });
                    for (actual, expected) in rendered.y.into_iter().zip(values) {
                        assert!((actual - expected).abs() < 1e-10);
                    }
                    if trace == TraceKind::Frf {
                        assert!(!curve.has_transfer_phase());
                    }
                }
                std::fs::remove_file(path).unwrap();
            }
        }
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn frequency_interpolation_exports_the_displayed_grid_from_main_and_detached_windows() {
        let mut snapshot = Snapshot::default();
        let start = 1000_f64;
        let adjacent = f64::from_bits(start.to_bits() + 1);
        let source = WorkspaceCurve {
            id: 1,
            name: "Measured PSD".into(),
            trace: TraceKind::Psd,
            unit: "V^2/Hz".into(),
            data: CurveData::Real {
                x: vec![start, adjacent, 1001., 1002.],
                y: vec![Some(1.), Some(4.), None, Some(16.)],
            },
            provenance: Default::default(),
            nonpositive_clipped: false,
        };
        Arc::make_mut(&mut snapshot.workspace).curves.push(source.clone());
        snapshot.workspace_upper.push(source.id);
        let mut panel = PlotPanelState::new("psd-interpolation-export", "PSD", TraceKind::Psd);
        [panel.log_x, panel.log_y] = [true, true];
        let original = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        let grid = PlotGrid::Frequency { step_hz: 1. };
        assert_eq!(panel.apply_interpolation(&original.0, grid).unwrap(), 1);
        let path = std::env::temp_dir().join(format!("vna-interpolated-export-{}.csv", std::process::id()));
        let current = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        panel.write_analysis_plot(&path, &current.0, "psd").unwrap();
        panel.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        panel.clear_curves();
        let mut detached = panel.detached[0].lock().unwrap();
        let window = &mut *detached;
        let frozen = window.panel.series(&window.snapshot, PlotSlot::Upper, &[], false);
        let dat_path = path.with_extension("dat");
        window.panel.write_analysis_plot(&dat_path, &frozen.0, "psd").unwrap();
        let csv = std::fs::read_to_string(&path).unwrap();
        let dat = std::fs::read_to_string(&dat_path).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(dat_path).unwrap();
        assert!(csv.starts_with("\u{feff}# python_vna_plot_export=1\n# plot_kind=psd\n"));
        assert!(dat.starts_with("# python_vna_plot_export=1\n# plot_kind=psd\n"));
        assert_eq!(csv.lines().skip(3).collect::<Vec<_>>(), dat.lines().skip(3).collect::<Vec<_>>());
        let points: Vec<_> = csv.lines().skip(4).map(|line| {
            let (x, y) = line.split_once(',').unwrap();
            (x.parse::<f64>().unwrap(), y.parse::<f64>().unwrap())
        }).collect();
        assert_eq!(points.iter().map(|&(x, _)| x).collect::<Vec<_>>(), [1000., 1001., 1002.]);
        assert_eq!(points[0].1, 4.);
        assert!((points[1].1 - 8.002770298916184).abs() < 1e-12);
        assert!((points[2].1 - 16.).abs() < 1e-12);
        assert_eq!(snapshot.workspace.curves[0].data, source.data);
    }

    #[test]
    fn analysis_interpolation_opens_the_axis_specific_dialog_and_only_applies_on_confirm() {
        for (trace, x, fields, expected) in [
            (TraceKind::Time, vec![0., 1., 2., 8.], vec!["输出方式", "时间步长", "总时间", "数据点数"],
                PlotGrid::TimeStep { step_s: 1., duration_s: 8. }),
            (TraceKind::Psd, vec![0., 2., 4., 12.], vec!["频率分辨率"],
                PlotGrid::Frequency { step_hz: 5. }),
        ] {
            let mut snapshot = Snapshot::default();
            Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
                id: 1, name: "Signal".into(), trace, unit: "V".into(),
                data: CurveData::Real { x: x.clone(), y: vec![Some(1.); x.len()] },
                provenance: Default::default(), nonpositive_clipped: false,
            });
            snapshot.workspace_upper.push(1);
            let mut panel = PlotPanelState::new("interpolation_dialog_test", "Signal", trace);
            if trace == TraceKind::Time {
                panel.x_unit = XAxisUnit::Milliseconds;
            } else {
                panel.log_x = true;
            }
            let ctx = egui::Context::default();
            let paint = |panel: &mut PlotPanelState, events| {
                ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    events,
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                            350., None, &mut None, true, PlotChrome::AnalysisHeaderBar);
                    });
                }).shapes
            };
            let click = |panel: &mut PlotPanelState, point| {
                let primary = egui::PointerButton::Primary;
                paint(panel, vec![egui::Event::PointerMoved(point), pointer_button(point, true, primary)]);
                paint(panel, vec![pointer_button(point, false, primary)]);
                paint(panel, vec![])
            };
            let initial = paint(&mut panel, vec![]);
            let button = shape_label(&initial, "插值").unwrap();
            let dialog = click(&mut panel, button);
            for field in fields {
                assert!(shape_label(&dialog, field).is_some(), "{field}");
            }
            assert_eq!(panel.interpolation_draft, Some(expected));
            assert_eq!(panel.last_interpolation(), None);
            let cancel = shape_label(&dialog, "取消").unwrap();
            click(&mut panel, cancel);
            assert_eq!(panel.interpolation_draft, None);
            assert_eq!(panel.last_interpolation(), None);
            let dialog = click(&mut panel, button);
            let confirm = shape_label(&dialog, "确定").unwrap();
            let press = |key| egui::Event::Key {
                key, physical_key: Some(key), pressed: true,
                repeat: false, modifiers: egui::Modifiers::NONE,
            };
            if trace == TraceKind::Time {
                click(&mut panel, confirm);
            } else {
                paint(&mut panel, vec![press(egui::Key::Escape)]);
                assert!(panel.interpolation_draft.is_none());
                assert!(panel.last_interpolation().is_none());
                let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
                panel.open_interpolation(&series.0);
                paint(&mut panel, vec![press(egui::Key::Enter)]);
                assert_eq!(panel.interpolation_draft, Some(expected));
                assert!(panel.last_interpolation().is_none());
                paint(&mut panel, vec![]);
                paint(&mut panel, vec![press(egui::Key::Enter)]);
            }
            assert_eq!(panel.interpolation_draft, None);
            assert_eq!(panel.last_interpolation(), Some(expected));
            assert_eq!(snapshot.workspace.curves[0].data.axis(), x);

            if trace == TraceKind::Psd {
                panel.log_x = false;
                let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
                let error = panel.apply_interpolation(&series.0, expected).unwrap_err();
                assert!(error.to_string().contains("无法按 Hz 插值"));
                assert_eq!(panel.last_interpolation(), Some(expected));
                assert_eq!(panel.interpolation_steps.as_ref().unwrap().len(), 1);
            }
        }
    }

    #[test]
    fn interpolation_defaults_follow_the_workbench_and_survive_recipe_restore() {
        let shared = AnalysisPlotMode::default();
        let mut main = PlotPanelState::new("interpolation-default-main", "Time", TraceKind::Time);
        main.share_analysis_interaction(&shared);
        let mut detached = main.detached_copy(PlotSlot::Upper);
        let mut other = PlotPanelState::new("interpolation-default-other", "Time", TraceKind::Time);
        other.share_analysis_interaction(&AnalysisPlotMode::default());

        let ctx = egui::Context::default();
        let draw = |panel: &mut PlotPanelState, key: Option<egui::Key>| {
            let mut selected = None;
            let _ = ctx.run(egui::RawInput {
                events: key.into_iter().map(|key| egui::Event::Key {
                    key, physical_key: Some(key), pressed: true, repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }).collect(),
                ..Default::default()
            }, |ctx| {
                selected = panel.render_interpolation(ctx);
            });
            selected
        };
        let points = PlotGrid::TimePoints { count: 4, duration_s: 2. };
        detached.interpolation_draft = Some(points);
        assert_eq!(draw(&mut detached, Some(egui::Key::Escape)), None);
        assert_eq!(main.interpolation_defaults(), InterpolationDefaults::default());

        detached.interpolation_draft = Some(points);
        assert_eq!(draw(&mut detached, Some(egui::Key::Enter)), Some(points));
        let saved = main.interpolation_defaults();
        assert_eq!(saved.time_resolution_s, Some(2. / 3.));
        assert_eq!(saved.frequency_resolution_hz, None);
        assert_eq!(other.interpolation_defaults(), InterpolationDefaults::default());

        let restored = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
        other.restore_interpolation_defaults(restored);
        other.open_interpolation(&[]);
        assert_eq!(other.interpolation_draft, Some(PlotGrid::TimeStep {
            step_s: 2. / 3., duration_s: 1.,
        }));
        other.restore_interpolation_defaults(InterpolationDefaults {
            frequency_resolution_hz: Some(2.5), time_resolution_s: None,
        });
        assert_eq!(other.interpolation_defaults().step(true), saved.step(true));
        assert_eq!(other.interpolation_defaults().step(false), 2.5);
    }

    #[test]
    fn interpolation_keeps_active_trace_cursor_and_zoom_history_in_both_windows() {
        let snapshot = interaction_snapshot();
        let mut main = PlotPanelState::new("interpolation-cursor", "Time", TraceKind::Time);
        let mut detached = main.detached_copy(PlotSlot::Upper);
        for panel in [&mut main, &mut detached] {
            let first_zoom = [Some([0.5, 1.5]), Some([1., 4.])];
            let second_zoom = [Some([0.75, 1.25]), Some([2., 3.5])];
            panel.change_view(first_zoom);
            panel.change_view(second_zoom);
            panel.cursor = Some(1.);
            panel.cursor_sample = Some(("ws#2".into(), 1));
            panel.selected_curve = Some("ws#2".into());
            panel.annotations.push(Annotation { x: 1., y: 3., ..Default::default() });
            let original = panel.series(&snapshot, PlotSlot::Upper, &[], false);
            assert_eq!(panel.cursor_y(&original.0, panel.axis_unit(), 1.), Some(3.));

            let invalid = PlotGrid::TimeStep { step_s: 8., duration_s: 1. };
            assert!(panel.apply_interpolation(&original.0, invalid).is_err());
            assert_eq!(panel.ranges(), second_zoom);
            assert_eq!(panel.annotations.len(), 1);
            assert_eq!(panel.cursor_y(&original.0, panel.axis_unit(), 1.), Some(3.));

            let grid = PlotGrid::TimePoints { count: 2, duration_s: 2. };
            assert_eq!(panel.apply_interpolation(&original.0, grid).unwrap(), 2);
            let resampled = panel.series(&snapshot, PlotSlot::Upper, &[], false);
            assert_eq!(panel.selected_curve(&resampled.0).unwrap().key, "ws#2");
            assert_eq!(resampled.0[1].x, [0., 2.]);
            assert_eq!(panel.cursor, Some(1.));
            assert!(panel.cursor_y(&resampled.0, panel.axis_unit(), 1.).is_none());
            assert!(panel.annotations.is_empty());
            assert_eq!(panel.ranges(), [None; 2]);
            panel.restore_zoom();
            assert_eq!(panel.ranges(), first_zoom);
            panel.restore_cursor(None);
            assert!(panel.cursor_y(&resampled.0, panel.axis_unit(), 1.).is_none());
        }
    }

    #[test]
    fn frequency_interpolation_keeps_its_axis_mode_and_curve_selection_after_reopen() {
        let mut snapshot = Snapshot::default();
        for (id, name, last_y) in [(1, "A", 81.), (2, "B", 16.)] {
            Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
                id, name: name.into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
                data: CurveData::Real { x: vec![1., 16.], y: vec![Some(1.), Some(last_y)] },
                provenance: Default::default(), nonpositive_clipped: false,
            });
        }
        snapshot.workspace_upper = vec![1, 2];
        let mut panel = PlotPanelState::new("psd-interpolation", "PSD", TraceKind::Psd);
        panel.log_x = true;
        panel.log_y = true;
        let original = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        panel.style_for(&original.0[1]).hidden = true;
        let first = PlotGrid::Frequency { step_hz: 2. };
        assert_eq!(panel.apply_interpolation(&original.0, first).unwrap(), 1);
        let log = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(log.0[0].x[1], 4.);
        assert!((log.0[0].y[1] - 9.).abs() < 1e-12);

        panel.log_y = false;
        panel.style_for(&original.0[1]).hidden = false;
        let linear = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        assert_eq!(linear.0[0].y, log.0[0].y);
        assert_eq!(linear.0[1].x, original.0[1].x);
        assert_eq!(linear.0[1].y, original.0[1].y);

        let second = PlotGrid::Frequency { step_hz: 3. };
        assert_eq!(panel.apply_interpolation(&linear.0, second).unwrap(), 2);
        let expected = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        for (input, output) in linear.0.iter().zip(&expected.0) {
            let (x, y) = resample::interpolate_display(&input.x, &input.y, second, false).unwrap();
            assert_eq!(output.x, x);
            assert_eq!(output.y, y);
        }
        let mut display = vna_formats::project::Display::default();
        display.views[0].log_axes = [true, false];
        panel.save_interpolation(&mut display.views[0]);
        let restored: vna_formats::project::Display =
            serde_json::from_slice(&serde_json::to_vec(&display).unwrap()).unwrap();
        restored.validate().unwrap();
        let mut reopened = PlotPanelState::new("psd-interpolation-reopened", "PSD", TraceKind::Psd);
        [reopened.log_x, reopened.log_y] = restored.views[0].log_axes;
        reopened.restore_interpolation(&restored.views[0]);
        let actual = reopened.series(&snapshot, PlotSlot::Upper, &[], false);
        for (actual, expected) in actual.0.iter().zip(&expected.0) {
            assert_eq!(actual.x, expected.x);
            assert_eq!(actual.y, expected.y);
        }
        let mut export = Vec::new();
        reopened.write_csv(&snapshot, PlotSlot::Upper, &[], false, &mut export).unwrap();
        let csv = String::from_utf8(export).unwrap();
        assert!(csv.lines().any(|row| row.starts_with("3,")));
        assert_eq!(snapshot.workspace.curves[0].data.axis(), [1., 16.]);
    }

    #[test]
    fn time_interpolation_count_updates_the_displayed_step() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("linked_interpolation_fields");
        let mut draft = PlotGrid::TimePoints { count: 5, duration_s: 8. };
        let draw = |draft: &mut PlotGrid, events| {
            ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::Grid::new(id).show(ui, |ui| {
                        *draft = render_time_interpolation(ui, id, *draft);
                    });
                });
            })
        };
        draw(&mut draft, vec![]);
        let output = draw(&mut draft, vec![]);
        assert!(shape_label(&output.shapes, "2.000000000 s").is_some());
        let count = shape_label(&output.shapes, "5").unwrap();
        let primary = egui::PointerButton::Primary;
        draw(&mut draft, vec![egui::Event::PointerMoved(count), pointer_button(count, true, primary)]);
        draw(&mut draft, vec![pointer_button(count, false, primary)]);
        draw(&mut draft, vec![egui::Event::Text("9".into())]);
        assert_eq!(draft, PlotGrid::TimePoints { count: 9, duration_s: 8. });
        let output = draw(&mut draft, vec![]);
        assert!(shape_label(&output.shapes, "1.000000000 s").is_some());
        assert!(ctx.requested_repaint_last_frame());
    }

    #[test]
    fn acquisition_main_and_detached_plots_paint_the_original_axis_titles() {
        let mut snapshot = interaction_snapshot();
        snapshot.revision += 1;
        for (channel, unit) in snapshot.session.ai_channels.iter_mut()
            .zip(["N", "m/s^2", "mm/s", "m/s^2"]) {
            channel.engineering_unit = unit.into();
            channel.db_reference = 0.0000123456;
        }
        let mut upper = PlotPanelState::new_acquisition("axis_title_upper", "上图", TraceKind::Time);
        let lower = PlotPanelState::new_acquisition("axis_title_lower", "下图", TraceKind::Frf);
        let ctx = egui::Context::default();
        let paint = |panel: &mut PlotPanelState, state: &Snapshot, slot, chrome| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, state, slot, &[], Palette::of(false),
                        360., None, &mut None, false, chrome);
                });
            }).shapes
        };
        let main = PlotChrome::LeftAxisSidebar;
        let shapes = paint(&mut upper, &snapshot, PlotSlot::Upper, main);
        assert!(shape_label(&shapes, "Seconds").is_some());
        assert!(shape_label(&shapes, "N,m/s^2,mm/s").is_some());

        assert!(upper.open_acquisition_window(&lower, &snapshot, &[], false).is_some());
        let handle = Arc::clone(&upper.detached[0]);
        snapshot.session.ai_channels[1].engineering_unit = "V".into();
        let mut window = handle.lock().unwrap();
        let DetachedPlot { lower, snapshot: frozen, .. } = &mut *window;
        let detached = lower.as_mut().unwrap();
        detached.value_mode = ValueMode::Nyquist;
        let shapes = paint(detached, frozen, PlotSlot::Lower, PlotChrome::DetachedAcquisition);
        assert!(shape_label(&shapes, "real (m/s^2,mm/s)/N").is_some());
        assert!(shape_label(&shapes, "imag (m/s^2,mm/s)/N").is_some());

        let mut spectrum = PlotPanelState::new_acquisition("axis_title_spectrum", "下图", TraceKind::Autospectrum);
        spectrum.select_acquisition_mode(ValueMode::DbPerSqrtHz, false);
        let shapes = paint(&mut spectrum, frozen, PlotSlot::Lower, main);
        assert!(shape_label(&shapes, "dB/rt(Hz) (0dB=1.23456e-05 N,m/s^2,mm/s)").is_some());
        spectrum.appearance.show_axis_labels = false;
        let shapes = paint(&mut spectrum, frozen, PlotSlot::Lower, main);
        assert!(shape_label(&shapes, "Hertz").is_none());
        assert!(shape_label(&shapes, "dB/rt(Hz) (0dB=1.23456e-05 N,m/s^2,mm/s)").is_none());
    }

    #[test]
    fn acquisition_plot_combos_apply_original_modes_and_preserve_manual_x() {
        let ctx = egui::Context::default();
        let snapshot = Snapshot::default();
        let mut panel = PlotPanelState::new_acquisition("acq_combos", "Lower", TraceKind::Frf);
        assert_eq!(panel.value_mode, ValueMode::Db);
        assert_eq!(panel.log_axes(), [true, false]);
        let paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_acquisition_trace_combo(ui, panel, &snapshot, 160., true);
                    render_acquisition_mode_combo(ui, panel, 160.);
                });
            }).shapes
        };
        let click_at = |panel: &mut PlotPanelState, pos| {
            let button = egui::PointerButton::Primary;
            paint(panel, vec![egui::Event::PointerMoved(pos), pointer_button(pos, true, button)]);
            paint(panel, vec![pointer_button(pos, false, button)]);
        };
        let click = |panel: &mut PlotPanelState, label| {
            let shapes = paint(panel, vec![]);
            click_at(panel, shape_label(&shapes, label).unwrap_or_else(|| panic!("missing {label}")));
        };
        click(&mut panel, "xfer");
        let common = paint(&mut panel, vec![]);
        for option in acquisition_options::COMMON {
            assert!(shape_label(&common, option.label).is_some());
        }
        for label in ["PSD", "fft", "XY 李萨如"] {
            assert!(shape_label(&common, label).is_none());
        }
        click(&mut panel, "aspec");
        assert_eq!(panel.trace, TraceKind::Autospectrum);
        assert_eq!(panel.value_mode, ValueMode::PowerPerHz);
        assert_eq!(panel.log_axes(), [true, true]);

        panel.restore_ranges([Some([1., 2.]), Some([-8., -2.])]);
        click(&mut panel, "Log rms^2/Hz");
        let modes = paint(&mut panel, vec![]);
        for &(label, _, _) in acquisition_options::modes(TraceKind::Autospectrum) {
            assert!(shape_label(&modes, label).is_some(), "{label}");
        }
        click(&mut panel, "rms^2/Hz");
        assert_eq!(panel.value_mode, ValueMode::PowerPerHz);
        assert_eq!(panel.log_axes(), [true, false]);
        assert_eq!(panel.ranges(), [Some([1., 2.]), None]);
    }

    #[test]
    fn acquisition_cursor_mark_anchors_a_and_moves_b_without_changing_view() {
        let ctx = egui::Context::default();
        let mut snapshot = interaction_snapshot();
        snapshot.revision = 1;
        let mut panel = PlotPanelState::new("cursor_mark", "Upper", TraceKind::Time);
        let mut status = None;
        panel.toggle_cursor_mark(&Snapshot::default(), &[], false, &mut status);
        assert!(status.is_some() && !panel.cursor_mark_active());

        let before = [Some([-1., 3.]), Some([-3., 3.])];
        panel.restore_ranges(before);
        let paint = |panel: &mut PlotPanelState, events| {
            let _ = ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        360., None, &mut None, true, PlotChrome::LeftAxisSidebar);
                });
            });
            panel.painted_plot.unwrap().0
        };
        paint(&mut panel, vec![]);
        let rect = paint(&mut panel, vec![]);
        let at = rect.center();
        let click = |panel: &mut PlotPanelState, pos, pressed| {
            paint(panel, vec![egui::Event::PointerMoved(pos),
                pointer_button(pos, pressed, egui::PointerButton::Primary)]);
        };
        click(&mut panel, at, true);
        click(&mut panel, at, false);
        panel.toggle_cursor_mark(&snapshot, &[], false, &mut status);
        let anchor = panel.marker_a.unwrap();
        assert_eq!(anchor[0], 1.);
        assert_eq!(panel.marker_b, Some(anchor));

        let end = at + egui::vec2(rect.width() * 0.24, 0.);
        click(&mut panel, at, true);
        paint(&mut panel, vec![egui::Event::PointerMoved(end)]);
        click(&mut panel, end, false);
        assert_eq!(panel.marker_a, Some(anchor));
        assert_eq!(panel.marker_b.unwrap()[0], 2.);
        assert_eq!(panel.ranges(), before);

        panel.toggle_cursor_mark(&snapshot, &[], false, &mut status);
        assert_eq!([panel.marker_a, panel.marker_b], [None; 2]);
        assert_eq!(panel.cursor, Some(2.));
    }

    #[test]
    fn dragging_acquisition_marker_lines_keeps_the_cursor_and_selected_curve() {
        let ctx = egui::Context::default();
        let snapshot = interaction_snapshot();
        let mut panel = PlotPanelState::new("marker_drag", "Upper", TraceKind::Time);
        panel.log_x = true;
        panel.marker_a = Some([1., 3.]);
        panel.marker_b = panel.marker_a;
        panel.marker_follows_cursor = true;
        panel.cursor = Some(1.);
        panel.cursor_sample = Some(("ws#2".into(), 1));
        panel.selected_curve = Some("ws#2".into());
        let bounds = [Some([-0.15, 0.45]), Some([-1., 4.])];
        panel.restore_ranges(bounds);
        let paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        350., None, &mut None, true, PlotChrome::LeftAxisSidebar);
                });
            }).shapes
        };
        let marker_line = |shapes: &[egui::epaint::ClippedShape], color| {
            shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Path(path) if path.stroke == egui::Stroke::new(1.2, color) =>
                    Some(path.points[0].lerp(path.points[1], 0.8)),
                _ => None,
            }).unwrap()
        };
        let primary = egui::PointerButton::Primary;
        paint(&mut panel, vec![]);
        let first = paint(&mut panel, vec![]);
        let a_color = Color32::from_rgb(201, 133, 31);
        let b_color = Color32::from_rgb(15, 107, 120);
        let a = marker_line(&first, a_color);
        assert_eq!(a, marker_line(&first, b_color));
        let end = egui::pos2(panel.painted_plot.unwrap().0.right() - 12., a.y);
        let drag = |panel: &mut PlotPanelState, start, end| {
            paint(panel, vec![egui::Event::PointerMoved(start), pointer_button(start, true, primary)]);
            paint(panel, vec![egui::Event::PointerMoved(end)]);
            paint(panel, vec![pointer_button(end, false, primary)]);
        };
        drag(&mut panel, a, end);
        assert_eq!(panel.marker_a, Some([1., 3.]));
        assert_eq!(panel.marker_b, Some([2., 2.]));
        assert_eq!(panel.cursor, Some(1.));
        assert_eq!(panel.selected_curve.as_deref(), Some("ws#2"));

        drag(&mut panel, a, end);
        assert_eq!(panel.marker_a, Some([2., 2.]));
        assert_eq!(panel.marker_b, panel.marker_a);
        assert_eq!(panel.cursor, Some(1.));
        assert_eq!(panel.ranges(), bounds);
        assert!(panel.history.previous.is_empty());
        assert!(panel.marker_drag.is_none());

        let shapes = paint(&mut panel, vec![]);
        assert!(shape_label(&shapes, "A\nX=2\nY=2").is_some());
        assert!(shape_label(&shapes, "B\nX=2\nY=2").is_some());
        let active = shape_label(&shapes, "Response").unwrap();
        paint(&mut panel, vec![egui::Event::PointerMoved(active), pointer_button(active, true, primary)]);
        paint(&mut panel, vec![pointer_button(active, false, primary)]);
        let popup = paint(&mut panel, vec![]);
        let reference = shape_label(&popup, "Reference").unwrap();
        paint(&mut panel, vec![egui::Event::PointerMoved(reference), pointer_button(reference, true, primary)]);
        paint(&mut panel, vec![pointer_button(reference, false, primary)]);
        assert_eq!(panel.selected_curve.as_deref(), Some("ws#1"));
        assert_eq!(panel.xy_channel, 0);
        let shapes = paint(&mut panel, vec![]);
        assert!(shape_label(&shapes, "A\nX=2\nY=0").is_some());
        assert!(shape_label(&shapes, "B\nX=2\nY=0").is_some());
        assert_eq!(panel.marker_a, Some([2., 0.]));
        assert_eq!(panel.marker_b, Some([2., 0.]));
        panel.clear_markers();
        panel.toggle_cursor_mark(&snapshot, &[], false, &mut None);
        assert_eq!(panel.marker_a, Some([1., 1.]));
        assert_eq!(panel.marker_b, panel.marker_a);
        assert_eq!(panel.cursor, Some(1.));
    }

    #[test]
    fn main_plot_gestures_move_the_cursor_and_record_box_zoom_once() {
        for chrome in [PlotChrome::LeftAxisSidebar, PlotChrome::AnalysisHeaderBar] {
            let snapshot = interaction_snapshot();
            let mut panel = PlotPanelState::new("gesture_test", "Time", TraceKind::Time);
            panel.x_unit = XAxisUnit::Milliseconds;
            let before = [Some([-1., 3.]), Some([-3., 3.])];
            panel.restore_ranges(before);
            let ctx = egui::Context::default();
            let mut paint = |events| {
                let output = ctx.run(egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[],
                            Palette::of(false), 360., None, &mut None, true, chrome);
                    });
                });
                let has_readout = output.shapes.iter().any(|clipped| {
                    matches!(&clipped.shape, egui::Shape::Text(text) if text.galley.text().starts_with("X ") && text.galley.text().contains("\nY "))
                });
                (panel.painted_plot.unwrap().0, panel.ranges(), panel.history.previous.clone(), panel.cursor, has_readout)
            };
            let (rect, _, _, _, _) = paint(vec![]);
            let start = rect.center() - egui::vec2(rect.width() * 0.23, 0.);
            let end = rect.center() + egui::vec2(rect.width() * 0.23, 0.);
            let primary = egui::PointerButton::Primary;
            paint(vec![egui::Event::PointerMoved(start), pointer_button(start, true, primary)]);
            let (_, _, _, first, _) = paint(vec![egui::Event::PointerMoved(start + egui::vec2(10., 0.))]);
            let (_, ranges, history, second, readout) = paint(vec![egui::Event::PointerMoved(end)]);
            assert_eq!(ranges, before);
            assert!(history.is_empty());
            assert!(first.zip(second).is_some_and(|(first, second)| first < second), "{first:?} {second:?}");
            assert!(readout);
            paint(vec![pointer_button(end, false, primary)]);

            let secondary = egui::PointerButton::Secondary;
            let start = start + egui::vec2(0., 55.);
            let end = end - egui::vec2(0., 55.);
            paint(vec![egui::Event::PointerMoved(start), pointer_button(start, true, secondary)]);
            let (_, selecting, history, _, _) = paint(vec![egui::Event::PointerMoved(end)]);
            assert_eq!(selecting, before);
            assert!(history.is_empty());
            let (_, zoomed, history, _, _) = paint(vec![pointer_button(end, false, secondary)]);
            assert_eq!(history, [before]);
            for (zoomed, original) in zoomed.into_iter().zip(before) {
                let [lo, hi] = zoomed.unwrap();
                let [original_lo, original_hi] = original.unwrap();
                assert!(original_lo < lo && lo < hi && hi < original_hi, "{zoomed:?}");
            }
            let (_, rendered, history, _, _) = paint(vec![]);
            assert_eq!(rendered, zoomed);
            assert_eq!(history, [before]);
        }
    }

    #[test]
    fn middle_pan_records_one_view_and_cursor_uses_canonical_units() {
        let mut snapshot = Snapshot::default();
        snapshot.channels = vec!["ai0".into()];
        Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
            id: 1, name: "Time".into(), trace: TraceKind::Time, unit: "V".into(),
            data: CurveData::Real { x: vec![0., 1., 2.], y: vec![Some(0.), Some(1.), Some(0.)] },
            provenance: Default::default(), nonpositive_clipped: false,
        });
        snapshot.workspace_upper.push(1);
        let mut panel = PlotPanelState::new("pan_test", "Time", TraceKind::Time);
        panel.x_unit = XAxisUnit::Milliseconds;
        let before = [Some([-1., 3.]), Some([-1., 2.])];
        panel.restore_ranges(before);
        let ctx = egui::Context::default();
        let mut paint = |events| {
            let _ = ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot_panel(ui, &mut panel, &snapshot, PlotSlot::Upper, &[true],
                        Palette::of(false), 350., None, &mut None);
                });
            });
            (panel.painted_plot.unwrap().0, panel.ranges(), panel.history.clone(), panel.cursor)
        };
        let (rect, _, _, _) = paint(vec![]);
        let start = rect.center();
        let moved = start + egui::vec2(30., 0.);
        let finished = moved + egui::vec2(16., 0.);
        let button = |pos, button, pressed| egui::Event::PointerButton {
            pos, button, pressed, modifiers: egui::Modifiers::NONE,
        };
        paint(vec![egui::Event::PointerMoved(start), button(start, egui::PointerButton::Middle, true)]);
        paint(vec![egui::Event::PointerMoved(moved)]);
        paint(vec![egui::Event::PointerMoved(finished)]);
        let (_, ranges, history, _) = paint(vec![button(finished, egui::PointerButton::Middle, false)]);
        assert!(ranges[0].unwrap()[0] < -1., "{ranges:?}");
        assert_eq!(ranges[1], before[1]);
        assert_eq!(history.previous, [before]);
        paint(vec![egui::Event::PointerMoved(start), button(start, egui::PointerButton::Primary, true)]);
        let (_, _, _, cursor) = paint(vec![button(start, egui::PointerButton::Primary, false)]);
        assert_eq!(cursor, Some(1.));
    }

    #[test]
    fn plot_csv_keeps_log_timestamps_gaps_aliases_and_visible_overlays() {
        let curve = |key: &str| DisplaySeries {
            key: key.into(), label: key.into(), x: vec![0.2, 0.3, 0.4],
            palette_slot: None,
            y: vec![-5., f64::NAN, 5.], color: Color32::BLACK, stroke: StrokeKind::Solid,
            width: 1., is_reference: false,
        };
        let series = [curve("sensor"), curve("hidden")];
        let styles = BTreeMap::from([
            ("sensor".into(), CurveStyleOverride { alias: "测点, X".into(), ..Default::default() }),
            ("hidden".into(), CurveStyleOverride { hidden: true, ..Default::default() }),
        ]);
        let source = vna_core::logs::Source {
            file_name: "sensor.dat".into(), headers: vec!["sensor".into()], groups: vec![], rows: 4,
            raw_time_text: ["09:00:00.100", "09:00:00.200", "09:00:00.300", "09:00:00.400"]
                .map(String::from).to_vec(),
            sample_axis: false,
        };
        let options = vna_core::logs::Options { start: 4, end: Some(2), ..Default::default() };
        let overlay = vna_core::ground::RealCurve { x: vec![1.], y: vec![2.] };
        let mut output = Vec::new();
        write_series_csv(&mut output, &series, &styles, "记录时间",
            Some(CsvLogTime::Shared((&source, &options))), [("[叠加] 参考".into(), overlay)].into_iter()).unwrap();
        let rows: Vec<_> = csv::ReaderBuilder::new().has_headers(false).from_reader(output.as_slice())
            .records().map(|row| row.unwrap().iter().map(String::from).collect::<Vec<_>>()).collect();
        assert_eq!(rows, [
            ["source_timestamp", "测点, X_x (记录时间)", "测点, X_y", "[叠加] 参考_x (记录时间)", "[叠加] 参考_y"],
            ["09:00:00.200", "0.2", "-5", "1", "2"],
            ["09:00:00.300", "0.3", "", "", ""],
            ["09:00:00.400", "0.4", "5", "", ""],
        ]);
    }

    #[test]
    fn point_picking_uses_every_original_xy_point_and_skips_hidden_curves() {
        let curve = |key: &str, x, y| DisplaySeries {
            key: key.into(), label: key.into(), x, y, color: Color32::BLACK,
            palette_slot: None,
            stroke: StrokeKind::Solid, width: 1., is_reference: false,
        };
        let mut x = vec![1.; 4096];
        let mut y = vec![10.; x.len()];
        x[2049] = 100.;
        y[2049] = 0.01;
        let input = [
            curve("xy", x, y),
            curve("hidden", vec![105.], vec![0.011]),
            curve("invalid", vec![105., 1e5], vec![0., 0.011]),
        ];
        let styles = BTreeMap::from([("hidden".into(), CurveStyleOverride {
            hidden: true, ..Default::default()
        })]);
        let transform = PlotTransform::new(
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200., 300.)),
            PlotBounds::from_min_max([-1., -3.], [3., 2.]),
            false, false,
        );
        let pointer = transform.position_from_point(&PlotPoint::new(105_f64.log10(), 0.011_f64.log10()));
        assert_eq!(
            nearest_point_on_series(&input, &styles, None, pointer, &transform, [true, true])
                .map(|(curve, _, point)| (curve.key.as_str(), point)),
            Some(("xy", [100., 0.01])),
        );
        assert!(nearest_point_on_series(&input[1..], &styles, None, pointer, &transform, [true, true]).is_none());
    }

    #[test]
    fn analysis_cursor_drag_keeps_the_curve_selected_by_click() {
        let mut snapshot = interaction_snapshot();
        let workspace = Arc::make_mut(&mut snapshot.workspace);
        for (curve, values) in workspace.curves.iter_mut().zip([[1., 2., 3.], [3., 2., 1.]]) {
            curve.data = CurveData::Real { x: vec![0., 1., 2.], y: values.into_iter().map(Some).collect() };
        }
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("analysis-crossing", "Time", TraceKind::Time);
        panel.share_analysis_interaction(&AnalysisPlotMode::default());
        panel.restore_ranges([Some([-1., 3.]), Some([0., 4.])]);
        let mut time = 0.;
        let mut paint = |events| {
            time += 0.4;
            let _ = ctx.run(egui::RawInput {
                events,
                time: Some(time),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        480., None, &mut None, false, PlotChrome::DetachedAnalysis);
                });
            });
            (panel.painted_plot.unwrap().0, panel.cursor_sample.clone())
        };
        paint(vec![]);
        let (frame, _) = paint(vec![]);
        let a = frame.center() + egui::vec2(-frame.width() * 0.24, frame.height() * 0.24);
        let b = frame.center() + egui::vec2(frame.width() * 0.24, frame.height() * 0.24);
        let primary = egui::PointerButton::Primary;
        paint(vec![egui::Event::PointerMoved(a), pointer_button(a, true, primary)]);
        assert_eq!(paint(vec![pointer_button(a, false, primary)]).1.unwrap().0, "ws#1");
        paint(vec![pointer_button(a, true, primary)]);
        let during_drag = paint(vec![egui::Event::PointerMoved(b)]).1.unwrap();
        assert_eq!(during_drag.0, "ws#1");
        paint(vec![pointer_button(b, false, primary)]);
        paint(vec![pointer_button(b, true, primary)]);
        assert_eq!(paint(vec![pointer_button(b, false, primary)]).1.unwrap().0, "ws#2");
    }

    #[test]
    fn analysis_cursor_paints_the_original_crosshair_and_readout_palette() {
        let snapshot = interaction_snapshot();
        for (dark, line_color) in [(false, [37, 99, 235]), (true, [56, 189, 248])] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("analysis-readout", "Time", TraceKind::Time);
            panel.share_analysis_interaction(&AnalysisPlotMode::default());
            panel.cursor = Some(1.);
            panel.cursor_sample = Some(("ws#1".into(), 1));
            let mut shapes = Vec::new();
            for _ in 0..2 {
                shapes = ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[], Palette::of(dark),
                            480., None, &mut None, false, PlotChrome::DetachedAnalysis);
                    });
                }).shapes;
            }
            let line_stroke = egui::Stroke::new(
                1.2,
                Color32::from_rgba_unmultiplied(line_color[0], line_color[1], line_color[2], 180),
            );
            assert_eq!(shapes.iter().filter(|shape| matches!(
                &shape.shape, egui::Shape::LineSegment { stroke, .. } if *stroke == line_stroke
            )).count(), 1);
            assert!(shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Circle(circle) if (circle.radius - 3.0).abs() < 0.01 && (circle.stroke.width - 1.7).abs() < 0.01
            )));
            assert!(shape_label(&shapes, "X 1\nY 1").is_some());
        }
    }

    #[test]
    fn horizontal_axis_link_requires_matching_coordinates() {
        let upper = PlotPanelState::new("upper", "上图", TraceKind::Fft);
        let mut lower = PlotPanelState::new("lower", "下图", TraceKind::Psd);
        assert!(upper.can_link_x_with(&lower));
        lower.x_unit = XAxisUnit::Kilohertz;
        assert!(!upper.can_link_x_with(&lower));
        lower.x_unit = XAxisUnit::Native;
        lower.log_x = true;
        assert!(!upper.can_link_x_with(&lower));
        lower.log_x = false;
        lower.trace = TraceKind::Time;
        assert!(!upper.can_link_x_with(&lower));
        lower.trace = TraceKind::Frf;
        lower.value_mode = ValueMode::Nyquist;
        assert!(!upper.can_link_x_with(&lower));
        lower.trace = TraceKind::Fft;
        lower.fft_channel_plane = true;
        assert!(!upper.can_link_x_with(&lower));
    }
    use vna_formats::project::{Display, PlotView};

    #[test]
    fn usb_range_is_stable_across_time_plot_redraws_and_auto_restores_data_bounds() {
        let mut snapshot = Snapshot::default();
        snapshot.session.ai_channels.truncate(1);
        snapshot.session.acquisition.frame_size = 128;
        snapshot.channels = vec!["ai0".into()];
        let wave: Vec<_> = (0..128).map(|i| 0.1 * (f64::from(i) / 8.).sin()).collect();
        let frame = vna_core::Frame {
            sample_rate: snapshot.session.acquisition.sample_rate, channel_names: snapshot.channels.clone(),
            volts: vec![wave], frame_index: 0, start_unix_ns: 0, metadata: Default::default(),
        };
        let mut processor = vna_core::dsp::Processor::new(snapshot.session.clone(), false).unwrap();
        snapshot.measurement = Some(Arc::new(processor.process(&frame).unwrap()));
        snapshot.time = Arc::new(frame.volts);
        let mut panel = PlotPanelState::new("upper_plot", "上图", TraceKind::Time);
        let mut lower = PlotPanelState::new("lower_plot", "下图", TraceKind::Psd);
        let power_range = Some([-1., 2.]);
        lower.restore_ranges([None, power_range]);
        let ctx = egui::Context::default();
        let mut paint = |range| {
            panel.sync_usb_display_range(Some(("ai0", range)), &snapshot.channels, &[true]);
            lower.sync_usb_display_range(Some(("ai0", range)), &snapshot.channels, &[true]);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot_panel(ui, &mut panel, &snapshot, PlotSlot::Upper, &[true], Palette::of(false), 250., None, &mut None);
                });
            });
            snapshot.revision += 1;
            (panel.last_bounds.unwrap()[1].unwrap(), lower.ranges()[1])
        };
        let fixed = [-1.5625, 1.5625];
        for _ in 0..3 {
            let (bounds, lower_range) = paint(UsbAxisRange::Fixed(fixed));
            assert_eq!(bounds, fixed);
            assert_eq!(lower_range, power_range);
        }
        let ([min, max], _) = paint(UsbAxisRange::Auto);
        assert!(min > -0.5 && min < 0. && max > 0. && max < 0.5, "{min}..{max}");
    }

    #[test]
    fn overlays_match_effective_integration_and_xy_source() {
        let channels = vec!["ai0".into(), "ai1".into()];
        let mut panel = PlotPanelState::new("upper_plot", "上图", TraceKind::Xy);
        panel.integration_index = 2;
        let mut store = vna_core::overlays::Store::default();
        let values = vna_core::ground::RealCurve { x: vec![0., 1.], y: vec![2., 3.] };
        let display = PowerDisplay { mode: panel.value_mode, ..Default::default() };
        store.capture_in_view(0, panel.trace, &display, "XY".into(), 0, &values, panel.overlay_axis(&channels)).unwrap();
        panel.overlays = std::mem::take(&mut store.slots[0]);
        assert_eq!(panel.visible_overlays(&channels).count(), 1);
        panel.xy_channel = 1;
        assert_eq!(panel.visible_overlays(&channels).count(), 0);

        panel.trace = TraceKind::Frf;
        store.capture_display(0, panel.trace, &display, "FRF".into(), 0, &values).unwrap();
        panel.overlays.extend(store.slots[0].drain(..));
        assert_eq!(panel.visible_overlays(&channels).count(), 0);
        panel.integration_index = 1;
        assert_eq!(panel.visible_overlays(&channels).count(), 1);
        panel.show_overlays = false;
        assert_eq!(panel.visible_overlays(&channels).count(), 0);
    }

    #[test]
    fn gaps_are_not_connected_and_source_values_are_kept() {
        let x = [0., 1., 2., 3., 4.];
        let y = [10., 50., f64::NAN, -1., 25.];
        let segments = draw_segments(&x, &y, [false, false]);
        assert_eq!(segments, vec![vec![[0., 10.], [1., 50.]], vec![[3., -1.], [4., 25.]]]);
        let log_segments = draw_segments(&x, &y, [true, true]);
        assert_eq!(log_segments, vec![vec![[0., 50_f64.log10()]], vec![[4_f64.log10(), 25_f64.log10()]]]);
        assert!(y[2].is_nan());
    }

    #[test]
    fn detached_plot_copies_annotations_markers_and_zoom_independently() {
        let mut panel = PlotPanelState::new("upper_plot", "上图", TraceKind::Time);
        let ranges = [Some([1., 2.]), Some([3., 4.])];
        panel.change_view(ranges);
        panel.last_bounds = Some(ranges);
        panel.appearance = PlotAppearance {
            show_grid: false, show_axis_labels: false, legend_size: LegendSize::Small,
        };
        panel.annotations.push(Annotation { name: "标记".into(), x: 1., y: 3., ..Default::default() });
        panel.marker_a = Some([1., 3.]);
        let mut snapshot = Snapshot::default();
        snapshot.revision = 23;
        panel.open_detached(&snapshot, PlotSlot::Third, &[true, false], Some(["".into(), "m/s²".into()]));
        let mut detached = panel.detached[0].lock().unwrap();
        assert_eq!(detached.panel.id, "third-detached");
        assert_eq!(detached.panel.ranges(), ranges);
        assert_eq!(detached.panel.annotations[0].name, "标记");
        assert_eq!(detached.panel.marker_a, Some([1., 3.]));
        assert_eq!(detached.snapshot.revision, 23);
        assert_eq!(detached.visible_channels, [true, false]);
        assert_eq!(detached.panel.appearance.legend_size, LegendSize::Small);
        assert!(detached.panel.appearance.show_grid && detached.panel.appearance.show_axis_labels);
        assert_eq!(detached.panel.labels.x.as_deref(), Some("X"));
        assert_eq!(detached.panel.labels.y.as_deref(), Some("m/s²"));
        detached.panel.annotations.clear();
        detached.panel.restore_zoom();
        assert_eq!(detached.panel.ranges(), [None; 2]);
        assert!(!panel.appearance.show_grid);
        assert_eq!(panel.annotations.len(), 1);
        assert_eq!(panel.ranges(), ranges);
    }

    #[test]
    fn detached_analysis_copies_are_independent_and_survive_a_source_trace_change() {
        let snapshot = interaction_snapshot();
        let mut source = PlotPanelState::new("detached-test", "Time", TraceKind::Time);
        source.selected_curve = Some("ws#2".into());
        source.labels.title = Some("Original plot".into());
        source.labels.x = Some("Time (s)".into());
        source.appearance.legend_size = LegendSize::Points(12);
        source.log_y = true;
        source.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        source.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        let first = Arc::clone(&source.detached[0]);
        let second = Arc::clone(&source.detached[1]);
        let first_id = first.lock().unwrap().viewport;
        let second_id = second.lock().unwrap().viewport;
        assert_ne!(first_id, second_id);

        first.lock().unwrap().panel.change_view([Some([0.5, 1.5]), None]);
        assert_eq!(second.lock().unwrap().panel.ranges(), [None; 2]);
        assert_eq!(source.ranges(), [None; 2]);
        source.replace_trace(TraceKind::Frf);
        source.labels.title = Some("New plot".into());
        source.labels.x = Some("Frequency (Hz)".into());
        source.appearance.legend_size = LegendSize::Points(18);
        source.log_y = false;
        for handle in [&first, &second] {
            let mut detached = handle.lock().unwrap();
            assert_eq!(detached.title, "Original plot");
            assert_eq!(detached.panel.trace, TraceKind::Time);
            let DetachedPlot { panel, snapshot, .. } = &mut *detached;
            let series = panel.series(snapshot, PlotSlot::Upper, &[], false);
            assert_eq!(panel.selected_curve(&series.0).unwrap().key, "ws#1");
            assert_eq!(detached.panel.labels.x.as_deref(), Some("Time (s)"));
            assert_eq!(detached.panel.appearance.legend_size, LegendSize::Points(12));
            assert!(detached.panel.log_y);
        }

        first.lock().unwrap().closed = true;
        let ctx = egui::Context::default();
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            source.render_detached(ctx, PlotSlot::Upper, Palette::of(false), &mut None);
        });
        assert_eq!(source.detached.len(), 1);
        assert!(!output.viewport_output.contains_key(&first_id));
        assert_eq!(second.lock().unwrap().viewport, second_id);
    }

    #[test]
    fn analysis_cursor_mode_changes_propagate_between_windows_without_sharing_annotations() {
        use analysis_mode::Action;

        let ctx = egui::Context::default();
        let snapshot = interaction_snapshot();
        let shared = AnalysisPlotMode::default();
        let mut main = PlotPanelState::new("shared-main", "Time", TraceKind::Time);
        let mut foundation = PlotPanelState::new("shared-foundation", "Coherence", TraceKind::Coherence);
        let mut processing = PlotPanelState::new("separate-processing", "PSD", TraceKind::Psd);
        main.share_analysis_interaction(&shared);
        foundation.share_analysis_interaction(&shared);
        processing.share_analysis_interaction(&AnalysisPlotMode::default());
        main.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        let handle = Arc::clone(&main.detached[0]);

        let _ = ctx.run(Default::default(), |ctx| {
            let mut window = handle.lock().unwrap();
            window.panel.apply_analysis_plot_action(ctx, Action::ToggleAnnotation);
        });
        assert!(main.sync_analysis_interaction());
        assert!(foundation.sync_analysis_interaction());
        assert_eq!(main.interaction_mode(), (true, false));
        assert_eq!(foundation.interaction_mode(), (true, false));
        assert_eq!(processing.interaction_mode(), (false, true));
        main.annotations.push(Annotation { name: "main only".into(), ..Default::default() });

        let _ = ctx.run(Default::default(), |ctx| {
            foundation.apply_analysis_plot_action(ctx, Action::ToggleAnnotation);
        });
        let mut window = handle.lock().unwrap();
        assert!(window.panel.sync_analysis_interaction());
        assert_eq!(window.panel.interaction_mode(), (false, true));
        assert!(window.panel.annotations.is_empty());
        assert_eq!(main.annotations.len(), 1);
        window.panel.restore_cursor(Some(0.25));

        // A hidden viewport can miss both frames of an off/on cycle.
        let _ = ctx.run(Default::default(), |ctx| {
            main.sync_analysis_interaction();
            main.apply_analysis_plot_action(ctx, Action::ToggleCursor);
            main.apply_analysis_plot_action(ctx, Action::PickPoint);
        });
        assert!(window.panel.sync_analysis_interaction());
        assert_eq!(window.panel.interaction_mode(), (false, true));
        assert!(window.panel.cursor.is_none());
    }

    #[test]
    fn analysis_export_target_follows_the_last_plot_and_uses_the_frozen_window_data() {
        let snapshot = interaction_snapshot();
        let shared = AnalysisPlotMode::default();
        let independent = AnalysisPlotMode::default();
        let mut main = PlotPanelState::new("export-main", "Time", TraceKind::Time);
        let mut foundation = PlotPanelState::new("export-foundation", "Coherence", TraceKind::Coherence);
        let mut processing = PlotPanelState::new("export-processing", "PSD", TraceKind::Psd);
        main.share_analysis_interaction(&shared);
        foundation.share_analysis_interaction(&shared);
        processing.share_analysis_interaction(&independent);
        let route = || match shared.target() {
            Some(AnalysisPlotTarget::Panel("export-main")) => "source",
            Some(AnalysisPlotTarget::Panel("export-foundation")) => "other",
            Some(AnalysisPlotTarget::Detached(_)) => "detached",
            None => "first",
            _ => "unrelated",
        };
        foundation.choose_for_analysis();
        assert_eq!(route(), "other");
        processing.choose_for_analysis();
        assert_eq!(route(), "other");

        main.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        let source_route = route();
        assert_eq!(source_route, "source");
        foundation.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        let second_route = route();
        assert_eq!(second_route, "other");
        let viewport = {
            let window = main.detached[0].lock().unwrap();
            window.panel.choose_for_analysis();
            window.viewport
        };
        assert!(matches!(shared.target(), Some(AnalysisPlotTarget::Detached(id)) if id == viewport));
        main.clear_curves();
        let csv = std::env::temp_dir().join(format!("vna-detached-export-{}.csv", std::process::id()));
        main.with_detached_analysis(viewport, |window| {
            let series = window.panel.series(&window.snapshot, PlotSlot::Upper, &window.visible_channels, false);
            window.panel.write_analysis_plot(&csv, &series.0, "time").unwrap();
        }).unwrap();
        let text = std::fs::read_to_string(&csv).unwrap();
        std::fs::remove_file(csv).unwrap();
        let detached_route = route();
        let kind = text.lines().find_map(|line| line.strip_prefix("# plot_kind=")).unwrap();
        assert_eq!(kind, "time");
        assert!(text.contains("Reference") && text.contains("Response"));
        let ctx = egui::Context::default();
        foundation.detached[0].lock().unwrap().closed = true;
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            foundation.render_detached(ctx, PlotSlot::Upper, Palette::of(false), &mut None);
        });
        assert!(matches!(shared.target(), Some(AnalysisPlotTarget::Detached(id)) if id == viewport));
        let inactive_close_route = route();
        main.detached[0].lock().unwrap().closed = true;
        assert!(main.with_detached_analysis(viewport, |_| ()).is_none());
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            main.render_detached(ctx, PlotSlot::Upper, Palette::of(false), &mut None);
        });
        let active_close_route = route();
        assert_eq!(active_close_route, "first");

        let mut status = None;
        foundation.clear_curves();
        foundation.choose_for_analysis();
        foundation.export_analysis_csv(&snapshot, PlotSlot::Upper, &[], false, &mut status);
        assert_eq!(route(), "other");
        let status = status.as_deref().unwrap();
        assert_eq!(status, "No curves in selected plot for export");

        if std::env::var_os("VNA_DETACHED_EXPORT_TEST").is_some() {
            println!("detached_export_route={source_route},{second_route},{detached_route}:{kind},{inactive_close_route},{active_close_route},{status}");
        }
    }

    #[test]
    fn analysis_export_directory_follows_loads_and_is_shared_with_detached_plots() {
        let shared = AnalysisPlotMode::default();
        let source = std::env::temp_dir();
        let target = source.join("测点导出");
        shared.remember_input(&source.join("source.vna"));
        let mut main = PlotPanelState::new("main", "Time", TraceKind::Time);
        let mut lower = PlotPanelState::new("lower", "PSD", TraceKind::Psd);
        main.share_analysis_interaction(&shared);
        lower.share_analysis_interaction(&shared);
        let snapshot = interaction_snapshot();
        main.open_detached(&snapshot, PlotSlot::Upper, &[], None);
        {
            let detached = main.detached[0].lock().unwrap();
            let destination = target.join("analysis_time.dat");
            assert_eq!(detached.panel.choose_analysis_export_path(|directory| {
                assert_eq!(directory, Some(source.as_path()));
                Some(destination.clone())
            }), Some(destination));
        }
        assert_eq!(lower.choose_analysis_export_path(|directory| {
            assert_eq!(directory, Some(target.as_path()));
            None
        }), None);
        assert_eq!(shared.data_directory(), Some(target));
        shared.remember_input(&source);
        assert_eq!(shared.data_directory(), Some(source));
    }

    #[test]
    fn clicking_data_reenables_the_shared_cursor_when_tracking_is_off() {
        let ctx = egui::Context::default();
        let snapshot = interaction_snapshot();
        let shared = AnalysisPlotMode::default();
        shared.restore_tracking(false);
        let mut panel = PlotPanelState::new("click-reenables-cursor", "Time", TraceKind::Time);
        panel.share_analysis_interaction(&shared);
        let mut paint = |events| {
            let _ = ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, &mut panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false), 500.,
                        None, &mut None, false, PlotChrome::DetachedAnalysis);
                });
            });
            panel.painted_plot.unwrap().0.center()
        };
        paint(vec![]);
        let point = paint(vec![]);
        let primary = egui::PointerButton::Primary;
        paint(vec![egui::Event::PointerMoved(point), pointer_button(point, true, primary)]);
        paint(vec![pointer_button(point, false, primary)]);
        assert!(shared.tracking());
        assert!(panel.cursor.is_some());
    }

    #[test]
    fn detached_windows_show_only_the_original_front_toolbar_controls() {
        let mut snapshot = interaction_snapshot();
        for (id, label) in [(3, "Channel C"), (4, "Channel D"), (5, "Channel E")] {
            let mut curve = snapshot.workspace.curves[0].clone();
            curve.id = id;
            curve.name = label.into();
            Arc::make_mut(&mut snapshot.workspace).curves.push(curve);
            snapshot.workspace_upper.push(id);
        }
        Arc::make_mut(&mut snapshot.workspace).curves.push(WorkspaceCurve {
            id: 6,
            name: "Lower spectrum".into(),
            trace: TraceKind::Psd,
            unit: "V^2/Hz".into(),
            data: CurveData::real(vna_core::ground::RealCurve {
                x: vec![10., 20., 30.],
                y: vec![1., 2., 1.],
            }),
            provenance: Default::default(),
            nonpositive_clipped: false,
        });
        snapshot.workspace_lower.push(6);
        let mut upper = PlotPanelState::new("test-upper", "上图", TraceKind::Time);
        let mut lower = PlotPanelState::new("test-lower", "下图", TraceKind::Psd);
        assert!(upper.open_acquisition_window(&lower, &Snapshot::default(), &[], false).is_none());
        upper.capture_plot_overlay(&snapshot, PlotSlot::Upper, &[], false, &mut None);
        lower.capture_plot_overlay(&snapshot, PlotSlot::Lower, &[], false, &mut None);
        assert!(!upper.overlays.is_empty());
        assert!(!lower.overlays.is_empty());
        let viewport = upper.open_acquisition_window(&lower, &snapshot, &[], false).unwrap();
        let handle = upper.detached[0].clone();
        let zoom = [Some([0.25, 1.75]), Some([-0.5, 3.5])];
        {
            let mut window = handle.lock().unwrap();
            window.panel.toggle_data_tips(true);
            window.panel.change_view(zoom);
            window.panel.annotations.push(Annotation {
                name: "Saved annotation".into(), x: 1., y: 1., curve_key: Some("ws#1".into()),
                ..Default::default()
            });
        }
        assert_eq!(upper.open_acquisition_window(&lower, &snapshot, &[], false), Some(viewport));
        assert_eq!(upper.detached.len(), 1);
        assert!(Arc::ptr_eq(&handle, &upper.detached[0]));
        let mut detached = handle.lock().unwrap();
        let DetachedPlot { panel, lower: detached_lower, snapshot, visible_channels, status, .. } = &mut *detached;
        assert_eq!(panel.ranges(), zoom);
        assert_eq!(panel.history.previous, [[None; 2]]);
        assert!(upper.annotations.is_empty());
        assert_eq!(upper.ranges(), [None; 2]);
        assert!(panel.data_tips_active());
        assert!(detached_lower.as_ref().unwrap().data_tips_active());
        assert!(panel.overlays.is_empty());
        assert!(detached_lower.as_ref().unwrap().overlays.is_empty());
        assert!(!upper.overlays.is_empty() && !lower.overlays.is_empty());
        let ctx = egui::Context::default();
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(460., 560.))),
            ..Default::default()
        };
        let output = ctx.run(input(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_acquisition_window(ui, [panel, detached_lower.as_mut().unwrap()], snapshot, visible_channels,
                    Palette::of(false), status);
            });
        });
        for label in ["数据标注", "清除标注", "自动范围", "Top - y(t) / real", "Bottom - PSD / rms^2"] {
            assert!(shape_label(&output.shapes, label).is_some(), "{label}");
        }
        assert!(shape_label(&output.shapes, "Saved annotation").is_some());
        for label in ["导出 CSV", "标 A", "捕获叠加", "曲线样式"] {
            assert!(shape_label(&output.shapes, label).is_none(), "{label}");
        }
        let [first, second, third, fourth, fifth] = ["Reference", "Response", "Channel C", "Channel D", "Channel E"]
            .map(|label| shape_label(&output.shapes, label).unwrap_or_else(|| panic!("missing {label}")));
        assert!(first.x < second.x && second.x < third.x && third.x < fourth.x);
        assert!((first.y - fourth.y).abs() <= 1.);
        assert!(fourth.y < fifth.y);
        let output = ctx.run(input(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_plot(ui, &mut lower, snapshot, PlotSlot::Lower, &[], Palette::of(false),
                    560., None, &mut None, false, PlotChrome::DetachedAnalysis);
            });
        });
        assert!(shape_label(&output.shapes, "PSD").is_some());
        for label in ["图窗", "图窗 2:", "导出数据", "导出 CSV", "标 A", "曲线样式", "显示参数 ▾"] {
            assert!(shape_label(&output.shapes, label).is_none(), "{label}");
        }
    }

    #[test]
    fn plot_view_stores_canonical_ranges_and_roundtrips_egui_styles() {
        let mut panel = PlotPanelState::new("test", "plot", TraceKind::Psd);
        panel.x_unit = XAxisUnit::Kilohertz;
        panel.log_x = true;
        panel.restore_ranges([Some([2., 4.]), Some([-2., 1.])]);
        assert_eq!(panel.manual_x_min, 0.1);
        assert_eq!(panel.manual_x_max, 10.);
        assert_eq!(panel.ranges(), [Some([2., 4.]), Some([-2., 1.])]);
        panel.change_view([None, None]);
        assert_eq!(panel.history.previous, vec![[Some([2., 4.]), Some([-2., 1.])]]);
        let style = CurveStyleOverride {
            alias: "参考曲线".into(), hidden: true, color: Some(Color32::from_rgb(10, 20, 30)),
            width: 2.75, stroke: StrokeKind::Dashed,
        };
        panel.styles.insert("live_0".into(), style);
        let mut view = PlotView::default();
        panel.save_styles(&mut view);
        let display = Display { views: [view, PlotView::default()], ..Default::default() };
        display.validate().unwrap();
        let stored: Display = serde_json::from_slice(&serde_json::to_vec(&display).unwrap()).unwrap();
        let mut reopened = PlotPanelState::new("test", "plot", TraceKind::Psd);
        reopened.restore_styles(&stored.views[0], false);
        let restored = &reopened.styles["live_0"];
        assert_eq!(restored.alias, "参考曲线");
        assert!(restored.hidden && restored.stroke == StrokeKind::Dashed);
        assert_eq!(restored.width, 2.75);
        assert_eq!(restored.color, Some(Color32::from_rgb(10, 20, 30)));
    }

    #[test]
    fn left_axis_sidebar_fits_inside_narrow_central_panel() {
        let ctx = egui::Context::default();
        theme::install_cjk_fonts(&ctx);
        theme::apply_theme(&ctx, false);
        let mut panel = PlotPanelState::new("upper_plot", "上图", TraceKind::Time);
        let mut snapshot = Snapshot::default();
        snapshot.session.acquisition.frame_size = 128;
        snapshot.channels = snapshot.session.ai_channels.iter().map(|c| c.name.clone()).collect();
        let n = snapshot.channels.len().max(1);
        let samples: Vec<Vec<f64>> = (0..n)
            .map(|c| (0..128).map(|i| ((i as f64) * 0.1 + c as f64).sin()).collect())
            .collect();
        let frame = vna_core::Frame {
            sample_rate: snapshot.session.acquisition.sample_rate,
            channel_names: snapshot.channels.clone(),
            volts: samples,
            frame_index: 0,
            start_unix_ns: 0,
            metadata: Default::default(),
        };
        let mut processor = vna_core::dsp::Processor::new(snapshot.session.clone(), false).unwrap();
        snapshot.measurement = Some(Arc::new(processor.process(&frame).unwrap()));
        snapshot.time = Arc::new(frame.volts);
        let visible = vec![true; n];
        let mut toast = None;
        let p = Palette::of(false);
        let mut content_rect = egui::Rect::NOTHING;
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(500.0, 280.0))),
            ..Default::default()
        };
        for _ in 0..2 {
            let _ = ctx.run(input.clone(), |ctx| {
                let res = egui::CentralPanel::default()
                    .frame(egui::Frame::none().inner_margin(egui::Margin::same(8.0)))
                    .show(ctx, |ui| {
                        render_plot_panel_with_axis_strip(
                            ui,
                            &mut panel,
                            &snapshot,
                            PlotSlot::Upper,
                            &visible,
                            p,
                            240.0,
                            None,
                            &mut toast,
                        );
                        ui.min_rect()
                    });
                content_rect = res.inner;
            });
        }
        assert!(
            content_rect.right() <= 492.5,
            "content_rect {:?} exceeded narrow panel right edge 492.5",
            content_rect
        );
    }

    #[test]
    fn analysis_header_combo_exposes_only_five_common_traces() {
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("analysis_header_five_traces", "上图", TraceKind::Time);
        let shared = AnalysisPlotMode::default();
        panel.share_analysis_interaction(&shared);
        let snapshot = interaction_snapshot();
        let mut status = None;
        let mut paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], Palette::of(false),
                        300., None, &mut status, true, PlotChrome::AnalysisHeaderBar);
                });
            }).shapes
        };
        let initial = paint(&mut panel, vec![]);
        let combo = shape_label(&initial, "Time").expect("header trace combo");
        let mut click = |pos| {
            let button = egui::PointerButton::Primary;
            paint(&mut panel, vec![egui::Event::PointerMoved(pos), pointer_button(pos, true, button)]);
            paint(&mut panel, vec![pointer_button(pos, false, button)]);
            paint(&mut panel, vec![])
        };
        let menu = click(combo);
        for expected in ["PSD", "CumPSD", "Trans", "Coherence"] {
            assert!(shape_label(&menu, expected).is_some(), "missing common trace option {expected} in header combo");
        }
        for advanced in ["自谱", "FFT 频谱", "互谱", "自相关", "互相关", "冲激响应", "1/3 倍频程速度", "动刚度", "XY 李萨如"] {
            assert!(shape_label(&menu, advanced).is_none(), "advanced trace {advanced} should only live in display settings");
        }
        let psd = shape_label(&menu, "PSD").unwrap();
        click(psd);
        assert_eq!(panel.trace, TraceKind::Psd);
    }

    #[test]
    fn legend_simplification_inline_default_and_light_readouts_match_spec() {
        let panel = PlotPanelState::new("spec-check", "Time", TraceKind::Time);
        assert!(!panel.inline_legend, "inline legend must be off by default");

        assert_eq!(normalize_channel_legend_name("CH 1 [V]"), "ch1");
        assert_eq!(normalize_channel_legend_name("CH 2 [m/s²/Hz]"), "ch2");
        assert_eq!(normalize_channel_legend_name("ai0 [V]"), "ch1");
        assert_eq!(normalize_channel_legend_name("Dev1/ai3 [N]"), "ch4");
        assert_eq!(normalize_channel_legend_name("ch2 [m/s²]"), "ch2");
        assert_eq!(normalize_channel_legend_name("Reference [V]"), "Reference");
        assert_eq!(normalize_channel_legend_name("Reference [V]#2"), "Reference#2");

        let light_cursor = analysis_readout::Colors::cursor([255, 255, 255]);
        assert_eq!(&light_cursor.fill[..3], &[255, 255, 255]);
        assert!(light_cursor.fill[3] < 230, "light cursor card should be translucent");
        assert!(light_cursor.text[0] < 80, "light cursor text should be dark");

        let light_ann = analysis_readout::Colors::annotation([255, 255, 255]);
        assert_eq!(&light_ann.fill[..3], &[255, 255, 255]);
        assert!(light_ann.fill[3] < 230, "light annotation card should be translucent");
        assert!(light_ann.text[0] < 80, "light annotation text should be dark");

        let dark_ann = analysis_readout::Colors::annotation([15, 23, 42]);
        assert!(dark_ann.fill[0] < 60 && dark_ann.text[0] > 200);
    }

    #[test]
    fn trace_palettes_contrast_by_theme_and_custom_colors_persist_and_reset() {
        // Light and dark palettes must differ across the primary channels.
        for slot in 0..4 {
            assert_ne!(
                theme::default_trace_color(slot, false),
                theme::default_trace_color(slot, true),
                "slot {slot} should have distinct light/dark colors"
            );
        }

        // Persistence roundtrip in a temporary file.
        let file = std::env::temp_dir().join(format!(
            "vna_trace_colors_test_{}.json",
            std::process::id()
        ));
        let mut overrides = theme::TraceColorOverrides::default();
        overrides.light.insert(0, [200, 10, 20]);
        overrides.dark.insert(1, [10, 240, 180]);
        theme::save_trace_colors_to(&file, &overrides).unwrap();
        let loaded = theme::load_trace_colors_from(&file);
        let _ = std::fs::remove_file(&file);
        assert_eq!(loaded, overrides);

        // Live in-memory override updates trace_color & palette revision and resets cleanly.
        let before_rev = theme::trace_palette_revision();
        let custom = Color32::from_rgb(12, 200, 99);
        theme::set_trace_color(2, false, custom);
        assert_eq!(theme::trace_color(2, false), custom);
        assert!(theme::trace_palette_revision() > before_rev);
        assert!(theme::has_custom_trace_colors(false));
        theme::reset_trace_colors(false);
        assert_eq!(theme::trace_color(2, false), theme::default_trace_color(2, false));
        assert!(!theme::has_custom_trace_colors(false));
    }

    #[test]
    fn legend_hover_hides_other_curves_and_annotation_drag_snaps_live_to_own_curve() {
        let snapshot = interaction_snapshot();
        let palette = Palette::of(false);
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("hover-solo-and-snap", "Time", TraceKind::Time);
        panel.restore_ranges([Some([0., 2.]), Some([-1., 5.])]);
        let paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, panel, &snapshot, PlotSlot::Upper, &[], palette, 320.,
                        None, &mut None, false, PlotChrome::AnalysisHeaderBar);
                });
            }).shapes
        };

        // Warm up NumericAxis width before measuring shapes.
        let _ = paint(&mut panel, vec![]);
        let path_count = |shapes: &[egui::epaint::ClippedShape], rect: egui::Rect| {
            shapes
                .iter()
                .filter(|s| {
                    matches!(&s.shape, egui::Shape::Path(p) if p.points.len() >= 2 && rect.expand(1.0).contains(p.points[0]))
                })
                .count()
        };

        // Without hover: 2 curve paths drawn inside data_rect.
        let all_shapes = paint(&mut panel, vec![]);
        assert_eq!(path_count(&all_shapes, panel.data_rect.unwrap()), 2, "expected 2 visible traces before legend hover");

        // With legend hover on ws#1: only ws#1 is drawn (other curve hidden).
        panel.hovered_legend_curve = Some("ws#1".into());
        let solo_shapes = paint(&mut panel, vec![]);
        assert_eq!(path_count(&solo_shapes, panel.data_rect.unwrap()), 1, "hovering legend should hide other curves");
        panel.hovered_legend_curve = None;

        // Annotation on ws#1 dragged live toward ws#2's Y stays snapped to ws#1 during drag (before release).
        let series = panel.series(&snapshot, PlotSlot::Upper, &[], false);
        panel.annotations.push(Annotation {
            x: 0.0,
            y: 0.0,
            curve_key: Some("ws#1".into()),
            ..Default::default()
        });
        let transform = PlotTransform::new(
            egui::Rect::from_min_max(egui::pos2(20., 20.), egui::pos2(700., 400.)),
            PlotBounds::from_min_max([-0.2, -1.], [2.2, 5.]),
            false,
            false,
        );
        let paint_ann = |panel: &mut PlotPanelState, events| {
            let _ = ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_annotations(
                        ui, panel, &snapshot, true, &series.0, &transform,
                        XAxisUnit::Native, [false, false], palette, None, None, None, None, None,
                    );
                });
            });
        };
        paint_ann(&mut panel, vec![]);
        let start = transform.position_from_point(&PlotPoint::new(0.0, 0.0));
        // Drag near x=2, y=3 (which is closer to ws#2 at (2, 2) than ws#1 at (2, 0)) without releasing.
        let drag_pos = transform.position_from_point(&PlotPoint::new(2.0, 3.0));
        let primary = egui::PointerButton::Primary;
        paint_ann(&mut panel, vec![egui::Event::PointerMoved(start), pointer_button(start, true, primary)]);
        paint_ann(&mut panel, vec![egui::Event::PointerMoved(drag_pos)]);
        // Must already be snapped live to ws#1 at (2.0, 0.0) before mouse release!
        assert_eq!(panel.annotations[0].curve_key.as_deref(), Some("ws#1"));
        assert_eq!((panel.annotations[0].x, panel.annotations[0].y), (2.0, 0.0));
    }

    #[test]
    fn spectrum_log_floating_legend_hover_keeps_bounds_and_corner_stable_without_flicker() {
        let mut ws = vna_core::workspace::Workspace::default();
        let freqs: Vec<f64> = (1..=100).map(|i| i as f64 * 10.0).collect(); // 10..1000 Hz
        let psd1: Vec<Option<f64>> = freqs.iter().map(|f| Some(1e-4 / (1.0 + (f / 100.0).powi(2)))).collect();
        let psd2: Vec<Option<f64>> = freqs.iter().map(|f| Some(1e-8 / (1.0 + (f / 200.0).powi(2)))).collect();
        let ids = ws.add_curves(vec![
            vna_core::workspace::WorkspaceCurve {
                id: 0,
                name: "ch1".into(),
                trace: TraceKind::Psd,
                unit: "m/s²/√Hz".into(),
                data: vna_core::workspace::CurveData::Real { x: freqs.clone(), y: psd1 },
                nonpositive_clipped: false,
                provenance: Default::default(),
            },
            vna_core::workspace::WorkspaceCurve {
                id: 0,
                name: "ch2".into(),
                trace: TraceKind::Psd,
                unit: "m/s²/√Hz".into(),
                data: vna_core::workspace::CurveData::Real { x: freqs, y: psd2 },
                nonpositive_clipped: false,
                provenance: Default::default(),
            },
        ]).unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.workspace = ws.document;
        snapshot.workspace_lower = ids;

        let palette = Palette::of(false);
        for chrome in [PlotChrome::AnalysisHeaderBar, PlotChrome::LeftAxisSidebar] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("spec-hover-stable", "PSD", TraceKind::Psd);
            panel.log_x = true;
            panel.log_y = true;
            panel.inline_legend = false;
            let paint = |panel: &mut PlotPanelState, events| {
                ctx.run(egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_plot(ui, panel, &snapshot, PlotSlot::Lower, &[], palette, 320.,
                            None, &mut None, false, chrome);
                    });
                }).shapes
            };

            let _ = paint(&mut panel, vec![]);
            let _ = paint(&mut panel, vec![]);
            let initial_bounds = panel.drawn_bounds();
            let initial_legend = panel.painted_legend.expect("floating legend should be painted");
            let hover_pos = egui::pos2(initial_legend.center().x, initial_legend.top() + 10.0);

            // Hover over first legend entry across 6 frames: must stay hovered, bounds must not explode, legend must not jump.
            for frame_idx in 0..6 {
                let _ = paint(&mut panel, vec![egui::Event::PointerMoved(hover_pos)]);
                if frame_idx >= 1 {
                    assert!(
                        panel.hovered_legend_curve.is_some(),
                        "frame {frame_idx} ({chrome:?}): hover dropped (flicker detected)"
                    );
                    assert_eq!(
                        panel.drawn_bounds(),
                        initial_bounds,
                        "frame {frame_idx} ({chrome:?}): spectrum log bounds shifted during legend hover"
                    );
                    assert_eq!(
                        panel.painted_legend,
                        Some(initial_legend),
                        "frame {frame_idx} ({chrome:?}): floating legend rect jumped during hover"
                    );
                }
            }
        }
    }

    #[test]
    fn many_curves_have_distinct_colors_and_bounded_floating_legend() {
        const CURVE_COUNT: usize = 1280;
        for dark in [false, true] {
            let colors: std::collections::HashSet<Color32> = (0..24)
                .map(|index| theme::trace_color(index, dark))
                .collect();
            assert_eq!(colors.len(), 24, "expected 24 unique trace colors for dark={dark}");
        }

        let mut ws = vna_core::workspace::Workspace::default();
        let x: Vec<f64> = (1..=32).map(|i| i as f64).collect();
        let curves: Vec<_> = (0..CURVE_COUNT).map(|idx| vna_core::workspace::WorkspaceCurve {
            id: 0,
            name: format!("VeryLongSensorChannelName_Condition_{idx:02}"),
            trace: TraceKind::Psd,
            unit: "m/s²/√Hz".into(),
            data: vna_core::workspace::CurveData::Real {
                x: x.clone(),
                y: x.iter().map(|v| Some((idx as f64 + 1.0) * 1e-3 / v)).collect(),
            },
            nonpositive_clipped: false,
            provenance: Default::default(),
        }).collect();
        let ids = ws.add_curves(curves).unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.workspace = ws.document;
        snapshot.workspace_lower = ids;

        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("many-curves-legend", "PSD", TraceKind::Psd);
        panel.inline_legend = false;
        let palette = Palette::of(false);
        for _ in 0..2 {
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(340., 210.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_plot(ui, &mut panel, &snapshot, PlotSlot::Lower, &[], palette, 165.,
                        None, &mut None, false, PlotChrome::AnalysisHeaderBar);
                });
            });
        }
        let series = panel.series(&snapshot, PlotSlot::Lower, &[], false);
        assert_eq!(series.0.len(), CURVE_COUNT);
        let distinct_series_colors: std::collections::HashSet<Color32> =
            series.0.iter().take(24).map(|c| c.color).collect();
        assert_eq!(distinct_series_colors.len(), 24, "all 24 plotted series must have unique colors");
        let legend = panel.painted_legend.expect("floating legend should be painted");
        let (plot_frame, _) = panel.painted_plot.expect("plot frame should be recorded");
        assert!(
            legend.left() >= plot_frame.left() - 0.5
                && legend.right() <= plot_frame.right() + 0.5
                && legend.top() >= plot_frame.top() - 0.5
                && legend.bottom() <= plot_frame.bottom() + 0.5,
            "floating legend {legend:?} overflowed plot frame {plot_frame:?}"
        );
    }

    #[test]
    fn main_analysis_trace_combo_lists_only_five_common_traces() {
        let ctx = egui::Context::default();
        let snapshot = Snapshot::default();
        let mut panel = PlotPanelState::new("trace-combo-five", "上图", TraceKind::Time);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640., 480.));
        let paint = |panel: &mut PlotPanelState, events| {
            ctx.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_trace_combo(ui, panel, &snapshot, 100., true, true, true);
                });
            }).shapes
        };
        let initial = paint(&mut panel, vec![]);
        let combo_pos = initial.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "Time" => Some(text.pos + text.galley.size() * 0.5),
            _ => None,
        }).expect("Time combo should be visible");
        let _ = paint(&mut panel, vec![
            egui::Event::PointerMoved(combo_pos),
            pointer_button(combo_pos, true, egui::PointerButton::Primary),
        ]);
        let _ = paint(&mut panel, vec![
            pointer_button(combo_pos, false, egui::PointerButton::Primary),
        ]);
        let popup_shapes = paint(&mut panel, vec![]);
        let texts: Vec<String> = popup_shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
            _ => None,
        }).collect();
        for &(_, expected) in analysis_main_controls::TRACES {
            assert!(texts.iter().any(|t| t == expected), "missing common trace {expected} in {texts:?}");
        }
        for hidden in ["FFT", "AutoSpec", "Impulse", "AutoCorr", "XY"] {
            assert!(!texts.iter().any(|t| t == hidden), "advanced trace {hidden} should not appear in main dropdown");
        }
    }
}
