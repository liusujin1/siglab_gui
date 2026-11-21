use egui::{layers::ShapeIdx, Color32, Painter, Shape, Stroke};
use egui_plot::{GridInput, GridMark, PlotTransform};

use super::grid;
use crate::theme::Palette;

pub(super) const GRID_METRIC_STEP: f32 = 8.;

pub(super) fn axis_marks(input: GridInput, logarithmic: bool) -> Vec<GridMark> {
    let (lo, hi) = input.bounds;
    // Qt measures the axis from one point before its near edge to one after its far edge.
    let length = (hi - lo) / input.base_step_size * f64::from(GRID_METRIC_STEP) + 2.;
    let levels = grid::tick_levels(lo, hi, length, logarithmic);
    let mut marks = Vec::new();
    for level in levels {
        if let Some(step_size) = level.spacing {
            marks.extend(
                level
                    .values
                    .into_iter()
                    .filter(|value| (lo..=hi).contains(value))
                    .map(|value| GridMark { value, step_size }),
            );
        } else {
            let first_fallback = marks.len();
            for value in level
                .values
                .into_iter()
                .filter(|value| *value == value.round())
            {
                if !marks[..first_fallback]
                    .iter()
                    .any(|mark| (mark.value - value).abs() < 1e-9)
                {
                    marks.push(GridMark {
                        value,
                        step_size: 1.,
                    });
                }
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
