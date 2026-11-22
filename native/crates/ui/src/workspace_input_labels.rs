use std::{borrow::Cow, collections::HashSet, path::Path};

pub fn file_label(path: &Path) -> Cow<'_, str> {
    let file = if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vna"))
    {
        path.file_stem()
    } else {
        path.file_name()
    };
    file.unwrap_or(path.as_os_str()).to_string_lossy()
}

pub fn input_labels<'a>(channels: impl IntoIterator<Item = (&'a Path, usize)>) -> Vec<String> {
    let mut used = HashSet::new();
    channels
        .into_iter()
        .map(|(path, channel)| {
            let file = file_label(path);
            let file = file.trim_start_matches(|ch: char| {
                ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
            });
            let root = format!("{file}+ch{channel}");
            let mut label = root.clone();
            for suffix in 2.. {
                if used.insert(label.clone()) {
                    break;
                }
                label = format!("{root}#{suffix}");
            }
            label
        })
        .collect()
}
