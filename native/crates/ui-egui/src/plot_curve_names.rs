use std::collections::BTreeSet;

pub(super) fn unique_label(label: &str, existing: &BTreeSet<String>) -> String {
    if !existing.contains(label) {
        return label.to_owned();
    }
    let mut index = 2;
    loop {
        let candidate = format!("{label}#{index}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        index += 1;
    }
}
