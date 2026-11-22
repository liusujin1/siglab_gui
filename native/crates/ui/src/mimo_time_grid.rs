pub(super) fn median_spacing(frequencies: &[f64]) -> Option<f64> {
    let mut diffs: Vec<_> = frequencies
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .filter(|diff| diff.is_finite() && *diff > 0.)
        .collect();
    diffs.sort_unstable_by(f64::total_cmp);
    let middle = diffs.len() / 2;
    let right = *diffs.get(middle)?;
    if diffs.len() % 2 == 0 {
        Some(0.5 * (diffs[middle - 1] + right))
    } else {
        Some(right)
    }
}

pub(super) fn preview_grid(frequencies: &[f64]) -> Option<(f64, usize)> {
    let mut positive: Vec<_> = frequencies
        .iter()
        .copied()
        .filter(|value| value.is_finite() && *value > 0.)
        .collect();
    positive.sort_unstable_by(f64::total_cmp);
    positive.dedup();
    let spacing = median_spacing(&positive)?;
    let rate = 2. * (positive.last()? + spacing);
    if !rate.is_finite() || !spacing.is_finite() {
        return None;
    }
    let count = (rate / spacing).round_ties_even().clamp(32., 30_000.) as usize;
    Some((rate, count + count % 2))
}
