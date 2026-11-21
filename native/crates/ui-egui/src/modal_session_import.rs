pub(super) fn allow_modal_session_import(has_files: bool, confirm: impl FnOnce() -> bool) -> bool {
    !has_files || confirm()
}
