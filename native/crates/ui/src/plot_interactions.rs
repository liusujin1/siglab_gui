#![cfg_attr(not(feature = "legacy-win32-ui"), allow(dead_code))]

use vna_core::{ground::RealCurve, Error, Result};
use vna_core::traces::XAxisUnit;
use vna_formats::project::{valid_curve_label, AxisRanges, CurvePresentation, PlotAppearance, PlotLabels, ViewHistory, VIEW_HISTORY_LIMIT};

pub(crate) type Presentation = std::collections::BTreeMap<String, CurvePresentation>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds { pub x: [f64; 2], pub y: [f64; 2] }
impl Bounds {
    pub fn coordinate(&self, area: [i32; 4], point: [i32; 2]) -> [f64; 2] {
        let horizontal = (point[0] - area[0]) as f64 / (area[2] - area[0]).max(1) as f64;
        let vertical = (area[3] - point[1]) as f64 / (area[3] - area[1]).max(1) as f64;
        [self.x[0] + horizontal * (self.x[1] - self.x[0]),
            self.y[0] + vertical * (self.y[1] - self.y[0])]
    }
    pub fn valid(&self) -> bool {
        [self.x, self.y].iter().all(|v| v[0].is_finite() && v[1].is_finite() && v[1] > v[0]
            && (v[1] - v[0]).is_finite())
    }
}
#[derive(Clone)]
pub struct View {
    pub x: Option<[f64; 2]>,
    pub y: Option<[f64; 2]>,
    pub cursor: Option<f64>,
    pub cursor_y: Option<f64>,
    pub annotations: Vec<Annotation>,
    pub markers: [Option<Annotation>; 2],
    pub tracking: bool,
    pub appearance: PlotAppearance,
    pub labels: PlotLabels,
    pub log_axes: [bool; 2],
    pub x_unit: XAxisUnit,
    pub xy_channel: Option<String>,
    pub xy_x_mode: vna_core::traces::ValueMode,
    pub fft_channel_plane: bool,
    pub curve_styles: std::collections::BTreeMap<String, vna_formats::project::CurveStyle>,
    pub(crate) presentation: Presentation,
    pub value_mode: Option<vna_core::traces::ValueMode>,
    pub channel_selection: Option<Vec<String>>,
    pub integration_index: Option<usize>,
    pub show_vna_spectra: bool,
    pub vna_reference: Option<String>,
    pub legacy_window_correction: Option<bool>,
    pub legacy_display_units: bool,
    pub(crate) history: ViewHistory,
    pub(crate) pan_origin: Option<AxisRanges>,
}
impl Default for View {
    fn default()->Self{Self{x:None,y:None,cursor:None,cursor_y:None,annotations:vec![],markers:[None,None],tracking:true,
        appearance:PlotAppearance::default(),labels:PlotLabels::default(),log_axes:[false; 2],x_unit:Default::default(),curve_styles:Default::default(),presentation:Default::default(),
        xy_channel:None,xy_x_mode:vna_core::traces::ValueMode::Real,fft_channel_plane:false,
        value_mode:None,channel_selection:None,integration_index:None,
        show_vna_spectra:false,vna_reference:None,legacy_window_correction:None,legacy_display_units:false,
        history: Default::default(), pan_origin: None}}
}
pub use vna_formats::project::Annotation;

pub(crate) fn curve_label<'a>(presentation: &'a Presentation, name: &'a str) -> &'a str {
    presentation.get(name).and_then(|entry| entry.label.as_deref()).unwrap_or(name)
}

pub(crate) fn curve_visible(presentation: &Presentation, name: &str) -> bool {
    !presentation.get(name).is_some_and(|entry| entry.hidden)
}

pub(crate) fn rename_legend(presentation: &mut Presentation, names: &[String], source: &str, label: &str) -> Result<()> {
    let label = label.trim();
    if !valid_curve_label(label) {
        return Err(Error::Invalid("请输入非空、无控制字符的图例名称".into()));
    }
    if names.iter().filter(|name| name.as_str() == source).count() != 1 {
        return Err(Error::Invalid("原始曲线名称重复或不存在，无法单独编辑".into()));
    }
    if label != source && (names.iter().any(|name| name == label)
        || presentation.iter().any(|(name, entry)| name != source && entry.label.as_deref() == Some(label))) {
        return Err(Error::Invalid("此图例名称已存在".into()));
    }
    let mut entry = presentation.get(source).cloned().unwrap_or_default();
    entry.label = (label != source).then(|| label.to_owned());
    store_presentation(presentation, source, entry)
}

pub(crate) fn set_curve_visibility(presentation: &mut Presentation, names: &[String], selected: &[usize],
    visible: bool) -> Result<()> {
    let mut draft = presentation.clone();
    for &index in selected {
        let source = names.get(index).ok_or_else(|| Error::Invalid("曲线选择已变化".into()))?;
        if names.iter().filter(|name| *name == source).count() != 1 {
            return Err(Error::Invalid("原始曲线名称重复，无法单独编辑".into()));
        }
        let mut entry = draft.get(source).cloned().unwrap_or_default();
        entry.hidden = !visible;
        store_presentation(&mut draft, source, entry)?;
    }
    *presentation = draft;
    Ok(())
}

fn store_presentation(presentation: &mut Presentation, source: &str, entry: CurvePresentation) -> Result<()> {
    if entry == CurvePresentation::default() {
        presentation.remove(source);
    } else if source.trim().is_empty() || source.len() > 2048
        || (!presentation.contains_key(source) && presentation.len() >= vna_core::workspace::MAX_WORKSPACE_CURVES) {
        return Err(Error::Invalid("图窗曲线编辑已达上限".into()));
    } else {
        presentation.insert(source.to_owned(), entry);
    }
    Ok(())
}

impl View {
    fn ranges(&self) -> AxisRanges {
        [self.x, self.y]
    }

    fn remember(&mut self, previous: AxisRanges) {
        if previous == self.ranges() { return; }
        self.history.next.clear();
        if self.history.previous.len() == VIEW_HISTORY_LIMIT { self.history.previous.remove(0); }
        self.history.previous.push(previous);
    }

    fn set_ranges(&mut self, ranges: AxisRanges) {
        [self.x, self.y] = ranges;
    }

    fn change_ranges(&mut self, ranges: AxisRanges) {
        let previous = self.ranges();
        self.set_ranges(ranges);
        self.remember(previous);
    }

    pub fn reset_view(&mut self) {
        self.change_ranges([None, None]);
        self.cursor = None;
    }

    pub fn track(&mut self, [x, y]: [f64; 2], log_axes: [bool; 2]) {
        self.cursor = Some(from_axis(x, log_axes[0]));
        self.cursor_y = Some(from_axis(y, log_axes[1]));
    }

    pub fn clear_xy_view(&mut self) {
        self.reset_view();
        self.clear_history();
        self.annotations.clear();
        self.markers = [None, None];
    }

    pub fn has_previous_view(&self) -> bool {
        !self.history.previous.is_empty()
    }

    pub fn restore_view(&mut self) {
        if let Some(previous) = self.history.previous.pop() {
            self.history.next.push(self.ranges());
            self.set_ranges(previous);
            self.cursor = None;
        }
    }

    pub fn restore_next_view(&mut self) {
        if let Some(next) = self.history.next.pop() {
            self.history.previous.push(self.ranges());
            self.set_ranges(next);
            self.cursor = None;
        }
    }

    pub fn apply_axis_ranges(&mut self, ranges: [Option<[f64; 2]>; 2]) {
        self.change_ranges(ranges);
        self.cursor = None;
    }

    pub fn clear_history(&mut self) {
        self.history = ViewHistory::default();
        self.pan_origin = None;
    }

    pub fn set_log(&mut self, axis: usize) {
        self.log_axes[axis] = !self.log_axes[axis];
        self.reset_view();
        self.clear_history();
    }

    pub fn bounds(&self, automatic: Bounds) -> Bounds {
        Bounds { x: self.x.unwrap_or(automatic.x), y: self.y.unwrap_or(automatic.y) }
    }
    pub fn zoom(&mut self, bounds: Bounds, anchor: [f64; 2], factor: f64) {
        if !factor.is_finite() || factor <= 0. { return; }
        let range = |values: [f64; 2], at: f64| [at + (values[0] - at) * factor, at + (values[1] - at) * factor];
        let next = Bounds { x: range(bounds.x, anchor[0]), y: range(bounds.y, anchor[1]) };
        if next.valid() && next != bounds {
            self.change_ranges([Some(next.x), Some(next.y)]);
        }
    }
    pub fn select(&mut self, bounds: Bounds, area: [i32; 4], start: [i32; 2], end: [i32; 2]) {
        if (end[0] - start[0]).abs() < 5 || (end[1] - start[1]).abs() < 5 { return; }
        let point = |p: [i32; 2]| [p[0].clamp(area[0], area[2]), p[1].clamp(area[1], area[3])];
        let start = bounds.coordinate(area, point(start)); let end = bounds.coordinate(area, point(end));
        let selected = Bounds { x: [start[0].min(end[0]), start[0].max(end[0])],
            y: [start[1].min(end[1]), start[1].max(end[1])] };
        if selected.valid() && selected != bounds {
            self.change_ranges([Some(selected.x), Some(selected.y)]);
        }
    }

    pub fn begin_pan(&mut self) {
        self.pan_origin = Some(self.ranges());
    }

    pub fn finish_pan(&mut self) {
        if let Some(previous) = self.pan_origin.take() { self.remember(previous); }
    }

    pub fn pan(&mut self, bounds: Bounds, area: [i32; 4], start: [i32; 2], end: [i32; 2]) {
        if start == end {
            if let Some(previous) = self.pan_origin { self.set_ranges(previous); }
            return;
        }
        let start = bounds.coordinate(area, start); let end = bounds.coordinate(area, end);
        let shifted = Bounds { x: bounds.x.map(|v| v + start[0] - end[0]), y: bounds.y.map(|v| v + start[1] - end[1]) };
        if shifted.valid() { self.x = Some(shifted.x); self.y = Some(shifted.y); }
    }
}
pub fn to_axis(value: f64, log: bool) -> f64 {
    if !log || !value.is_finite() { value }
    else if value > 0. { value.log10() }
    else { f64::NAN }
}

pub fn from_axis(value: f64, log: bool) -> f64 {
    if log { 10_f64.powf(value) } else { value }
}

pub(crate) fn map_axis_ranges(ranges: AxisRanges, log: [bool; 2],
    convert: impl Fn(f64, bool) -> f64) -> Option<AxisRanges> {
    let converted = std::array::from_fn(|axis| ranges[axis]
        .map(|range| range.map(|value| convert(value, log[axis])))
        .filter(|[low, high]| low.is_finite() && high.is_finite() && low < high && (high - low).is_finite()));
    (ranges == [None, None] || converted != [None, None]).then_some(converted)
}

pub fn scaled_curves(curves: &mut [(String, usize, RealCurve)], log_axes: [bool; 2], planar: bool) {
    for (_, _, curve) in curves {
        if log_axes[0] {
            let count = curve.x.len().min(curve.y.len());
            curve.x.truncate(count);
            curve.y.truncate(count);
            if !planar {
                let start = curve.x.partition_point(|&x| x <= 0.);
                curve.x.drain(..start);
                curve.y.drain(..start);
            }
            for x in &mut curve.x { *x = to_axis(*x, true); }
        }
        if log_axes[1] {
            for y in &mut curve.y { *y = to_axis(*y, true); }
        }
    }
}
pub fn nearest(curve: &RealCurve, x: f64) -> Option<(usize, f64, f64)> {
    let length = curve.x.len().min(curve.y.len());
    let position = curve.x[..length].partition_point(|v| *v < x);
    [position.checked_sub(1), (position < length).then_some(position)].into_iter().flatten()
        .filter(|i| curve.x[*i].is_finite() && curve.y[*i].is_finite())
        .min_by(|a, b| (curve.x[*a] - x).abs().total_cmp(&(curve.x[*b] - x).abs()))
        .map(|index| (index, curve.x[index], curve.y[index]))
}

pub fn nearest_xy(curve: &RealCurve, point: [f64; 2], bounds: Bounds) -> Option<(usize, f64, f64)> {
    let x_span = bounds.x[1] - bounds.x[0];
    let y_span = bounds.y[1] - bounds.y[0];
    let distance = |x: f64, y: f64| ((x - point[0]) / x_span).hypot((y - point[1]) / y_span);
    nearest_by(curve, distance)
}

pub fn nearest_by(curve: &RealCurve, distance: impl Fn(f64, f64) -> f64) -> Option<(usize, f64, f64)> {
    curve.x.iter().copied().zip(curve.y.iter().copied()).enumerate()
        .filter_map(|(index, (x, y))| (x.is_finite() && y.is_finite()).then_some((index, x, y)))
        .min_by(|a, b| distance(a.1, a.2).total_cmp(&distance(b.1, b.2)))
}
pub fn export(path: &std::path::Path, curves: &[(String, usize, RealCurve)], presentation: &Presentation, x_unit: XAxisUnit) -> Result<()> {
    let visible = || curves.iter().filter(|(name, _, _)| curve_visible(presentation, name));
    if visible().all(|(_, _, curve)| curve.x.is_empty()) {
        return Err(Error::Invalid("没有可导出的曲线".into()));
    }
    vna_formats::session::atomic_write(path, |file| {
        let mut writer = csv::Writer::from_writer(file);
        let axis = x_unit.symbol().map_or_else(|| "x".into(), |unit| format!("x ({unit})"));
        writer.write_record(["curve", &axis, "display_y"]).map_err(vna_formats::format_error)?;
        for (name, _, curve) in visible() {
            if curve.x.len() != curve.y.len() { return Err(Error::Invalid("曲线横纵轴长度不同".into())); }
            let name = curve_label(presentation, name);
            for (x, y) in curve.x.iter().zip(&curve.y) {
                let field = |v: &f64| if v.is_finite() { v.to_string() } else { String::new() };
                writer.write_record([name.to_owned(), field(&x_unit.display(*x)), field(y)])
                    .map_err(vna_formats::format_error)?;
            }
        }
        writer.flush()?; Ok(())
    })
}

pub fn pick_point(curves: &mut [(String, usize, RealCurve)], location: [f64; 2],
    bounds: Bounds, log_axes: [bool; 2], planar: bool) -> Option<Annotation> {
    scaled_curves(curves, log_axes, planar);
    let distance = |x: f64, y: f64| {
        let dx = (x - location[0]) / (bounds.x[1] - bounds.x[0]);
        dx.hypot((y - location[1]) / (bounds.y[1] - bounds.y[0]))
    };
    let (name, x, y) = curves.iter().filter_map(|(name, _, curve)| {
        let point = if planar { nearest_xy(curve, location, bounds) } else { nearest(curve, location[0]) };
        point.map(|(_, x, y)| (name, x, y))
    }).min_by(|a, b| distance(a.1, a.2).total_cmp(&distance(b.1, b.2)))?;
    Some(Annotation { name: name.clone(), x: from_axis(x, log_axes[0]), y: from_axis(y, log_axes[1]), ..Default::default() })
}

pub fn marker_delta(markers: &[Option<Annotation>; 2]) -> Option<[f64; 2]> {
    let (a, b) = markers[0].as_ref().zip(markers[1].as_ref())?;
    let delta = [b.x - a.x, b.y - a.y];
    (a.name == b.name && delta.iter().all(|value| value.is_finite())).then_some(delta)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zoom_box_and_pan_keep_data_coordinates_in_both_directions() {
        let area = [10, 20, 210, 120];
        let bounds = Bounds { x: [0., 100.], y: [-10., 10.] };
        let mut view = View::default();
        view.select(bounds, area, [160, 95], [60, 45]);
        assert_eq!(view.x, Some([25., 75.])); assert_eq!(view.y, Some([-5., 5.]));
        view.zoom(bounds, [25., 0.], 0.5);
        assert_eq!(view.x, Some([12.5, 62.5])); assert_eq!(view.y, Some([-5., 5.]));
        view.pan(bounds, area, [10, 20], [30, 30]);
        assert_eq!(view.x, Some([-10., 90.])); assert_eq!(view.y, Some([-8., 12.]));
        let before = view.x;
        view.zoom(bounds, [0., 0.], f64::INFINITY);
        assert_eq!(view.x, before);
    }
    #[test]
    fn view_history_restores_auto_ranges_and_records_one_step_per_drag() {
        let mut view = View::default();
        let bounds = Bounds { x: [0., 100.], y: [-10., 10.] };
        let area = [10, 20, 210, 120];
        view.y = Some(bounds.y);
        view.zoom(bounds, [50., 0.], 0.5);
        let zoomed = view.bounds(bounds);
        view.begin_pan();
        for point in [[20, 30], [30, 40], [40, 50]] { view.pan(zoomed, area, [10, 20], point); }
        view.finish_pan();
        view.reset_view();
        view.restore_view();
        assert_ne!(view.bounds(bounds), zoomed);
        view.restore_view();
        assert_eq!(view.bounds(bounds), zoomed);
        view.restore_view();
        assert_eq!((view.x, view.y), (None, Some(bounds.y)));
        assert!(!view.has_previous_view());
        view.restore_next_view();
        assert_eq!(view.bounds(bounds), zoomed);
        view.restore_view();

        view.begin_pan();
        view.pan(bounds, area, [10, 20], [20, 30]);
        view.pan(bounds, area, [10, 20], [10, 20]);
        view.finish_pan();
        assert!(!view.has_previous_view());
        for _ in 0..40 { view.zoom(view.bounds(bounds), [50., 0.], 0.9); }
        assert_eq!(view.history.previous.len(), VIEW_HISTORY_LIMIT);
        assert!(view.history.next.is_empty());
        view.set_log(0);
        assert!(!view.has_previous_view());
    }
    #[test]
    fn cursor_reads_original_samples_and_does_not_interpolate_over_gaps() {
        let curve = RealCurve { x: vec![0., 1., 2., 3.], y: vec![0., 100., f64::NAN, 0.] };
        assert_eq!(nearest(&curve, 0.8), Some((1, 1., 100.)));
        assert_eq!(nearest(&curve, 2.), Some((1, 1., 100.)));
        assert_eq!(nearest(&curve, 2.9), Some((3, 3., 0.)));
        assert_eq!(nearest(&RealCurve { x: vec![], y: vec![] }, 0.), None);
    }
    #[test]
    fn nyquist_annotation_can_distinguish_points_with_the_same_real_value() {
        let curve = RealCurve { x: vec![1., -4., 1., f64::NAN], y: vec![10., 0., -10., f64::NAN] };
        let bounds = Bounds { x: [-5., 5.], y: [-20., 20.] };
        assert_eq!(nearest_xy(&curve, [0.9, -9.], bounds), Some((2, 1., -10.)));
    }
    #[test]
    fn marker_difference_uses_original_values_and_requires_the_same_curve() {
        let mut curves = [("PSD".into(), 0, RealCurve { x: vec![1., 10., 100.], y: vec![2., 10., 100.] })];
        let bounds = Bounds { x: [0., 2.], y: [0., 2.] };
        let a = pick_point(&mut curves.clone(), [1., 1.], bounds, [true; 2], false).unwrap();
        let b = pick_point(&mut curves, [2., 2.], bounds, [true; 2], false).unwrap();
        assert_eq!(marker_delta(&[Some(a.clone()), Some(b.clone())]), Some([90., 90.]));
        assert_eq!(marker_delta(&[Some(a), Some(Annotation { name: "FRF".into(), ..b })]), None);
    }
    #[test]
    fn log_axes_keep_positive_frequencies_and_mark_nonpositive_y_as_gaps() {
        let mut curves = [("spectrum".into(), 0, RealCurve {
            x: vec![0., 1., 10., 100.], y: vec![2., 1., 0., 100.],
        })];
        scaled_curves(&mut curves, [true, true], false);
        assert_eq!(curves[0].2.x, [0., 1., 2.]);
        assert_eq!(curves[0].2.y[0], 0.);
        assert!(curves[0].2.y[1].is_nan());
        assert_eq!(from_axis(curves[0].2.y[2], true), 100.);
        let mut view = View::default();
        view.x = Some([0., 1.]);
        view.set_log(0);
        assert_eq!(view.log_axes, [true, false]);
        assert!(view.x.is_none());
    }
    #[test]
    fn csv_export_keeps_every_point_peak_and_missing_value_and_failed_export_preserves_file() {
        let path=std::env::temp_dir().join(format!("vna-plot-data-{}.csv",std::process::id()));
        let curve=RealCurve{x:(0..5000).map(|i|i as f64/100.).collect(),
            y:(0..5000).map(|i|if i==1257{100.}else if i==33{f64::NAN}else{0.}).collect()};
        export(&path,&[("带,逗号".into(),0,curve)], &Presentation::new(), XAxisUnit::Native).unwrap();
        let before=std::fs::read(&path).unwrap();
        let mut reader=csv::Reader::from_reader(before.as_slice());
        let rows=reader.records().map(|r|r.unwrap()).collect::<Vec<_>>();
        assert_eq!(rows.len(),5000);assert_eq!(&rows[1257][0],"带,逗号");assert_eq!(&rows[1257][2],"100");
        assert_eq!(&rows[33][2],"");
        let bad=RealCurve{x:vec![1.,2.],y:vec![1.]};
        assert!(export(&path,&[("bad".into(),0,bad)], &Presentation::new(), XAxisUnit::Native).is_err());
        assert_eq!(std::fs::read(&path).unwrap(),before);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn display_csv_uses_selected_x_unit_without_changing_the_curve() {
        let path = std::env::temp_dir().join(format!("vna-plot-units-{}.csv", std::process::id()));
        let curves = [("response".into(), 0, RealCurve { x: vec![100., 200.], y: vec![4., f64::NAN] })];
        export(&path, &curves, &Presentation::new(), XAxisUnit::Rpm).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "curve,x (rpm),display_y\nresponse,6000,4\nresponse,12000,\n");
        assert_eq!(curves[0].2.x, [100., 200.]);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn presentation_renames_export_headers_without_mutating_or_exporting_hidden_data() {
        let names = vec!["原始 [V]".into(), "另一条 [V]".into()];
        let mut view = View::default();
        let mut edits = Presentation::new();
        assert!(rename_legend(&mut edits, &names, &names[0], &names[1]).is_err());
        assert!(rename_legend(&mut edits, &names, &names[0], " \t ").is_err());
        rename_legend(&mut edits, &names, &names[0], "  参考,通道  ").unwrap();
        assert!(rename_legend(&mut edits, &names, &names[1], "参考,通道").is_err());
        assert!(set_curve_visibility(&mut edits, &names, &[0, 9], false).is_err());
        assert!(curve_visible(&edits, &names[0]));
        set_curve_visibility(&mut edits, &names, &[1], false).unwrap();
        view.presentation = edits;
        let curves = vec![(names[0].clone(), 0, RealCurve { x: vec![1.], y: vec![2.] }),
            (names[1].clone(), 1, RealCurve { x: vec![1.], y: vec![999.] })];
        let path = std::env::temp_dir().join(format!("vna-curve-label-{}.csv", std::process::id()));
        export(&path, &curves, &view.presentation, XAxisUnit::Native).unwrap();
        let mut csv = csv::Reader::from_path(&path).unwrap();
        let rows: Vec<_> = csv.records().map(|row| row.unwrap()).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].iter().collect::<Vec<_>>(), ["参考,通道", "1", "2"]);
        assert_eq!(curves[1].2.y, [999.]);
        set_curve_visibility(&mut view.presentation, &names, &[1], true).unwrap();
        rename_legend(&mut view.presentation, &names, &names[0], &names[0]).unwrap();
        assert!(view.presentation.is_empty());
        drop(csv);
        std::fs::remove_file(path).unwrap();
    }
}
