use super::camera_motion::{self, PanPlane};
use egui::{Event, MouseWheelUnit, PointerButton, Pos2, Response, Ui, Vec2};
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
    let angles = [camera.azimuth, camera.elevation];
    let (button, delta) = camera_drag(ui, response);
    let control = ui.input(|input| input.modifiers.ctrl);
    let plane = match (button, control) {
        (Some(PointerButton::Primary), true) => Some(PanPlane::View),
        (Some(PointerButton::Middle), false) => Some(PanPlane::Horizontal),
        (Some(PointerButton::Middle), true) => Some(PanPlane::Vertical),
        _ => None,
    };
    let delta = [f64::from(delta.x), f64::from(delta.y)];
    if let Some(plane) = plane.filter(|_| delta != [0.; 2]) {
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
                }
            }
            // egui continues to smooth wheel input on frames without a new wheel event.
            input.smooth_scroll_delta = egui::Vec2::ZERO;
        });
    }
    (button == Some(PointerButton::Primary) && !control && delta != [0.; 2])
        .then(|| camera_motion::orbit(angles, delta))
}

fn camera_drag(ui: &Ui, response: &Response) -> (Option<PointerButton>, Vec2) {
    let id = response.id.with("camera-drag");
    let mut capture = ui.data(|data| data.get_temp::<(PointerButton, Pos2)>(id));
    let press = ui.input(|input| {
        input.events.iter().find_map(|event| match event {
            Event::PointerButton { pos, pressed: true, .. } => Some(*pos),
            _ => None,
        })
    });
    // Read the press position even if egui processes the release in the same frame.
    let inside = press.is_some_and(|pos| response.enabled() && response.interact_rect.contains(pos)
        && ui.ctx().layer_id_at(pos) == Some(response.layer_id));
    let result = ui.input(|input| {
        let mut gesture = (None, Vec2::ZERO);
        for event in &input.events {
            match *event {
                Event::PointerButton { pos, button, pressed: true, .. } => {
                    capture = (capture.is_none() && inside && press == Some(pos)
                        && matches!(button, PointerButton::Primary | PointerButton::Middle))
                        .then_some((button, pos));
                }
                Event::PointerMoved(pos) => {
                    if let Some((button, previous)) = capture.as_mut() {
                        gesture.0 = Some(*button);
                        gesture.1 += pos - *previous;
                        *previous = pos;
                    }
                }
                Event::PointerButton { pos, button, pressed: false, .. } => {
                    if let Some((held, previous)) = capture.filter(|(held, _)| *held == button) {
                        gesture.0 = Some(held);
                        gesture.1 += pos - previous;
                        capture = None;
                    }
                }
                Event::PointerGone | Event::WindowFocused(false) => capture = None,
                _ => {}
            }
        }
        capture = capture.filter(|(held, _)| input.pointer.button_down(*held));
        gesture
    });
    ui.data_mut(|data| {
        if let Some(capture) = capture {
            data.insert_temp(id, capture);
        } else {
            data.remove::<(PointerButton, Pos2)>(id);
        }
    });
    result
}
