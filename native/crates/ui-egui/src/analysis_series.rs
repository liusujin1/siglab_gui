use std::collections::HashSet;
use std::path::Path;
use vna_formats::project::AnalysisChannelKey as Key;
use vna_ui::{plot_data::ArchivedGains, runtime::DatasetEntry};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Row {
    pub key: Key,
    pub base_label: String,
    pub label: String,
    pub condition: String,
}

pub(crate) fn rows(entries: &[DatasetEntry]) -> Vec<Row> {
    let mut used = HashSet::new();
    entries.iter().flat_map(|entry| {
        let file_name = display_file_name(&entry.source, &entry.dataset.title);
        let condition = entry.readme.as_ref().and_then(|readme| readme.condition.as_deref())
            .unwrap_or("").split_whitespace().collect::<Vec<_>>().join(" ");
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
    anchor: Option<Key>,
}

impl Selection {
    pub fn restore(&mut self, keys: Option<Vec<Key>>) {
        self.keys = keys;
        self.anchor = None;
    }

    pub fn retain(&mut self, keep: impl Fn(&Key) -> bool) {
        if let Some(keys) = &mut self.keys {
            keys.retain(&keep);
        }
        if self.anchor.as_ref().is_some_and(|key| !keep(key)) {
            self.anchor = None;
        }
    }

    pub fn click(&mut self, rows: &[Row], index: usize, modifiers: egui::Modifiers, fallback: &[Key]) {
        let key = &rows[index].key;
        let mut selected: HashSet<_> = if modifiers.command {
            self.keys.as_deref().unwrap_or(fallback).iter().collect()
        } else {
            HashSet::new()
        };
        if modifiers.shift {
            let anchor = self.anchor.as_ref().and_then(|anchor| rows.iter().position(|row| &row.key == anchor))
                .unwrap_or(index);
            selected.extend(rows[anchor.min(index)..=anchor.max(index)].iter().map(|row| &row.key));
        } else {
            self.anchor = Some(key.clone());
            if !selected.remove(key) { selected.insert(key); }
        }
        self.keys = Some(rows.iter().filter(|row| selected.contains(&row.key)).map(|row| row.key.clone()).collect());
    }
}
