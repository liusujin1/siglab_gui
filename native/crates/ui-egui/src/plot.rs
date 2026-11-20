use crate::{acquisition_view::UsbAxisRange, theme::{self, Palette}};
use egui::Color32;
use egui_plot::{Corner, Legend, Line, LineStyle, Plot, PlotBounds, PlotPoint, PlotPoints, PlotTransform, Points, Text, VLine};
use std::{collections::BTreeMap, path::PathBuf, sync::{Arc, Mutex}};
use vna_core::{
    traces::{self, PowerDisplay, TraceKind, ValueMode, XAxisUnit},
    vc,
    workspace::{CurveData, WorkspaceCurve},
};
use vna_formats::project::{LegendSize, PlotAppearance};
use vna_ui::runtime::{PlotSlot, Snapshot};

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
            width: 1.8,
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

#[derive(Clone, Copy)]
enum ImageAction {
    Copy,
    Save,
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
    pub xy_channel: usize,
    pub xy_x_mode: ValueMode,
    pub fft_channel_plane: bool,
    pub channel_selection: Option<Vec<String>>,
    pub show_vna_spectra: bool,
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
    // The stored cursor uses canonical x coordinates, independent of display units and logarithmic axes.
    pub cursor: Option<f64>,
    // A/B markers stored in displayed linear/physical coordinates (not log10)
    pub marker_a: Option<[f64; 2]>,
    pub marker_b: Option<[f64; 2]>,
    pub marker_pick: MarkerPickMode,
    pub annotations: Vec<vna_formats::project::Annotation>,
    annotation_pick: bool,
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
    range_draft: Option<(bool, [f64; 2], bool, [f64; 2])>,
    cache: Option<(PlotKey, Arc<PlotSeries>)>,
    draw_cache: Option<(Arc<PlotSeries>, [bool; 2], usize, DrawPoints)>,
    last_bounds: Option<vna_formats::project::AxisRanges>,
    drag_origin: Option<vna_formats::project::AxisRanges>,
    detached: Option<Arc<Mutex<DetachedPlot>>>,
    painted_plot: Option<(egui::Rect, f32)>,
    pending_image: Option<(ImageAction, u8)>,
}

struct DetachedPlot {
    panel: PlotPanelState,
    snapshot: Snapshot,
    visible_channels: Vec<bool>,
    closed: bool,
    status: Option<String>,
}

type PlotSeries = (Vec<DisplaySeries>, String, String, Vec<String>);
type DrawPoints = Arc<Vec<Vec<Vec<[f64; 2]>>>>;

#[derive(Clone, PartialEq)]
struct PlotKey {
    revision: u64,
    trace: TraceKind,
    mode: ValueMode,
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
    dark: bool,
}

impl PlotPanelState {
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
            xy_channel: 0,
            xy_x_mode: ValueMode::Real,
            fft_channel_plane: false,
            channel_selection: None,
            show_vna_spectra: false,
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
            cursor: None,
            marker_a: None,
            marker_b: None,
            marker_pick: MarkerPickMode::None,
            annotations: Vec::new(),
            annotation_pick: false,
            manual_x: false,
            manual_x_min: 0.0,
            manual_x_max: 1000.0,
            manual_y: false,
            manual_y_min: -10.0,
            manual_y_max: 10.0,
            apply_bounds_once: false,
            usb_axis_range: None,
            styles: BTreeMap::new(),
            range_draft: None,
            cache: None,
            draw_cache: None,
            last_bounds: None,
            drag_origin: None,
            detached: None,
            painted_plot: None,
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

    pub fn data_tips_active(&self) -> bool {
        self.annotation_pick
    }

    pub fn toggle_data_tips(&mut self, active: bool) {
        self.annotation_pick = active;
        if active {
            self.marker_pick = MarkerPickMode::None;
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
        self.marker_pick = if self.marker_pick == mode { MarkerPickMode::None } else { mode };
        self.annotation_pick = false;
    }

    fn clear_markers(&mut self) {
        self.marker_a = None;
        self.marker_b = None;
        self.marker_pick = MarkerPickMode::None;
    }

    fn series(&mut self, snapshot: &Snapshot, slot: PlotSlot, channels: &[bool], dark: bool) -> Arc<PlotSeries> {
        let key = PlotKey {
            revision: snapshot.revision, trace: self.trace, mode: self.value_mode, unit: self.axis_unit(),
            integration: self.integration_index, channels: channels.to_vec(),
            channel_selection: self.channel_selection.clone(), x_channel: self.xy_channel,
            x_mode: self.xy_x_mode, fft_plane: self.fft_channel_plane, stored: self.show_vna_spectra,
            reference: self.vna_reference.clone(), correction: self.legacy_window_correction,
            original_units: self.legacy_display_units, vc: self.show_vc, dark,
        };
        if let Some((cached, series)) = &self.cache {
            if *cached == key { return Arc::clone(series); }
        }
        let series = Arc::new(collect_series(snapshot, self, slot, channels, dark));
        self.cache = Some((key, Arc::clone(&series)));
        series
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
        self.overlays.iter().filter(move |item| self.show_overlays && item.trace == self.trace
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
            "overlays": self.overlays.len(),
            "visible_overlays": self.visible_overlays(channels).count(),
            "vc": vna_core::vc::LEVELS.into_iter().zip(self.show_vc)
                .filter_map(|(level, enabled)| enabled.then_some(level)).collect::<Vec<_>>(),
            "annotation_count": self.annotations.len(),
            "series_points": visible.map(|item| item.x.len()).collect::<Vec<_>>(),
        })
    }

    pub fn restore_styles(&mut self, view: &vna_formats::project::PlotView, dark: bool) {
        use vna_formats::project::StrokePattern;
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
    let display = PowerDisplay {
        mode: panel.value_mode,
        integration_index: panel.integration_index,
        ..Default::default()
    };
    let x_unit = panel.axis_unit();
    let key = format!("ws#{}", curve.id);
    let (mut data, unit) = if panel.show_vna_spectra {
        (
            vna_ui::plot_data::stored_curve(curve, &display, panel.legacy_window_correction, panel.legacy_display_units),
            vna_ui::plot_data::archived_unit(curve, panel.legacy_display_units),
        )
    } else {
        (vna_ui::plot_data::workspace_curve(curve, &display), curve.unit.as_str())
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
        width: 1.8,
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

pub fn collect_series(
    snapshot: &Snapshot,
    panel: &PlotPanelState,
    slot: PlotSlot,
    visible_channels: &[bool],
    dark: bool,
) -> (Vec<DisplaySeries>, String, String, Vec<String>) {
    let mut series = Vec::new();
    let mut available_channels = Vec::new();
    let x_unit = panel.axis_unit();
    let plot_channels = channels_for_plot(snapshot, panel);
    let mut x_label = if panel.channel_plane() {
        plot_channels.get(panel.xy_channel).cloned().unwrap_or_else(|| "X 通道".into())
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

    let visible = |index: usize, channel: &str| panel.channel_selection.as_ref().map_or_else(
        || visible_channels.get(index).copied().unwrap_or(true),
        |channels| channels.iter().any(|name| name == channel),
    );
    let display = PowerDisplay { mode: panel.value_mode, integration_index: panel.integration_index, ..Default::default() };
    let ws_ids = match slot {
        PlotSlot::Upper => &snapshot.workspace_upper,
        PlotSlot::Lower => &snapshot.workspace_lower,
    };
    let archived = panel.show_vna_spectra && archived_trace(panel.trace) && has_vna_spectra(snapshot);
    if archived {
        let entry = snapshot.datasets.iter().find(|entry| Some(entry.id) == snapshot.active_dataset).unwrap();
        let archive = |kind| snapshot.workspace.curves.iter()
            .filter(move |curve| curve.trace == kind && entry.vna_curves.contains(&curve.id));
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
            let shown = panel.channel_selection.as_ref().map_or_else(
                || snapshot.channels.iter().position(|name| name == channel)
                    .map_or(true, |index| visible(index, channel)),
                |names| names.iter().any(|name| name == channel));
            if !shown || reference.is_some_and(|name| {
                panel.vna_reference.as_deref().is_some_and(|expected| name != expected)
            }) { continue; }
            let mut item = workspace_curve_series(curve, panel, theme::trace_color(index, dark));
            if panel.channel_plane() {
                let Some(x_curve) = x_fft else { continue };
                let (CurveData::Complex { x: frequencies, y: samples }, CurveData::Complex { x: x_axis, y: x_samples }) =
                    (&curve.data, &x_curve.data) else { continue };
                let count = x_axis.len().min(frequencies.len());
                if x_axis[..count] != frequencies[..count] { continue; }
                let bins = |samples: &[Option<num_complex::Complex64>]| samples.iter().map(|sample| {
                    sample.unwrap_or(num_complex::Complex64::new(f64::NAN, f64::NAN))
                }).collect::<Vec<_>>();
                let x_factor = vna_ui::plot_data::archived_scale(x_curve, panel.legacy_display_units);
                let y_factor = vna_ui::plot_data::archived_scale(curve, panel.legacy_display_units)
                    * vna_ui::plot_data::archived_fft_gain(curve, panel.legacy_window_correction.unwrap_or(false));
                let projected = traces::paired_fft_curve(&bins(x_samples), &bins(samples), &frequencies[..count],
                    x_factor, y_factor, panel.xy_x_mode, &display);
                (item.x, item.y) = (projected.x, projected.y);
            }
            series.push(item);
        }
        return (series, x_label, y_label, plot_channels.to_vec());
    }

    // Workspace and log curves override ordinary data after they are assigned to this slot.
    if !ws_ids.is_empty() && !panel.show_vna_spectra {
        for (idx, id) in ws_ids.iter().enumerate() {
            if let Some(curve) = snapshot.workspace.curves.iter().find(|c| c.id == *id && c.trace == panel.trace) {
                series.push(workspace_curve_series(curve, panel, theme::trace_color(idx, dark)));
            }
        }
        if !series.is_empty() {
            return (series, x_label, y_label, available_channels);
        }
    }

    // 2) Log plot if assigned to this slot
    let log_plot = match slot {
        PlotSlot::Upper => &snapshot.log_upper,
        PlotSlot::Lower => &snapshot.log_lower,
    };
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

    // 3) Offline analysis result (VIanalysis)
    if let Some(analysis) = &snapshot.analysis {
        available_channels = analysis.channels.iter().map(|c| c.name.clone()).collect();
        if panel.channel_plane() {
            let x_ch = panel.xy_channel.min(analysis.channels.len().saturating_sub(1));
            if let Some(base) = analysis.channels.get(x_ch) {
                x_label = format!("{} [{}]", base.name, base.unit);
                for (i, ch) in analysis.channels.iter().enumerate() {
                    if (panel.trace == TraceKind::Xy && i == x_ch) || !visible(i, &ch.name) {
                        continue;
                    }
                    let curve = if panel.fft_channel_plane && panel.trace == TraceKind::Fft {
                        traces::paired_fft_curve(&base.fft, &ch.fft, &analysis.fft_frequencies,
                            1., 1., panel.xy_x_mode, &display)
                    } else {
                        traces::paired_time_curve(&base.time, &ch.time, 1., 1., panel.xy_x_mode, panel.value_mode)
                    };
                    series.push(DisplaySeries {
                        key: format!("xy_{i}"),
                        label: format!("{} vs {}", ch.name, base.name),
                        x: curve.x,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        stroke: StrokeKind::Solid,
                        width: 1.7,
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
                if !visible(i, &ch.name) {
                    continue;
                }
                if traces::is_nyquist(panel.trace, panel.value_mode) {
                    let complex = match panel.trace {
                        TraceKind::Frf => &ch.frf,
                        TraceKind::CrossSpectrum => &ch.cross_psd,
                        _ => &ch.fft,
                    };
                    let curve = traces::spectral_curve(panel.trace, &analysis.frequencies, complex, &display);
                    series.push(DisplaySeries {
                        key: format!("ch_{i}"),
                        label: format!("{} (Nyquist)", ch.name),
                        x: curve.x,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        stroke: StrokeKind::Solid,
                        width: 1.7,
                        is_reference: false,
                    });
                } else if let Ok(curve) = analysis.curve(i, panel.trace, &display) {
                    let xs: Vec<f64> = curve.x.iter().map(|&v| x_unit.display(v)).collect();
                    series.push(DisplaySeries {
                        key: format!("ch_{i}"),
                        label: if ch.unit.is_empty() {
                            ch.name.clone()
                        } else {
                            format!("{} [{}]", ch.name, ch.unit)
                        },
                        x: xs,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        stroke: StrokeKind::Solid,
                        width: 1.7,
                        is_reference: false,
                    });
                }
            }
        }
    } else if let Some(meas) = &snapshot.measurement {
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
                    width: 1.7,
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
                    width: 1.7, is_reference: false,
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

fn write_series_csv(
    output: impl std::io::Write,
    series: &[DisplaySeries],
    styles: &BTreeMap<String, CurveStyleOverride>,
    x_label: &str,
    log: Option<(&vna_core::logs::Source, &vna_core::logs::Options)>,
    overlays: impl Iterator<Item = (String, vna_core::ground::RealCurve)>,
) -> vna_core::Result<()> {
    use vna_formats::format_error;
    let overlays: Vec<_> = overlays.collect();
    let visible: Vec<_> = series.iter().filter_map(|curve| {
        let style = styles.get(&curve.key);
        if style.is_some_and(|style| style.hidden) || curve.x.is_empty() || curve.y.is_empty() {
            return None;
        }
        let name = style.map(|style| style.alias.trim()).filter(|alias| !alias.is_empty()).unwrap_or(&curve.label);
        Some((name, curve.x.as_slice(), curve.y.as_slice()))
    }).chain(overlays.iter().map(|(name, curve)| (name.as_str(), curve.x.as_slice(), curve.y.as_slice()))).collect();
    if visible.is_empty() {
        return Err(vna_core::Error::Invalid("当前图窗没有可导出的可见曲线".into()));
    }
    let mut writer = csv::Writer::from_writer(output);
    let mut header = Vec::new();
    let log = log.filter(|(source, _)| !source.raw_time_text.is_empty());
    if log.is_some() {
        header.push("source_timestamp".into());
    }
    for (name, _, _) in &visible {
        header.push(format!("{name}_x ({x_label})"));
        header.push(format!("{name}_y"));
    }
    writer.write_record(&header).map_err(format_error)?;
    let max_len = visible.iter().map(|(_, x, y)| x.len().min(y.len())).max().unwrap_or(0);
    let mut record = csv::StringRecord::new();
    for row in 0..max_len {
        record.clear();
        if let Some((source, options)) = log {
            record.push_field(vna_core::logs::selection_timestamp(source, options, row).unwrap_or_default());
        }
        for (_, x, y) in &visible {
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

fn export_plot_csv(
    series: &[DisplaySeries],
    panel: &PlotPanelState,
    channels: &[String],
    x_label: &str,
    log: Option<(&vna_core::logs::Source, &vna_core::logs::Options)>,
) -> vna_core::Result<Option<PathBuf>> {
    let Some(path) = crate::dialogs::save_file("导出当前图窗曲线 CSV", "plot_curves.csv", "csv", crate::dialogs::CSV_FILTERS) else {
        return Ok(None);
    };
    let axis_unit = panel.axis_unit();
    let overlays = panel.visible_overlays(channels).map(|overlay| {
        let mut data = overlay.curve();
        data.x.iter_mut().for_each(|x| *x = axis_unit.display(*x));
        (format!("[叠加] {}", overlay.name), data)
    });
    vna_formats::session::atomic_write(&path, |file| write_series_csv(file, series, &panel.styles, x_label, log, overlays))?;
    Ok(Some(path))
}

fn nearest_point_on_series(
    series: &[DisplaySeries],
    styles: &BTreeMap<String, CurveStyleOverride>,
    pointer: egui::Pos2,
    transform: &PlotTransform,
    log_axes: [bool; 2],
) -> Option<[f64; 2]> {
    let target = transform.value_from_position(pointer);
    let scale = transform.dpos_dvalue();
    let bounds = transform.bounds();
    let lower = bounds.min();
    let upper = bounds.max();
    let mut best: Option<(f64, [f64; 2])> = None;
    for curve in series {
        if styles.get(&curve.key).is_some_and(|style| style.hidden) {
            continue;
        }
        // Picking runs only on click and uses the original points behind the drawn curve.
        for (&x, &y) in curve.x.iter().zip(&curve.y) {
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
            if best.map_or(true, |(previous, _)| distance_squared < previous) {
                best = Some((distance_squared, [x, y]));
            }
        }
    }
    best.map(|(_, point)| point)
}

impl PlotPanelState {
    fn open_detached(&mut self, snapshot: &Snapshot, slot: PlotSlot, visible: &[bool]) {
        self.detached = None;
        let snapshot = snapshot.clone();
        let mut panel = self.clone();
        panel.id = match slot { PlotSlot::Upper => "upper-detached", PlotSlot::Lower => "lower-detached" };
        panel.detached = None;
        panel.painted_plot = None;
        panel.pending_image = None;
        panel.marker_pick = MarkerPickMode::None;
        panel.annotation_pick = false;
        panel.drag_origin = None;
        if let Some(ranges) = self.last_bounds {
            panel.restore_ranges(ranges);
        }
        self.detached = Some(Arc::new(Mutex::new(DetachedPlot {
            panel, snapshot, visible_channels: visible.to_vec(), closed: false, status: None,
        })));
    }
}

fn plot_pixel_bounds(area: egui::Rect, scale: f32) -> [i32; 4] {
    [(area.left() * scale).ceil() as i32, (area.top() * scale).ceil() as i32,
        (area.right() * scale).floor() as i32, (area.bottom() * scale).floor() as i32]
}

fn capture_plot_bitmap(area: egui::Rect, scale: f32, action: ImageAction) -> vna_core::Result<Option<String>> {
    use windows_sys::Win32::{System::Threading::GetCurrentProcessId,
        UI::{Input::KeyboardAndMouse::GetActiveWindow, WindowsAndMessaging::GetWindowThreadProcessId}};
    let width = (area.width() * scale).ceil() as i32;
    let height = (area.height() * scale).ceil() as i32;
    if width <= 0 || height <= 0 || !area.is_finite() || !scale.is_finite() {
        return Err(vna_core::Error::Invalid("图像导出范围无效".into()));
    }
    let window = unsafe {
        let window = GetActiveWindow();
        let mut process = 0;
        GetWindowThreadProcessId(window, &mut process);
        if window == 0 || process != GetCurrentProcessId() {
            return Err(vna_core::Error::Invalid("请激活当前图窗后重试".into()));
        }
        window
    };
    let image = vna_ui::image_export::read_window_region(window, plot_pixel_bounds(area, scale))?;
    if matches!(action, ImageAction::Copy) {
        image.copy_to_clipboard(window)?;
        return Ok(Some("已复制图像".into()));
    }
    let Some(path) = crate::dialogs::save_file("导出图像", "plot.bmp", "bmp", &[("BMP (*.bmp)", "*.bmp")]) else {
        return Ok(None);
    };
    image.save(&path)?;
    Ok(Some(format!("已导出图像 {}", path.display())))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PlotChrome {
    Standard,
    LeftAxisSidebar,
    AnalysisHeaderBar,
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
) {
    render_plot(ui, panel, snapshot, slot, visible_channels, p, height, link_x_group, status_toast, true, PlotChrome::LeftAxisSidebar);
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
) {
    render_plot(ui, panel, snapshot, slot, visible_channels, p, height, link_x_group, status_toast, true, PlotChrome::AnalysisHeaderBar);
}

impl PlotPanelState {
    pub fn render_detached(&mut self, context: &egui::Context, slot: PlotSlot, p: Palette, status_toast: &mut Option<String>) {
        let Some(handle) = self.detached.clone() else { return };
        let (id, title) = {
            let mut detached = handle.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(message) = detached.status.take() { *status_toast = Some(message); }
            if detached.closed {
                self.detached = None;
                return;
            }
            (detached.panel.id, format!("{} · 独立图窗", detached.panel.title))
        };
        context.show_viewport_deferred(
            egui::ViewportId::from_hash_of(id),
            egui::ViewportBuilder::default().with_title(&title)
                .with_inner_size([800., 480.]).with_min_inner_size([330., 250.]),
            move |ctx, class| {
                let mut detached = handle.lock().unwrap_or_else(|error| error.into_inner());
                let DetachedPlot { panel, snapshot, visible_channels, closed, status } = &mut *detached;
                if *closed { return; }
                let mut contents = |ui: &mut egui::Ui| {
                    render_plot(ui, panel, snapshot, slot, visible_channels,
                        p, ui.available_height(), None, status, false, PlotChrome::Standard);
                };
                if class == egui::ViewportClass::Embedded {
                    let mut open = true;
                    egui::Window::new(title.as_str()).id(egui::Id::new(id))
                        .open(&mut open).default_size([700., 410.]).show(ctx, &mut contents);
                    *closed = !open;
                } else {
                    *closed = ctx.input(|input| input.viewport().close_requested());
                    if !*closed { egui::CentralPanel::default().show(ctx, &mut contents); }
                }
                if *closed || status.is_some() { ctx.request_repaint_of(egui::ViewportId::ROOT); }
            },
        );
    }
}

fn render_trace_combo(ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, width: f32, enabled: bool) {
    let trace_name = ALL_TRACES
        .iter()
        .find(|(k, _)| *k == panel.trace)
        .map_or("时域波形", |(_, l)| *l);
    ui.add_enabled_ui(enabled, |ui| {
        egui::ComboBox::from_id_source((panel.id, "trace"))
            .selected_text(trace_name)
            .width(width)
            .show_ui(ui, |ui| {
                for &(kind, label) in ALL_TRACES {
                    let previous_axis = channels_for_plot(snapshot, panel).get(panel.xy_channel);
                    if ui.selectable_value(&mut panel.trace, kind, label).changed() {
                        panel.xy_channel = channels_for_plot(snapshot, panel).iter()
                            .position(|name| Some(name) == previous_axis).unwrap_or(0);
                        panel.log_y = matches!(kind, TraceKind::Psd | TraceKind::ThirdOctave | TraceKind::DynamicStiffness);
                        panel.value_mode = match kind {
                            TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse => ValueMode::Real,
                            TraceKind::Psd | TraceKind::Autospectrum => ValueMode::Power,
                            _ => ValueMode::Linear,
                        };
                        panel.marker_a = None;
                        panel.marker_b = None;
                        panel.cursor = None;
                        panel.annotations.clear();
                        panel.history = Default::default();
                        panel.restore_ranges([None, None]);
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
    if channels.is_empty() {
        ui.label(egui::RichText::new("暂无通道").size(11.0).color(p.muted_text));
        return;
    }
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("通道选择").size(11.0).color(p.muted_text));
        if ui.small_button("全").clicked() {
            panel.channel_selection = Some(channels.to_vec());
        }
        if ui.small_button("清").clicked() {
            panel.channel_selection = Some(Vec::new());
        }
    });
    for name in channels {
        let mut selected = panel.channel_selection.as_ref().map_or_else(
            || snapshot.channels.iter().position(|channel| channel == name)
                .and_then(|index| visible_channels.get(index)).copied().unwrap_or(true),
            |selection| selection.contains(name),
        );
        if ui.checkbox(&mut selected, name).changed() {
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
    if archived_trace(panel.trace) && has_vna_spectra(snapshot) {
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

fn render_plot(
    ui: &mut egui::Ui, panel: &mut PlotPanelState, snapshot: &Snapshot, slot: PlotSlot,
    visible_channels: &[bool], p: Palette, height: f32, link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>, allow_detach: bool, chrome: PlotChrome,
) {
    if let Some((action, frames)) = panel.pending_image.take() {
        if frames > 1 {
            panel.pending_image = Some((action, frames - 1));
            ui.ctx().request_repaint();
        } else if let Some((area, scale)) = panel.painted_plot {
            match capture_plot_bitmap(area, scale, action) {
                Ok(Some(status)) => *status_toast = Some(status),
                Ok(None) => {}
                Err(error) => *status_toast = Some(format!("图像操作失败：{error}")),
            }
        }
    }
    let log_plot = match slot { PlotSlot::Upper => &snapshot.log_upper, PlotSlot::Lower => &snapshot.log_lower };
    let log_source = log_plot.as_ref().and_then(|log| snapshot.workspace.log_sources.get(&log.source));
    let log_export = log_source.zip(log_plot.as_ref()).map(|(source, plot)| (source, &plot.options));

    let frame = theme::card_frame(p);
    let plot_bottom = ui.next_widget_position().y + height - frame.inner_margin.bottom - frame.stroke.width;
    let mut open_detached = false;
    let mut export_csv = false;
    frame.show(ui, |ui| {
        let total_width = ui.available_width().max(64.0);
        let strip_width = if chrome == PlotChrome::LeftAxisSidebar && total_width >= 320.0 {
            if total_width < 560.0 { (total_width * 0.34).clamp(118.0, 156.0) } else { 184.0 }
        } else {
            0.0
        };
        let mut draw_canvas_area = |ui: &mut egui::Ui, panel: &mut PlotPanelState, plot_width: f32| {
        let cached = panel.series(snapshot, slot, visible_channels, p.dark);
        let (series, x_label, y_label, available_channels) = cached.as_ref();

        if chrome == PlotChrome::AnalysisHeaderBar {
            let slot_name = match slot { PlotSlot::Upper => "图窗 1:", PlotSlot::Lower => "图窗 2:" };
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(slot_name).strong().color(p.text));
                render_trace_combo(ui, panel, snapshot, 118.0, log_plot.is_none());
                if allow_detach && ui.button("图窗").clicked() {
                    open_detached = true;
                }
                ui.menu_button("插值", |ui| {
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
                    });
                });
                if ui.button("导出数据").clicked() {
                    export_csv = true;
                }
                ui.menu_button("显示参数 ▾", |ui| {
                    ui.horizontal(|ui| {
                        ui.label("数值模式:");
                        render_mode_combo(ui, panel, 90.0);
                    });
                    ui.horizontal(|ui| {
                        ui.label("X单位:");
                        render_xunit_combo(ui, panel, log_source.is_some_and(|s| s.sample_axis), 70.0);
                    });
                    if ui.checkbox(&mut panel.log_x, "LogX").changed() { panel.reset_view_once = true; }
                    if ui.checkbox(&mut panel.log_y, "LogY").changed() { panel.reset_view_once = true; }
                    if panel.supports_integration() {
                        ui.horizontal(|ui| {
                            ui.label("积分阶次:");
                            let cur = INTEGRATION_LABELS.get(panel.integration_index.saturating_sub(1)).copied().unwrap_or("原始");
                            egui::ComboBox::from_id_source((panel.id, "integ")).selected_text(cur).width(70.0).show_ui(ui, |ui| {
                                for (idx, &label) in INTEGRATION_LABELS.iter().enumerate() {
                                    ui.selectable_value(&mut panel.integration_index, idx + 1, label);
                                }
                            });
                        });
                    }
                    ui.separator();
                    render_plot_data_source_menu(ui, panel, snapshot, visible_channels);
                    if panel.trace == TraceKind::ThirdOctave {
                        ui.menu_button("VC 参考", |ui| {
                            for (idx, level) in vc::LEVELS.iter().enumerate() {
                                ui.checkbox(&mut panel.show_vc[idx], level.name());
                            }
                        });
                    }
                });
            });
        } else if chrome == PlotChrome::Standard {
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new(panel.title).strong().color(p.accent));
                ui.separator();
                render_trace_combo(ui, panel, snapshot, 124.0, log_plot.is_none());
                render_mode_combo(ui, panel, 84.0);
                render_xunit_combo(ui, panel, log_source.is_some_and(|s| s.sample_axis), 52.0);
            });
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

            // Axis range menu
            ui.menu_button("范围", |ui| {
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
            });

            // Per-curve style manager
            if !series.is_empty() {
                ui.menu_button("曲线样式", |ui| {
                    ui.set_min_width(340.0);
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for s in series {
                            let entry = panel.styles.entry(s.key.clone()).or_insert_with(|| CurveStyleOverride {
                                alias: String::new(),
                                hidden: false,
                                color: Some(s.color),
                                width: s.width,
                                stroke: s.stroke,
                            });
                            ui.horizontal(|ui| {
                                let mut visible = !entry.hidden;
                                if ui.checkbox(&mut visible, "").changed() {
                                    entry.hidden = !visible;
                                }
                                let mut c = entry.color.unwrap_or(s.color);
                                if ui.color_edit_button_srgba(&mut c).changed() {
                                    entry.color = Some(c);
                                }
                                ui.add(
                                    egui::TextEdit::singleline(&mut entry.alias)
                                        .desired_width(120.0)
                                        .hint_text(&s.label),
                                );
                                ui.add(egui::DragValue::new(&mut entry.width).speed(0.1).clamp_range(0.5..=5.0).suffix("px"));
                                egui::ComboBox::from_id_source((panel.id, "st", &s.key))
                                    .width(56.0)
                                    .selected_text(match entry.stroke {
                                        StrokeKind::Solid => "实线",
                                        StrokeKind::Dashed => "虚线",
                                        StrokeKind::Dotted => "点线",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut entry.stroke, StrokeKind::Solid, "实线");
                                        ui.selectable_value(&mut entry.stroke, StrokeKind::Dashed, "虚线");
                                        ui.selectable_value(&mut entry.stroke, StrokeKind::Dotted, "点线");
                                    });
                            });
                        }
                    });
                    if ui.small_button("重置全部样式").clicked() {
                        panel.styles.clear();
                    }
                });
            }

            {
                if ui.small_button("导出 CSV").clicked() {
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
                    let mut store = vna_core::overlays::Store::default();
                    store.slots[0] = std::mem::take(&mut panel.overlays);
                    let display = PowerDisplay { mode: panel.value_mode, integration_index: panel.effective_integration(), ..Default::default() };
                    let unit = panel.axis_unit();
                    let axis = panel.overlay_axis(available_channels);
                    for (index, s) in series.iter().enumerate() {
                        if !s.is_reference && !panel.styles.get(&s.key).map_or(false, |st| st.hidden) {
                            let curve = vna_core::ground::RealCurve {
                                x: s.x.iter().map(|&value| unit.canonical(value)).collect(),
                                y: s.y.clone(),
                            };
                            let label = panel.styles.get(&s.key).filter(|style| !style.alias.trim().is_empty())
                                .map_or_else(|| s.label.clone(), |style| style.alias.trim().to_owned());
                            if let Err(error) = store.capture_in_view(0, panel.trace, &display, label, index, &curve, axis.clone()) {
                                *status_toast = Some(error.to_string());
                            }
                        }
                    }
                    panel.overlays = std::mem::take(&mut store.slots[0]);
                    panel.show_overlays = store.enabled;
                }
            }
        });
        }

        // A/B marker readout strip (only consumes space when markers exist or picking active)
        if panel.marker_a.is_some() || panel.marker_b.is_some() || panel.marker_pick != MarkerPickMode::None {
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
        let xl = x_label.clone();
        let yl = y_label.clone();
        let axis_unit = if log_source.is_some_and(|source| source.sample_axis) { XAxisUnit::Native }
            else { panel.axis_unit() };

        let plot_height = (plot_bottom - ui.next_widget_position().y).max(64.0);
        let mut plot = Plot::new(panel.id)
            .width(plot_width)
            .height(plot_height)
            .show_x(panel.tracking)
            .show_y(panel.tracking)
            .show_grid(panel.appearance.show_grid)
            .x_axis_formatter(move |mark, _, _| {
                if log_x {
                    format_eng(10.0_f64.powf(mark.value))
                } else {
                    format_eng(mark.value)
                }
            })
            .y_axis_formatter(move |mark, _, _| {
                if log_y {
                    format_eng(10.0_f64.powf(mark.value))
                } else {
                    format_eng(mark.value)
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
        if panel.appearance.show_axis_labels {
            plot = plot
                .x_axis_label(if log_x { format!("{x_label} (log10)") } else { x_label.clone() })
                .y_axis_label(if log_y { format!("{y_label} (log10)") } else { y_label.clone() });
        }
        if let Some(style) = legend_text_style(panel.appearance.legend_size, plot_width, plot_height) {
            plot = plot.legend(Legend::default().position(Corner::RightTop).text_style(style));
        }

        if let Some(group) = link_x_group {
            plot = plot.link_axis(group, true, false);
            if panel.tracking { plot = plot.link_cursor(group, true, false); }
        }
        let resetting = panel.reset_view_once;
        if resetting {
            plot = plot.reset();
            panel.reset_view_once = false;
        }

        let current_view = panel.ranges();
        let x_scale = axis_unit.display(1.);
        let plot_rect = egui::Rect::from_min_size(ui.next_widget_position(), egui::vec2(plot_width, plot_height));
        let response = plot.show(ui, |plot_ui| {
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
                let color = style_override.and_then(|st| st.color).unwrap_or(s.color);
                let width = style_override.map_or(s.width, |st| st.width);
                let stroke = style_override.map_or(s.stroke, |st| st.stroke);

                for segment in segments {
                    if segment.len() == 1 {
                        plot_ui.points(Points::new(segment.clone()).name(name).color(color).radius(width));
                    } else {
                        let line = Line::new(PlotPoints::new(segment.clone())).name(name).color(color).width(width);
                        plot_ui.line(match stroke {
                            StrokeKind::Solid => line,
                            StrokeKind::Dashed => line.style(LineStyle::Dashed { length: 8.0 }),
                            StrokeKind::Dotted => line.style(LineStyle::Dotted { spacing: 5.0 }),
                        });
                    }
                }
            }

            for overlay in panel.visible_overlays(available_channels) {
                let color = theme::trace_color(overlay.color, p.dark);
                let mut curve = overlay.curve();
                let unit = panel.axis_unit();
                curve.x.iter_mut().for_each(|x| *x = unit.display(*x));
                for points in draw_segments(&curve.x, &curve.y, [log_x, log_y], draw_limit) {
                    plot_ui.line(Line::new(PlotPoints::new(points))
                        .name(format!("[叠加] {}", overlay.name))
                        .color(color.gamma_multiply(0.65))
                        .width(1.35)
                        .style(LineStyle::Dashed { length: 8. }));
                }
            }

            // Render A/B markers
            let to_plot = |pt: [f64; 2]| -> Option<[f64; 2]> {
                let tx = if log_x { if pt[0] > 0.0 { pt[0].log10() } else { return None } } else { pt[0] };
                let ty = if log_y { if pt[1] > 0.0 { pt[1].log10() } else { return None } } else { pt[1] };
                Some([tx, ty])
            };
            if let Some(a) = panel.marker_a.and_then(to_plot) {
                let col = Color32::from_rgb(0xC9, 0x85, 0x1F);
                plot_ui.vline(VLine::new(a[0]).color(Color32::from_rgba_unmultiplied(201, 133, 31, 130)).style(LineStyle::Dashed { length: 5.0 }));
                plot_ui.points(Points::new(vec![a]).name("标记 A").radius(6.0).color(col));
            }
            if let Some(b) = panel.marker_b.and_then(to_plot) {
                let col = p.accent;
                plot_ui.vline(VLine::new(b[0]).color(Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 130)).style(LineStyle::Dashed { length: 5.0 }));
                plot_ui.points(Points::new(vec![b]).name("标记 B").radius(6.0).color(col));
            }

            for annotation in &panel.annotations {
                let value = [panel.axis_unit().display(annotation.x), annotation.y];
                if let Some([x, y]) = to_plot(value) {
                    plot_ui.text(Text::new(PlotPoint::new(x, y), annotation.name.as_str()).color(p.accent));
                }
            }
        });

        panel.painted_plot = Some((plot_rect.intersect(ui.clip_rect()), ui.ctx().pixels_per_point()));
        if panel.tracking && response.response.hovered() {
            if let Some(timestamp) = log_plot.as_ref().and_then(|log| {
                let source = snapshot.workspace.log_sources.get(&log.source)?;
                let pointer = ui.input(|input| input.pointer.hover_pos())?;
                let displayed = response.transform.value_from_position(pointer).x;
                let real_x = if log_x { 10_f64.powf(displayed) } else { displayed };
                let axis = log.curves.first()?.data.axis();
                vna_core::logs::cursor_timestamp(source, &log.options, axis, axis_unit.canonical(real_x))
            }) {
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
            let wheel = response.response.hovered() && ui.input(|input| {
                input.smooth_scroll_delta != egui::Vec2::ZERO || input.zoom_delta() != 1.
            });
            if response.response.drag_started() {
                panel.drag_origin = Some(current_view);
            }
            if changed && (wheel || response.response.dragged() || response.response.drag_stopped()) {
                if wheel && panel.drag_origin.is_none() {
                    panel.record_previous(current_view, ranged);
                }
                panel.set_range_fields(ranged);
            }
            if response.response.drag_stopped() {
                if let Some(origin) = panel.drag_origin.take() {
                    panel.record_previous(origin, panel.ranges());
                }
            }
            if response.response.double_clicked() {
                panel.record_previous(current_view, [None, None]);
                panel.set_range_fields([None, None]);
            }
        }

        let picking = panel.marker_pick != MarkerPickMode::None || panel.annotation_pick;
        let clicked_point = response.response.interact_pointer_pos()
            .filter(|_| (picking || panel.tracking) && response.response.clicked() && !response.response.double_clicked())
            .and_then(|pointer| nearest_point_on_series(series, &panel.styles, pointer, &response.transform, [log_x, log_y]));
        if let Some(snapped) = clicked_point {
            if !picking { panel.cursor = Some(axis_unit.canonical(snapped[0])); }
            if panel.annotation_pick && panel.annotations.len() < 1024 {
                panel.annotation_pick = false;
                panel.annotations.push(vna_formats::project::Annotation {
                    name: format!("{}, {}", format_eng(snapped[0]), format_eng(snapped[1])),
                    x: panel.axis_unit().canonical(snapped[0]), y: snapped[1],
                });
            }
            match panel.marker_pick {
                MarkerPickMode::PickA => {
                    panel.marker_a = Some(snapped);
                    panel.marker_pick = MarkerPickMode::None;
                }
                MarkerPickMode::PickB => {
                    panel.marker_b = Some(snapped);
                    panel.marker_pick = MarkerPickMode::None;
                }
                MarkerPickMode::None => {}
            }
        }
        response.response.context_menu(|ui| {
            if ui.button("恢复自动范围").clicked() {
                panel.change_view([None, None]);
                ui.close_menu();
            }
            panel.render_view_history(ui);
            ui.separator();
            let label = if panel.tracking { "隐藏游标" } else { "显示游标" };
            if ui.button(label).clicked() {
                panel.tracking = !panel.tracking;
                ui.close_menu();
            }
            if ui.add_enabled(panel.cursor.is_some(), egui::Button::new("清除固定游标")).clicked() {
                panel.cursor = None;
                ui.close_menu();
            }
            if ui.add_enabled(!series.is_empty(), egui::Button::new("放置 A 标记")).clicked() {
                panel.pick_marker(MarkerPickMode::PickA);
                ui.close_menu();
            }
            if ui.add_enabled(!series.is_empty(), egui::Button::new("放置 B 标记")).clicked() {
                panel.pick_marker(MarkerPickMode::PickB);
                ui.close_menu();
            }
            if ui.add_enabled(!series.is_empty(), egui::Button::new("添加点标注")).clicked() {
                panel.marker_pick = MarkerPickMode::None;
                panel.annotation_pick = true;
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
            ui.menu_button("数据源与通道平面", |ui| render_plot_data_source_menu(ui, panel, snapshot, visible_channels));
            ui.menu_button("显示选项", |ui| render_appearance_menu(ui, &mut panel.appearance));
            if ui.button("捕获叠加").clicked() {
                let mut store = vna_core::overlays::Store::default();
                store.slots[0] = std::mem::take(&mut panel.overlays);
                let display = PowerDisplay { mode: panel.value_mode, integration_index: panel.effective_integration(), ..Default::default() };
                let unit = panel.axis_unit();
                let axis = panel.overlay_axis(available_channels);
                for (index, s) in series.iter().enumerate() {
                    if !s.is_reference && !panel.styles.get(&s.key).map_or(false, |st| st.hidden) {
                        let curve = vna_core::ground::RealCurve {
                            x: s.x.iter().map(|&value| unit.canonical(value)).collect(),
                            y: s.y.clone(),
                        };
                        let label = panel.styles.get(&s.key).filter(|style| !style.alias.trim().is_empty())
                            .map_or_else(|| s.label.clone(), |style| style.alias.trim().to_owned());
                        if let Err(error) = store.capture_in_view(0, panel.trace, &display, label, index, &curve, axis.clone()) {
                            *status_toast = Some(error.to_string());
                        }
                    }
                }
                panel.overlays = std::mem::take(&mut store.slots[0]);
                panel.show_overlays = store.enabled;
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
            if ui.button("导出 CSV").clicked() {
                export_csv = true;
                ui.close_menu();
            }
            image_actions(ui, panel);
        });
        if let Some(x) = panel.cursor.filter(|_| panel.tracking).map(|x| axis_unit.display(x)) {
            let coordinate = if log_x { x.log10() } else { x };
            let frame = *response.transform.frame();
            let x = response.transform.position_from_point_x(coordinate);
            if (frame.left()..=frame.right()).contains(&x) {
                ui.painter().with_clip_rect(frame).line_segment(
                    [egui::pos2(x, frame.top()), egui::pos2(x, frame.bottom())],
                    egui::Stroke::new(1., p.accent.gamma_multiply(0.65)),
                );
            }
        }
        };

        if strip_width > 0.0 {
            let strip_height = (plot_bottom - ui.next_widget_position().y).max(64.0);
            ui.horizontal_top(|ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(strip_width, strip_height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        egui::ScrollArea::vertical()
                            .id_source((panel.id, "axis_strip_scroll"))
                            .max_height(strip_height)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let panel_heading = match slot { PlotSlot::Upper => "Upper", PlotSlot::Lower => "Lower" };
                                ui.vertical_centered(|ui| {
                                    ui.label(egui::RichText::new(panel_heading).strong().color(p.accent));
                                });
                                let inner_w = (strip_width - 10.0).max(60.0);
                                let combo_w = (inner_w - 28.0).max(48.0);
                                ui.horizontal(|ui| {
                                    ui.label("x:");
                                    egui::ComboBox::from_id_source((panel.id, "xlog"))
                                        .width((combo_w * 0.56).max(36.0))
                                        .selected_text(if panel.log_x { "Log" } else { "Linear" })
                                        .show_ui(ui, |ui| {
                                            if ui.selectable_value(&mut panel.log_x, false, "Linear").changed() {
                                                panel.reset_view_once = true;
                                            }
                                            if ui.selectable_value(&mut panel.log_x, true, "Log").changed() {
                                                panel.reset_view_once = true;
                                            }
                                        });
                                    render_xunit_combo(ui, panel, log_source.is_some_and(|s| s.sample_axis), 44.0);
                                });
                                ui.horizontal(|ui| {
                                    ui.label("y:");
                                    egui::ComboBox::from_id_source((panel.id, "ylog"))
                                        .width(combo_w)
                                        .selected_text(if panel.log_y { "Log" } else { "Linear" })
                                        .show_ui(ui, |ui| {
                                            if ui.selectable_value(&mut panel.log_y, false, "Linear").changed() {
                                                panel.reset_view_once = true;
                                            }
                                            if ui.selectable_value(&mut panel.log_y, true, "Log").changed() {
                                                panel.reset_view_once = true;
                                            }
                                        });
                                });
                                render_mode_combo(ui, panel, inner_w);
                                ui.horizontal(|ui| {
                                    ui.label("active");
                                    render_trace_combo(ui, panel, snapshot, (inner_w - 46.0).max(48.0), log_plot.is_none());
                                });
                                if panel.supports_integration() {
                                    let cur = INTEGRATION_LABELS
                                        .get(panel.integration_index.saturating_sub(1))
                                        .copied()
                                        .unwrap_or("原始");
                                    egui::ComboBox::from_id_source((panel.id, "integ"))
                                        .selected_text(cur)
                                        .width(inner_w)
                                        .show_ui(ui, |ui| {
                                            for (idx, &label) in INTEGRATION_LABELS.iter().enumerate() {
                                                ui.selectable_value(&mut panel.integration_index, idx + 1, label);
                                            }
                                        });
                                }
                                render_plot_channel_selector(ui, panel, snapshot, visible_channels, p);
                            });
                    },
                );
                let (sep_rect, _) = ui.allocate_exact_size(egui::vec2(6.0, strip_height), egui::Sense::hover());
                ui.painter().vline(
                    sep_rect.center().x,
                    sep_rect.y_range(),
                    ui.visuals().widgets.noninteractive.bg_stroke,
                );
                let remaining_w = ui.available_width().max(64.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(remaining_w, strip_height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        draw_canvas_area(ui, panel, remaining_w);
                    },
                );
            });
        } else {
            draw_canvas_area(ui, panel, total_width);
        }
    });
    if export_csv {
        let cached = panel.series(snapshot, slot, visible_channels, p.dark);
        let (series, x_label, _, available_channels) = cached.as_ref();
        match export_plot_csv(series, panel, available_channels, x_label, log_export) {
            Ok(Some(path)) => *status_toast = Some(format!("已导出曲线 CSV：{}", path.display())),
            Ok(None) => {}
            Err(error) => *status_toast = Some(format!("导出失败：{error}")),
        }
    }
    if open_detached {
        panel.open_detached(snapshot, slot, visible_channels);
    }
}

fn image_actions(ui: &mut egui::Ui, panel: &mut PlotPanelState) {
    let enabled = panel.painted_plot.is_some() && panel.pending_image.is_none();
    for (label, action) in [("复制图像", ImageAction::Copy), ("导出 BMP", ImageAction::Save)] {
        if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
            // Capture a frame after the menu has disappeared.
            panel.pending_image = Some((action, 2));
            ui.close_menu();
            ui.ctx().request_repaint();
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
    }
}

fn render_appearance_menu(ui: &mut egui::Ui, appearance: &mut PlotAppearance) {
    ui.checkbox(&mut appearance.show_grid, "显示网格");
    ui.checkbox(&mut appearance.show_axis_labels, "显示轴标题");
    ui.menu_button("图例大小", |ui| {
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

fn annotation_editor(ui: &mut egui::Ui, panel: &mut PlotPanelState) {
    let axis_unit = panel.axis_unit();
    let mut remove = None;
    egui::ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
        for (index, annotation) in panel.annotations.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut annotation.name)
                        .desired_width(132.0).char_limit(256))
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
            Some((&source, &options)), [("[叠加] 参考".into(), overlay)].into_iter()).unwrap();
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
            nearest_point_on_series(&input, &styles, pointer, &transform, [true, true]),
            Some([100., 0.01]),
        );
        assert_eq!(
            nearest_point_on_series(&input[1..], &styles, pointer, &transform, [true, true]),
            None,
        );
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
    fn plot_bitmap_crops_interior_of_rendered_plot_at_high_dpi() {
        let area = egui::Rect::from_min_max(egui::pos2(0.6, 0.5), egui::pos2(4.4, 2.9));
        assert_eq!(plot_pixel_bounds(area, 2.), [2, 1, 8, 5]);
    }

    #[test]
    fn detached_plot_keeps_source_view_without_sharing_mutable_state() {
        let mut panel = PlotPanelState::new("upper_plot", "上图", TraceKind::Time);
        let ranges = [Some([1., 2.]), Some([3., 4.])];
        panel.last_bounds = Some(ranges);
        panel.appearance = PlotAppearance {
            show_grid: false, show_axis_labels: true, legend_size: LegendSize::Small,
        };
        panel.annotations.push(vna_formats::project::Annotation { name: "标记".into(), x: 1., y: 3. });
        let mut snapshot = Snapshot::default();
        snapshot.revision = 23;
        panel.open_detached(&snapshot, PlotSlot::Upper, &[true, false]);
        let mut detached = panel.detached.as_ref().unwrap().lock().unwrap();
        assert_eq!(detached.panel.id, "upper-detached");
        assert_eq!(detached.panel.ranges(), ranges);
        assert_eq!(detached.snapshot.revision, 23);
        assert_eq!(detached.visible_channels, [true, false]);
        assert_eq!(detached.panel.appearance, panel.appearance);
        detached.panel.appearance.show_grid = true;
        detached.panel.annotations.clear();
        assert!(!panel.appearance.show_grid);
        assert_eq!(panel.annotations.len(), 1);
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
