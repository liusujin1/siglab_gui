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
mod grid_view;
#[path = "plot_labels.rs"]
mod labels;
#[path = "plot_overlay.rs"]
mod overlay_paint;
#[path = "plot_legend.rs"]
mod legend_placement;
#[path = "plot_marker.rs"]
mod marker;
#[path = "plot_ticks.rs"]
mod ticks;
#[path = "plot_wheel.rs"]
mod wheel;
use std::{collections::{BTreeMap, BTreeSet}, sync::{atomic::{AtomicUsize, Ordering}, Arc, Mutex}};
use vna_core::{
    overlays::Capture,
    resample::{self, InterpolationDefaults, PlotGrid, PlotInterpolation},
    traces::{self, PowerDisplay, TraceKind, ValueMode, XAxisUnit},
    vc,
    workspace::{CurveData, PsdResult, WorkspaceCurve},
};
use vna_formats::project::{AnalysisChannelKey, Annotation, LegendSize, PlotAppearance, PlotLabels, PlotView};
use vna_ui::{
    mimo_display::{self, MimoDisplay, PlotData, ResultMode, TimePsd},
    runtime::{DatasetEntry, PlotSlot, Snapshot, WorkspacePowerSource},
};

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
const TRACE_ACTIVE_WIDTH: f32 = 2.2;
const TRACE_CURVE_ALPHA: u8 = 225;

#[derive(Clone, Copy, PartialEq, Eq)]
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

#[derive(Default)]
struct AnalysisInteraction {
    mode: analysis_mode::Mode,
    revision: u64,
    target: Option<AnalysisPlotTarget>,
    interpolation_defaults: InterpolationDefaults,
}

#[derive(Clone, Default)]
pub(crate) struct AnalysisPlotMode(Arc<Mutex<AnalysisInteraction>>);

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
        self.0.lock().unwrap_or_else(|error| error.into_inner()).target
    }

    pub(crate) fn clear_target(&self) {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).target = None;
    }

    fn choose(&self, target: AnalysisPlotTarget) {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).target = Some(target);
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
    pub(crate) log_subplots: bool,
    host_log: bool,
    pub(crate) acquisition_value_log: Option<bool>,
    pub xy_channel: usize,
    pub xy_x_mode: ValueMode,
    pub fft_channel_plane: bool,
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
    cursor_y_before_interpolation: Option<f64>,
    // A/B markers stored in displayed linear/physical coordinates (not log10)
    pub marker_a: Option<[f64; 2]>,
    pub marker_b: Option<[f64; 2]>,
    pub marker_pick: MarkerPickMode,
    marker_follows_cursor: bool,
    marker_drag: Option<MarkerDrag>,
    pub annotations: Vec<Annotation>,
    annotation_pick: bool,
    analysis_interaction: Option<AnalysisPlotMode>,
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
    curve_manager_open: bool,
    curve_manager_selection: Option<crate::workspace_target_selection::TargetSelection<u64>>,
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
    foundation_plot: bool,
    cache: Option<(PlotKey, Arc<PlotSeries>)>,
    source_delete_pending_replot: bool,
    draw_cache: Option<(Arc<PlotSeries>, [bool; 2], usize, DrawPoints)>,
    analysis_extents: Option<(Arc<PlotSeries>, [bool; 2], Vec<[analysis_range::Extent; 2]>)>,
    legend_samples: Option<(Arc<PlotSeries>, [bool; 2], Vec<Vec<[f64; 2]>>)>,
    last_bounds: Option<vna_formats::project::AxisRanges>,
    drag_origin: Option<vna_formats::project::AxisRanges>,
    box_zoom_origin: Option<egui::Pos2>,
    detached: Vec<Arc<Mutex<DetachedPlot>>>,
    painted_plot: Option<(egui::Rect, f32)>,
    workspace_transform: Option<PlotTransform>,
    pending_image: Option<image::Request>,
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
type DrawPoints = Arc<Vec<Vec<Vec<[f64; 2]>>>>;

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
    fft_plane: bool,
    stored: bool,
    reference: Option<String>,
    correction: Option<bool>,
    original_units: bool,
    vc: [bool; 6],
    cleared: bool,
    interpolation_steps: Option<Arc<Vec<PlotInterpolation>>>,
    dark: bool,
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
            log_subplots: false,
            host_log: false,
            acquisition_value_log: None,
            xy_channel: 0,
            xy_x_mode: ValueMode::Real,
            fft_channel_plane: false,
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
            cursor_y_before_interpolation: None,
            marker_a: None,
            marker_b: None,
            marker_pick: MarkerPickMode::None,
            marker_follows_cursor: false,
            marker_drag: None,
            annotations: Vec::new(),
            annotation_pick: false,
            analysis_interaction: None,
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
            foundation_plot: false,
            cache: None,
            source_delete_pending_replot: false,
            draw_cache: None,
            analysis_extents: None,
            legend_samples: None,
            last_bounds: None,
            drag_origin: None,
            box_zoom_origin: None,
            detached: Vec::new(),
            painted_plot: None,
            workspace_transform: None,
            pending_image: None,
        }
    }

    pub fn channel_plane(&self) -> bool {
        self.trace == TraceKind::Xy || (self.trace == TraceKind::Fft && self.fft_channel_plane)
    }

    pub fn can_link_x_with(&self, other: &Self) -> bool {
        use TraceKind::*;

        #[derive(PartialEq, Eq)]
        enum AxisDomain { Time, Lag, Frequency }

        let axis_domain = |panel: &Self| {
            if panel.channel_plane() || traces::is_nyquist(panel.trace, panel.value_mode) {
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
        if self.channel_plane() || traces::is_nyquist(self.trace, self.value_mode) {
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

    pub(crate) fn choose_for_analysis(&self) {
        if let Some(mode) = &self.analysis_interaction {
            mode.choose(self.analysis_detached_id.map_or(
                AnalysisPlotTarget::Panel(self.id), AnalysisPlotTarget::Detached,
            ));
        }
    }

    fn apply_analysis_plot_action(&mut self, ctx: &egui::Context, action: analysis_mode::Action) {
        let Some(shared) = &self.analysis_interaction else { return };
        if shared.apply(action) {
            self.sync_analysis_interaction();
            ctx.request_repaint_of(egui::ViewportId::ROOT);
            let viewports = ctx.input(|input| input.raw.viewports.keys().copied().collect::<Vec<_>>());
            for viewport in viewports {
                ctx.request_repaint_of(viewport);
            }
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
            marker::snap_by_x(&curve.x, &curve.y, x).map(|[_, y]| [x, y])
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
            x_mode: self.xy_x_mode, fft_plane: self.fft_channel_plane, stored: self.show_vna_spectra,
            reference: self.vna_reference.clone(), correction: self.legacy_window_correction,
            original_units: self.legacy_display_units, vc: self.show_vc, dark,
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
        let xy_axis = if key.trace == TraceKind::Xy || (key.trace == TraceKind::Fft && key.fft_plane) {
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
                color: theme::trace_color(capture.color, dark), stroke: StrokeKind::Solid, width: 1.7, is_reference: false }
        }).collect();
        if !held.is_empty() {
            let mut labels: BTreeSet<_> = held.iter().map(|curve| self.curve_label(curve).to_owned()).collect();
            for (index, curve) in current.iter_mut().filter(|curve| !curve.is_reference).enumerate() {
                curve.label = curve_names::unique_label(&curve.label, &labels);
                labels.insert(self.curve_label(curve).to_owned());
                curve.color = theme::trace_color(held.len() + index, dark);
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
        self.cursor_y_before_interpolation = None;
    }

    fn cursor_y(&self, series: &[DisplaySeries], canonical_x: f64) -> Option<f64> {
        self.cursor_y_before_interpolation.or_else(|| {
            let (key, index) = self.cursor_sample.as_ref()?;
            let curve = series.iter().find(|curve| curve.key == *key && !self.curve_hidden(curve))?;
            let x = self.axis_unit().canonical(*curve.x.get(*index)?);
            if x != canonical_x { return None; }
            curve.y.get(*index).copied().filter(|y| y.is_finite())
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

    fn style_for(&mut self, curve: &DisplaySeries) -> &mut CurveStyleOverride {
        self.styles.entry(curve.key.clone()).or_insert_with(|| CurveStyleOverride {
            color: Some(curve.color),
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
        if curve.is_reference || self.removed_curves.len() >= 1024 {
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
        self.cursor_y_before_interpolation = self.cursor.and_then(|x| self.cursor_y(series, x));
        self.cursor_sample = None;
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
        crate::acquisition_setup::modal_backdrop(ctx, id);
        egui::Window::new(if time { "时域曲线插值" } else { "曲线插值" })
            .id(id).anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .open(&mut open).collapsible(false).resizable(false)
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

    fn draw_points(&mut self, series: &Arc<PlotSeries>, logs: [bool; 2], limit: usize) -> DrawPoints {
        if let Some((source, previous_logs, previous_limit, points)) = &self.draw_cache {
            if Arc::ptr_eq(source, series) && *previous_logs == logs && *previous_limit == limit {
                return Arc::clone(points);
            }
        }
        let points = Arc::new(series.0.iter()
            .map(|item| draw_segments(&item.x, &item.y, logs, limit)).collect());
        self.draw_cache = Some((Arc::clone(series), logs, limit, Arc::clone(&points)));
        points
    }

    fn analysis_auto_extent(&mut self, series: &Arc<PlotSeries>, logs: [bool; 2]) -> [analysis_range::Extent; 2] {
        if !self.analysis_extents.as_ref().is_some_and(|(source, scales, _)| {
            Arc::ptr_eq(source, series) && *scales == logs
        }) {
            let extents = series.0.iter().map(|curve| {
                [analysis_range::extent(&curve.x, logs[0]), analysis_range::extent(&curve.y, logs[1])]
            }).collect();
            self.analysis_extents = Some((series.clone(), logs, extents));
        }
        let mut combined = [None; 2];
        if let Some((_, _, extents)) = &self.analysis_extents {
            for (curve, extents) in series.0.iter().zip(extents) {
                if !self.curve_hidden(curve) {
                    combined = std::array::from_fn(|axis| analysis_range::merge(combined[axis], extents[axis]));
                }
            }
        }
        std::array::from_fn(|axis| combined[axis].map(|extent| analysis_range::plot_extent(extent, logs[axis], axis)))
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
        let series = self.cache.as_ref().map(|(_, series)| &series.0);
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
        })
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
    pub stroke: StrokeKind,
    pub width: f32,
    pub is_reference: bool,
}

fn trace_stroke(panel: &PlotPanelState, curve: &DisplaySeries) -> egui::Stroke {
    let style = panel.styles.get(&curve.key);
    let color = style.and_then(|item| item.color).unwrap_or(curve.color);
    let width = style.map_or(curve.width, |item| item.width);
    if curve.is_reference {
        return egui::Stroke::new(width, color);
    }
    let width = if panel.selected_curve.as_deref() == Some(curve.key.as_str()) {
        width + (TRACE_ACTIVE_WIDTH - TRACE_CURVE_WIDTH)
    } else {
        width
    };
    let color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), TRACE_CURVE_ALPHA);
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

/// Select the extrema of each bucket while preserving sample order.
pub fn decimate_preserve_peaks(x: &[f64], y: &[f64], log_x: bool, log_y: bool, max_points: usize) -> Vec<[f64; 2]> {
    let n = x.len().min(y.len());
    let mut valid: Vec<[f64; 2]> = Vec::with_capacity(n.min(max_points + 8));
    let transform = |xv: f64, yv: f64| -> Option<[f64; 2]> {
        if !xv.is_finite() || !yv.is_finite() {
            return None;
        }
        let tx = if log_x {
            if xv > 0.0 { xv.log10() } else { return None }
        } else {
            xv
        };
        let ty = if log_y {
            if yv > 0.0 { yv.log10() } else { return None }
        } else {
            yv
        };
        Some([tx, ty])
    };

    if n <= max_points {
        for i in 0..n {
            if let Some(pt) = transform(x[i], y[i]) {
                valid.push(pt);
            }
        }
        return valid;
    }

    let buckets = (max_points / 2).max(1);
    for b in 0..buckets {
        let start = b * n / buckets;
        let end = (b + 1) * n / buckets;
        if start >= end {
            continue;
        }
        let mut min_pt: Option<(usize, [f64; 2])> = None;
        let mut max_pt: Option<(usize, [f64; 2])> = None;
        for i in start..end {
            if let Some(pt) = transform(x[i], y[i]) {
                if min_pt.map_or(true, |(_, m)| pt[1] < m[1]) {
                    min_pt = Some((i, pt));
                }
                if max_pt.map_or(true, |(_, m)| pt[1] > m[1]) {
                    max_pt = Some((i, pt));
                }
            }
        }
        match (min_pt, max_pt) {
            (Some((i1, p1)), Some((i2, p2))) if i1 != i2 => {
                if i1 < i2 {
                    valid.push(p1);
                    valid.push(p2);
                } else {
                    valid.push(p2);
                    valid.push(p1);
                }
            }
            (Some((_, p1)), _) => valid.push(p1),
            _ => {}
        }
    }
    valid
}

pub fn draw_segments(x: &[f64], y: &[f64], [log_x, log_y]: [bool; 2], limit: usize) -> Vec<Vec<[f64; 2]>> {
    let count = x.len().min(y.len());
    let valid = |index: usize| x[index].is_finite() && y[index].is_finite()
        && (!log_x || x[index] > 0.) && (!log_y || y[index] > 0.);
    let mut segments = Vec::new();
    let mut start = 0;
    while start < count {
        if !valid(start) {
            start += 1;
            continue;
        }
        let end = (start + 1..count).find(|&index| !valid(index)).unwrap_or(count);
        let budget = ((end - start) * limit / count).max(2);
        segments.push(decimate_preserve_peaks(&x[start..end], &y[start..end], log_x, log_y, budget));
        start = end;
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
        for (index, curve) in series.iter_mut().enumerate() {
            curve.key = format!("host-frequency/{index}");
            curve.color = theme::trace_color(index, dark);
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
        let mut series: Vec<_> = snapshot.log_page.iter().flat_map(|plot| &plot.curves).enumerate()
            .map(|(index, curve)| {
                let mut series = workspace_curve_series(&curve.data, panel, theme::trace_color(index, dark));
                series.key = index.to_string();
                series.label.clone_from(&curve.data.name);
                series.x.clone_from_slice(curve.data.data.axis());
                series
            }).collect();
        let mut label = series.first().map_or_else(|| "数值".into(), |curve| curve.label.clone());
        if panel.log_subplots {
            series.retain(|curve| curve.y.iter().any(|value| value.is_finite()));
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
        let mut combined = (Vec::new(), String::new(), String::new(), channels_for_plot(snapshot, panel).to_vec());
        let mut color_index = 0;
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
                    curve.key = format!("data#{}/{}", entry.id, curve.key);
                    curve.color = theme::trace_color(color_index, dark);
                    color_index += 1;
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
    let display = PowerDisplay { mode: panel.value_mode, integration_index: panel.integration_index, ..Default::default() };
    let samples = spectrum.values.iter().map(|sample| *sample * panel.analysis_scale).collect::<Vec<_>>();
    let vna_core::ground::RealCurve { mut x, y } =
        traces::spectral_curve(TraceKind::Frf, &spectrum.frequencies, &samples, &display);
    if !traces::is_nyquist(TraceKind::Frf, panel.value_mode) {
        x.iter_mut().for_each(|value| *value = panel.axis_unit().display(*value));
    }
    let key = format!("paired/{}/{}->{}/{}", reference.dataset, reference.channel, response.dataset, response.channel);
    Some(series(vec![DisplaySeries { key, label, x, y, color: theme::trace_color(0, dark), stroke: StrokeKind::Solid,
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
        if !selected_archive || !series.is_empty() || entry.analysis.is_none() {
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
                    let Some((result, values)) = analysis.and_then(|result| {
                        result.channels.get(index).map(|values| (result, values))
                    }) else { continue; };
                    let y = values.workbench_coherence.as_deref().unwrap_or(&values.coherence);
                    let key = if source.is_some() { format!("ch/{channel}") } else { format!("ch_{index}") };
                    (key, coherence_points(&result.frequencies, y.iter().copied().map(Some)))
                };
                let Some((x, y)) = points.filter(|(x, _)| !x.is_empty()) else {
                    continue;
                };
                series.push(DisplaySeries {
                    key, label: label_for(channel),
                    x: x.into_iter().map(|value| x_unit.display(value)).collect(), y,
                    color: theme::trace_color(index, dark), stroke: StrokeKind::Solid,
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
                    || source.is_some() && panel.trace == TraceKind::Frf && i == analysis.options.reference_channel
                {
                    continue;
                }
                let label = label_for(&ch.name);
                if let Ok(mut curve) = analysis.curve_scaled(i, panel.trace, &display, panel.analysis_scale) {
                    if workbench_psd.is_some() && panel.trace == TraceKind::Psd {
                        (curve.x, curve.y) = curve.x.into_iter().zip(curve.y).zip(&ch.psd)
                            .filter_map(|((x, y), power)| (x > 0. && *power > 0. && y.is_finite()).then_some((x, y)))
                            .unzip();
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
                    stroke: StrokeKind::Solid,
                    width: TRACE_CURVE_WIDTH,
                    is_reference: false,
                });
            }
        } else {
            for (i, name) in meas.channel_names.iter().enumerate() {
                if !visible(i, name) {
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
    if x.is_empty() { return None; }
    x.iter_mut().for_each(|value| *value = panel.axis_unit().display(*value));
    Some(DisplaySeries {
        key: format!("ws#{}", curve.id), label, x, y, color,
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
            });
        }
    }
}

type LogTime<'a> = (&'a vna_core::logs::Source, &'a vna_core::logs::Options);

enum CsvLogTime<'a> {
    Shared(LogTime<'a>),
    PerCurve(&'a vna_ui::host_logs::Plot, &'a vna_core::workspace::Document),
}

fn host_log_time<'a>(
    plot: &'a vna_ui::host_logs::Plot, document: &'a vna_core::workspace::Document, key: &str,
) -> Option<LogTime<'a>> {
    let curve = plot.curves.get(key.parse::<usize>().ok()?)?;
    let source = document.log_sources.get(&curve.selection.0)?;
    (!source.raw_time_text.is_empty()).then_some((source, &curve.selection.1))
}

fn host_log_hover_timestamp<'a>(
    snapshot: &'a Snapshot, series: &[DisplaySeries], panel: &PlotPanelState,
    transform: &PlotTransform, pointer: egui::Pos2,
) -> Option<&'a str> {
    let x = transform.value_from_position(pointer).x;
    let (curve, index, _) = series.iter().filter(|curve| !panel.curve_hidden(curve))
        .flat_map(|curve| {
            let right = curve.x.partition_point(|sample| *sample < x);
            [right.saturating_sub(1), right].into_iter().filter_map(move |index| {
                let point = transform.position_from_point(&PlotPoint::new(
                    *curve.x.get(index)?, *curve.y.get(index)?,
                ));
                let distance = pointer.distance_sq(point);
                (distance <= 18.0_f32.powi(2)).then_some((curve, index, distance))
            })
        }).min_by(|left, right| left.2.total_cmp(&right.2))?;
    let (source, options) = host_log_time(snapshot.log_page.as_deref()?, &snapshot.workspace, &curve.key)?;
    vna_core::logs::selection_timestamp(source, options, index)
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
    let mut record = csv::StringRecord::new();
    for row in 0..max_len {
        record.clear();
        if let Some((source, options)) = log {
            record.push_field(vna_core::logs::selection_timestamp(source, options, row).unwrap_or_default());
        }
        for (_, x, y, time) in &visible {
            if let Some((source, options)) = time {
                record.push_field(vna_core::logs::selection_timestamp(source, options, row).unwrap_or_default());
            }
            for values in [x, y] {
                if let Some(value) = values.get(row).filter(|value| value.is_finite()) {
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
            _ => None,
        }
    }

    pub(crate) fn export_analysis_csv(
        &mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], dark: bool, status: &mut Option<String>,
    ) {
        if !self.has_visible_curves(snapshot, slot, visible, dark) {
            *status = Some("当前图窗没有可导出的可见曲线".into());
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
        let Some(path) = crate::dialogs::save_file("导出当前图窗数据", &name, "csv",
            &[("CSV (*.csv)", "*.csv"), ("DAT (*.dat)", "*.dat")]) else { return; };
        *status = Some(match self.write_analysis_plot(&path, &cached.0, kind) {
            Ok(()) => format!("已导出曲线：{}", path.display()),
            Err(error) => format!("导出失败：{error}"),
        });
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
        let curves: Vec<_> = series.0.iter().filter(|curve| !self.curve_hidden(curve)).collect();
        let Some(count) = curves.iter().map(|curve| curve.x.len()).max() else {
            return Err(vna_core::Error::Invalid("当前图窗没有可导出的可见曲线".into()));
        };
        let mut writer = csv::Writer::from_writer(output);
        writer.write_record(curves.iter().flat_map(|curve| {
            let label = self.curve_label(curve);
            [format!("{label}_X"), format!("{label}_Y")]
        })).map_err(vna_formats::format_error)?;
        for index in 0..count {
            writer.write_record(curves.iter().flat_map(|curve| {
                if let Some((&x, &y)) = curve.x.get(index).zip(curve.y.get(index)) {
                    [x.to_string(), y.to_string()]
                } else {
                    [String::new(), String::new()]
                }
            })).map_err(vna_formats::format_error)?;
        }
        writer.flush()?;
        Ok(())
    }

    pub(crate) fn write_csv(&mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], dark: bool,
        output: impl std::io::Write) -> vna_core::Result<()> {
        if self.foundation_plot {
            return self.write_foundation_curves(output, true, dark);
        }
        let cached = self.series(snapshot, slot, visible, dark);
        let (series, x_label, _, channels) = cached.as_ref();
        let log = if self.host_log {
            snapshot.log_page.as_deref().map(|plot| CsvLogTime::PerCurve(plot, &snapshot.workspace))
        } else {
            snapshot.plot_log(slot).and_then(|plot| {
                snapshot.workspace.log_sources.get(&plot.source)
                    .map(|source| CsvLogTime::Shared((source, &plot.options)))
            })
        };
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
            let Some(path) = crate::dialogs::save_file("导出当前图窗数据", &name, "csv",
                &[("CSV (*.csv)", "*.csv"), ("DAT (*.dat)", "*.dat")]) else { return; };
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
        let Some(path) = crate::dialogs::save_file("导出当前图窗曲线 CSV", "plot_curves.csv", "csv", crate::dialogs::CSV_FILTERS) else {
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

fn nearest_point_on_series<'a>(
    series: &'a [DisplaySeries],
    styles: &BTreeMap<String, CurveStyleOverride>,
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
        if curve.is_reference || styles.get(&curve.key).is_some_and(|style| style.hidden) {
            continue;
        }
        // Selection and data tips use original points, including points omitted by display decimation.
        for (index, (&x, &y)) in curve.x.iter().zip(&curve.y).enumerate() {
            let plotted_x = if log_axes[0] { x.log10() } else { x };
            let plotted_y = if log_axes[1] { y.log10() } else { y };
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
    active: Option<&str>,
) -> Option<(&'a DisplaySeries, usize, [f64; 2])> {
    let target = transform.value_from_position(pointer);
    let target = [target.x, target.y];
    let bounds = transform.bounds();
    let search = analysis_snap::Search {
        target: std::array::from_fn(|axis| if log_axes[axis] { 10_f64.powf(target[axis]) } else { target[axis] }),
        spans: [bounds.width(), bounds.height()],
        log_axes,
    };
    let visible = || series.iter().filter(|curve| !styles.get(&curve.key).is_some_and(|style| style.hidden));
    let curve = if let Some(active) = active {
        visible().find(|curve| curve.key == active)?
    } else {
        visible().filter_map(|curve| search.trace_score(&curve.x, &curve.y).map(|score| (score, curve)))
            .min_by(|a, b| a.0.total_cmp(&b.0))?.1
    };
    let (index, point) = search.point(&curve.x, &curve.y)?;
    Some((curve, index, point))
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
        let Some(x) = marker_x(*point, log_x) else { continue; };
        VLine::new(x).color(color).width(1.2).shapes(ui, transform, &mut lines);
        if follows_cursor {
            let Some([_, value]) = selected.and_then(|curve| marker::snap_by_x(&curve.x, &curve.y, point[0]))
            else { continue; };
            point[1] = value;
        }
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
        panel.id = match slot {
            PlotSlot::Upper => "upper-detached",
            PlotSlot::Lower => "lower-detached",
            PlotSlot::Third => "third-detached",
        };
        panel.detached.clear();
        panel.painted_plot = None;
        panel.painted_legend = None;
        panel.label_editor = None;
        panel.workspace_transform = None;
        panel.pending_image = None;
        panel.interpolation_draft = None;
        panel.clear_markers();
        panel.annotations.clear();
        panel.curve_manager_open = false;
        panel.curve_rename = None;
        panel.drag_origin = None;
        panel.box_zoom_origin = None;
        panel.restore_cursor(None);
        panel.history = Default::default();
        panel.last_bounds = None;
        panel.restore_ranges([None; 2]);
        panel
    }

    fn open_detached(&mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool], axes: Option<[String; 2]>) {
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
            closed: false,
            status: None,
        })));
    }

    pub(crate) fn open_acquisition_window(
        &mut self, lower: &Self, snapshot: &Snapshot, visible: &[bool], dark: bool,
    ) -> bool {
        if !self.has_visible_curves(snapshot, PlotSlot::Upper, visible, dark)
            && !lower.has_visible_curves(snapshot, PlotSlot::Lower, visible, dark) {
            return false;
        }
        let mut panel = self.detached_copy(PlotSlot::Upper);
        let mut lower = lower.detached_copy(PlotSlot::Lower);
        panel.title = "Top";
        lower.title = "Bottom";
        panel.set_interaction_mode((false, false));
        lower.set_interaction_mode((false, false));
        let refreshed = DetachedPlot {
            viewport: egui::ViewportId::from_hash_of("acquisition-detached"),
            title: "Current Plot Window".to_owned(),
            diagnostic: false,
            panel, lower: Some(lower), snapshot: snapshot.clone(),
            visible_channels: visible.to_vec(), closed: false, status: None,
        };
        if let Some(window) = self.detached.first() {
            let mut window = window.lock().unwrap_or_else(|error| error.into_inner());
            let tips = window.panel.data_tips_active();
            *window = refreshed;
            window.panel.toggle_data_tips(tips);
            if let Some(lower) = &mut window.lower { lower.toggle_data_tips(tips); }
        } else {
            self.detached.push(Arc::new(Mutex::new(refreshed)));
        }
        true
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlotChrome {
    Standard,
    LeftAxisSidebar,
    AnalysisHeaderBar,
    Workspace,
    Diagnostic,
    DetachedAnalysis,
    DetachedDiagnostic,
    DetachedAcquisition,
}

impl PlotChrome {
    fn context(self) -> Option<context::ContextKind> {
        use context::ContextKind;
        match self {
            Self::LeftAxisSidebar => Some(ContextKind::Acquisition),
            Self::DetachedAcquisition => Some(ContextKind::DetachedAcquisition),
            Self::AnalysisHeaderBar | Self::DetachedAnalysis | Self::Workspace => Some(ContextKind::Analysis),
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
                color, stroke: StrokeKind::Dashed, width, is_reference: true }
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
        for mut curve in incoming {
            if keep_existing {
                curve.label = curve_names::unique_label(&curve.label, &labels);
                labels.insert(curve.label.clone());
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

    pub(crate) fn retheme_foundation(&mut self, dark: bool) {
        if let Some(series) = &mut self.frozen_series {
            let previous_colors = if dark { &theme::LIGHT_TRACE_COLORS } else { &theme::DARK_TRACE_COLORS };
            for curve in Arc::make_mut(series).0.iter_mut().filter(|curve| !curve.is_reference) {
                if let Some(index) = previous_colors.iter().position(|color| *color == curve.color) {
                    curve.color = theme::trace_color(index, dark);
                }
            }
            self.cache = None;
            self.draw_cache = None;
            self.legend_samples = None;
        }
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
        !self.workspace_axis_mixed && !self.channel_plane()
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
    ) {
        self.workspace_transform = None;
        render_plot(ui, self, &Snapshot::default(), PlotSlot::Upper, &[], p, height,
            None, status, false, PlotChrome::Workspace);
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

pub fn render_plot_panel_analysis_style(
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
        link_x_group, status_toast, true, PlotChrome::AnalysisHeaderBar);
    response.contains_pointer() && ui.input(|input| {
        input.pointer.any_pressed()
    })
}

impl PlotPanelState {
    pub(crate) fn close_detached(&mut self) {
        self.detached.clear();
    }

    pub fn render_detached(&mut self, context: &egui::Context, slot: PlotSlot, p: Palette, status_toast: &mut Option<String>) {
        self.detached.retain(|handle| {
            let mut detached = handle.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(message) = detached.status.take() { *status_toast = Some(message); }
            if detached.panel.sync_analysis_interaction() {
                context.request_repaint_of(detached.viewport);
            }
            !detached.closed
        });
        for handle in &self.detached {
            show_detached_window(context, Arc::clone(handle), slot, p);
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
                let DetachedPlot { panel, lower, snapshot, visible_channels, closed, status, diagnostic, .. } = &mut *detached;
                if *closed { return; }
                let mut contents = |ui: &mut egui::Ui| {
                    ui.push_id(id, |ui| {
                        if let Some(lower) = lower {
                            render_acquisition_window(ui, [panel, lower], snapshot, visible_channels, p, status);
                        } else {
                            render_plot(ui, panel, snapshot, slot, visible_channels,
                                p, ui.available_height(), None, status, false,
                                if *diagnostic { PlotChrome::DetachedDiagnostic } else { PlotChrome::DetachedAnalysis });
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
                if *closed || status.is_some() { ctx.request_repaint_of(egui::ViewportId::ROOT); }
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

fn render_trace_combo(ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot,
    width: f32, enabled: bool, analysis: bool, common_only: bool) {
    let label = |kind, fallback| if analysis {
        analysis_trace_name(kind).unwrap_or(fallback)
    } else {
        fallback
    };
    let trace_name = ALL_TRACES
        .iter()
        .find(|(k, _)| *k == panel.trace)
        .map_or("时域波形", |&(kind, name)| label(kind, name));
    ui.add_enabled_ui(enabled, |ui| {
        egui::ComboBox::from_id_source((panel.id, "trace"))
            .selected_text(trace_name)
            .width(width)
            .show_ui(ui, |ui| {
                let choices = if common_only { analysis_main_controls::TRACES } else { ALL_TRACES };
                for &(kind, name) in choices {
                    let previous_axis = channels_for_plot(snapshot, panel).get(panel.xy_channel);
                    if ui.selectable_value(&mut panel.trace, kind, label(kind, name)).changed() {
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
                }
            });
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
            .selected_text(label)
            .width(width)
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
    let mode = if panel.value_mode == ValueMode::Linear && panel.trace != TraceKind::Autospectrum {
        ValueMode::Mag
    } else {
        panel.value_mode
    };
    let log_y = panel.acquisition_value_log.unwrap_or(panel.log_y);
    let selected = options.iter().find(|&&(_, value, log)| value == mode && log == log_y)
        .or_else(|| options.iter().find(|&&(_, value, _)| value == mode));
    let label = selected.map_or("原存档模式", |&(label, _, _)| label);
    egui::ComboBox::from_id_source((panel.id, "mode"))
        .selected_text(label)
        .width(width)
        .height((ui.ctx().screen_rect().height() * 0.5).min(320.0))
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

fn render_plot_channel_selector(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    visible_channels: &[bool],
    p: Palette,
) {
    let channels = channels_for_plot(snapshot, panel);
    ui.label(egui::RichText::new("通道选择").size(11.0).color(p.muted_text));
    theme::white_list_frame(p).show(ui, |ui| {
        ui.set_min_width(ui.available_width().max(48.0));
        if channels.is_empty() {
            ui.label(egui::RichText::new("暂无通道").size(11.0).color(p.muted_text));
            return;
        }
        for (idx, name) in channels.iter().enumerate() {
            let mut selected = panel.channel_selection.as_ref().map_or_else(
                || snapshot.channels.iter().position(|channel| channel == name)
                    .and_then(|index| visible_channels.get(index)).copied().unwrap_or(true),
                |selection| selection.contains(name),
            );
            let label = format!("{}  {}", idx + 1, name);
            if ui.checkbox(&mut selected, label).changed() {
                let selection = panel.channel_selection.get_or_insert_with(|| {
                    channels.iter().filter(|channel| snapshot.channels.iter().position(|n| n == *channel)
                        .and_then(|index| visible_channels.get(index)).copied().unwrap_or(true))
                        .cloned().collect()
                });
                selection.retain(|channel| channel != name);
                if selected {
                    selection.push(name.clone());
                }
            }
        }
    });
}

fn acquisition_curve_label<'a>(
    panel: &'a PlotPanelState, snapshot: &'a Snapshot, curve: &'a DisplaySeries,
) -> &'a str {
    let label = panel.curve_label(curve);
    if label != curve.label {
        return label;
    }
    let channel = if let Some(id) = curve.key.strip_prefix("ws#").and_then(|id| id.parse::<u64>().ok()) {
        snapshot.workspace.curves.iter().find(|source| source.id == id)
            .and_then(|source| source.provenance.metadata.get("vna_channel"))
            .and_then(serde_json::Value::as_str)
    } else {
        curve.key.strip_prefix("live_").or_else(|| curve.key.strip_prefix("ch_"))
            .and_then(|index| index.parse::<usize>().ok())
            .and_then(|index| snapshot.channels.get(index)).map(String::as_str)
    };
    channel.map_or_else(|| label.split_once(" [").map_or(label, |(name, _)| name),
        |channel| channel_label(snapshot, channel))
}

fn render_active_acquisition_curve(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, series: &[DisplaySeries], width: f32,
) {
    let active = panel.selected_curve(series);
    let active_label = active.map_or("--", |curve| acquisition_curve_label(panel, snapshot, curve));
    let mut selected = active.map(|curve| curve.key.clone());
    let spacing = ui.spacing();
    let text_width = (width - 2. * spacing.button_padding.x - spacing.icon_width - spacing.icon_spacing).max(1.);
    let mut text = egui::text::LayoutJob::simple(
        active_label.to_owned(), egui::TextStyle::Button.resolve(ui.style()),
        Color32::PLACEHOLDER, text_width,
    );
    text.wrap = egui::text::TextWrapping::truncate_at_width(text_width);
    let text = ui.fonts(|fonts| fonts.layout_job(text));
    egui::ComboBox::from_id_source((panel.id, "active_trace"))
        .width(width)
        .selected_text(text)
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

fn render_plot(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, slot: PlotSlot,
    visible_channels: &[bool], p: Palette, height: f32, link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>, allow_detach: bool, chrome: PlotChrome,
) -> egui::Response {
    if matches!(chrome, PlotChrome::AnalysisHeaderBar | PlotChrome::Workspace) {
        panel.allow_curve_removal = true;
    }
    panel.sync_analysis_interaction();
    image::poll(ui.ctx(), &mut panel.pending_image, panel.painted_plot, status_toast);
    let log_plot = snapshot.plot_log(slot);
    let log_source = log_plot.as_ref().and_then(|log| snapshot.workspace.log_sources.get(&log.source));

    let frame = match chrome {
        PlotChrome::LeftAxisSidebar => egui::Frame::none()
            .fill(p.plot_workspace_bg)
            .inner_margin(egui::Margin::symmetric(6.0, 4.0)),
        PlotChrome::AnalysisHeaderBar | PlotChrome::Workspace | PlotChrome::Diagnostic => egui::Frame::none()
            .fill(p.window_bg)
            .inner_margin(egui::Margin::symmetric(0.0, 2.0)),
        PlotChrome::Standard => theme::card_frame(p),
        PlotChrome::DetachedAnalysis | PlotChrome::DetachedDiagnostic | PlotChrome::DetachedAcquisition => egui::Frame::none()
            .fill(p.window_bg)
            .inner_margin(egui::Margin::same(3.)),
    };
    let plot_bottom = ui.next_widget_position().y + height - frame.inner_margin.bottom - frame.stroke.width;
    let mut open_detached = false;
    let mut export_csv = false;
    let mut detached_axes = None;
    let response = frame.show(ui, |ui| {
        let total_width = ui.available_width().max(64.0);
        let strip_width = if chrome == PlotChrome::LeftAxisSidebar && total_width >= 320.0 {
            (total_width - 202.0).min(196.0)
        } else {
            0.0
        };
        let mut draw_canvas_area = |ui: &mut egui::Ui, panel: &mut PlotPanelState, plot_width: f32| {
        let cached = if chrome == PlotChrome::AnalysisHeaderBar {
            let slot_name = match slot {
                PlotSlot::Upper => "图窗 1:",
                PlotSlot::Lower => "图窗 2:",
                PlotSlot::Third => "图窗 3:",
            };
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(slot_name);
                render_trace_combo(ui, panel, snapshot, 128.0, log_plot.is_none(), true, true);
                let cached = panel.series(snapshot, slot, visible_channels, p.dark);
                let series = &cached.0;
                if allow_detach && ui.button("图窗").clicked() {
                    open_detached = series.iter().any(|curve| !panel.curve_hidden(curve));
                    if !open_detached { *status_toast = Some("当前图窗没有可见曲线".into()); }
                }
                if ui.button("插值").clicked() {
                    let can_interpolate = log_plot.is_none() && panel.workspace_can_interpolate()
                        && !traces::is_nyquist(panel.trace, panel.value_mode)
                        && series.iter().any(|curve| !curve.is_reference && !panel.curve_hidden(curve));
                    if can_interpolate {
                        panel.open_interpolation(series);
                    } else {
                        *status_toast = Some("当前图窗没有可插值曲线".into());
                    }
                }
                if ui.button("导出数据").clicked() {
                    export_csv = true;
                }
                cached
            }).inner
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
        let main_plot = chrome == PlotChrome::AnalysisHeaderBar;
        let initial_empty = main_plot && snapshot.dataset.is_none() && series.is_empty()
            && panel.labels.title.is_none() && panel.labels.x.is_none() && panel.labels.y.is_none();
        let analysis_plot = matches!(chrome.context(), Some(context::ContextKind::Analysis | context::ContextKind::Diagnostic));
        let removed_last_curve = series.is_empty() && !panel.removed_curves.is_empty();
        if analysis_plot && !initial_empty && !panel.cleared && !removed_last_curve && !panel.visible_title().is_empty() {
            let title = panel.visible_title();
            let response = ui.vertical_centered(|ui| {
                ui.add(egui::Label::new(title).truncate(true).sense(egui::Sense::click()))
                    .on_hover_cursor(egui::CursorIcon::Text).on_hover_text("双击编辑")
            }).inner;
            if response.double_clicked() {
                panel.label_editor = Some(labels::Editor::text(labels::TextTarget::Title, title));
            }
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
                        .strong()
                        .size(11.5)
                        .color(p.text),
                    );
                }
            });
        }

        ui.add_space(4.0);

        let [log_x, log_y] = panel.log_axes();
        let draw_limit = (plot_width * ui.ctx().pixels_per_point() * 2.).round().clamp(256., 6000.) as usize;
        let draw = panel.draw_points(&cached, [log_x, log_y], draw_limit);
        let mut axis_labels = if matches!(chrome, PlotChrome::LeftAxisSidebar | PlotChrome::DetachedAcquisition) {
            acquisition_axis_titles(snapshot, panel, slot)
        } else {
            None
        }.unwrap_or_else(|| [x_label.clone(), y_label.clone()]);
        if initial_empty {
            axis_labels = Default::default();
        } else if main_plot && log_plot.is_none() && !panel.channel_plane()
            && !traces::is_nyquist(panel.trace, panel.value_mode)
        {
            if panel.axis_unit() == XAxisUnit::Native {
                if let Some(label) = analysis_main_controls::x_label(panel.trace) {
                    axis_labels[0] = label.into();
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

        let plot_height = (plot_bottom - ui.next_widget_position().y).max(64.0);
        let tracking = panel.tracking && !panel.annotation_pick && chrome != PlotChrome::DetachedAcquisition;
        let legend_hover = panel.painted_legend.take().is_some_and(|rect| analysis_plot && ui.rect_contains_pointer(rect));
        if legend_hover && panel.label_editor.is_none() {
            ui.input_mut(|input| labels::scroll_legend(input, &mut panel.appearance.legend_size));
        }
        let original_wheel = chrome.context().is_some();
        let wheel_angle = if original_wheel && !legend_hover && panel.label_editor.is_none() {
            ui.input(|input| {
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
            })
        } else {
            0.
        };
        let subplot_labels = panel.log_subplots.then(|| {
            series.iter().rev().map(|curve| curve.label.clone()).collect::<Vec<_>>()
        });
        let subplot_count = subplot_labels.as_ref().map(Vec::len);
        let y_spacer = grid_view::axis_spacer(ui, false, log_y);
        let y_axis = if subplot_count.is_some() {
            AxisHints::new_y()
        } else {
            AxisHints::new_y().label_spacing(0.0..=1.0)
        };
        let mut plot = Plot::new(panel.id)
            .width(plot_width)
            .height(plot_height)
            .allow_drag(false)
            .allow_boxed_zoom(false)
            .allow_scroll(!original_wheel)
            .allow_zoom(!legend_hover && wheel_angle == 0.)
            .show_x(tracking && chrome == PlotChrome::Standard)
            .show_y(tracking && chrome == PlotChrome::Standard)
            .show_background(false)
            .show_grid(false)
            .grid_spacing(egui::Rangef::new(grid_view::GRID_METRIC_STEP, 300.))
            .custom_x_axes(vec![AxisHints::new_x().label_spacing(0.0..=1.0)])
            .custom_y_axes(vec![y_axis])
            .x_grid_spacer(grid_view::axis_spacer(ui, true, log_x))
            .y_grid_spacer(move |input| {
                if let Some(count) = subplot_count {
                    (0..count).map(|index| egui_plot::GridMark { value: index as f64 + 0.5, step_size: 1. }).collect()
                } else {
                    y_spacer(input)
                }
            })
            .x_axis_formatter(move |mark, _, _| grid_view::tick_label(mark, true, log_x))
            .y_axis_formatter(move |mark, _, _| {
                if let Some(labels) = &subplot_labels {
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
        if chrome.context() == Some(context::ContextKind::Analysis) {
            plot = plot.set_margin_fraction(egui::Vec2::ZERO);
            let [x_extent, y_extent] = panel.analysis_auto_extent(&cached, [log_x, log_y]);
            if let Some([lo, hi]) = x_extent {
                plot = plot.include_x(lo).include_x(hi);
            }
            if let Some([lo, hi]) = y_extent {
                plot = plot.include_y(lo).include_y(hi);
            }
        }
        if panel.appearance.show_axis_labels {
            plot = plot.x_axis_label(axis_labels[0].clone()).y_axis_label(axis_labels[1].clone());
        }
        if let Some(group) = link_x_group {
            plot = plot.link_axis(group, true, false);
            if tracking && chrome == PlotChrome::Standard { plot = plot.link_cursor(group, true, false); }
        }
        let resetting = panel.reset_view_once;
        if resetting {
            plot = plot.reset();
            panel.reset_view_once = false;
        }

        let current_view = panel.ranges();
        let x_scale = axis_unit.display(1.);
        let plot_rect = egui::Rect::from_min_size(ui.next_widget_position(), egui::vec2(plot_width, plot_height));
        let wheel_pointer = (!resetting && wheel_angle != 0. && ui.rect_contains_pointer(plot_rect))
            .then(|| ui.input(|input| input.pointer.hover_pos())).flatten();
        let mut wheel_axes = [false; 2];
        let grid_layer = ui.painter().add(egui::Shape::Noop);
        let response = theme::show_plot(ui, plot, |plot_ui| {
            if let Some(count) = subplot_count {
                for index in 1..count {
                    plot_ui.hline(egui_plot::HLine::new(index as f64).color(p.subtle_border)
                        .width(0.6).style(LineStyle::Dashed { length: 5. }));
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

            if !resetting && plot_ui.response().dragged_by(egui::PointerButton::Middle) {
                let pointer = plot_ui.response().drag_delta();
                let [x_scale, y_scale] = plot_ui.transform().dvalue_dpos();
                plot_ui.translate_bounds(egui::vec2(
                    (-f64::from(pointer.x) * x_scale) as f32,
                    (-f64::from(pointer.y) * y_scale) as f32,
                ));
            }

            for (s, segments) in series.iter().zip(draw.iter()) {
                let style_override = panel.styles.get(&s.key);
                if style_override.map_or(false, |st| st.hidden) {
                    continue;
                }
                let name = style_override
                    .filter(|st| !st.alias.trim().is_empty())
                    .map_or(s.label.as_str(), |st| st.alias.trim());
                let pen = trace_stroke(panel, s);
                let stroke = style_override.map_or(s.stroke, |st| st.stroke);

                for segment in segments {
                    if segment.len() == 1 {
                        plot_ui.points(Points::new(segment.clone()).name(name).color(pen.color).radius(pen.width));
                    } else {
                        let line = Line::new(PlotPoints::new(segment.clone())).name(name).stroke(pen);
                        plot_ui.line(match stroke {
                            StrokeKind::Solid => line,
                            StrokeKind::Dashed => line.style(LineStyle::Dashed { length: 8.0 }),
                            StrokeKind::Dotted => line.style(LineStyle::Dotted { spacing: 5.0 }),
                        });
                        if panel.foundation_plot && panel.trace == TraceKind::ThirdOctave && !s.is_reference
                        {
                            plot_ui.points(Points::new(segment.clone()).color(pen.color).radius(2.5));
                        }
                    }
                }
            }

            let acquisition = matches!(chrome.context(),
                Some(context::ContextKind::Acquisition | context::ContextKind::DetachedAcquisition));
            for overlay in panel.visible_overlays(available_channels) {
                let stroke = if acquisition {
                    overlay_paint::stroke(overlay.color, p.dark)
                } else {
                    egui::Stroke::new(1.35, theme::trace_color(overlay.color, p.dark).gamma_multiply(0.65))
                };
                let mut curve = overlay.curve();
                let unit = panel.axis_unit();
                curve.x.iter_mut().for_each(|x| *x = unit.display(*x));
                for points in draw_segments(&curve.x, &curve.y, [log_x, log_y], draw_limit) {
                    if acquisition {
                        plot_ui.add(overlay_paint::OverlayLine::new(points, stroke));
                    } else {
                        plot_ui.line(Line::new(PlotPoints::new(points))
                            .name(format!("[叠加] {}", overlay.name))
                            .stroke(stroke)
                            .style(LineStyle::Dashed { length: 8. }));
                    }
                }
            }

        });

        grid_view::paint(ui.painter(), grid_layer, &response.transform, [log_x, log_y],
            [panel.appearance.show_grid, panel.appearance.show_grid && subplot_count.is_none()], p);
        panel.painted_plot = Some((plot_rect.intersect(ui.clip_rect()), ui.ctx().pixels_per_point()));
        if chrome == PlotChrome::Workspace {
            panel.workspace_transform = Some(response.transform.clone());
        }
        if tracking && response.response.hovered() {
            let timestamp = if panel.host_log && !log_x && !log_y {
                ui.input(|input| input.pointer.hover_pos()).and_then(|pointer| {
                    host_log_hover_timestamp(snapshot, series, panel, &response.transform, pointer)
                })
            } else {
                log_plot.as_ref().and_then(|log| {
                let source = snapshot.workspace.log_sources.get(&log.source)?;
                let pointer = ui.input(|input| input.pointer.hover_pos())?;
                let displayed = response.transform.value_from_position(pointer).x;
                let real_x = if log_x { 10_f64.powf(displayed) } else { displayed };
                let axis = log.curves.first()?.data.axis();
                vna_core::logs::cursor_timestamp(source, &log.options, axis, axis_unit.canonical(real_x))
                })
            };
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
        if !resetting {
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
        if analysis_plot && panel.appearance.show_axis_labels {
            labels::edit_axis_on_double_click(ui, ui.id().with((panel.id, "axis-label")), plot_rect, frame,
                axis_labels.each_ref().map(String::as_str), &mut panel.label_editor);
        }
        let secondary = egui::PointerButton::Secondary;
        if response.response.drag_started_by(secondary) {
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
        if let Some(font) = legend_font {
            render_plot_legend(ui, panel, &cached, &response.transform, font, p, chrome);
        }

        let picking = panel.marker_pick != MarkerPickMode::None || panel.annotation_pick;
        let primary = egui::PointerButton::Primary;
        let dragging_marker = chrome == PlotChrome::LeftAxisSidebar
            && panel.drag_marker(ui, &response.response, &response.transform, series, log_x);
        let primary_drag = response.response.dragged_by(primary) || response.response.drag_stopped_by(primary);
        let analysis_snap = panel.analysis_interaction.is_some();
        if response.response.clicked() || response.response.secondary_clicked() || primary_drag {
            panel.choose_for_analysis();
        }
        let cursor_drag = !picking && !dragging_marker && primary_drag
            && ui.input(|input| input.pointer.delta() != egui::Vec2::ZERO);
        let clicked_point = response.response.interact_pointer_pos()
            .filter(|pointer| frame.contains(*pointer) && (cursor_drag
                || (response.response.clicked() && !response.response.double_clicked())
                || response.response.secondary_clicked()))
            .and_then(|pointer| {
                if analysis_snap {
                    let active = cursor_drag.then(|| panel.context_curve(series).map(|curve| curve.key.as_str()))
                        .flatten();
                    analysis_plot_pick(series, &panel.styles, pointer, &response.transform, [log_x, log_y], active)
                } else {
                    nearest_point_on_series(series, &panel.styles, pointer, &response.transform, [log_x, log_y])
                }
            });
        if let Some((curve, index, snapped)) = clicked_point {
            panel.selected_curve = Some(curve.key.clone());
            if !picking && (response.response.clicked() || cursor_drag) {
                panel.apply_analysis_plot_action(ui.ctx(), analysis_mode::Action::PickPoint);
                if tracking || (panel.analysis_interaction.is_some() && panel.tracking) {
                    panel.cursor = Some(axis_unit.canonical(snapped[0]));
                    panel.cursor_sample = Some((curve.key.clone(), index));
                    panel.cursor_y_before_interpolation = None;
                    if panel.marker_follows_cursor {
                        panel.marker_b = Some(snapped);
                    }
                }
            }
            if response.response.clicked() {
                if panel.annotation_pick && panel.annotations.len() < 1024 {
                    panel.annotations.push(Annotation {
                        x: axis_unit.canonical(snapped[0]), y: snapped[1],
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
                render_original_plot_menu(ui, panel, series, kind);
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
        let analysis_menu = chrome.context() == Some(context::ContextKind::Analysis);
        render_curve_dialogs(ui, panel, series, analysis_menu);
        labels::render_editor(ui, ui.id().with((panel.id, "label-editor")), &mut panel.label_editor,
            &mut panel.labels, &mut panel.appearance.legend_size);
        if let Some(canonical) = panel.cursor.filter(|_| panel.tracking && !panel.annotation_pick
            && chrome != PlotChrome::DetachedAcquisition)
        {
            let analysis = panel.analysis_interaction.is_some();
            let [r, g, b, _] = p.plot_bg.to_array();
            let colors = analysis_readout::Colors::cursor([r, g, b]);
            let cursor_color = if analysis { rgb(colors.line) } else { p.accent.gamma_multiply(0.65) };
            let x = axis_unit.display(canonical);
            let coordinate = if analysis { analysis_snap::Search::coordinate(x, log_x) }
                else if log_x { x.log10() } else { x };
            let pixel_x = response.transform.position_from_point_x(coordinate);
            if (frame.left()..=frame.right()).contains(&pixel_x) {
                let painter = ui.painter().with_clip_rect(frame);
                painter.line_segment(
                    [egui::pos2(pixel_x, frame.top()), egui::pos2(pixel_x, frame.bottom())],
                    egui::Stroke::new(if analysis { 1.4 } else { 1. }, cursor_color),
                );
                let y = panel.cursor_y(series, canonical).filter(|y| analysis || !log_y || *y > 0.);
                if let Some(y) = y {
                    let plotted_y = if analysis { analysis_snap::Search::coordinate(y, log_y) }
                        else if log_y { y.log10() } else { y };
                    let point = response.transform.position_from_point(&PlotPoint::new(coordinate, plotted_y));
                    if frame.contains(point) && analysis {
                        let stroke = egui::Stroke::new(1.8, cursor_color);
                        for delta in [egui::vec2(5., 0.), egui::vec2(0., 5.)] {
                            painter.line_segment([point - delta, point + delta], stroke);
                        }
                        let text = analysis_values(x, y);
                        let galley = painter.layout_no_wrap(text, egui::FontId::proportional(11.), rgb(colors.text));
                        let size = galley.size() + egui::vec2(8., 4.);
                        let origin = analysis_readout_origin(&response.transform, point, [coordinate, plotted_y], size);
                        draw_analysis_readout(&painter, origin, size, galley, &colors, 0.9);
                    } else if frame.contains(point) {
                        painter.circle_stroke(point, 4., egui::Stroke::new(1.5, p.accent));
                        let mut label = format!("X {}\nY {}", format_eng(x), format_eng(y));
                        if panel.host_log {
                            if let Some(time) = panel.cursor_sample.as_ref().and_then(|(key, row)| {
                                let (source, options) = host_log_time(snapshot.log_page.as_deref()?, &snapshot.workspace, key)?;
                                vna_core::logs::selection_timestamp(source, options, *row)
                            }) {
                                label.push_str(&format!("\n时间 {time}"));
                            }
                        }
                        let galley = painter.layout_no_wrap(label, egui::FontId::proportional(11.), p.text);
                        let size = galley.size() + egui::vec2(8., 4.);
                        let origin = point + egui::vec2(6., -size.y - 4.);
                        let origin = frame.shrink(1.).clamp(origin).min(frame.right_bottom() - size);
                        painter.rect_filled(egui::Rect::from_min_size(origin, size), 2., p.window_bg);
                        painter.galley(origin + egui::vec2(4., 2.), galley, p.text);
                    }
                }
            }
        }
        if let Some(rect) = zoom_preview {
            let painter = ui.painter().with_clip_rect(frame);
            painter.rect_filled(rect, 0., p.accent.gamma_multiply(0.18));
            painter.rect_stroke(rect, 0., egui::Stroke::new(1., p.accent));
        }
        render_annotations(ui, panel, series, &response.transform, axis_unit, [log_x, log_y], p);
        };

        if strip_width > 0.0 {
            let strip_height = (plot_bottom - ui.next_widget_position().y).max(64.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(strip_width, strip_height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                        ui.spacing_mut().button_padding = egui::vec2(6.0, 3.0);
                        egui::ScrollArea::vertical()
                            .id_source((panel.id, "axis_strip_scroll"))
                            .max_height(strip_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let panel_heading = match slot {
                                    PlotSlot::Upper => "Upper",
                                    PlotSlot::Lower => "Lower",
                                    PlotSlot::Third => "Transfer",
                                };
                                ui.vertical_centered(|ui| {
                                    ui.label(egui::RichText::new(panel_heading).strong().size(12.5).color(p.accent));
                                });
                                let inner_w = (strip_width - 10.0).max(60.0);
                                let combo_w = (inner_w - 22.0).max(48.0);
                                // Row 1: x: [linear / log]
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new("x:").size(11.5).color(p.text));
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
                                // Row 2: y: [trace kind: y(t) / aspec / CumPSD / xfer / coh / ...]
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new("y:").size(11.5).color(p.text));
                                    render_acquisition_trace_combo(ui, panel, snapshot, combo_w, log_plot.is_none());
                                });
                                // Row 3: full-width value mode (real / mag / imag / dB / log mag / phase)
                                render_acquisition_mode_combo(ui, panel, inner_w);
                                let active_width = (inner_w - 40.0).max(44.0);
                                ui.horizontal(|ui| {
                                    if panel.channel_plane() {
                                        ui.label(egui::RichText::new("X").size(11.0).color(p.text));
                                        let ch_list = channels_for_plot(snapshot, panel);
                                        let active_name = ch_list.get(panel.xy_channel)
                                            .or_else(|| ch_list.first()).map_or("--", String::as_str);
                                        egui::ComboBox::from_id_source((panel.id, "active_ch"))
                                            .width(active_width)
                                            .selected_text(active_name)
                                            .show_ui(ui, |ui| {
                                                for (idx, name) in ch_list.iter().enumerate() {
                                                    ui.selectable_value(&mut panel.xy_channel, idx, name);
                                                }
                                            });
                                    } else {
                                        ui.label(egui::RichText::new("active").size(11.0).color(p.text));
                                        let series = panel.series(snapshot, slot, visible_channels, p.dark);
                                        render_active_acquisition_curve(ui, panel, snapshot, &series.0, active_width);
                                    }
                                });
                                // Row 5: 通道选择 + white checkbox list box
                                render_plot_channel_selector(ui, panel, snapshot, visible_channels, p);
                            });
                    },
                );
                ui.add_space(4.0);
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
        } else if chrome == PlotChrome::AnalysisHeaderBar {
            draw_canvas_area(ui, panel, total_width);
        } else {
            draw_canvas_area(ui, panel, total_width);
        }
    }).response;
    if let Some(grid) = panel.render_interpolation(ui.ctx()) {
        let current = panel.series(snapshot, slot, visible_channels, p.dark);
        *status_toast = Some(match panel.apply_interpolation(&current.0, grid) {
            Ok(count) => interpolation_status::completed(grid, count),
            Err(error) => error.to_string(),
        });
    }
    if export_csv {
        panel.choose_for_analysis();
        if chrome == PlotChrome::AnalysisHeaderBar {
            panel.export_analysis_csv(snapshot, slot, visible_channels, p.dark, status_toast);
        } else {
            panel.export_csv(snapshot, slot, visible_channels, p.dark, status_toast);
        }
    }
    if open_detached {
        panel.choose_for_analysis();
        panel.open_detached(snapshot, slot, visible_channels, detached_axes);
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
        panel.pending_image = Some(image::Request::Queued(action));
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
                ui.menu_button("曲线类型", |ui| {
                    render_trace_combo(ui, self, snapshot, 128., log.is_none(), true, false);
                });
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
    ui: &mut egui::Ui, panel: &mut PlotPanelState, series: &[DisplaySeries], kind: context::ContextKind,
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
                if clicked { panel.change_view([None; 2]); }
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
            Command::Rename => {
                let selected = panel.context_curve(series);
                let clicked = ui.add_enabled(selected.is_some(), egui::Button::new(label)).clicked();
                if let Some(curve) = selected.filter(|_| clicked) { panel.start_curve_rename(curve); }
                clicked
            }
            Command::LegendSize => {
                let clicked = ui.button(label).clicked();
                if clicked {
                    panel.label_editor = Some(labels::Editor::Legend(labels::legend_points(panel.appearance.legend_size)));
                }
                clicked
            }
            Command::Delete => {
                let selected = panel.context_curve(series).filter(|curve| !curve.is_reference);
                let clicked = ui.add_enabled(selected.is_some() && panel.removed_curves.len() < 1024,
                    egui::Button::new(label)).clicked();
                if let Some(curve) = selected.filter(|_| clicked) {
                    panel.remove_curve(curve, series);
                    panel.restore_ranges([None; 2]);
                }
                clicked
            }
            Command::Manage => {
                let clicked = ui.add_enabled(!series.is_empty(), egui::Button::new(label)).clicked();
                if clicked {
                    panel.curve_manager_open = true;
                }
                clicked
            }
            Command::Copy => {
                let clicked = ui.add_enabled(has_data && panel.pending_image.is_none(), egui::Button::new(label)).clicked();
                if clicked {
                    panel.pending_image = Some(image::Request::Queued(image::Action::copy()));
                    ui.ctx().request_repaint();
                }
                clicked
            }
        };
        if close { ui.close_menu(); }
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
    if ui.add_enabled(selected.is_some(), egui::Button::new("重命名图例")).clicked() {
        if let Some(curve) = selected {
            panel.start_curve_rename(curve);
        }
        ui.close_menu();
    }
    if allow_hide && ui.add_enabled(selected.is_some(), egui::Button::new("隐藏当前曲线")).clicked() {
        if let Some(curve) = selected {
            panel.style_for(curve).hidden = true;
            panel.skip_unusable_selection(series);
        }
        ui.close_menu();
    }
    if panel.allow_curve_removal && ui.add_enabled(selected.is_some() && panel.removed_curves.len() < 1024,
        egui::Button::new("删除当前曲线")).clicked() {
        if let Some(curve) = selected {
            panel.remove_curve(curve, series);
        }
        ui.close_menu();
        ui.ctx().request_repaint();
    }
    let manageable = series.iter().any(|curve| !curve.is_reference);
    if ui.add_enabled(manageable, egui::Button::new("管理当前图窗曲线")).clicked() {
        panel.curve_manager_open = true;
        ui.close_menu();
    }
}

fn render_analysis_curve_manager(ui: &egui::Ui, panel: &mut PlotPanelState, series: &[DisplaySeries]) {
    use crate::workspace_target_selection::TargetKey;

    let key = |curve: &DisplaySeries| egui::Id::new(&curve.key).value();
    let available: Vec<_> = series.iter().filter(|item| !item.is_reference).map(key).collect();
    let id = ui.id().with((panel.id, "analysis-curve-manager"));
    let focus = id.with("table");
    let ctx = ui.ctx();
    if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        panel.curve_manager_open = false;
        panel.curve_manager_selection = None;
        return;
    }
    let just_opened = panel.curve_manager_selection.is_none();
    let mut selection = panel.curve_manager_selection.take().unwrap_or_default();
    selection.retain(&available);
    if just_opened {
        if series.first().is_some_and(|item| !item.is_reference) {
            selection.focus(&available);
        }
        ctx.memory_mut(|memory| memory.request_focus(focus));
    }
    crate::acquisition_setup::modal_backdrop(ctx, id);
    let mut open = true;
    let close = egui::Window::new("当前图窗曲线").id(id).open(&mut open).collapsible(false)
        .default_width(550.).show(ctx, |ui| {
            const TABLE_HEIGHT: f32 = 238.;
            let focused = ui.memory(|memory| memory.has_focus(focus));
            let mut scroll_to = None;
            if focused {
                ui.memory_mut(|memory| memory.set_focus_lock_filter(focus, egui::EventFilter {
                    horizontal_arrows: true, vertical_arrows: true, ..Default::default()
                }));
                let before = selection.current_index(&available);
                let page = (TABLE_HEIGHT / (ui.spacing().interact_size.y + 5.0)) as usize;
                ui.input_mut(|input| input.events.retain(|event| {
                    let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { return true };
                    if modifiers.alt { return true; }
                    let action = match key {
                        egui::Key::ArrowUp => TargetKey::Up,
                        egui::Key::ArrowDown => TargetKey::Down,
                        egui::Key::Home if modifiers.command => TargetKey::Home,
                        egui::Key::End if modifiers.command => TargetKey::End,
                        egui::Key::PageUp => TargetKey::PageUp,
                        egui::Key::PageDown => TargetKey::PageDown,
                        egui::Key::Space => TargetKey::Space,
                        egui::Key::A if modifiers.command && !modifiers.shift => TargetKey::All,
                        _ => return true,
                    };
                    if selection.current_index(&available).is_some() {
                        selection.key(&available, action, page.max(1), modifiers.command, modifiers.shift);
                    } else if matches!(action, TargetKey::All) {
                        selection.replace(available.clone());
                    }
                    false
                }));
                scroll_to = selection.current_index(&available).filter(|index| Some(*index) != before)
                    .map(|index| available[index]);
            }
            let current = selection.current_index(&available).map(|index| available[index]);
            egui::ScrollArea::vertical().max_height(TABLE_HEIGHT).show(ui, |ui| {
                ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
                egui::Grid::new("analysis-curve-rows").striped(true).num_columns(3)
                    .spacing([12., 5.]).show(ui, |ui| {
                    for label in ["曲线", "类型", "来源"] { ui.strong(label); }
                    ui.end_row();
                    for item in series {
                        let item_id = key(item);
                        let selected = selection.selected().contains(&item_id);
                        let (kind, source) = if item.is_reference {
                            ("参考线", "参考标准")
                        } else {
                            (if panel.foundation_plot { "数据" } else { panel.detached_title() }, "当前图窗数据")
                        };
                        let mut row = egui::Rect::NOTHING;
                        let mut clicked = false;
                        for (label, width) in [(panel.curve_label(item), 230.), (kind, 125.), (source, 105.)] {
                            let mut text = egui::text::LayoutJob::simple(label.to_owned(),
                                egui::TextStyle::Button.resolve(ui.style()), ui.visuals().text_color(), width);
                            text.wrap.max_rows = 1;
                            text.wrap.break_anywhere = true;
                            let sense = egui::Sense { focusable: false, ..egui::Sense::click() };
                            let button = egui::Button::new(text).selected(selected).min_size(egui::vec2(width, 0.)).sense(sense);
                            let response = ui.add_enabled(!item.is_reference, button).on_hover_text(label);
                            row = row.union(response.rect);
                            clicked |= response.clicked();
                        }
                        if focused && current == Some(item_id) {
                            ui.painter().rect_stroke(row.shrink(1.), 0., ui.visuals().selection.stroke);
                        }
                        if scroll_to == Some(item_id) && !ui.clip_rect().contains_rect(row) {
                            ui.scroll_to_rect(row, Some(egui::Align::Center));
                        }
                        if let Some(index) = clicked.then(|| available.iter().position(|&id| id == item_id)).flatten() {
                            ui.memory_mut(|memory| memory.request_focus(focus));
                            let modifiers = ui.input(|input| input.modifiers);
                            selection.click(&available, index, modifiers.command, modifiers.shift);
                        }
                        ui.end_row();
                    }
                });
            });
            let mut close = false;
            ui.horizontal(|ui| {
                if ui.button("全选").clicked() {
                    selection.replace(available.clone());
                }
                if ui.button("全不选").clicked() {
                    selection.replace(Vec::new());
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = ui.button("关闭").clicked();
                    let selected = selection.selected();
                    let removals: Vec<_> = series.iter().filter(|item| !item.is_reference && selected.contains(&key(item))).collect();
                    if ui.add_enabled(!removals.is_empty(), egui::Button::new("删除选中")).clicked() {
                        for item in removals {
                            panel.remove_curve(item, series);
                        }
                        panel.restore_ranges([None; 2]);
                        close = true;
                    }
                });
            });
            close
        }).and_then(|result| result.inner).unwrap_or(false);
    panel.curve_manager_open = open && !close;
    panel.curve_manager_selection = panel.curve_manager_open.then_some(selection);
}

fn render_curve_dialogs(ui: &egui::Ui, panel: &mut PlotPanelState, series: &[DisplaySeries], analysis: bool) {
    if panel.curve_manager_open && analysis {
        render_analysis_curve_manager(ui, panel, series);
    } else if panel.curve_manager_open {
        let id = ui.id().with((panel.id, "curve-manager"));
        let mut open = true;
        let close = egui::Window::new("当前图窗曲线").id(id).open(&mut open)
            .default_width(430.).show(ui.ctx(), |ui| {
                let mut close = false;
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
                    if ui.button("重置样式").clicked() {
                        panel.styles.clear();
                    }
                    close = ui.button("关闭").clicked();
                });
                egui::ScrollArea::vertical().max_height(246.).show(ui, |ui| {
                    for curve in series.iter().filter(|curve| !curve.is_reference) {
                        ui.push_id(&curve.key, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                let mut visible = !panel.curve_hidden(curve);
                                if ui.checkbox(&mut visible, "").on_hover_text("显示曲线").changed() {
                                    panel.style_for(curve).hidden = !visible;
                                }
                                let mut color = panel.styles.get(&curve.key).and_then(|style| style.color).unwrap_or(curve.color);
                                if ui.color_edit_button_srgba(&mut color).changed() {
                                    panel.style_for(curve).color = Some(color);
                                }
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
                                }
                                if response.double_clicked() || ui.small_button("重命名").clicked() {
                                    panel.start_curve_rename(curve);
                                }
                            });
                        });
                    }
                });
                close
            }).and_then(|result| result.inner).unwrap_or(false);
        panel.curve_manager_open = open && !close;
        panel.skip_unusable_selection(series);
    }
    if let Some(mut rename) = panel.curve_rename.take() {
        let Some(curve) = series.iter().find(|curve| curve.key == rename.key) else { return; };
        let mut open = true;
        let mut finished = false;
        egui::Window::new("重命名图例").id(ui.id().with((panel.id, "curve-rename")))
            .open(&mut open).collapsible(false).resizable(false).show(ui.ctx(), |ui| {
                let field = ui.add(egui::TextEdit::singleline(&mut rename.draft).desired_width(230.).char_limit(512));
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
    ui: &mut egui::Ui, panel: &mut PlotPanelState, plot_series: &Arc<PlotSeries>,
    transform: &PlotTransform, font: egui::FontId, p: Palette, chrome: PlotChrome,
) {
    use legend_placement::Corner;
    let (series, _, _, channels) = plot_series.as_ref();
    let frame = *transform.frame();
    let compact_columns = chrome == PlotChrome::DetachedAcquisition;
    let analysis = matches!(chrome.context(), Some(context::ContextKind::Analysis | context::ContextKind::Diagnostic));
    let acquisition = matches!(chrome.context(),
        Some(context::ContextKind::Acquisition | context::ContextKind::DetachedAcquisition));
    let data = series.iter().filter(|curve| !panel.curve_hidden(curve)).map(|curve| {
        ((analysis || !curve.is_reference).then_some(curve), panel.curve_label(curve).to_owned(), trace_stroke(panel, curve))
    });
    let overlays = panel.visible_overlays(channels).filter(|_| !acquisition).map(|overlay| {
        let color = theme::trace_color(overlay.color, p.dark).gamma_multiply(0.65);
        (None, format!("[叠加] {}", overlay.name), egui::Stroke::new(1.35, color))
    });
    let markers = [(panel.marker_a, "标记 A", Color32::from_rgb(201, 133, 31)), (panel.marker_b, "标记 B", p.accent)]
        .into_iter().filter(|_| !acquisition)
        .filter_map(|(value, label, color)| value.map(|_| (None, label.to_owned(), egui::Stroke::new(2., color))));
    let rows: Vec<_> = data.chain(overlays).chain(markers).collect();
    if rows.is_empty() || frame.width() < 90. || frame.height() < 42. { return; }
    let label_width = rows.iter().map(|(_, label, _)| ui.painter().layout_no_wrap(label.clone(), font.clone(), p.text).size().x)
        .fold(0., f32::max);
    let columns = if compact_columns {
        ((frame.width() - 16.) / 65.).floor().clamp(1., 4.) as usize
    } else {
        1
    }.min(rows.len());
    let spacing = 4.;
    let gaps = (columns - 1) as f32 * spacing;
    let item_width = if compact_columns {
        (label_width + 21.).min((frame.width() - 16. - gaps) / columns as f32)
    } else {
        label_width.min((frame.width() * 0.48).max(65.)) + 27.
    };
    let width = columns as f32 * item_width + gaps;
    let height = (frame.height() * 0.53).max(30.);
    let corner = panel.legend_corner(plot_series, panel.log_axes(), transform.bounds(), channels,
        rows.iter().map(|(_, label, _)| label.chars().count()));
    let row_height = ui.fonts(|fonts| fonts.row_height(&font)).max(10.);
    let row_count = (rows.len() + columns - 1) / columns;
    let content_height = (row_count as f32 * row_height + (row_count - 1) as f32 * ui.spacing().item_spacing.y)
        .min(height);
    let x = match corner {
        Corner::TopLeft | Corner::BottomLeft => frame.left() + 6.,
        Corner::TopRight | Corner::BottomRight => frame.right() - width - 6.,
    };
    let y = match corner {
        Corner::TopLeft | Corner::TopRight => frame.top() + 6.,
        Corner::BottomLeft | Corner::BottomRight => frame.bottom() - content_height - 6.,
    };
    let origin = egui::pos2(x, y);
    let area = egui::Rect::from_min_size(origin, egui::vec2(width, height));
    let mut legend = ui.child_ui_with_id_source(area, egui::Layout::top_down(egui::Align::Min), (panel.id, "legend"));
    legend.set_clip_rect(frame.intersect(ui.clip_rect()));
    let background = legend.painter().add(egui::Shape::Noop);
    let response = egui::ScrollArea::vertical().max_height(height).show(&mut legend, |ui| {
        ui.set_width(width);
        ui.spacing_mut().interact_size.y = row_height;
        for row in rows.chunks(columns) {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = spacing;
                for &(curve, ref label, pen) in row {
                    ui.push_id(curve.map_or(label.as_str(), |item| item.key.as_str()), |ui| {
                        ui.allocate_ui(egui::vec2(item_width, row_height), |ui| {
                            let (swatch, _) = ui.allocate_exact_size(egui::vec2(10., 10.), egui::Sense::hover());
                            ui.painter().line_segment([swatch.left_center(), swatch.right_center()], pen);
                            let selected = curve.is_some_and(|item| panel.selected_curve.as_deref() == Some(item.key.as_str()));
                            let text = egui::RichText::new(label).font(font.clone()).color(if selected { p.accent } else { p.text });
                            let sense = if compact_columns { egui::Sense::hover() } else { egui::Sense::click() };
                            let response = ui.add(egui::Label::new(text).truncate(true).sense(sense))
                                .on_hover_text(label);
                            if let Some(curve) = curve.filter(|_| !compact_columns) {
                                if response.clicked() || response.secondary_clicked() {
                                    panel.selected_curve = Some(curve.key.clone());
                                }
                                if response.double_clicked() {
                                    panel.start_curve_rename(curve);
                                }
                                response.context_menu(|ui| {
                                    if let Some(kind) = chrome.context() {
                                        render_original_plot_menu(ui, panel, series, kind);
                                    } else {
                                        curve_commands(ui, panel, series, true);
                                    }
                                });
                            }
                        });
                    });
                }
            });
        }
    });
    let size = egui::vec2(response.inner_rect.width(), response.content_size.y.min(response.inner_rect.height()));
    let background_rect = egui::Rect::from_min_size(response.inner_rect.min, size);
    panel.painted_legend = Some(background_rect.expand(3.).intersect(ui.clip_rect()).intersect(frame));
    legend.painter().set(background, egui::Shape::rect_filled(background_rect.expand(3.), 4., p.legend_bg));
    legend.painter().rect_stroke(background_rect.expand(3.), 4., egui::Stroke::new(0.8, p.legend_border));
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

fn draw_analysis_readout(
    painter: &egui::Painter, origin: egui::Pos2, size: egui::Vec2,
    galley: Arc<egui::Galley>, colors: &analysis_readout::Colors, border: f32,
) {
    let [r, g, b, a] = colors.fill;
    painter.rect(egui::Rect::from_min_size(origin, size), 0.,
        Color32::from_rgba_unmultiplied(r, g, b, a),
        egui::Stroke::new(border, rgb(colors.border)));
    painter.galley(origin + (size - galley.size()) / 2., galley, rgb(colors.text));
}

fn render_annotations(
    ui: &egui::Ui, panel: &mut PlotPanelState, series: &[DisplaySeries], transform: &PlotTransform,
    axis_unit: XAxisUnit, log_axes: [bool; 2], p: Palette,
) {
    let frame = *transform.frame();
    let clipped = frame.intersect(ui.clip_rect());
    let painter = ui.painter().with_clip_rect(clipped);
    let mut remove = None;
    let mut activated = false;
    let primary = egui::PointerButton::Primary;
    let analysis_snap = panel.analysis_interaction.is_some();
    for (index, annotation) in panel.annotations.iter_mut().enumerate() {
        let values = [axis_unit.display(annotation.x), annotation.y];
        let [x, y] = std::array::from_fn(|i| if log_axes[i] { values[i].log10() } else { values[i] });
        let mut anchor = transform.position_from_point(&PlotPoint::new(x, y));
        if !frame.contains(anchor) { continue; }
        let id = ui.id().with((panel.id, "annotation", index));
        let point = egui::Rect::from_center_size(anchor, egui::Vec2::splat(14.));
        let point_response = ui.interact(point.intersect(clipped), id, egui::Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::Grab);
        if !analysis_snap && point_response.dragged_by(primary) {
            if let Some(pointer) = point_response.interact_pointer_pos() {
                anchor = frame.clamp(pointer);
            }
        } else if point_response.drag_stopped_by(primary) || (analysis_snap && point_response.dragged_by(primary)) {
            let pointer = ui.input(|input| input.pointer.latest_pos());
            if let Some((curve, _, [x, y])) = pointer.and_then(|pointer| {
                if analysis_snap {
                    analysis_plot_pick(series, &panel.styles, frame.clamp(pointer), transform, log_axes,
                        panel.selected_curve.as_deref().or(annotation.curve_key.as_deref()))
                } else {
                    nearest_point_on_series(series, &panel.styles, frame.clamp(pointer), transform, log_axes)
                }
            }) {
                annotation.x = axis_unit.canonical(x);
                annotation.y = y;
                annotation.curve_key = Some(curve.key.clone());
                if analysis_snap {
                    let x = analysis_snap::Search::coordinate(x, log_axes[0]);
                    let y = analysis_snap::Search::coordinate(y, log_axes[1]);
                    anchor = transform.position_from_point(&PlotPoint::new(x, y));
                } else {
                    panel.selected_curve = Some(curve.key.clone());
                }
                ui.ctx().request_repaint();
            }
        }
        let colors = analysis_readout::Colors::ANNOTATION;
        let (text, text_color) = if analysis_snap {
            let text = if annotation.name.trim().is_empty() {
                analysis_values(axis_unit.display(annotation.x), annotation.y)
            } else {
                annotation.name.clone()
            };
            (text, rgb(colors.text))
        } else {
            (annotation_text(annotation, axis_unit), p.text)
        };
        let galley = painter.layout(text, egui::TextStyle::Small.resolve(ui.style()), text_color, (frame.width() * 0.55).max(20.));
        let label_size = galley.size() + egui::vec2(10., 6.);
        let quadrant_offset = |quadrant| {
            let [x, y] = analysis_readout::quadrant_anchor(quadrant);
            -egui::vec2(x * label_size.x, y * label_size.y)
        };
        let offset = if let Some(quadrant) = annotation.label_quadrant.filter(|_| analysis_snap) {
            quadrant_offset(quadrant)
        } else if let Some([x, y]) = annotation.label_offset {
            egui::vec2(x, y)
        } else {
            if analysis_snap {
                let value = transform.value_from_position(anchor);
                analysis_readout_origin(transform, anchor, [value.x, value.y], label_size) - anchor
            } else {
                let dx = if anchor.x + label_size.x + 9. > frame.right() { -label_size.x - 9. } else { 9. };
                let dy = if anchor.y - label_size.y - 7. < frame.top() { 7. } else { -label_size.y - 7. };
                egui::vec2(dx, dy)
            }
        };
        let label_bounds = egui::Rect::from_min_max(frame.min, (frame.max - label_size).max(frame.min));
        let mut label_position = label_bounds.clamp(anchor + offset);
        let label_response = ui.interact(egui::Rect::from_min_size(label_position, label_size).intersect(clipped),
            id.with("label"), egui::Sense::click_and_drag()).on_hover_cursor(egui::CursorIcon::Move);
        let moving_label = label_response.dragged_by(primary)
            || (analysis_snap && label_response.drag_stopped_by(primary));
        if moving_label && analysis_snap {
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
        if analysis_snap {
            painter.circle(anchor, 4.5, Color32::from_rgb(255, 245, 157), egui::Stroke::new(0.8, rgb(colors.border)));
            draw_analysis_readout(&painter, label.min, label_size, galley, &colors, 0.8);
        } else {
            painter.line_segment([anchor, label.clamp(anchor)], egui::Stroke::new(1., p.accent));
            painter.rect(label, 3., p.panel_bg, egui::Stroke::new(1., p.accent));
            painter.galley(label.min + egui::vec2(5., 3.), galley, p.text);
            painter.circle_filled(anchor, 4., p.accent);
        }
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
mod tests {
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
                egui::CentralPanel::default().show(ctx, |ui| panel.render_workspace_plot(ui, palette, 350., &mut None));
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
                            &[], Palette::of(false), 270., None, &mut None) {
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

    fn shape_label(shapes: &[egui::epaint::ClippedShape], label: &str) -> Option<egui::Pos2> {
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
    fn analysis_main_header_uses_original_choices_and_opens_with_the_visible_axes() {
        let ctx = egui::Context::default();
        let mut panel = PlotPanelState::new("analysis_header", "上图", TraceKind::Time);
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
        let header = ["图窗 1:", "Time", "图窗", "插值", "导出数据"]
            .map(|label| shape_label(&initial, label).unwrap());
        assert!(header.windows(2).all(|pair| pair[0].x < pair[1].x));
        let menu = click(&mut panel, &empty, header[1]);
        let modes = ["PSD", "CumPSD", "Trans", "Coherence"]
            .map(|label| shape_label(&menu, label).unwrap().y);
        assert!(modes.windows(2).all(|pair| pair[0] < pair[1]));
        click(&mut panel, &empty, egui::pos2(425., 250.));
        click(&mut panel, &empty, header[2]);
        assert!(panel.detached.is_empty());

        let mut loaded = interaction_snapshot();
        loaded.revision = 1;
        let drawn = click(&mut panel, &loaded, egui::pos2(425., 250.));
        assert!(shape_label(&drawn, "Time (s)").is_some());
        click(&mut panel, &loaded, header[2]);
        let detached = panel.detached[0].lock().unwrap();
        assert_eq!(status.as_deref(), Some("当前图窗没有可见曲线"));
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
                let position = shape_label(&shapes, text);
                assert!(!position.is_some_and(|point| point.y >= frame.bottom()));
            }
            assert!(shape_label(&shapes, "2").is_some_and(|point| point.x < frame.left()));
            assert!(shape_label(&shapes, "3").is_some_and(|point| point.x < frame.left()));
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
                for (label, size) in [("Time (s)", 12.), ("0.4", 12.), ("Reference [V]", legend_size)] {
                    let font = shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == label =>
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
    fn rendered_legends_avoid_a_dense_corner_in_main_and_detached_plots() {
        let mut snapshot = interaction_snapshot();
        let curves = &mut Arc::make_mut(&mut snapshot.workspace).curves;
        curves[0].data = CurveData::Real { x: vec![0., 1.], y: vec![Some(10.), Some(9.)] };
        snapshot.workspace_upper.truncate(1);

        for chrome in [PlotChrome::LeftAxisSidebar, PlotChrome::AnalysisHeaderBar,
            PlotChrome::DetachedAcquisition, PlotChrome::DetachedAnalysis] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("dense_corner", "Time", TraceKind::Time);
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
            let label = shape_label(&shapes, "Reference [V]").unwrap();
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
                let legend = shape_label(&shapes, "Reference [V]").unwrap();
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
                    assert!(shape_label(&shapes, "Reference [V]").is_some());
                    assert_eq!(panel.last_bounds.unwrap(), bounds);
                }
            }
            let legend = shape_label(&shapes, "Reference [V]").unwrap();
            let plot_rect = panel.painted_plot.unwrap().0;
            let frame = shapes.iter().map(|shape| shape.clip_rect)
                .filter(|rect| plot_rect.contains_rect(*rect) && rect.contains(legend))
                .max_by(|a, b| a.area().total_cmp(&b.area())).unwrap();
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
                assert!(matches!(panel.label_editor, Some(labels::Editor::Text { .. })), "{label}");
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
                let shapes = paint(&mut panel, &snapshot, vec![]);
                let plot_rect = panel.painted_plot.unwrap().0;
                let legend = shape_label(&shapes, "Reference [V]").unwrap();
                let canvas = shapes.iter().map(|shape| shape.clip_rect)
                    .filter(|rect| plot_rect.contains_rect(*rect) && rect.contains(legend))
                    .max_by(|a, b| a.area().total_cmp(&b.area())).unwrap();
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
        let pen = trace_stroke(&panel, curve);
        assert_eq!(pen.width, 1.45);
        assert_eq!(pen.color.a(), 225);
        panel.selected_curve = Some(curve.key.clone());
        assert_eq!(trace_stroke(&panel, curve).width, 2.2);
        let style = panel.style_for(curve);
        style.width = 3.;
        style.color = Some(Color32::RED);
        panel.selected_curve = None;
        assert_eq!(trace_stroke(&panel, curve), egui::Stroke::new(3., Color32::from_rgba_unmultiplied(255, 0, 0, 225)));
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
    }

    #[test]
    fn analysis_and_detached_acquisition_can_place_more_than_one_annotation() {
        let snapshot = interaction_snapshot();
        let left = egui::PointerButton::Primary;
        let right = egui::PointerButton::Secondary;
        for chrome in [PlotChrome::AnalysisHeaderBar, PlotChrome::Workspace, PlotChrome::Diagnostic,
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
                    "重命名图例", "图例大小…", "复制图像"];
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
            paint(&mut panel, vec![]);
            let first = paint(&mut panel, vec![]);
            let label = shape_label(&first, "Response [V]").unwrap();
            let bounds = panel.last_bounds.unwrap();
            for _ in 0..2 {
                paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, primary)]);
                paint(&mut panel, vec![pointer_button(label, false, primary)]);
            }
            assert_eq!(panel.selected_curve.as_deref(), Some("ws#2"));
            assert_eq!(panel.curve_rename.take().unwrap().key, "ws#2");
            assert_eq!(panel.last_bounds.unwrap(), bounds);

            let label = shape_label(&paint(&mut panel, vec![]), "Response [V]").unwrap();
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
                for extra in ["高级图像", "导出 CSV", "隐藏当前曲线", "放置 A 标记"] {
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
                let manage = shape_label(&popup, "管理当前图窗曲线").unwrap();
                paint(&mut panel, vec![egui::Event::PointerMoved(manage), pointer_button(manage, true, primary)]);
                paint(&mut panel, vec![pointer_button(manage, false, primary)]);
                assert!(panel.curve_manager_open);
                paint(&mut panel, vec![]);
                let manager = paint(&mut panel, vec![]);
                for title in ["曲线", "类型", "来源", "全选", "全不选", "删除选中"] {
                    assert!(shape_label(&manager, title).is_some(), "{title}");
                }
                assert!(shape_label(&manager, "隐藏全部").is_none());
                paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, secondary)]);
                paint(&mut panel, vec![pointer_button(label, false, secondary)]);
                let blocked = paint(&mut panel, vec![]);
                assert!(shape_label(&blocked, "管理当前图窗曲线").is_none());
                paint(&mut panel, vec![egui::Event::Key {
                    key: egui::Key::Escape, physical_key: Some(egui::Key::Escape),
                    pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
                }]);
                assert!(!panel.curve_manager_open);
                assert!(panel.removed_curves.is_empty());

                paint(&mut panel, vec![]);
                paint(&mut panel, vec![egui::Event::PointerMoved(label), pointer_button(label, true, secondary)]);
                paint(&mut panel, vec![pointer_button(label, false, secondary)]);
                let popup = paint(&mut panel, vec![]);
                let manage = shape_label(&popup, "管理当前图窗曲线").unwrap();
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
            let manage = shape_label(&popup, "管理当前图窗曲线").unwrap();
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
    fn plot_layers_keep_markers_cursor_and_annotations_above_the_legend() {
        let snapshot = interaction_snapshot();
        let palette = Palette::of(false);
        for chrome in [PlotChrome::LeftAxisSidebar, PlotChrome::AnalysisHeaderBar] {
            let ctx = egui::Context::default();
            let mut panel = PlotPanelState::new("annotation_layer", "Time", TraceKind::Time);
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
            let cursor = shapes.iter().position(|shape| matches!(&shape.shape,
                egui::Shape::LineSegment { stroke, .. } if *stroke == egui::Stroke::new(1., palette.accent.gamma_multiply(0.65)))).unwrap();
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
                    render_annotations(ui, panel, &series.0, &transform, XAxisUnit::Milliseconds, [false, false], Palette::of(false));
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
                    render_annotations(ui, panel, &series.0, &transform, XAxisUnit::Native, [false; 2], Palette::of(false));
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
            assert_eq!(panel.cursor_y(&original.0, 1.), Some(3.));

            let invalid = PlotGrid::TimeStep { step_s: 8., duration_s: 1. };
            assert!(panel.apply_interpolation(&original.0, invalid).is_err());
            assert_eq!(panel.ranges(), second_zoom);
            assert_eq!(panel.annotations.len(), 1);
            assert_eq!(panel.cursor_y(&original.0, 1.), Some(3.));

            let grid = PlotGrid::TimePoints { count: 2, duration_s: 2. };
            assert_eq!(panel.apply_interpolation(&original.0, grid).unwrap(), 2);
            let resampled = panel.series(&snapshot, PlotSlot::Upper, &[], false);
            assert_eq!(panel.selected_curve(&resampled.0).unwrap().key, "ws#2");
            assert_eq!(resampled.0[1].x, [0., 2.]);
            assert_eq!(panel.cursor, Some(1.));
            assert_eq!(panel.cursor_y(&resampled.0, 1.), Some(3.));
            assert!(panel.annotations.is_empty());
            assert_eq!(panel.ranges(), [None; 2]);
            panel.restore_zoom();
            assert_eq!(panel.ranges(), first_zoom);
            panel.restore_cursor(None);
            assert!(panel.cursor_y(&resampled.0, 1.).is_none());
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

        assert!(upper.open_acquisition_window(&lower, &snapshot, &[], false));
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
            nearest_point_on_series(&input, &styles, pointer, &transform, [true, true])
                .map(|(curve, _, point)| (curve.key.as_str(), point)),
            Some(("xy", [100., 0.01])),
        );
        assert!(nearest_point_on_series(&input[1..], &styles, pointer, &transform, [true, true]).is_none());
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
        for (dark, line_color) in [(false, [15, 76, 129]), (true, [255, 241, 118])] {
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
            let cross = egui::Stroke::new(1.8, rgb(line_color));
            assert_eq!(shapes.iter().filter(|shape| matches!(
                &shape.shape, egui::Shape::LineSegment { stroke, .. } if *stroke == cross
            )).count(), 2);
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
        let segments = draw_segments(&x, &y, [false, false], 6000);
        assert_eq!(segments, vec![vec![[0., 10.], [1., 50.]], vec![[3., -1.], [4., 25.]]]);
        let log_segments = draw_segments(&x, &y, [true, true], 6000);
        assert_eq!(log_segments, vec![vec![[0., 50_f64.log10()]], vec![[4_f64.log10(), 25_f64.log10()]]]);
        assert!(y[2].is_nan());
    }

    #[test]
    fn detached_plot_keeps_legend_size_and_starts_with_the_original_window_defaults() {
        let mut panel = PlotPanelState::new("upper_plot", "上图", TraceKind::Time);
        let ranges = [Some([1., 2.]), Some([3., 4.])];
        panel.last_bounds = Some(ranges);
        panel.appearance = PlotAppearance {
            show_grid: false, show_axis_labels: false, legend_size: LegendSize::Small,
        };
        panel.annotations.push(Annotation { name: "标记".into(), x: 1., y: 3., ..Default::default() });
        let mut snapshot = Snapshot::default();
        snapshot.revision = 23;
        panel.open_detached(&snapshot, PlotSlot::Third, &[true, false], Some(["".into(), "m/s²".into()]));
        let detached = panel.detached[0].lock().unwrap();
        assert_eq!(detached.panel.id, "third-detached");
        assert_eq!(detached.panel.ranges(), [None; 2]);
        assert!(detached.panel.annotations.is_empty());
        assert_eq!(detached.snapshot.revision, 23);
        assert_eq!(detached.visible_channels, [true, false]);
        assert_eq!(detached.panel.appearance.legend_size, LegendSize::Small);
        assert!(detached.panel.appearance.show_grid && detached.panel.appearance.show_axis_labels);
        assert_eq!(detached.panel.labels.x.as_deref(), Some("X"));
        assert_eq!(detached.panel.labels.y.as_deref(), Some("m/s²"));
        assert!(!panel.appearance.show_grid);
        assert_eq!(panel.annotations.len(), 1);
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
        foundation.choose_for_analysis();
        assert!(matches!(shared.target(), Some(AnalysisPlotTarget::Panel("export-foundation"))));
        processing.choose_for_analysis();
        assert!(matches!(shared.target(), Some(AnalysisPlotTarget::Panel("export-foundation"))));

        main.open_detached(&snapshot, PlotSlot::Upper, &[], None);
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
        assert!(text.contains("# plot_kind=time") && text.contains("Reference") && text.contains("Response"));
        main.detached[0].lock().unwrap().closed = true;
        assert!(main.with_detached_analysis(viewport, |_| ()).is_none());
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
        let mut upper = PlotPanelState::new("test-upper", "上图", TraceKind::Time);
        let mut lower = PlotPanelState::new("test-lower", "下图", TraceKind::Psd);
        assert!(!upper.open_acquisition_window(&lower, &Snapshot::default(), &[], false));
        assert!(upper.open_acquisition_window(&lower, &snapshot, &[], false));
        let handle = upper.detached[0].clone();
        handle.lock().unwrap().panel.toggle_data_tips(true);
        assert!(upper.open_acquisition_window(&lower, &snapshot, &[], false));
        assert_eq!(upper.detached.len(), 1);
        assert!(Arc::ptr_eq(&handle, &upper.detached[0]));
        let mut detached = handle.lock().unwrap();
        let DetachedPlot { panel, lower: detached_lower, snapshot, visible_channels, status, .. } = &mut *detached;
        assert!(panel.data_tips_active());
        assert!(detached_lower.as_ref().unwrap().data_tips_active());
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
        for label in ["导出 CSV", "标 A", "捕获叠加", "曲线样式"] {
            assert!(shape_label(&output.shapes, label).is_none(), "{label}");
        }
        let [first, second, third, fourth, fifth] = ["Reference [V]", "Response [V]", "Channel C [V]", "Channel D [V]", "Channel E [V]"]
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
}
