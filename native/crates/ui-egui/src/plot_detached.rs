pub(super) fn window_labels<'a>(title: &'a str, x: &'a str, y: &'a str) -> [&'a str; 3] {
    let title = if title.is_empty() {
        "Analysis Plot"
    } else {
        title
    };
    let x = if x.is_empty() { "X" } else { x };
    let y = if y.is_empty() { "Y" } else { y };
    [title, x, y]
}
