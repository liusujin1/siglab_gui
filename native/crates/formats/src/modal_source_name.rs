use std::path::{Component, Path};

fn basename(value: &str) -> &str {
    match Path::new(value).components().next_back() {
        Some(Component::Normal(name)) => name.to_str().unwrap_or_default(),
        Some(Component::ParentDir) => "..",
        _ => "",
    }
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.')
        .filter(|(prefix, _)| prefix.chars().any(|ch| ch != '.'))
        .map_or(name, |(prefix, _)| prefix)
}

pub fn matches_source(request: &str, path: &str, name: &str) -> bool {
    let request =
        request.trim_matches(|ch: char| ch.is_whitespace() || ('\x1c'..='\x1f').contains(&ch));
    if request.is_empty() {
        return false;
    }
    let requested = basename(request);
    let requested_stem = stem(requested).to_lowercase();
    let requested = requested.to_lowercase();
    let path = basename(path);
    [path, stem(path), name, stem(basename(name))]
        .into_iter()
        .map(str::to_lowercase)
        .any(|alias| alias == requested || alias == requested_stem)
}
