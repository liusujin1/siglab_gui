pub(crate) fn coherence_points(
    frequencies: &[f64],
    coherence: impl Iterator<Item = Option<f64>>,
) -> Option<(Vec<f64>, Vec<f64>)> {
    let (x, y): (Vec<_>, Vec<_>) = frequencies
        .iter()
        .copied()
        .zip(coherence)
        .filter_map(|(frequency, value)| {
            let value = value?;
            (frequency.is_finite() && frequency > 0. && value.is_finite())
                .then_some((frequency, value))
        })
        .unzip();
    (x.len() >= 2).then_some((x, y))
}
