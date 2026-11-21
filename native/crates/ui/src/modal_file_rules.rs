pub(super) fn supports_modal(bins: i64, transfer: bool, autospectrum: bool) -> bool {
    bins > 0 && (transfer || autospectrum)
}
