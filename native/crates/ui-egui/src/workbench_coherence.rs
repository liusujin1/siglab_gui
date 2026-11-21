pub(crate) fn coherence_points(
    frequencies: &[f64],
    coherence: impl ExactSizeIterator<Item = Option<f64>>,
) -> Option<(Vec<f64>, Vec<f64>)> {
    if frequencies.len().min(coherence.len()) < 2 {
        return None;
    }
    Some(
        frequencies
            .iter()
            .copied()
            .zip(coherence)
            .filter_map(|(frequency, value)| {
                let value = value?;
                (frequency.is_finite() && frequency > 0. && value.is_finite())
                    .then_some((frequency, value))
            })
            .unzip(),
    )
}
