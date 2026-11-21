use super::camera_motion::{self, PanPlane};
use egui::{Event, MouseWheelUnit, PointerButton, Response, Ui};
use vna_core::modal::shape::{Camera, Shape};

fn scene_bounds(shape: &Shape) -> ([f64; 3], f64) {
    let mut mean = [0.; 3];
    let mut low = [f64::INFINITY; 3];
    let mut high = [f64::NEG_INFINITY; 3];
    let count = shape.points.len().max(1) as f64;
    for point in &shape.points {
        for (axis, value) in point.coordinates.into_iter().enumerate() {
            mean[axis] += value / count;
            low[axis] = low[axis].min(value);
            high[axis] = high[axis].max(value);
        }
    }
    let span = high.into_iter().zip(low).map(|(high, low)| high - low).fold(0., f64::max);
    (mean, if span > 0. { span } else { 1. })
}

pub(super) fn fit(shape: &Shape, angles: [f64; 2]) -> Camera {
    let (_, span) = scene_bounds(shape);
    Camera {
        center: [0.; 3],
        azimuth: angles[0],
        elevation: angles[1],
        distance: (span * 3.2).max(2.),
        fov: 55.,
        zoom: 1.,
        pan: [0.; 2],
        legacy_projection: true,
    }
}

pub(super) fn for_scene(camera: &Camera, shape: &Shape) -> Camera {
    let mut camera = camera.clone();
    if camera.legacy_projection {
        // Qt renders the model relative to its centroid and saves the local camera center.
        let (origin, _) = scene_bounds(shape);
        for (center, origin) in camera.center.iter_mut().zip(origin) {
            *center += origin;
        }
    }
    camera
}

pub(super) fn update(ui: &mut Ui, response: &Response, camera: &mut Camera) -> Option<[f64; 2]> {
    let delta = response.drag_delta();
    let delta = [f64::from(delta.x), f64::from(delta.y)];
    let angles = [camera.azimuth, camera.elevation];
    let (primary, middle, control) = ui.input(|input| {
        (
            input.pointer.button_down(PointerButton::Primary)
                && !input.pointer.button_down(PointerButton::Middle)
                && !input.pointer.button_down(PointerButton::Secondary),
            input.pointer.button_down(PointerButton::Middle)
                && !input.pointer.button_down(PointerButton::Primary)
                && !input.pointer.button_down(PointerButton::Secondary),
            input.modifiers.ctrl,
        )
    });
    let rotating = primary && !control && response.dragged_by(PointerButton::Primary);
    let plane = if primary && control && response.dragged_by(PointerButton::Primary) {
        Some(PanPlane::View)
    } else if middle && response.dragged_by(PointerButton::Middle) {
        Some(if control { PanPlane::Vertical } else { PanPlane::Horizontal })
    } else {
        None
    };
    if let Some(plane) = plane {
        camera.center = camera_motion::pan(
            camera.center,
            angles,
            camera.distance / camera.zoom,
            camera.fov,
            f64::from(response.rect.width()),
            delta,
            plane,
        );
    }
    if response.hovered() {
        ui.input_mut(|input| {
            let mut handled = false;
            for event in &input.events {
                if let Event::MouseWheel { unit, delta, modifiers } = event {
                    let multiplier = match unit {
                        MouseWheelUnit::Line | MouseWheelUnit::Page => 120.,
                        MouseWheelUnit::Point => 120. / 50.,
                    };
                    (camera.distance, camera.fov) = camera_motion::wheel(
                        camera.distance,
                        camera.fov,
                        [f64::from(delta.x) * multiplier, f64::from(delta.y) * multiplier],
                        modifiers.ctrl,
                    );
                    handled = true;
                }
            }
            if handled {
                input.smooth_scroll_delta = egui::Vec2::ZERO;
            }
        });
    }
    (rotating && delta != [0.; 2]).then(|| camera_motion::orbit(angles, delta))
}
