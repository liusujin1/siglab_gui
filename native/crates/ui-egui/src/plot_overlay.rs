use std::ops::RangeInclusive;

use egui::{Color32, Id, Shape, Stroke, Ui};
use egui_plot::{Line, PlotBounds, PlotGeometry, PlotItem, PlotPoints, PlotTransform};

#[path = "overlay_style.rs"]
mod style;

pub(super) fn stroke(index: usize, dark: bool) -> Stroke {
    let [r, g, b, _] = crate::theme::trace_color(index, dark).to_array();
    let [r, g, b] = style::rgb([r, g, b], dark);
    Stroke::new(style::WIDTH, Color32::from_rgb(r, g, b))
}

pub(super) struct OverlayLine {
    line: Line,
    stroke: Stroke,
}

impl OverlayLine {
    pub fn new(points: Vec<[f64; 2]>, stroke: Stroke) -> Self {
        Self {
            line: Line::new(PlotPoints::new(points)),
            stroke,
        }
    }
}

impl PlotItem for OverlayLine {
    fn shapes(&self, _ui: &Ui, transform: &PlotTransform, shapes: &mut Vec<Shape>) {
        let PlotGeometry::Points(points) = self.line.geometry() else {
            return;
        };
        let pixels: Vec<_> = points
            .iter()
            .map(|point| transform.position_from_point(point))
            .collect();
        if let [point] = pixels.as_slice() {
            shapes.push(Shape::circle_filled(
                *point,
                self.stroke.width / 2.,
                self.stroke.color,
            ));
        } else {
            shapes.extend(Shape::dashed_line(
                &pixels,
                self.stroke,
                style::DASH,
                style::GAP,
            ));
        }
    }

    fn initialize(&mut self, range: RangeInclusive<f64>) {
        self.line.initialize(range);
    }

    fn name(&self) -> &str {
        ""
    }

    fn color(&self) -> Color32 {
        self.stroke.color
    }

    fn highlight(&mut self) {}

    fn highlighted(&self) -> bool {
        false
    }

    fn geometry(&self) -> PlotGeometry<'_> {
        PlotGeometry::None
    }

    fn bounds(&self) -> PlotBounds {
        self.line.bounds()
    }

    fn id(&self) -> Option<Id> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, Rect};

    #[test]
    fn overlay_draws_the_original_dash_cycle_without_changing_data_bounds() {
        let line = OverlayLine::new(vec![[0., 5.], [80., 5.]], stroke(0, false));
        let transform = PlotTransform::new(
            Rect::from_min_max(pos2(0., 0.), pos2(80., 10.)),
            PlotBounds::from_min_max([0., 0.], [80., 10.]),
            false,
            false,
        );
        assert_eq!(line.bounds(), PlotBounds::from_min_max([0., 5.], [80., 5.]));
        let mut shapes = Vec::new();
        let ctx = egui::Context::default();
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                line.shapes(ui, &transform, &mut shapes);
            });
        });
        let segments: Vec<_> = shapes
            .iter()
            .filter_map(|shape| match shape {
                Shape::LineSegment { points, stroke } if stroke.width == 1. => {
                    Some(points.map(|point| point.x))
                }
                _ => None,
            })
            .collect();
        assert_eq!(segments, [[0., 12.], [20., 32.], [40., 52.], [60., 72.]]);
    }
}
