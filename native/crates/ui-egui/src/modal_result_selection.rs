#[derive(Clone, Copy)]
pub(super) enum Navigation {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Space,
    All,
    Tab,
}

#[derive(Default)]
pub(super) struct Selection {
    pub current: Option<(usize, usize)>,
    pub selected: Vec<usize>,
    anchor: usize,
    committed: Vec<usize>,
}

impl Selection {
    pub fn reset(&mut self, row: Option<usize>) {
        *self = Self::default();
        if let Some(row) = row {
            self.click(row, 0, false, false);
        }
    }

    pub fn click(&mut self, row: usize, column: usize, control: bool, shift: bool) -> bool {
        self.current = Some((row, column));
        if shift {
            self.select_range(row)
        } else {
            self.anchor = row;
            if control {
                self.space(row, true)
            } else {
                self.committed.clear();
                self.replace(vec![row])
            }
        }
    }

    pub fn key(
        &mut self,
        action: Navigation,
        row_count: usize,
        columns: usize,
        page: usize,
        control: bool,
        shift: bool,
    ) -> bool {
        let Some((row, column)) = self.current else {
            return false;
        };
        if row_count == 0 || columns == 0 {
            return false;
        }
        let last = row_count - 1;
        let target = match action {
            Navigation::Up => (row.saturating_sub(1), column),
            Navigation::Down => ((row + 1).min(last), column),
            Navigation::Left => (row, column.saturating_sub(1)),
            Navigation::Right => (row, (column + 1).min(columns - 1)),
            Navigation::Home => (if control { 0 } else { row }, 0),
            Navigation::End => (if control { last } else { row }, columns - 1),
            Navigation::PageUp => (row.saturating_sub(page), column),
            Navigation::PageDown => (row.saturating_add(page).min(last), column),
            Navigation::Tab if shift && column == 0 => {
                (row.checked_sub(1).unwrap_or(last), columns - 1)
            }
            Navigation::Tab if shift => (row, column - 1),
            Navigation::Tab if column + 1 == columns => ((row + 1) % row_count, 0),
            Navigation::Tab => (row, column + 1),
            Navigation::Space => return self.space(row, control),
            Navigation::All if control && !shift => {
                self.committed.clear();
                return self.replace((0..row_count).collect());
            }
            Navigation::All => return false,
        };
        if target == (row, column) {
            return false;
        }
        self.current = Some(target);
        if control {
            self.anchor = target.0;
            false
        } else if shift && !matches!(action, Navigation::Tab) {
            self.select_range(target.0)
        } else {
            self.anchor = target.0;
            self.committed.clear();
            self.replace(vec![target.0])
        }
    }

    // The source manager opens without a current cell; Space only toggles with Ctrl.
    pub fn dialog_key(
        &mut self,
        action: Navigation,
        rows: usize,
        columns: usize,
        page: usize,
        control: bool,
        shift: bool,
    ) {
        if rows == 0 || columns == 0 || matches!(action, Navigation::Space) && !control {
            return;
        }
        if self.current.is_some() {
            self.key(action, rows, columns, page, control, shift);
        } else {
            match action {
                Navigation::All if control && !shift => {
                    self.replace((0..rows).collect());
                }
                Navigation::All | Navigation::Space => {}
                _ if control => self.current = Some((0, 0)),
                _ => {
                    self.click(0, 0, false, false);
                }
            }
        }
    }

    fn space(&mut self, row: usize, toggle: bool) -> bool {
        self.committed.clone_from(&self.selected);
        let mut selected = self.committed.clone();
        match selected.binary_search(&row) {
            Ok(index) if toggle => {
                selected.remove(index);
            }
            Err(index) => selected.insert(index, row),
            _ => {}
        }
        self.replace(selected)
    }

    fn select_range(&mut self, row: usize) -> bool {
        let mut next = self.committed.clone();
        next.extend(self.anchor.min(row)..=self.anchor.max(row));
        next.sort_unstable();
        next.dedup();
        self.replace(next)
    }

    fn replace(&mut self, selected: Vec<usize>) -> bool {
        let changed = self.selected != selected;
        self.selected = selected;
        changed
    }
}
