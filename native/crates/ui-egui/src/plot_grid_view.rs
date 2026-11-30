use egui::{layers::ShapeIdx, Color32, Painter, Shape, Stroke, Ui};
use egui_plot::{GridInput, GridMark, PlotTransform};
use std::{cell::Cell, rc::Rc};

use super::{grid, ticks};
use crate::theme::{self, Palette};

pub(super) const GRID_METRIC_STEP: f32 = 8.;
const AXIS_LANE: f32 = 12.;
const MIN_AXIS_LANES: usize = 2;
const AXIS_TITLE_GAP: f32 = 4.;

#[derive(Clone, Copy, Default)]
struct AxisWidth {
    frame: u64,
    current: usize,
    previous: usize,
}

pub(crate) struct NumericAxis {
    group: egui::Id,
    plot: egui::Id,
    width: usize,
    tick_width: Rc<Cell<f32>>,
    title: Option<std::sync::Arc<egui::Galley>>,
}

impl NumericAxis {
    pub(crate) fn new(ui: &Ui, group: egui::Id, plot: egui::Id, title: &str) -> Self {
        let frame = ui.ctx().frame_nr();
        let group = group.with(ui.ctx().viewport_id());
        let width = ui.data_mut(|data| {
            let state = data.get_temp_mut_or_default::<AxisWidth>(group);
            if state.frame != frame {
                state.previous = if state.frame + 1 == frame { state.current } else { 0 };
                state.current = 0;
                state.frame = frame;
            }
            if state.previous == 0 { 3 } else { state.previous }
        });
        let title = (!title.trim().is_empty()).then(|| {
            let font = theme::plot_font(ui.ctx(), theme::PLOT_AXIS_POINTS);
            ui.painter().layout_no_wrap(title.to_owned(), font, Color32::PLACEHOLDER)
        });
        Self { group, plot, width, tick_width: Default::default(), title }
    }

    pub(crate) fn hints(&self, ui: &Ui,
        formatter: impl Fn(GridMark) -> String + 'static,
    ) -> egui_plot::AxisHints {
        let context = ui.ctx().clone();
        let font = theme::plot_font(&context, theme::PLOT_AXIS_POINTS);
        let measured = self.tick_width.clone();
        // egui_plot 0.27 reserves 12 points per "digit".
        egui_plot::AxisHints::new_y().max_digits(self.width)
            .label_spacing(0.0..=1.0)
            .formatter(move |mark, _, _| {
                let text = formatter(mark);
                if !text.is_empty() {
                    let width = context.fonts(|fonts| fonts.layout_no_wrap(text.clone(), font.clone(), Color32::WHITE).size().x);
                    measured.set(measured.get().max(width));
                }
                text
            })
    }

    pub(crate) fn finish(self, ui: &Ui, frame: egui::Rect, color: Color32) -> Option<egui::Rect> {
        let tick_left = frame.left() - self.tick_width.get();
        let title_right = tick_left - AXIS_TITLE_GAP;
        let title_origin = self.title.as_ref().map(|title| {
            // Rotation maps the galley's bottom ink edge to the right.
            egui::pos2(title_right - title.mesh_bounds.bottom(), frame.center().y + title.size().x / 2.)
        });
        let title_width = self.title.as_ref()
            .map_or(0., |title| title.mesh_bounds.height() + AXIS_TITLE_GAP + 1.);
        let width = (((self.tick_width.get() + title_width) / AXIS_LANE).ceil() as usize)
            .max(MIN_AXIS_LANES);
        let changed = ui.data_mut(|data| {
            let state = data.get_temp_mut_or_default::<AxisWidth>(self.group);
            state.current = state.current.max(width);
            let previous = data.get_temp_mut_or_default::<usize>(self.group.with(self.plot));
            let changed = *previous != width;
            *previous = width;
            changed || width > self.width
        });
        if changed {
            ui.ctx().request_repaint();
        }
        let (title, origin) = self.title.zip(title_origin)?;
        let clip = ui.clip_rect();
        let band = egui::Rect::from_min_max(
            egui::pos2(frame.left() - self.width as f32 * AXIS_LANE, clip.top()),
            egui::pos2(title_right, clip.bottom()),
        );
        let ink = title.mesh_bounds;
        let hit = egui::Rect::from_min_max(
            origin + egui::vec2(ink.top(), -ink.right()),
            origin + egui::vec2(ink.bottom(), -ink.left()),
        ).expand(2.).intersect(band);
        if hit.is_positive() {
            let shape = egui::epaint::TextShape::new(origin, title, color)
                .with_angle(-std::f32::consts::FRAC_PI_2);
            ui.painter().with_clip_rect(band).add(shape);
            Some(hit)
        } else {
            None
        }
    }
}

pub(super) fn tick_label(mark: GridMark, horizontal: bool, logarithmic: bool) -> String {
    if logarithmic {
        if horizontal {
            ticks::log_tick(mark.value)
        } else {
            ticks::log_y_tick(mark.value)
        }
    } else if horizontal {
        ticks::x_tick(mark.value, mark.step_size)
    } else {
        ticks::y_tick(mark.value)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VerticalLabels {
    Default,
    Reference,
    InsetReference,
    InsetWithClearance,
}

pub(super) fn axis_spacer(
    ui: &Ui,
    horizontal: bool,
    logarithmic: bool,
    vertical_labels: VerticalLabels,
    label_width_allowance: f64,
) -> impl Fn(GridInput) -> Vec<GridMark> + 'static {
    let context = ui.ctx().clone();
    let font = theme::plot_font(&context, theme::PLOT_AXIS_POINTS);
    // Qt measures the text box before egui's extra line leading.
    let vertical_label_height = (vertical_labels != VerticalLabels::Default).then_some(f64::from(font.size));
    move |input| {
        context.fonts(|fonts| {
            axis_marks(input, horizontal, logarithmic, vertical_label_height, vertical_labels, |text| {
                let size = fonts.layout_no_wrap(text, font.clone(), Color32::WHITE).size();
                if horizontal { f64::from(size.x) + label_width_allowance } else { f64::from(size.y) }
            })
        })
    }
}

fn axis_marks(
    input: GridInput,
    horizontal: bool,
    logarithmic: bool,
    vertical_label_height: Option<f64>,
    vertical_labels: VerticalLabels,
    mut measure: impl FnMut(String) -> f64,
) -> Vec<GridMark> {
    let (lo, hi) = input.bounds;
    let axis_span = (hi - lo) / input.base_step_size * f64::from(GRID_METRIC_STEP);
    // Qt measures the axis from one point before its near edge to one after its far edge.
    let length = axis_span + 2.;
    let mut text_extent = 0.;
    let mut marks = Vec::new();
    let inset_vertical_endpoints = matches!(
        vertical_labels, VerticalLabels::InsetReference | VerticalLabels::InsetWithClearance
    );
    for (index, level) in grid::tick_levels(lo, hi, length, logarithmic)
        .into_iter()
        .enumerate()
    {
        let first = marks.len();
        let step_size = level.spacing.unwrap_or(1.);
        for value in level
            .values
            .into_iter()
            .filter(|value| (lo..=hi).contains(value))
        {
            let mark = GridMark { value, step_size };
            let text = tick_label(mark, horizontal, logarithmic);
            if text.is_empty() {
                continue;
            }
            let size = measure(text);
            let extent = if horizontal { size } else { vertical_label_height.unwrap_or(size) * 0.8 };
            text_extent += extent;
            if index > 0 && !grid::allows_more_labels(length, text_extent, first) {
                marks.truncate(first);
                return marks;
            }
            let position = (value - lo) / (hi - lo) * axis_span;
            let fits = (!horizontal && !inset_vertical_endpoints)
                || (extent / 2. <= position && position <= axis_span - extent / 2.);
            let duplicate = level.spacing.is_none()
                && marks[..first]
                    .iter()
                    .any(|mark: &GridMark| (mark.value - value).abs() < 1e-9);
            let clear = vertical_labels != VerticalLabels::InsetWithClearance
                || marks.iter().all(|other: &GridMark| {
                    (other.value - value).abs() * axis_span / (hi - lo) >= extent + 1.
                });
            if fits && !duplicate && clear {
                // egui_plot also rejects labels against the full font height. The
                // vertical labels already passed the original axis density check.
                let step_size = if vertical_label_height.is_some() {
                    step_size.max((size + 0.1) * (hi - lo) / axis_span)
                } else {
                    step_size
                };
                marks.push(GridMark { value, step_size });
            }
        }
    }
    marks
}

pub(crate) fn paint(
    painter: &Painter,
    slot: ShapeIdx,
    transform: &PlotTransform,
    logarithmic: [bool; 2],
    show_grid: [bool; 2],
    palette: Palette,
) {
    let canvas = *transform.frame();
    let painter = painter.with_clip_rect(canvas);
    let mut shapes = vec![Shape::rect_filled(canvas, 2., palette.plot_bg)];
    if show_grid.into_iter().any(|axis| axis) {
        let bounds = transform.bounds();
        let lengths = [canvas.width(), canvas.height()];
        let width = 1. / painter.ctx().pixels_per_point();
        for (axis, logarithmic) in logarithmic.into_iter().enumerate() {
            if !show_grid[axis] { continue; }
            let length = f64::from(lengths[axis]) + 2.;
            let lo = bounds.min()[axis];
            let hi = bounds.max()[axis];
            for (index, level) in grid::tick_levels(lo, hi, length, logarithmic)
                .into_iter()
                .enumerate()
            {
                let density = (0.06 * length / (level.values.len() + 1) as f64).min(1.);
                let (level_weight, min_alpha) = if index == 0 {
                    (1.0, if palette.dark { 38_u8 } else { 52_u8 })
                } else if level.spacing.is_none() {
                    // Logarithmic sub-decades (2..9): clearly visible yet subordinate to decades.
                    (0.50, if palette.dark { 18_u8 } else { 26_u8 })
                } else {
                    (0.58 / index as f64, if palette.dark { 20_u8 } else { 28_u8 })
                };
                let raw = (f64::from(palette.grid_alpha) * density * level_weight).round() as u8;
                let opacity = if raw == 0 { 0 } else { raw.max(min_alpha) };
                if opacity == 0 {
                    continue;
                }
                let pen = Stroke::new(
                    width,
                    Color32::from_rgba_unmultiplied(
                        palette.axis.r(),
                        palette.axis.g(),
                        palette.axis.b(),
                        opacity,
                    ),
                );
                for value in level
                    .values
                    .into_iter()
                    .filter(|value| (lo..=hi).contains(value))
                {
                    let mut start = canvas.min;
                    let mut end = canvas.max;
                    let position = if axis == 0 {
                        transform.position_from_point_x(value)
                    } else {
                        transform.position_from_point_y(value)
                    };
                    start[axis] = position;
                    end[axis] = position;
                    shapes.push(Shape::line_segment([start, end], pen));
                }
            }
        }
    }
    painter.set(slot, Shape::Vec(shapes));
}

pub(crate) fn paint_axis_lines(painter: &Painter, canvas: egui::Rect, color: Color32) {
    let pen = Stroke::new(1. / painter.ctx().pixels_per_point(), color);
    painter.line_segment([canvas.left_top(), canvas.left_bottom()], pen);
    painter.line_segment([canvas.left_bottom(), canvas.right_bottom()], pen);
}
