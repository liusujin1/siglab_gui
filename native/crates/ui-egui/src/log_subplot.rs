pub(crate) fn sample_row(axis: &[f64], x: f64) -> Option<usize> {
    let index = axis.partition_point(|sample| *sample < x);
    (axis.get(index) == Some(&x)).then_some(index)
}

pub(crate) fn scale_band(values: &mut [f64], center: f64) {
    let (low, high) = values.iter().copied().filter(|value| value.is_finite()).fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(low, high), value| (low.min(value), high.max(value)),
    );
    let span = high - low;
    for value in values.iter_mut().filter(|value| value.is_finite()) {
        *value = if span.is_finite() && span > 1e-300 {
            ((*value - low) / span - 0.5) * 0.72 + center
        } else {
            center
        };
    }
}
