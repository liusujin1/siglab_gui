pub(crate) const ROW_HEIGHT: f32 = 24.;

#[derive(Clone, Copy)]
pub(crate) enum Layout {
    Trace,
    IdeTransfer,
    HacTransfer,
}

impl Layout {
    pub(crate) fn height(self, window_height: f32) -> f32 {
        // Qt's fixed chrome outside the file-list viewport and the settings stack.
        let remaining = window_height - 338.;
        match self {
            Self::Trace => (remaining - 436.).clamp(84., 186.),
            Self::IdeTransfer => (remaining - 133.).max(44.),
            Self::HacTransfer => (remaining - 129.).max(44.),
        }
    }
}

pub(crate) fn visible_rows(height: f32) -> usize {
    (height / ROW_HEIGHT).floor().max(1.) as usize
}

pub(crate) fn reveal_row(first: usize, row: usize, visible: usize, count: usize) -> usize {
    first
        .max((row + 1).saturating_sub(visible))
        .min(row)
        .min(count.saturating_sub(visible))
}
