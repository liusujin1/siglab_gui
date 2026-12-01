use std::{
    ops::RangeInclusive,
    sync::{Arc, Mutex},
};

use egui::{Color32, ColorImage, Id, Pos2, Rect, Shape, Stroke, TextureHandle, TextureOptions, Ui};
use egui_plot::{PlotBounds, PlotGeometry, PlotItem, PlotPoint, PlotTransform};

use super::PlotSeries;

pub(super) fn project([x, y]: [f64; 2], [log_x, log_y]: [bool; 2]) -> Option<[f64; 2]> {
    let x = if log_x { x.log10() } else { x };
    let y = if log_y { y.log10() } else { y };
    (x.is_finite() && y.is_finite()).then_some([x, y])
}

pub(super) struct CurveBounds {
    bounds: PlotBounds,
    ordered_x: bool,
}

impl CurveBounds {
    pub(super) fn new(x: &[f64], y: &[f64], logs: [bool; 2]) -> Self {
        let mut bounds = PlotBounds::NOTHING;
        let mut ordered_x = true;
        let mut previous_x = f64::NEG_INFINITY;
        for (&x, &y) in x.iter().zip(y) {
            ordered_x &= x.is_finite() && x >= previous_x;
            previous_x = x;
            if let Some([x, y]) = project([x, y], logs) {
                bounds.extend_with(&PlotPoint::new(x, y));
            }
        }
        Self { bounds, ordered_x }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct RasterTrace {
    pub index: usize,
    pub stroke: Stroke,
    pub lane: Option<(f64, f64)>,
}

pub(super) type RasterCache = Arc<Mutex<Option<RasterFrame>>>;

pub(super) struct RasterFrame {
    curves: Arc<PlotSeries>,
    visible: Vec<RasterTrace>,
    bounds: PlotBounds,
    size: [usize; 2],
    logs: [bool; 2],
    pixels_per_point: f32,
    texture: TextureHandle,
}

// Dense plots use a pixel-sized texture so tessellating every original line segment
// does not require geometry buffers proportional to the size of the input file.
pub(super) struct RasterPlot {
    pub curves: Arc<PlotSeries>,
    pub limits: Arc<Vec<CurveBounds>>,
    pub visible: Vec<RasterTrace>,
    pub logs: [bool; 2],
    pub cache: RasterCache,
}

impl PlotItem for RasterPlot {
    fn shapes(&self, ui: &Ui, transform: &PlotTransform, shapes: &mut Vec<Shape>) {
        let frame = *transform.frame();
        if !frame.is_positive() || self.visible.is_empty() {
            return;
        }
        let max_side = ui.input(|input| input.max_texture_side).max(1);
        let pixels_per_point = ui.ctx().pixels_per_point();
        let size = [frame.width(), frame.height()]
            .map(|side| ((side * pixels_per_point).ceil() as usize).clamp(1, max_side));
        let bounds = *transform.bounds();
        let mut cache = self.cache.lock().unwrap();
        let matches = cache.as_ref().is_some_and(|cached| {
            Arc::ptr_eq(&cached.curves, &self.curves)
                && cached.visible == self.visible
                && cached.bounds == bounds
                && cached.size == size
                && cached.logs == self.logs
                && cached.pixels_per_point == pixels_per_point
        });
        if !matches {
            let image = self.image(bounds, size, pixels_per_point);
            let texture = if let Some(cached) = cache.as_mut() {
                cached.texture.set(image, TextureOptions::NEAREST);
                cached.texture.clone()
            } else {
                ui.ctx()
                    .load_texture("plot traces", image, TextureOptions::NEAREST)
            };
            *cache = Some(RasterFrame {
                curves: self.curves.clone(),
                visible: self.visible.clone(),
                bounds,
                size,
                logs: self.logs,
                pixels_per_point,
                texture,
            });
        }
        let texture = &cache.as_ref().unwrap().texture;
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1., 1.));
        shapes.push(Shape::image(texture.id(), frame, uv, Color32::WHITE));
    }

    fn initialize(&mut self, _: RangeInclusive<f64>) {}
    fn name(&self) -> &str {
        ""
    }
    fn color(&self) -> Color32 {
        Color32::TRANSPARENT
    }
    fn highlight(&mut self) {}
    fn highlighted(&self) -> bool {
        false
    }
    fn geometry(&self) -> PlotGeometry<'_> {
        PlotGeometry::None
    }
    fn id(&self) -> Option<Id> {
        None
    }

    fn bounds(&self) -> PlotBounds {
        let mut bounds = PlotBounds::NOTHING;
        for trace in &self.visible {
            let mut limit = self.limits[trace.index].bounds;
            if let Some((center, scale)) = trace.lane {
                let [x0, y0] = limit.min();
                let [x1, y1] = limit.max();
                limit =
                    PlotBounds::from_min_max([x0, center + y0 * scale], [x1, center + y1 * scale]);
            }
            bounds.merge(&limit);
        }
        bounds
    }
}

impl RasterPlot {
    fn image(&self, bounds: PlotBounds, size: [usize; 2], pixels_per_point: f32) -> ColorImage {
        let [width, height] = size;
        let mut image = ColorImage::new(size, Color32::TRANSPARENT);
        let mut mask = vec![false; width * height];
        let [x_min, y_min] = bounds.min();
        let [x_max, y_max] = bounds.max();
        let sx = width as f64 / (x_max - x_min);
        let sy = height as f64 / (y_max - y_min);
        for trace in &self.visible {
            let curve = &self.curves.0[trace.index];
            let count = curve.x.len().min(curve.y.len());
            let x = &curve.x[..count];
            let y = &curve.y[..count];
            let radius = f64::from(trace.stroke.width * pixels_per_point) * 0.5;
            let margin = (radius + 1.) / sx;
            let raw_x = |x| if self.logs[0] { 10_f64.powf(x) } else { x };
            let range = if self.limits[trace.index].ordered_x {
                let start = x
                    .partition_point(|&x| x < raw_x(x_min - margin))
                    .saturating_sub(1);
                let end = (x.partition_point(|&x| x <= raw_x(x_max + margin)) + 1).min(count);
                start..end
            } else {
                0..count
            };
            let mut previous = None;
            let mut run_start = true;
            for (&x, &y) in x[range.clone()].iter().zip(&y[range]) {
                if let Some([x, y]) = project([x, y], self.logs) {
                    let y = trace.lane.map_or(y, |(center, scale)| center + y * scale);
                    let point = [(x - x_min) * sx, (y_max - y) * sy];
                    if let Some(last) = previous {
                        cover_segment(&mut mask, size, last, point, radius);
                        run_start = false;
                    }
                    previous = Some(point);
                } else {
                    if let Some(point) = previous.filter(|_| run_start) {
                        cover_segment(&mut mask, size, point, point, radius);
                    }
                    previous = None;
                    run_start = true;
                }
            }
            if let Some(point) = previous.filter(|_| run_start) {
                cover_segment(&mut mask, size, point, point, radius);
            }
            let source = trace.stroke.color.to_array();
            for (column, coverage) in mask.chunks_exact_mut(height).enumerate() {
                for (row, covered) in coverage.iter_mut().enumerate() {
                    if *covered {
                        let pixel = &mut image.pixels[row * width + column];
                        let destination = pixel.to_array();
                        let result: [u8; 4] = std::array::from_fn(|i| {
                            let below =
                                u16::from(destination[i]) * u16::from(255 - source[3]) / 255;
                            (u16::from(source[i]) + below).min(255) as u8
                        });
                        *pixel = Color32::from_rgba_premultiplied(
                            result[0], result[1], result[2], result[3],
                        );
                        *covered = false;
                    }
                }
            }
        }
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plot::{DisplaySeries, StrokeKind};

    #[test]
    fn dense_raster_draws_non_extrema_and_does_not_bridge_gaps() {
        let sample_count = 300_000;
        let mut curve = DisplaySeries {
            key: "dense".into(),
            label: "dense".into(),
            x: (0..sample_count).map(f64::from).collect(),
            y: vec![0.; sample_count as usize],
            color: Color32::BLUE,
            palette_slot: None,
            stroke: StrokeKind::Solid,
            width: 1.,
            is_reference: false,
        };
        curve.y[35_001..35_006].copy_from_slice(&[4., -1., -4., f64::NAN, 0.]);
        let limits = vec![CurveBounds::new(&curve.x, &curve.y, [false; 2])];
        let raster = RasterPlot {
            curves: Arc::new((vec![curve], String::new(), String::new(), Vec::new())),
            limits: Arc::new(limits),
            visible: vec![RasterTrace {
                index: 0,
                stroke: Stroke::new(1., Color32::BLUE),
                lane: None,
            }],
            logs: [false; 2],
            cache: Default::default(),
        };
        let bounds = PlotBounds::from_min_max([35_000., -5.], [35_008., 5.]);
        let image = raster.image(bounds, [800, 800], 1.);
        assert_eq!(
            image.pixels[480 * 800 + 200],
            Color32::BLUE,
            "the original non-extremum at (35002, -1)"
        );
        assert_eq!(
            image.pixels[400 * 800 + 400],
            Color32::TRANSPARENT,
            "missing sample must split the line"
        );
        assert_eq!(
            image.pixels[400 * 800 + 500],
            Color32::BLUE,
            "line resumes at the next original sample"
        );
        let overview = raster.image(
            PlotBounds::from_min_max([0., -5.], [f64::from(sample_count), 5.]),
            [800, 800],
            1.,
        );
        assert_eq!(overview.pixels[400 * 800 + 799], Color32::BLUE);
    }
}

fn cover_segment(
    mask: &mut [bool],
    size: [usize; 2],
    a: [f64; 2],
    b: [f64; 2],
    radius: f64,
) {
    let height = size[1];
    covered_columns(size, a, b, radius, |column, top, bottom| {
        let offset = column * height;
        mask[offset + top..offset + bottom].fill(true);
    });
}

pub(crate) fn covered_columns(
    [width, height]: [usize; 2],
    mut a: [f64; 2],
    mut b: [f64; 2],
    radius: f64,
    mut cover: impl FnMut(usize, usize, usize),
) {
    if !a.iter().chain(&b).all(|value| value.is_finite()) {
        return;
    }
    if a[0] > b[0] {
        std::mem::swap(&mut a, &mut b);
    }
    if a[1].max(b[1]) + radius < 0. || a[1].min(b[1]) - radius >= height as f64 {
        return;
    }
    let first = (a[0] - radius).floor().max(0.) as usize;
    let end = ((b[0] + radius).floor() + 1.).clamp(0., width as f64) as usize;
    let dx = b[0] - a[0];
    for column in first..end {
        let left = column as f64 - radius;
        let right = column as f64 + 1. + radius;
        let [y0, y1] = if dx == 0. || (a[0] >= left && b[0] <= right) {
            [a[1], b[1]]
        } else {
            [left, right].map(|x| {
                let fraction = ((x - a[0]) / dx).clamp(0., 1.);
                a[1] * (1. - fraction) + b[1] * fraction
            })
        };
        let top = (y0.min(y1) - radius).floor().max(0.) as usize;
        let bottom = ((y0.max(y1) + radius).floor() + 1.).clamp(0., height as f64) as usize;
        if top < bottom {
            cover(column, top, bottom);
        }
    }
}
