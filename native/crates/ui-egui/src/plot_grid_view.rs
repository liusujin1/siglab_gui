use egui::{layers::ShapeIdx, Color32, Painter, Shape, Stroke, Ui};
use egui_plot::{GridInput, GridMark, PlotTransform};

use super::{grid, ticks};
use crate::theme::{self, Palette};

pub(super) const GRID_METRIC_STEP: f32 = 8.;

pub(super) fn tick_label(mark: GridMark, horizontal: bool, logarithmic: bool) -> String {
    if logarithmic {
        ticks::log_tick(mark.value)
    } else if horizontal {
        ticks::x_tick(mark.value, mark.step_size)
    } else {
        ticks::y_tick(mark.value)
    }
}

pub(super) fn axis_spacer(
    ui: &Ui,
    horizontal: bool,
    logarithmic: bool,
) -> impl Fn(GridInput) -> Vec<GridMark> + 'static {
    let context = ui.ctx().clone();
    let font = theme::plot_font(&context, theme::PLOT_AXIS_POINTS);
    move |input| {
        context.fonts(|fonts| {
            axis_marks(input, horizontal, logarithmic, |text| {
                let size = fonts.layout_no_wrap(text, font.clone(), Color32::WHITE).size();
                if horizontal { f64::from(size.x) } else { f64::from(size.y) * 0.8 }
            })
        })
    }
}

fn axis_marks(
    input: GridInput,
    horizontal: bool,
    logarithmic: bool,
    mut measure: impl FnMut(String) -> f64,
) -> Vec<GridMark> {
    let (lo, hi) = input.bounds;
    let axis_span = (hi - lo) / input.base_step_size * f64::from(GRID_METRIC_STEP);
    // Qt measures the axis from one point before its near edge to one after its far edge.
    let length = axis_span + 2.;
    let mut text_extent = 0.;
    let mut marks = Vec::new();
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
            let extent = measure(text);
            text_extent += extent;
            if index > 0 && !grid::allows_more_labels(length, text_extent, first) {
                marks.truncate(first);
                return marks;
            }
            let position = (value - lo) / (hi - lo) * axis_span;
            let fits =
                !horizontal || (extent / 2. <= position && position <= axis_span - extent / 2.);
            let duplicate = level.spacing.is_none()
                && marks[..first]
                    .iter()
                    .any(|mark: &GridMark| (mark.value - value).abs() < 1e-9);
            if fits && !duplicate {
                marks.push(mark);
            }
        }
    }
    marks
}

pub(super) fn paint(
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
                let density = (0.05 * length / (level.values.len() + 1) as f64).min(1.);
                let opacity = (f64::from(palette.grid_alpha) * density / (index + 1) as f64) as u8;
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
    shapes.push(Shape::rect_stroke(
        canvas,
        2.,
        Stroke::new(1., palette.subtle_border),
    ));
    painter.set(slot, Shape::Vec(shapes));
}
