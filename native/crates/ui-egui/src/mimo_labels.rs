pub(super) fn endpoints(top_to_base: bool) -> [&'static str; 2] {
    if top_to_base {
        ["顶部", "地基"]
    } else {
        ["地基", "顶部"]
    }
}
