use std::collections::VecDeque;

pub(crate) type ControlPoints = Vec<[f64; 2]>;

pub(crate) struct ProfileChange {
    pub curve: u64,
    /// None represents the original curve with no dB correction.
    pub before: Option<ControlPoints>,
    pub after: Option<ControlPoints>,
    pub show_sample_after_undo: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum HistoryStep {
    Undo,
    Redo,
}

#[derive(Default)]
pub(crate) struct CurveEditHistory {
    undo: VecDeque<ProfileChange>,
    redo: Vec<ProfileChange>,
}

impl CurveEditHistory {
    pub fn record(&mut self, change: ProfileChange) {
        if self.undo.len() == 100 {
            self.undo.pop_front();
        }
        self.undo.push_back(change);
        self.redo.clear();
    }

    pub fn next(&self, step: HistoryStep) -> Option<&ProfileChange> {
        match step {
            HistoryStep::Undo => self.undo.back(),
            HistoryStep::Redo => self.redo.last(),
        }
    }

    pub fn advance(&mut self, step: HistoryStep) {
        match step {
            HistoryStep::Undo => {
                if let Some(change) = self.undo.pop_back() {
                    self.redo.push(change);
                }
            }
            HistoryStep::Redo => {
                if let Some(change) = self.redo.pop() {
                    self.undo.push_back(change);
                }
            }
        }
    }
}
