pub(crate) fn matching_channels(labels: &[String], preferred: &[String]) -> Vec<usize> {
    let mut matches: Vec<_> = labels
        .iter()
        .enumerate()
        .filter_map(|(index, label)| {
            (preferred.is_empty() || preferred.contains(label)).then_some(index)
        })
        .collect();
    if matches.is_empty() && !labels.is_empty() {
        matches.push(0);
    }
    matches
}

pub(crate) fn sample_range(start: &str, end: &str, rows: usize) -> (usize, usize) {
    let rows = rows.max(1);
    let parse = |value: &str, default| {
        value
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map_or(default, |value| {
                value.round_ties_even().clamp(1., rows as f64) as usize
            })
    };
    let start = parse(start, 1);
    let end = parse(end, rows);
    (start.min(end), start.max(end))
}
