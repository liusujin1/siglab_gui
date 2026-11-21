pub fn nearest_spectrum_bin(frequency: &[f64], target: f64) -> Option<usize> {
    if frequency.is_empty() || !target.is_finite() {
        return None;
    }
    let upper = frequency.partition_point(|&value| value < target);
    let nearest = match (upper.checked_sub(1), frequency.get(upper)) {
        (Some(lower), Some(&high)) if target - frequency[lower] <= high - target => lower,
        (Some(lower), None) => lower,
        _ => upper,
    };
    let distance = (frequency[nearest] - target).abs();
    // Like argmin, keep the first index when subtraction rounds several distances to the same value.
    Some(frequency[..nearest].partition_point(|&value| (value - target).abs() > distance))
}

pub fn grouped_frequency(
    groups: impl IntoIterator<Item = impl IntoIterator<Item = f64>>,
) -> Option<f64> {
    let median = |mut values: Vec<f64>| {
        values.sort_by(f64::total_cmp);
        let middle = values.len() / 2;
        let &high = values.get(middle)?;
        if values.len() - middle == middle {
            Some(0.5 * values[middle - 1] + 0.5 * high)
        } else {
            Some(high)
        }
    };
    median(
        groups
            .into_iter()
            .filter_map(|group| median(group.into_iter().collect()))
            .collect(),
    )
}
