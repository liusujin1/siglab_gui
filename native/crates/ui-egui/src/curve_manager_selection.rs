use super::workspace_target_selection::{TargetKey, TargetSelection};

#[derive(Clone, Default)]
pub(crate) struct CurveManagerSelection(TargetSelection<u64>);

impl CurveManagerSelection {
    pub fn retain(&mut self, rows: &[u64]) {
        self.0.retain(rows);
    }

    pub fn replace(&mut self, rows: Vec<u64>) {
        self.0.replace(rows);
    }

    pub fn focus_row(&mut self, row: u64) {
        self.0.focus_row(row);
    }

    pub fn current(&self, rows: &[u64]) -> Option<u64> {
        self.0.current_index(rows).map(|index| rows[index])
    }

    pub fn click(&mut self, rows: &[u64], row: u64, control: bool, shift: bool) {
        if let Some(index) = rows.iter().position(|&id| id == row) {
            if shift && self.current(rows).is_none() {
                self.focus_row(row);
            } else {
                self.0.click(rows, index, control, shift);
            }
        }
    }

    pub fn key(&mut self, rows: &[u64], key: TargetKey, page: usize, control: bool, shift: bool) {
        match key {
            TargetKey::All if control && !shift && self.current(rows).is_none() => {
                self.replace(rows.to_vec());
            }
            TargetKey::Space if !control || shift => {}
            TargetKey::Home | TargetKey::End if !control => {}
            _ if self.current(rows).is_some() => {
                self.0.key(rows, key, page, control, shift);
            }
            _ => {}
        }
    }

    pub fn page(
        &mut self,
        rows: &[u64],
        table: &[u64],
        down: bool,
        page: usize,
        control: bool,
        shift: bool,
    ) {
        let Some(current) = self.current(rows) else {
            return;
        };
        let Some(index) = table.iter().position(|&row| row == current) else {
            return;
        };
        // Qt counts protected rows in the page and searches back toward the
        // current row if the destination is protected.
        let next = if down {
            let end = index.saturating_add(page).min(table.len() - 1);
            table[index + 1..end + 1]
                .iter()
                .rev()
                .find(|row| rows.contains(row))
        } else {
            let start = index.saturating_sub(page);
            table[start..index].iter().find(|row| rows.contains(row))
        };
        if let Some(&row) = next {
            if control {
                self.focus_row(row);
            } else {
                self.click(rows, row, false, shift);
            }
        }
    }

    pub fn selected(&self) -> &[u64] {
        self.0.selected()
    }
}
