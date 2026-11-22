#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    Off,
    #[default]
    Cursor,
    Annotation,
}

pub(super) enum Action {
    ToggleAnnotation,
    ToggleCursor,
    PickPoint,
}

impl Mode {
    pub(super) fn after(self, action: Action) -> Self {
        match (self, action) {
            (Self::Annotation, Action::ToggleAnnotation) => Self::Cursor,
            (_, Action::ToggleAnnotation) => Self::Annotation,
            (Self::Annotation, _) => Self::Annotation,
            (Self::Cursor, Action::ToggleCursor) => Self::Off,
            (_, Action::ToggleCursor | Action::PickPoint) => Self::Cursor,
        }
    }
}
