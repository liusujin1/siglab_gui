use num_complex::Complex64;
use vna_core::modal::shape::Shape;

pub(super) fn normalize_local(shape: &mut Shape) -> Option<()> {
    let mut reference = Complex64::default();
    let mut magnitude = 0.;
    for &value in shape.points.iter().flat_map(|point| &point.displacement) {
        let norm = value.norm();
        if norm > magnitude {
            magnitude = norm;
            reference = value;
        }
    }
    if !magnitude.is_finite() || magnitude <= 1e-300 {
        return None;
    }
    let direction = (reference / magnitude).conj();
    for value in shape
        .points
        .iter_mut()
        .flat_map(|point| &mut point.displacement)
    {
        *value = (*value / magnitude) * direction;
    }
    Some(())
}

pub(super) fn amplitude_per_gain(shape: &Shape) -> f64 {
    let mut minimum = [f64::INFINITY; 3];
    let mut maximum = [f64::NEG_INFINITY; 3];
    let mut largest_component = 0_f64;
    for point in &shape.points {
        for (axis, coordinate) in point.coordinates.into_iter().enumerate() {
            minimum[axis] = minimum[axis].min(coordinate);
            maximum[axis] = maximum[axis].max(coordinate);
            largest_component = largest_component.max(point.displacement[axis].norm());
        }
    }
    let span = maximum
        .into_iter()
        .zip(minimum)
        .map(|(high, low)| high - low)
        .fold(1., f64::max);
    let (_, radius) = shape.center_radius();
    // Shape::positions uses a point-vector norm, while the legacy view scales by the largest component.
    let relative_norm = shape.maximum_displacement() / largest_component.max(1e-300);
    0.15 * (span / radius) * relative_norm
}
