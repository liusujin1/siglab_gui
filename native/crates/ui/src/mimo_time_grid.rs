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

pub(super) fn interpolation_grid(
    frequencies: &[f64],
    step: f64,
    duration: f64,
    points: Option<usize>,
) -> Option<(f64, usize)> {
    let spacing = median_spacing(frequencies)?;
    let rate = if let Some(count) = points {
        (count.checked_sub(1)? as f64 / duration).max(1e-20)
    } else {
        step.recip().max(2. * (frequencies.last()? + spacing))
    };
    if !rate.is_finite() || rate <= 0. || !duration.is_finite() || duration <= 0. {
        return None;
    }
    let count =
        points.unwrap_or_else(|| ((rate * duration).floor() + 1.).clamp(2., 30_000.) as usize);
    (count >= 2).then_some((rate, count))
}
