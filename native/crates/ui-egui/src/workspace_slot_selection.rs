#[derive(Clone)]
pub(crate) struct Row<T> {
    pub kind: &'static str,
    pub label: String,
    pub value: T,
}

pub(crate) fn preferred_transfer<T: Copy + Eq>(
    previous: Option<T>,
    choices: &[T],
    manual: T,
) -> Option<T> {
    previous
        .filter(|choice| choices.contains(choice) && (*choice != manual || choices.len() == 1))
        .or_else(|| choices.first().copied())
}

#[derive(Default)]
pub(crate) struct Selection {
    pub visible: Vec<usize>,
    pub current: Option<usize>,
}

pub(crate) enum Navigation {
    Previous(usize),
    Next(usize),
}

impl Selection {
    pub fn refresh<T>(&mut self, rows: &[Row<T>], query: &str) {
        let pattern = query
            .trim_matches(|ch: char| ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch))
            .to_lowercase();
        self.visible = rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let matches = pattern.is_empty()
                    || format!("{} {}", row.kind, row.label)
                        .to_lowercase()
                        .contains(&pattern);
                matches.then_some(index)
            })
            .collect();
        self.current = (!self.visible.is_empty()).then_some(0);
    }

    pub fn navigate(&mut self, navigation: Navigation) {
        let Some(current) = self.current else { return };
        self.current = Some(match navigation {
            Navigation::Previous(count) => current.saturating_sub(count),
            Navigation::Next(count) => (current + count).min(self.visible.len() - 1),
        });
    }

    pub fn chosen<T: Copy>(&self, rows: &[Row<T>]) -> Option<T> {
        let index = *self.visible.get(self.current?)?;
        rows.get(index).map(|row| row.value)
    }
}
