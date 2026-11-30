use std::borrow::Cow;
use std::collections::HashSet;
use std::path::Path;
use vna_formats::project::AnalysisChannelKey as Key;
use vna_ui::{plot_data::ArchivedGains, runtime::DatasetEntry};
use crate::workspace_target_selection::{TargetKey, TargetSelection};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub key: Key,
    pub base_label: String,
    pub label: String,
    pub condition: String,
}

pub(crate) fn is_host_dataset(entry: &DatasetEntry) -> bool {
    entry.imported.as_ref().is_some_and(|imported| {
        imported.options.as_ref().is_some_and(|options| options.host_analysis)
    })
}

pub(crate) fn is_host_table(entry: &vna_formats::project::TableEntry) -> bool {
    entry.imported.0.options.as_ref().is_some_and(|options| options.host_analysis)
}

pub(crate) fn rows(entries: &[DatasetEntry]) -> Vec<Row> {
    let mut used = HashSet::new();
    entries.iter().filter(|entry| !is_host_dataset(entry)).flat_map(|entry| {
        let file_name = display_file_name(&entry.source, &entry.dataset.title);
        let condition = condition_note(entry).split_whitespace().collect::<Vec<_>>().join(" ");
        let condition = if condition.chars().count() > 40 {
            format!("{}...", condition.chars().take(39).collect::<String>())
        } else {
            condition
        };
        let gains = ArchivedGains::new(entry);
        let mut rows = Vec::new();
        for (index, name) in entry.archived_channels().iter().enumerate() {
            let key = Key { dataset: entry.id, channel: name.clone() };
            let alias = entry.channel_label(name);
            let number = entry.archived_channel_number(index).unwrap_or(index + 1);
            let base_label = if alias == name { format!("{file_name}+ch{number}") } else { strip_factor(alias).to_owned() };
            let base = factor_label(&base_label, gains.channel(name));
            let mut label = base.clone();
            let mut duplicate = 1;
            while !used.insert(label.clone()) {
                duplicate += 1;
                label = format!("{base}#{duplicate}");
            }
            rows.push(Row { key, base_label, label, condition: condition.clone() });
        }
        rows
    }).collect()
}

pub(crate) fn condition_note(entry: &DatasetEntry) -> Cow<'_, str> {
    if let Some(condition) = entry.readme.as_ref().and_then(|readme| readme.condition.as_deref())
        .filter(|condition| !condition.trim().is_empty())
    {
        return Cow::Borrowed(condition);
    }
    let note = entry.notes.trim();
    if (note.is_empty() || note == "Enter your notes here.") && entry.recorded_vna.is_some()
        && entry.source.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vna"))
    {
        return Cow::Owned(format!("Imported legacy VNA file: {}",
            entry.source.file_name().unwrap_or_default().to_string_lossy()));
    }
    Cow::Borrowed(&entry.notes)
}

pub(crate) fn display_file_name<'a>(path: &'a Path, fallback: &'a str) -> &'a str {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or(fallback);
    if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vna")) {
        path.file_stem().and_then(|stem| stem.to_str()).unwrap_or(name)
    } else {
        name
    }
}

pub(crate) fn factor_label(base: &str, factor: f64) -> String {
    let base = strip_factor(base);
    if factor.is_finite() && (factor - 1.).abs() > 1e-12 + 1e-12 {
        format!("{base} (*{})", crate::channel_range::significant(factor, 6))
    } else {
        base.to_owned()
    }
}

pub(crate) fn strip_factor(label: &str) -> &str {
    let label = label.trim();
    if label.ends_with(')') {
        for marker in [" (*", " (放大", " (缩小到", " (系数"] {
            if let Some((base, _)) = label.rsplit_once(marker) {
                return base.trim();
            }
        }
    }
    label
}

#[derive(Default)]
pub(crate) struct Selection {
    pub keys: Option<Vec<Key>>,
    rows: TargetSelection<Key>,
}

impl Selection {
    pub fn restore(&mut self, keys: Option<Vec<Key>>) {
        self.rows = TargetSelection::default();
        self.rows.replace(keys.clone().unwrap_or_default());
        self.keys = keys;
    }

    pub fn retain(&mut self, keep: impl Fn(&Key) -> bool) {
        if let Some(keys) = &mut self.keys {
            keys.retain(&keep);
        }
        self.rows.retain_where(keep);
    }

    pub fn replace(&mut self, selected: Vec<Key>) {
        self.rows.replace(selected.clone());
        self.keys = Some(selected);
    }

    pub fn current_index(&self, ordered: &[Key]) -> Option<usize> {
        self.rows.current_index(ordered)
    }

    pub fn click(&mut self, ordered: &[Key], index: usize, modifiers: egui::Modifiers, fallback: &[Key]) -> bool {
        self.prepare(fallback);
        let changed = self.rows.click(ordered, index, modifiers.command, modifiers.shift);
        self.sync(ordered, changed)
    }

    pub fn navigate(&mut self, ordered: &[Key], key: TargetKey, page: usize, modifiers: egui::Modifiers, fallback: &[Key]) -> bool {
        self.prepare(fallback);
        let changed = self.rows.key(ordered, key, page, modifiers.command, modifiers.shift);
        self.sync(ordered, changed)
    }

    fn prepare(&mut self, fallback: &[Key]) {
        if self.keys.is_none() {
            self.rows.replace(fallback.to_vec());
        }
    }

    fn sync(&mut self, ordered: &[Key], changed: bool) -> bool {
        if changed {
            let selected: HashSet<_> = self.rows.selected().iter().collect();
            self.keys = Some(ordered.iter().filter(|key| selected.contains(key)).cloned().collect());
        }
        changed
    }
}
