pub(super) fn frequencies_match(left: f64, right: f64) -> bool {
    left.is_finite()
        && right.is_finite()
        && (left - right).abs() <= 1e-6 * left.abs().max(right.abs()).max(1.)
}

pub(super) fn merge_frequency_candidates(
    values: impl IntoIterator<Item = f64>,
    limit: usize,
) -> Vec<f64> {
    let mut merged: Vec<f64> = Vec::new();
    for value in values {
        if !value.is_finite() || value <= 0. {
            continue;
        }
        let log = value.log10();
        if merged
            .iter()
            .any(|existing| (log - existing.log10()).abs() <= 0.015)
        {
            continue;
        }
        merged.push(value);
        if merged.len() >= limit {
            break;
        }
    }
    merged.sort_by(f64::total_cmp);
    merged
}

#[derive(Clone, Copy)]
pub(super) struct CandidateRow {
    pub number: Option<usize>,
    pub frequency: f64,
}

pub(super) fn candidate_rows(manual: &[f64], automatic: &[f64]) -> Vec<CandidateRow> {
    let mut rows: Vec<CandidateRow> = Vec::with_capacity(manual.len() + automatic.len());
    let manual = manual.iter().map(|&frequency| CandidateRow {
        number: None,
        frequency,
    });
    let automatic = automatic
        .iter()
        .enumerate()
        .map(|(index, &frequency)| CandidateRow {
            number: Some(index + 1),
            frequency,
        });
    for row in manual.chain(automatic) {
        if !rows
            .iter()
            .any(|old| frequencies_match(old.frequency, row.frequency))
        {
            rows.push(row);
        }
    }
    rows
}

pub(super) fn selected_row(rows: &[CandidateRow], active: Option<f64>) -> Option<usize> {
    if rows.is_empty() {
        return None;
    }
    Some(
        active
            .and_then(|frequency| {
                rows.iter()
                    .rposition(|row| frequencies_match(row.frequency, frequency))
            })
            .unwrap_or(0),
    )
}
