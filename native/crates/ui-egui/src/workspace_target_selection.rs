#[derive(Clone, Copy)]
pub(crate) enum TargetKey {
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    All,
}

/// The ordered selection in the workspace's batch target list.
#[derive(Clone)]
pub(crate) struct TargetSelection<T> {
    committed: Vec<Vec<T>>,
    current: Vec<Vec<T>>,
    deselect: bool,
    anchor: Option<T>,
    current_id: Option<T>,
    selected: Vec<T>,
}

impl<T> Default for TargetSelection<T> {
    fn default() -> Self {
        Self {
            committed: Vec::new(),
            current: Vec::new(),
            deselect: false,
            anchor: None,
            current_id: None,
            selected: Vec::new(),
        }
    }
}

impl<T: Copy + Eq> TargetSelection<T> {
    pub fn replace(&mut self, selected: Vec<T>) {
        self.committed = selected.iter().map(|&id| vec![id]).collect();
        self.current.clear();
        self.deselect = false;
        self.selected = selected;
    }

    pub fn retain(&mut self, available: &[T]) {
        for range in &mut self.committed {
            range.retain(|id| available.contains(id));
        }
        self.committed.retain(|range| !range.is_empty());
        for range in &mut self.current {
            range.retain(|id| available.contains(id));
        }
        self.current.retain(|range| !range.is_empty());
        self.selected.retain(|id| available.contains(id));
        if self.anchor.is_some_and(|id| !available.contains(&id)) {
            self.anchor = None;
        }
        if self.current_id.is_some_and(|id| !available.contains(&id)) {
            self.current_id = None;
        }
    }

    pub fn click(&mut self, ordered: &[T], index: usize, control: bool, shift: bool) -> bool {
        let id = ordered[index];
        self.current_id = Some(id);
        if shift {
            let anchor = self
                .anchor
                .and_then(|id| ordered.iter().position(|row| *row == id))
                .unwrap_or(0);
            // The original list collects the anchor-side range first and
            // the clicked-side range second, including for upward selection.
            self.current = if anchor < index {
                vec![ordered[anchor..index].to_vec(), vec![id]]
            } else if anchor > index {
                vec![vec![ordered[anchor]], ordered[index..anchor].to_vec()]
            } else {
                vec![vec![id]]
            };
            self.deselect = false;
        } else {
            let deselect = control && self.selected.contains(&id);
            self.committed = if control { self.merged() } else { Vec::new() };
            self.current = vec![vec![id]];
            self.deselect = deselect;
            self.anchor = Some(id);
        }
        self.update_selected()
    }

    pub fn current_index(&self, ordered: &[T]) -> Option<usize> {
        let id = self.current_id?;
        ordered.iter().position(|row| *row == id)
    }

    pub fn focus(&mut self, ordered: &[T]) {
        if self.current_index(ordered).is_none() {
            self.current_id = ordered.first().copied();
            self.anchor = self.current_id;
        }
    }

    pub fn key(
        &mut self,
        ordered: &[T],
        key: TargetKey,
        page: usize,
        control: bool,
        shift: bool,
    ) -> bool {
        self.focus(ordered);
        let Some(index) = self.current_index(ordered) else {
            return false;
        };
        let last = ordered.len() - 1;
        let next = match key {
            TargetKey::Up => index.saturating_sub(1),
            TargetKey::Down => (index + 1).min(last),
            TargetKey::Home => 0,
            TargetKey::End => last,
            TargetKey::PageUp => index.saturating_sub(page),
            TargetKey::PageDown => index.saturating_add(page).min(last),
            TargetKey::Space if control && !shift => {
                return self.click(ordered, index, true, false);
            }
            TargetKey::Space => {
                let id = ordered[index];
                self.anchor = Some(id);
                if self.selected.contains(&id) {
                    return false;
                }
                self.committed = self.merged();
                self.current = vec![vec![id]];
                self.deselect = false;
                return self.update_selected();
            }
            TargetKey::All if control && !shift => {
                self.committed.clear();
                self.current = vec![ordered.to_vec()];
                self.deselect = false;
                return self.update_selected();
            }
            TargetKey::All => return false,
        };
        if next == index {
            return false;
        }
        if control {
            self.current_id = Some(ordered[next]);
            self.anchor = self.current_id;
            return false;
        }
        self.click(ordered, next, false, shift)
    }

    fn update_selected(&mut self) -> bool {
        let selected: Vec<_> = self.merged().into_iter().flatten().collect();
        let changed = selected.len() != self.selected.len()
            || selected.iter().any(|id| !self.selected.contains(id));
        self.selected = selected;
        changed
    }

    pub fn selected(&self) -> &[T] {
        &self.selected
    }

    fn merged(&self) -> Vec<Vec<T>> {
        let mut merged = self.committed.clone();
        // Overlapping committed ranges move their surviving pieces behind
        // untouched ranges before the new selection is appended.
        for current in &self.current {
            let mut split = Vec::new();
            merged.retain(|range| {
                if !range.iter().any(|id| current.contains(id)) {
                    return true;
                }
                split.extend(
                    range
                        .split(|id| current.contains(id))
                        .filter(|piece| !piece.is_empty())
                        .map(|piece| piece.to_vec()),
                );
                false
            });
            merged.extend(split);
        }
        if !self.deselect {
            merged.extend(self.current.iter().cloned());
        }
        merged
    }
}
