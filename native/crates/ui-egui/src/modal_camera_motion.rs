#[derive(Clone, Copy)]
pub(super) enum PanPlane {
    View,
    Horizontal,
    Vertical,
}

pub(super) fn orbit(angles: [f64; 2], delta: [f64; 2]) -> [f64; 2] {
    [
        angles[0] - delta[0],
        (angles[1] + delta[1]).clamp(-90., 90.),
    ]
}

pub(super) fn pan(
    center: [f64; 3],
    angles: [f64; 2],
    distance: f64,
    fov: f64,
    width: f64,
    delta: [f64; 2],
    plane: PanPlane,
) -> [f64; 3] {
    let [dx, dy] = delta;
    let (sin_azimuth, cos_azimuth) = angles[0].to_radians().sin_cos();
    let (sin_elevation, cos_elevation) = angles[1].to_radians().sin_cos();
    let scale = distance * 2. * (fov.to_radians() / 2.).tan() / width.max(1.);
    let right = [sin_azimuth * dx, -cos_azimuth * dx, 0.];
    // At either pole the upright pan basis has no horizontal component.
    let upright = if angles[1].abs() == 90. { 0. } else { 1. };
    let shift = match plane {
        PanPlane::View => [
            right[0] - sin_elevation * cos_azimuth * dy,
            right[1] - sin_elevation * sin_azimuth * dy,
            cos_elevation * dy,
        ],
        PanPlane::Horizontal => [
            upright * (right[0] - cos_azimuth * dy),
            upright * (right[1] - sin_azimuth * dy),
            0.,
        ],
        PanPlane::Vertical => [upright * right[0], upright * right[1], dy],
    };
    // The reference stores its look-at point in a QVector3D.
    std::array::from_fn(|axis| f64::from((center[axis] + scale * shift[axis]) as f32))
}

pub(super) fn wheel(distance: f64, fov: f64, delta: [f64; 2], control: bool) -> (f64, f64) {
    let angle = if delta[0] == 0. { delta[1] } else { delta[0] };
    let factor = 0.999_f64.powf(angle);
    if control {
        (distance, (fov * factor).clamp(1., 169.999))
    } else {
        ((distance * factor).clamp(f64::MIN_POSITIVE, f64::MAX), fov)
    }
}
