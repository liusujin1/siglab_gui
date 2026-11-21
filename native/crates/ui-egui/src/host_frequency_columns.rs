use std::collections::BTreeMap;

pub(crate) fn paired_columns(headers: &[String]) -> Vec<(usize, usize)> {
    let by_name: BTreeMap<_, _> = headers
        .iter()
        .enumerate()
        .map(|(index, name)| (name.to_lowercase(), index))
        .collect();
    headers
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let lower = name.to_lowercase();
            let stem = lower.strip_suffix("_x")?;
            let y = by_name.get(&format!("{stem}_y"))?;
            Some((index, *y))
        })
        .collect()
}

pub(crate) fn pair_label(left: &str, right: &str, index: usize) -> String {
    let left = left.trim();
    let right = right.trim();
    let prefix: String = left
        .chars()
        .zip(right.chars())
        .take_while(|(a, b)| a == b)
        .map(|(a, _)| a)
        .collect();
    let prefix = prefix.trim_end_matches(['_', '-', '/', ' ']);
    [prefix, left, right]
        .iter()
        .copied()
        .find(|name| !name.is_empty())
        .map_or_else(|| format!("Pair {}", index + 1), str::to_owned)
}
