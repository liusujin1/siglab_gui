#[derive(Clone)]
pub(crate) struct Selection<T = u64> {
    selected: Vec<T>,
    anchor: Option<T>,
    before_range: Vec<T>,
}

impl<T> Default for Selection<T> {
    fn default() -> Self {
        Self {
            selected: Vec::new(),
            anchor: None,
            before_range: Vec::new(),
        }
    }
}

impl<T: Clone + PartialEq> Selection<T> {
    pub fn replace(&mut self, selected: Vec<T>) {
        self.anchor = selected.first().cloned();
        self.before_range.clone_from(&selected);
        self.selected = selected;
    }

    pub fn retain(&mut self, available: &[T]) {
        self.selected.retain(|id| available.contains(id));
        self.before_range.retain(|id| available.contains(id));
        if self
            .anchor
            .as_ref()
            .is_some_and(|id| !available.contains(id))
        {
            self.anchor = None;
        }
    }

    pub fn click(&mut self, ordered: &[T], index: usize, control: bool, shift: bool) -> bool {
        let previous = self.selected.clone();
        let id = &ordered[index];
        if shift {
            let anchor = self
                .anchor
                .as_ref()
                .and_then(|id| ordered.iter().position(|row| row == id))
                .unwrap_or(index);
            self.selected.clone_from(&self.before_range);
            for id in &ordered[anchor.min(index)..=anchor.max(index)] {
                if !self.selected.contains(id) {
                    self.selected.push(id.clone());
                }
            }
        } else {
            if !control {
                self.selected.clear();
            }
            if let Some(previous) = self.selected.iter().position(|row| row == id) {
                self.selected.remove(previous);
            } else {
                self.selected.push(id.clone());
            }
            self.anchor = Some(id.clone());
            self.before_range.clone_from(&self.selected);
        }
        previous.len() != self.selected.len()
            || previous.iter().any(|id| !self.selected.contains(id))
    }

    pub fn selected(&self) -> &[T] {
        &self.selected
    }
}
