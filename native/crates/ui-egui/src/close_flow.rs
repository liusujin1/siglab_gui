pub(crate) fn requires_confirmation(visible: bool, confirmed: bool, bypass: bool) -> bool {
    visible && !confirmed && !bypass
}
