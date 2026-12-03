use super::{defaults::default_channels, ModalRow, ModalViewState};
#[path = "modal_session_picker.rs"]
mod session_picker;
pub(super) use session_picker::SessionPicker;
use crate::{batch_targets::Selection, dialogs, theme};
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};
use num_complex::Complex64;
use vna_core::{modal::{Measurement, MAX_MAPPED_RESPONSES}, Dataset, Error, Result};
use vna_formats::{modal::{file_key as key, matches_source, selected_force, Autospectrum, EmbeddedAutospectra, EmbeddedSources}, point_map::{self, Row}};
use vna_ui::{
    modal_inputs::{file_autospectrum, file_measurements, file_preview_transfer, is_modal_file, workspace_measurements, FilesToLoad},
    runtime::{DatasetEntry, Request, Runtime, Snapshot},
};

const FILTERS: &[(&str, &str)] = &[("VNA / MAT (*.vna;*.mat)", "*.vna;*.mat")];

struct SharedSource {
    id: u64,
    path: String,
    dataset: Weak<Dataset>,
    from_session: bool,
}

pub(super) struct PreviewRow<'a> {
    pub mapping: Row,
    pub axes: [Option<PreviewAxis<'a>>; 3],
    pub expected: [bool; 3],
}

pub(super) enum PreviewAxis<'a> {
    Transfer(Cow<'a, Measurement>),
    Spectrum(Cow<'a, Autospectrum>),
}

impl PreviewAxis<'_> {
    pub(super) fn bins(&self) -> (&[f64], &[Option<Complex64>]) {
        match self {
            Self::Transfer(source) => (&source.frequency_hz, &source.values),
            Self::Spectrum(source) => (&source.frequency_hz, &source.values),
        }
    }
}

#[derive(Default)]
pub(super) struct ModalSources {
    revision: Option<u64>,
    shared: Vec<SharedSource>,
    pub(super) embedded: EmbeddedSources,
    pub(super) autospectra: EmbeddedAutospectra,
    hidden: BTreeSet<String>,
    selection: Selection<String>,
    current: Option<String>,
    search_pending: bool,
    pub(super) hide_candidates: bool,
}

impl ModalSources {
    pub(super) fn is_shared(&self, identity: &str) -> bool {
        self.shared.iter().any(|source| key(&source.path) == identity)
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

impl ModalViewState {
    pub(super) fn sync_observed_modal_sources(&mut self, snapshot: &Snapshot) {
        if self.sources.revision.is_some() {
            self.sync_modal_sources(snapshot);
        }
    }

    pub(super) fn sync_modal_sources(&mut self, snapshot: &Snapshot) {
        if snapshot.busy || self.sources.revision == Some(snapshot.revision) {
            return;
        }
        self.sources.revision = Some(snapshot.revision);
        let shared: Vec<_> = snapshot
            .datasets
            .iter()
            .filter(|entry| entry.dataset.metadata.contains_key("modal_session_source")
                || is_modal_file(snapshot, entry))
            .map(|entry| SharedSource {
                id: entry.id,
                path: entry.source.to_string_lossy().into_owned(),
                dataset: Arc::downgrade(&entry.dataset),
                from_session: entry.dataset.metadata.contains_key("modal_session_source"),
            })
            .collect();
        let removed: BTreeSet<_> = self
            .sources
            .shared
            .iter()
            .map(|source| key(&source.path))
            .filter(|old| !shared.iter().any(|source| key(&source.path) == *old))
            .collect();
        if !removed.is_empty() {
            self.sources.hidden.retain(|path| !removed.contains(path));
            let removed_session: BTreeSet<_> = self.sources.shared.iter().filter(|source| source.from_session)
                .map(|source| key(&source.path)).filter(|path| removed.contains(path)).collect();
            if !removed_session.is_empty() {
                Arc::make_mut(&mut self.sources.embedded)
                    .retain(|source| !removed_session.contains(&key(&source.file_name)));
                Arc::make_mut(&mut self.sources.autospectra)
                    .retain(|source| !removed_session.contains(&key(&source.file_name)));
            }
            let mut removed = removed;
            removed.retain(|path| !self.has_embedded_source(path));
            self.file_options.retain(|path, _| !removed.contains(path));
            self.remove_file_points(|path| removed.contains(&key(path)));
            self.sources.hide_candidates = true;
        }

        let mut candidates_changed = false;
        let mut appended = false;
        for source in &shared {
            let identity = key(&source.path);
            if source.from_session || self.sources.hidden.contains(&identity) || self.has_embedded_source(&identity) {
                continue;
            }
            let previous = self
                .sources
                .shared
                .iter()
                .find(|previous| key(&previous.path) == identity);
            if previous.is_some_and(|old| old.dataset.ptr_eq(&source.dataset)) {
                continue;
            }
            let Some(entry) = find_entry(snapshot, &source.path) else {
                continue;
            };
            let unresolved = self.point_mappings().any(|(row, location)| {
                location.indices == [None; 3] && !row.is_geometry_only()
                    && find_entry(snapshot, &row.file_name).is_some_and(|found| found.id == entry.id)
            });
            if self.has_file_point(&source.path) || unresolved {
                if previous.is_some() || unresolved {
                    candidates_changed |= self.rebind_file(snapshot, entry).is_ok();
                }
                continue;
            }
            candidates_changed |= self.append_point_for_entry(entry, snapshot) > 0;
            appended = true;
        }
        self.sources.shared = shared;
        self.update_configured_force_axes();
        if appended {
            self.mark_input_changed();
            self.rebuild_skeleton(true);
        }
        self.sources.search_pending |= candidates_changed;
        self.sources.selection.retain(&self.file_keys());
    }

    fn has_file_point(&self, path: &str) -> bool {
        let path = key(path);
        self.rows
            .iter()
            .any(|row| key(&row.measurement.file_name) == path)
            || self
                .geometry_points
                .iter()
                .any(|row| key(&row.file_name) == path)
    }

    pub(super) fn file_paths(&self) -> Vec<String> {
        let mut seen = BTreeSet::new();
        self.sources
            .shared
            .iter()
            .map(|source| &source.path)
            .chain(self.sources.embedded.iter().map(|source| &source.file_name))
            .chain(self.sources.autospectra.iter().map(|source| &source.file_name))
            .chain(self.rows.iter().map(|row| &row.measurement.file_name))
            .filter(|path| {
                let identity = key(path);
                !identity.is_empty()
                    && !self.sources.hidden.contains(&identity)
                    && seen.insert(identity)
            })
            .cloned()
            .collect()
    }

    fn previous_session_dataset_ids(&self) -> Vec<u64> {
        let mut grouped = BTreeMap::<_, Vec<&SharedSource>>::new();
        for source in &self.sources.shared {
            let identity = key(&source.path);
            if !self.sources.hidden.contains(&identity) {
                grouped.entry(identity).or_default().push(source);
            }
        }
        let mut ids = Vec::new();
        for entries in grouped.values() {
            let before = ids.len();
            ids.extend(entries.iter().filter(|entry| entry.from_session).map(|entry| entry.id));
            if ids.len() == before {
                ids.extend(entries.first().map(|entry| entry.id));
            }
        }
        ids
    }

    pub(crate) fn begin_session_import(&mut self, path: PathBuf, snapshot: &Snapshot, runtime: &Runtime) -> bool {
        self.session_directory = path.parent().map(Path::to_path_buf);
        self.sync_modal_sources(snapshot);
        if self.file_paths().is_empty() {
            runtime.request(Request::LoadModalSession { path, previous_dataset_ids: self.previous_session_dataset_ids() });
            true
        } else {
            self.pending_session_import = Some((path, true));
            false
        }
    }

    pub(crate) fn render_session_import_confirmation(
        &mut self, ctx: &egui::Context, snapshot: &Snapshot, runtime: &Runtime,
    ) -> bool {
        if let Some(picker) = &mut self.session_picker {
            let (path, open) = picker.render(ctx, snapshot.busy);
            if !open { self.session_picker = None; }
            if let Some(path) = path { return self.begin_session_import(path, snapshot, runtime); }
            return false;
        }
        let Some((_, first_frame)) = &mut self.pending_session_import else { return false };
        let focus_cancel = std::mem::take(first_frame);
        let id = egui::Id::new("modal_session_import_confirmation");
        let p = theme::Palette::of(ctx.style().visuals.dark_mode);
        let mut open = true;
        let mut accepted = false;
        let mut cancelled = ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        theme::modal_backdrop(ctx, id);
        theme::dialog_window(ctx, "导入模态会话")
            .id(id)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_width(350.)
            .resizable(false)
            .show(ctx, |ui| {
                ui.add(egui::Label::new("将替换当前模态数据、测点表及结果，并同步对应的共享数据。是否继续？").wrap(true));
                ui.separator();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let cancel = ui.button("取消");
                    if focus_cancel { cancel.request_focus(); }
                    cancelled |= cancel.clicked();
                    accepted = ui.add_enabled(!snapshot.busy, theme::primary_action("导入", p)).clicked();
                });
            });
        if cancelled || !open {
            self.pending_session_import = None;
            return false;
        }
        if !accepted { return false; }
        let Some((path, _)) = self.pending_session_import.take() else { return false };
        self.sync_modal_sources(snapshot);
        runtime.request(Request::LoadModalSession { path, previous_dataset_ids: self.previous_session_dataset_ids() });
        true
    }

    fn file_keys(&self) -> Vec<String> {
        self.file_paths().iter().map(|path| key(path)).collect()
    }

    pub(super) fn add_selected_point(&mut self, snapshot: &Snapshot, count: usize) {
        if let Some(path) = self.sources.current.clone() {
            if let Some(path) = self.embedded_path(&path).map(str::to_owned) {
                let catalog = self.embedded_transfers(&path).cloned().collect();
                self.append_point_from_catalog(path, catalog, bind_embedded_available);
                self.points_changed();
                return;
            }
            if let Some(entry) = find_entry(snapshot, &path) {
                self.append_point_for_entry(entry, snapshot);
                self.points_changed();
                return;
            }
        }
        self.add_point(count);
    }

    fn append_point_for_entry(&mut self, entry: &DatasetEntry, snapshot: &Snapshot) -> usize {
        self.append_point_from_catalog(
            entry.source.to_string_lossy().into_owned(), file_measurements(snapshot, entry), bind_available,
        )
    }

    fn append_point_from_catalog(
        &mut self, file_name: String, measurements: Vec<Measurement>,
        bind: impl Fn(&Row, &[Measurement]) -> Result<Vec<ModalRow>>,
    ) -> usize {
        let count = self.point_count();
        let paired = measurements.iter().any(|measurement| measurement.force_key.starts_with("ai"));
        let mapping = Row {
            point: format!("P{}", count + 1),
            file_name,
            channels: default_channels(measurements.len() as i64, paired),
            factors: [1.; 3],
            coordinates: [count as f64, 0., 0.],
            blank_coordinates: [false; 3],
            enabled: true,
        };
        let force = self.file_options.get(&key(&mapping.file_name)).and_then(|options| options.force_key.as_deref());
        let measurements = select_reference(measurements, force);
        let bound = bind(&mapping, &measurements).unwrap_or_default();
        let count = bound.len();
        self.remember_point(&mapping);
        if self.rows.len() + count > MAX_MAPPED_RESPONSES {
            self.geometry_points.push(mapping);
            return 0;
        }
        if count < mapping.channels.iter().filter(|&&channel| channel > 0).count() {
            self.geometry_points.push(mapping);
        }
        self.rows.extend(bound);
        count
    }

    pub(super) fn preview_rows(&self, snapshot: &Snapshot) -> Vec<PreviewRow<'_>> {
        let sources = self.mapping_sources(snapshot);
        self.point_mappings().filter(|(row, _)| row.enabled).map(|(mapping, location)| {
            let aliases = mapping_aliases(&sources, &mapping.file_name);
            let requested = key(&mapping.file_name);
            let exact = aliases.contains_key(requested.as_str());
            let ambiguous = aliases.len() > 1 && !exact;
            let embedded = (!ambiguous).then(|| self.embedded_path(&mapping.file_name)).flatten()
                .filter(|path| !exact || key(path) == requested);
            let path = embedded.unwrap_or(&mapping.file_name);
            let entry = (!ambiguous).then(|| find_entry(snapshot, path)).flatten()
                .filter(|entry| embedded.is_none() && !exact
                    || key(&entry.source.to_string_lossy()) == key(path));
            let identity = entry.map_or_else(|| key(path), |entry| key(&entry.source.to_string_lossy()));
            let options = self.file_options.get(&identity);
            let configured_force = options.and_then(|options| options.force_key.as_deref());
            // A single-frequency preview uses every mapped response. The force group applies to peak search and identification.
            let expected = std::array::from_fn(|axis| mapping.channels[axis] != 0 && !identity.is_empty());
            let axes = std::array::from_fn(|axis| {
                if !expected[axis] { return None; }
                let channel = mapping.channels[axis];
                let bound = location.indices[axis].map(|index| &self.rows[index].measurement);
                let force = configured_force.or_else(|| bound.map(|source| source.force_key.as_str()));
                let embedded = embedded.and_then(|path| self.embedded_transfers(path).find(|source|
                    point_map::channel_number(&source.response_key) == Some(channel)
                        && force.map_or(true, |force| force == source.force_key)));
                let shared = entry.filter(|entry| embedded.is_none() || entry.recorded_vna.is_some())
                    .and_then(|entry| file_preview_transfer(snapshot, entry, channel, bound, configured_force));
                if let Some(transfer) = shared.map(Cow::Owned).or_else(|| embedded.map(Cow::Borrowed))
                    .or_else(|| bound.filter(|source| force.map_or(true, |force| force == source.force_key)).map(Cow::Borrowed)) {
                    return Some(PreviewAxis::Transfer(transfer));
                }
                if ambiguous { return None; }
                let embedded = self.sources.autospectra.iter().find(|source| {
                    source.channel == channel && key(&source.file_name) == identity
                });
                let spectrum = embedded.map(Cow::Borrowed)
                    .or_else(|| entry.and_then(|entry| file_autospectrum(snapshot, entry, channel)).map(Cow::Owned))?;
                Some(PreviewAxis::Spectrum(spectrum))
            });
            PreviewRow { mapping, axes, expected }
        }).collect()
    }

    pub(super) fn bind_shared_point(&self, snapshot: &Snapshot, entry: &DatasetEntry, row: &Row) -> Result<Vec<ModalRow>> {
        let measurements = self.shared_catalog(snapshot, entry);
        let mut mapping = row.clone();
        mapping.file_name = entry.source.to_string_lossy().into_owned();
        bind_available(&mapping, &measurements)
    }

    pub(super) fn embedded_path(&self, path: &str) -> Option<&str> {
        let paths = self.sources.embedded.iter().map(|source| source.file_name.as_str())
            .chain(self.sources.autospectra.iter().map(|source| source.file_name.as_str()));
        mapped_path(path, paths)
    }

    fn mapping_sources(&self, snapshot: &Snapshot) -> BTreeMap<String, (String, String)> {
        let paths = self.sources.embedded.iter().map(|source| source.file_name.as_str())
            .chain(self.sources.autospectra.iter().map(|source| source.file_name.as_str()))
            .chain(self.rows.iter().map(|row| row.measurement.file_name.as_str()))
            .chain(snapshot.workspace.curves.iter().filter_map(|curve| {
                let [path] = curve.provenance.source_files.as_slice() else { return None };
                curve.has_transfer_phase().then_some(path.as_str())
            }));
        let mut sources = BTreeMap::new();
        for path in paths.filter(|path| !path.trim().is_empty()) {
            sources.entry(key(path)).or_insert_with(|| (path.to_owned(), String::new()));
        }
        for entry in &snapshot.datasets {
            let path = entry.source.to_string_lossy();
            sources.insert(key(&path), (path.into_owned(), entry.dataset.title.clone()));
        }
        sources
    }

    fn has_embedded_source(&self, identity: &str) -> bool {
        self.sources.embedded.iter().any(|source| key(&source.file_name) == identity)
            || self.sources.autospectra.iter().any(|source| key(&source.file_name) == identity)
    }

    pub(super) fn embedded_transfers<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a Measurement> {
        let identity = key(path);
        self.sources.embedded.iter().filter(move |source| key(&source.file_name) == identity)
    }

    pub(super) fn bind_embedded_point(&self, path: &str, row: &Row) -> Result<Vec<ModalRow>> {
        let catalog = self.embedded_catalog(path);
        let mut mapping = row.clone();
        mapping.file_name = path.into();
        bind_embedded_available(&mapping, &catalog)
    }

    pub(super) fn embedded_response_factor(&self, measurement: &Measurement) -> f64 {
        self.embedded_transfers(&measurement.file_name)
            .find(|source| source.force_key == measurement.force_key
                && (source.response_key == measurement.response_key || source.label.split_once("->")
                    .is_some_and(|(_, response)| response == measurement.response_key)))
            .map_or(1., |source| source.response_factor)
    }

    fn embedded_catalog(&self, path: &str) -> Vec<Measurement> {
        let options = self.file_options.get(&key(path));
        select_reference(self.embedded_transfers(path).cloned().collect(),
            options.and_then(|options| options.force_key.as_deref()))
    }

    fn shared_catalog(&self, snapshot: &Snapshot, entry: &DatasetEntry) -> Vec<Measurement> {
        let options = self.file_options.get(&key(&entry.source.to_string_lossy()));
        select_reference(file_measurements(snapshot, entry), options.and_then(|options| options.force_key.as_deref()))
    }

    pub(super) fn resolve_mapping(
        &self, rows: impl IntoIterator<Item = (usize, Row)>, snapshot: &Snapshot,
    ) -> Result<(Vec<ModalRow>, Vec<Row>, Vec<String>)> {
        let mut measurements = Vec::new();
        let mut mappings = Vec::new();
        let mut diagnostics = Vec::new();
        let mut catalogs = BTreeMap::new();
        let mut catalogs_embedded = BTreeMap::new();
        let mut workspace = None;
        let mut total_bins = 0;
        let mapping_sources = self.mapping_sources(snapshot);
        for (line, mut row) in rows {
            if row.is_geometry_only() {
                mappings.push(row);
                continue;
            }
            let message = |detail: &str| format!("第 {line} 行 {}：{detail}", row.point);
            let aliases = mapping_aliases(&mapping_sources, &row.file_name);
            let exact = aliases.contains_key(key(&row.file_name).as_str());
            if aliases.len() > 1 && !exact {
                diagnostics.push(message(&format!("file_name {} 匹配多个文件，请填写完整路径。{}",
                    row.file_name, aliases.into_values().collect::<Vec<_>>().join("、"))));
                mappings.push(row);
                continue;
            }
            let embedded = self.embedded_path(&row.file_name)
                .filter(|path| !exact || key(path) == key(&row.file_name));
            let bound = if let Some(path) = embedded {
                let catalog = catalogs_embedded.entry(path).or_insert_with(|| self.embedded_catalog(path));
                row.file_name = path.to_owned();
                bind_embedded_available(&row, catalog)
            } else if let Some(entry) = find_entry(snapshot, &row.file_name)
                .filter(|entry| !exact || key(&entry.source.to_string_lossy()) == key(&row.file_name))
            {
                let catalog = catalogs.entry(entry.id).or_insert_with(|| self.shared_catalog(snapshot, entry));
                row.file_name = entry.source.to_string_lossy().into_owned();
                bind_available(&row, catalog)
            } else {
                let existing = self.rows.iter().map(|row| &row.measurement);
                let sources = if let Some(path) = mapped_source(&row.file_name, existing.clone()) {
                    row.file_name = path.to_owned();
                    existing.filter(|source| source.file_name == path).collect::<Vec<_>>()
                } else {
                    let catalog = workspace.get_or_insert_with(|| workspace_measurements(&snapshot.workspace.curves));
                    mapped_source(&row.file_name, catalog.iter()).map(|path| {
                        row.file_name = path.to_owned();
                        catalog.iter().filter(|source| source.file_name == path).collect()
                    }).unwrap_or_default()
                };
                let force = self.file_options.get(&key(&row.file_name)).and_then(|options| options.force_key.as_deref());
                let sources = unique_sources(sources, force);
                bind_available(&row, &sources)
            }.map_err(|error| Error::Invalid(message(&error.to_string())))?;
            total_bins += bound.iter().map(|row| row.measurement.values.len()).sum::<usize>();
            if measurements.len() + bound.len() > MAX_MAPPED_RESPONSES || total_bins > vna_core::modal::MAX_MODAL_VALUES {
                return Err(Error::Invalid(format!("模态映射最多支持 {MAX_MAPPED_RESPONSES} 条测点响应及 1600 万个频点")));
            }
            let missing: Vec<_> = row.channels.iter().enumerate()
                .filter(|&(axis, &number)| number != 0 && !bound.iter().any(|row| row.measurement.axis == axis))
                .map(|(axis, number)| format!("{}={number}", ["x_ch", "y_ch", "z_ch"][axis])).collect();
            if !missing.is_empty() {
                diagnostics.push(message(&format!("{} 的 {} 待绑定 FRF", row.file_name, missing.join("、"))));
            }
            mappings.push(row);
            measurements.extend(bound);
        }
        Ok((measurements, mappings, diagnostics))
    }

    pub(super) fn rebind_file(&mut self, snapshot: &Snapshot, entry: &DatasetEntry) -> Result<()> {
        let file_name = entry.source.to_string_lossy();
        let catalog = self.shared_catalog(snapshot, entry);
        self.rebind_catalog(&file_name, |row| bind_available(row, &catalog), |row| {
            find_entry(snapshot, &row.file_name).is_some_and(|found| found.id == entry.id)
        })
    }

    pub(super) fn rebind_embedded_file(&mut self, path: &str) -> Result<()> {
        let catalog = self.embedded_catalog(path);
        self.rebind_catalog(path, |row| bind_embedded_available(row, &catalog), |_| false)
    }

    fn rebind_catalog(&mut self, file_name: &str, bind: impl Fn(&Row) -> Result<Vec<ModalRow>>, alias_matches: impl Fn(&Row) -> bool) -> Result<()> {
        let path = key(file_name);
        let mappings: Vec<_> = self.point_mappings().filter(|(row, location)| {
            key(&row.file_name) == path || (location.indices == [None; 3] && !row.is_geometry_only()
                && alias_matches(row))
        }).collect();
        let mut removed = BTreeSet::new();
        let mut replacements = Vec::new();
        let mut pending = Vec::new();
        let mut drafts = Vec::new();
        for (mut row, location) in mappings {
            row.file_name = file_name.to_string();
            removed.extend(location.indices.into_iter().flatten());
            let bound = bind(&row)?;
            if let Some(index) = location.draft {
                drafts.push((index, row));
            } else if bound.is_empty() || bound.len() < row.channels.iter().filter(|&&number| number != 0).count() {
                pending.push(row);
            }
            replacements.extend(bound);
        }
        if self.rows.len() - removed.len() + replacements.len() > MAX_MAPPED_RESPONSES {
            return Err(Error::Invalid(format!("模态映射最多支持 {MAX_MAPPED_RESPONSES} 条测点响应")));
        }
        self.replace_measurements(&removed, replacements);
        for (index, row) in drafts {
            self.geometry_points[index] = row;
        }
        self.geometry_points.extend(pending);
        self.point_table = super::point_table::PointTable::default();
        self.mark_input_changed();
        self.rebuild_skeleton(false);
        Ok(())
    }

    fn delete_selected_sources(&mut self) -> usize {
        let selected: BTreeSet<_> = self.sources.selection.selected().iter().cloned().collect();
        let deleted = selected.len();
        if deleted > 0 {
            self.remove_file_points(|path| selected.contains(&key(path)));
            Arc::make_mut(&mut self.sources.embedded).retain(|source| !selected.contains(&key(&source.file_name)));
            Arc::make_mut(&mut self.sources.autospectra).retain(|source| !selected.contains(&key(&source.file_name)));
            self.file_options.retain(|path, _| !selected.contains(path));
            self.sources.hidden.extend(selected);
            self.sources.current = None;
            self.sources.selection.replace(Vec::new());
            self.sources.hide_candidates = true;
            self.sources.search_pending = false;
        }
        deleted
    }

    fn clear_modal_sources(&mut self) {
        self.sources.hidden.extend(self.file_keys());
        self.sources.selection.replace(Vec::new());
        self.sources.current = None;
        self.sources.hide_candidates = true;
        self.sources.search_pending = false;
        self.rows.clear();
        self.sources.embedded = Default::default();
        self.sources.autospectra = Default::default();
        self.file_options.clear();
        self.geometry_points.clear();
        self.point_order.clear();
        self.line_table.replace(Vec::new());
        self.point_table = super::point_table::PointTable::default();
        self.reset_preview();
        self.driving_index = 0;
        self.reference_axis = None;
        self.frequency_applied = false;
        self.manual_candidates.clear();
        self.automatic_candidates = Some(Vec::new());
        self.show_smoothed_frf = false;
        self.mark_input_changed();
    }

    pub(super) fn search_new_sources(&mut self, runtime: &Runtime, snapshot: &Snapshot) {
        if snapshot.busy || !std::mem::take(&mut self.sources.search_pending) {
            return;
        }
        if snapshot.load_report.as_ref().is_some_and(|report| report.finished
            && (!report.skipped.is_empty() || report.outcomes.iter().any(|item| item.result.is_err())))
            || self.check_file_references(snapshot, false).is_err() { return; }
        let request = self.candidate_request();
        if !request.curves.is_empty() {
            runtime.request(Request::BackgroundModalCandidates { request });
        }
    }

    fn reopen_sources(&mut self, files: &FilesToLoad) {
        let matches = |path: &Path| match files {
            FilesToLoad::Paths(paths) => paths.iter().any(|candidate| {
                candidate
                    .file_name()
                    .zip(path.file_name())
                    .is_some_and(|(a, b)| {
                        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
                    })
            }),
            FilesToLoad::Folder(folder) => path.parent().is_some_and(|parent| {
                key(&parent.to_string_lossy()) == key(&folder.to_string_lossy())
            }),
        };
        self.sources.hidden.retain(|path| !matches(Path::new(path)));
        self.sources
            .shared
            .retain(|source| !matches(Path::new(&source.path)));
        self.sources.revision = None;
    }

    pub(super) fn render_files(
        &mut self,
        ui: &mut egui::Ui,
        runtime: &Runtime,
        snapshot: &Snapshot,
        p: theme::Palette,
        status: &mut Option<String>,
    ) {
        let mut load = None;
        ui.add_enabled_ui(!snapshot.busy, |ui| {
            ui.columns(3, |columns| {
                if button(&mut columns[0], "加载文件").clicked() {
                    let paths = dialogs::open_files("加载模态 VNA 文件", FILTERS, true);
                    if !paths.is_empty() {
                        load = Some(FilesToLoad::Paths(paths));
                    }
                }
                if button(&mut columns[1], "加载文件夹").clicked() {
                    load = dialogs::pick_folder("加载模态 VNA 文件夹").map(FilesToLoad::Folder);
                }
                columns[2].add_enabled_ui(!self.sources.selection.selected().is_empty(), |ui| {
                    if button(ui, "删除文件").clicked() {
                        *status = Some(format!(
                            "已删除模态文件：{} 个",
                            self.delete_selected_sources()
                        ));
                    }
                });
            });
            self.render_mapping_actions(ui, snapshot, status);
            self.render_session_actions(ui, runtime);
        });
        if let Some(files) = load {
            self.reopen_sources(&files);
            runtime.request(Request::LoadModalFiles { files });
        }
        let paths = self.file_paths();
        let names: Vec<_> = paths.iter().map(|path| key(path)).collect();
        theme::white_list_frame(p).show(ui, |ui| {
            let height = ui.available_height().clamp(48., 112.);
            egui::ScrollArea::vertical()
                .id_source("modal_files")
                .max_height(height)
                .min_scrolled_height(height.min(72.))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    let row_h = ui.spacing().interact_size.y.max(20.0);
                    let row_w = ui.available_width().max(60.0);
                    for (index, path) in paths.iter().enumerate() {
                        let selected = self.sources.selection.selected().contains(&names[index]);
                        let (rect, row) = ui.allocate_exact_size(egui::vec2(row_w, row_h), egui::Sense::click());
                        let visuals = ui.style().interact_selectable(&row, selected);
                        if selected || row.hovered() {
                            ui.painter().rect(rect, visuals.rounding, visuals.weak_bg_fill, visuals.bg_stroke);
                        } else if index % 2 != 0 {
                            ui.painter().rect_filled(rect, 0.0, p.panel_bg.gamma_multiply(0.65));
                        }
                        if index + 1 < paths.len() {
                            ui.painter().hline(rect.x_range(), rect.bottom(), egui::Stroke::new(0.75, p.subtle_border));
                        }
                        ui.painter().with_clip_rect(rect.intersect(ui.clip_rect())).text(
                            rect.left_center() + egui::vec2(6.0, 0.0),
                            egui::Align2::LEFT_CENTER,
                            file_name(path),
                            egui::TextStyle::Body.resolve(ui.style()),
                            visuals.text_color(),
                        );
                        let row = row.on_hover_text(path);
                        if row.clicked() {
                            let modifiers = ui.input(|input| input.modifiers);
                            self.sources.selection.click(
                                &names,
                                index,
                                modifiers.command,
                                modifiers.shift,
                            );
                            self.sources.current = Some(names[index].clone());
                        }
                    }
                });
        });
    }

    fn render_mapping_actions(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        status: &mut Option<String>,
    ) {
        ui.columns(3, |columns| {
            if button(&mut columns[0], "导入映射表").clicked() {
                if let Some(path) = dialogs::open_file(
                    "导入测点映射",
                    &[("CSV/Excel (*.csv;*.xlsx)", "*.csv;*.xlsx")],
                ) {
                    *status = Some(match self.load_mapping(&path, snapshot) {
                        Ok((mapped, diagnostics, conflicts)) => {
                            let summary = format!("已导入 {} 行测点映射，已匹配 {mapped} 条 FRF", self.point_count());
                            self.mapping_report = (!diagnostics.is_empty() || !conflicts.is_empty()).then(|| {
                                let mut report = summary.clone();
                                if !diagnostics.is_empty() {
                                    report.push_str(&format!("。{} 行待绑定。\n\n{}", diagnostics.len(), diagnostics.join("\n")));
                                }
                                if !conflicts.is_empty() {
                                    report.push_str(&format!("\n\n{} 处坐标冲突。\n{}", conflicts.len(), conflicts.join("\n")));
                                }
                                report
                            });
                            summary
                        }
                        Err(error) => {
                            self.mapping_report = Some(format!("{} 导入失败\n\n{error}", path.display()));
                            "导入测点映射失败".into()
                        }
                    });
                }
            }
            columns[1].add_enabled_ui(
                !self.rows.is_empty() || !self.geometry_points.is_empty(),
                |ui| {
                    if button(ui, "导出映射表").clicked() {
                        if let Some(path) = dialogs::save_file(
                            "导出测点映射",
                            "point_map.csv",
                            "csv",
                            &[("CSV (*.csv)", "*.csv"), ("Excel (*.xlsx)", "*.xlsx")],
                        ) {
                        let rows: Vec<_> = self.point_mappings().map(|(row, _)| row).collect();
                        let result = point_map::save(&path, &rows);
                            *status = Some(match result {
                                Ok(()) => format!("已导出映射表：{}", path.display()),
                                Err(error) => format!("导出失败：{error}"),
                            });
                        }
                    }
                },
            );
            if button(&mut columns[2], "清空").clicked() {
                self.clear_modal_sources();
                *status = Some("模态振型页面已清空".into());
            }
        });
    }

    pub(super) fn render_mapping_report(&mut self, ctx: &egui::Context) {
        let Some(text) = self.mapping_report.as_deref() else { return };
        let mut details = text;
        let mut open = true;
        let mut close = false;
        let width = (ctx.screen_rect().width() - 32.).clamp(0., 560.);
        theme::dialog_window(ctx, "测点映射导入报告").open(&mut open).default_width(width).show(ctx, |ui| {
            egui::ScrollArea::vertical().max_height(280.).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(&mut details).desired_width(width));
            });
            ui.horizontal(|ui| {
                if ui.button("复制详情").clicked() {
                    ui.output_mut(|output| output.copied_text = text.to_owned());
                }
                close = ui.button("关闭").clicked();
            });
        });
        if !open || close || ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            self.mapping_report = None;
        }
    }

    fn render_session_actions(&mut self, ui: &mut egui::Ui, runtime: &Runtime) {
        let source_paths = self.file_paths();
        ui.columns(2, |columns| {
            if button(&mut columns[0], "导入模态会话").clicked() {
                self.session_picker = Some(SessionPicker::new(self.session_directory.as_deref()));
            }
            columns[1].add_enabled_ui(
                !self.rows.is_empty() || !self.geometry_points.is_empty() || !source_paths.is_empty(),
                |ui| {
                    if button(ui, "导出模态会话").clicked() {
                        if let Some(path) = dialogs::save_file(
                            "保存模态会话",
                            "modal-session.vnamodal",
                            "vnamodal",
                            dialogs::MODAL_FILTERS,
                        ) {
                            if let Some(draft) = self.for_project() {
                                self.session_directory = path.parent().map(Path::to_path_buf);
                                runtime.request(Request::SaveModalSession {
                                    path,
                                    draft,
                                    lines: self.active_lines(),
                                    source_paths,
                                });
                            }
                        }
                    }
                },
            );
        });
    }
}

fn mapping_aliases<'a>(sources: &'a BTreeMap<String, (String, String)>, name: &str) -> BTreeMap<&'a str, &'a str> {
    if let Some((identity, (path, _))) = sources.get_key_value(&key(name)) {
        return BTreeMap::from([(identity.as_str(), path.as_str())]);
    }
    sources.iter().filter(|(_, (path, title))| matches_source(name, path, title))
        .map(|(identity, (path, _))| (identity.as_str(), path.as_str())).collect()
}

pub(super) fn find_entry<'a>(snapshot: &'a Snapshot, path: &str) -> Option<&'a DatasetEntry> {
    if path.trim().is_empty() {
        return None;
    }
    let identity = key(path);
    if let Some(entry) = snapshot.datasets.iter().find(|entry| key(&entry.source.to_string_lossy()) == identity) {
        return Some(entry);
    }
    let mut entries = snapshot.datasets.iter().filter(|entry| {
        matches_source(path, &entry.source.to_string_lossy(), &entry.dataset.title)
    });
    let entry = entries.next()?;
    entries.next().is_none().then_some(entry)
}

fn mapped_source<'a>(requested: &str, sources: impl Iterator<Item = &'a Measurement> + Clone) -> Option<&'a str> {
    mapped_path(requested, sources.map(|source| source.file_name.as_str()))
}

fn mapped_path<'a>(requested: &str, sources: impl Iterator<Item = &'a str> + Clone) -> Option<&'a str> {
    let identity = key(requested);
    if let Some(source) = sources.clone().find(|source| key(source) == identity) {
        return Some(source);
    }
    let paths: BTreeSet<_> = sources.filter(|path| !path.is_empty() && matches_source(requested, path, "")).collect();
    paths.first().copied().filter(|_| paths.len() == 1)
}

fn unique_sources(sources: Vec<&Measurement>, configured: Option<&str>) -> Vec<Measurement> {
    let mut unique: Vec<&Measurement> = Vec::new();
    for source in sources {
        if !unique.iter().any(|previous| previous.force_key == source.force_key
            && previous.response_key == source.response_key && previous.frequency_hz == source.frequency_hz
            && previous.force_unit == source.force_unit && previous.response_unit == source.response_unit
            && previous.force_factor == source.force_factor && previous.mass_warning == source.mass_warning
            && previous.values == source.values && previous.coherence == source.coherence)
        {
            unique.push(source);
        }
    }
    select_reference(unique.into_iter().cloned().collect(), configured)
}

fn select_reference(mut measurements: Vec<Measurement>, configured: Option<&str>) -> Vec<Measurement> {
    let keys: BTreeSet<_> = measurements.iter().map(|measurement| measurement.force_key.clone()).collect();
    let names: Vec<_> = keys.iter().map(String::as_str).collect();
    if let Some(force) = selected_force(&names, configured) {
        measurements.retain(|measurement| measurement.force_key == force);
    }
    measurements
}

fn bind_available(mapping: &Row, sources: &[Measurement]) -> Result<Vec<ModalRow>> {
    let mut mapping = mapping.clone();
    let mut counts = BTreeMap::new();
    for number in sources.iter().filter_map(|measurement| point_map::channel_number(&measurement.response_key)) {
        *counts.entry(number).or_insert(0usize) += 1;
    }
    for channel in &mut mapping.channels {
        if counts.get(channel) != Some(&1) { *channel = 0; }
    }
    if mapping.is_geometry_only() { return Ok(Vec::new()) }
    let (bound, included, _) = point_map::bind(&[mapping], sources)?;
    Ok(bound.into_iter().zip(included).map(|(measurement, enabled)| ModalRow { measurement, enabled }).collect())
}

fn bind_embedded_available(mapping: &Row, sources: &[Measurement]) -> Result<Vec<ModalRow>> {
    let mut bound = bind_available(mapping, sources)?;
    for row in &mut bound {
        if let Some(source) = sources.iter().find(|source| source.response_key == row.measurement.response_key
            && source.force_key == row.measurement.force_key) {
            row.measurement.response_factor *= source.response_factor;
        }
    }
    Ok(bound)
}

fn button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add_sized([ui.available_width(), 24.], egui::Button::new(label))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_formats::modal::FileOptions;
    use std::{
        path::PathBuf,
        time::{Duration, Instant},
    };

    fn wait_for(runtime: &Runtime, after: u64, timeout: Duration) -> Snapshot {
        let limit = Instant::now() + timeout;
        loop {
            let snapshot = runtime.snapshot();
            if !snapshot.busy && snapshot.revision > after {
                assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
                return snapshot;
            }
            assert!(Instant::now() < limit, "{}", snapshot.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn wait(runtime: &Runtime, after: u64) -> Snapshot {
        wait_for(runtime, after, Duration::from_secs(20))
    }

    fn sample_snapshot() -> (Runtime, Snapshot, PathBuf) {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let bridge = root.join("../../target/format-bridge/Release/vna_formats.dll");
        if std::env::var_os("VNA_FORMATS_DLL").is_none() && bridge.is_file() {
            std::env::set_var("VNA_FORMATS_DLL", bridge);
        }
        let path = root.join("../../../dsa/vna/sample.vna").canonicalize().unwrap();
        let runtime = Runtime::start_three_plot_analysis();
        runtime.request(Request::LoadModalFiles {
            files: FilesToLoad::Paths(vec![path.clone(), path.clone()]),
        });
        let loaded = wait(&runtime, 0);
        (runtime, loaded, path)
    }

    #[test]
    fn replacing_modal_session_keeps_independently_loaded_same_path() {
        let shared = |id, path: &str, from_session| SharedSource {
            id,
            path: path.into(),
            dataset: Weak::new(),
            from_session,
        };
        let mut state = ModalViewState::default();
        state.sources.shared = vec![
            shared(1, "shared.vna", false),
            shared(2, "ordinary.vna", false),
            shared(3, "shared.vna", true),
            shared(4, "hidden.vna", true),
        ];
        state.sources.hidden.insert(key("hidden.vna"));
        assert_eq!(state.previous_session_dataset_ids(), [2, 3]);
    }

    #[test]
    fn modal_session_replace_dialog_waits_for_confirmation_and_escape_keeps_input() {
        let (runtime, snapshot, _) = sample_snapshot();
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&snapshot);
        let previous = state.previous_session_dataset_ids();
        assert_eq!(previous.len(), 1);
        let directory = std::env::temp_dir().join(format!("vna-modal-replace-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("test.vnamodal");
        runtime.request(Request::SaveModalSession {
            path: path.clone(), draft: state.for_project().unwrap(), lines: Vec::new(), source_paths: state.file_paths(),
        });
        let snapshot = wait(&runtime, snapshot.revision);
        let ctx = egui::Context::default();
        theme::install_cjk_fonts(&ctx);
        theme::apply_theme(&ctx, false);
        let paint = |state: &mut ModalViewState, events| {
            let mut accepted = false;
            let output = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640., 380.))),
                events,
                ..Default::default()
            }, |ctx| {
                accepted = state.render_session_import_confirmation(ctx, &snapshot, &runtime);
            });
            (accepted, output.shapes)
        };
        state.session_picker = Some(SessionPicker::new(Some(&directory)));
        let click = |state: &mut ModalViewState, pos| {
            let mouse = |pressed| egui::Event::PointerButton {
                pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            assert!(!paint(state, vec![egui::Event::PointerMoved(pos), mouse(true)]).0);
            paint(state, vec![mouse(false)]).0
        };
        paint(&mut state, vec![]);
        let (_, shapes) = paint(&mut state, vec![]);
        let file = crate::plot::tests::shape_label(&shapes, "test.vnamodal").expect("session file");
        assert!(!click(&mut state, file));
        let (_, shapes) = paint(&mut state, vec![]);
        let open = crate::plot::tests::shape_label(&shapes, "打开").expect("open picker button");
        assert!(!click(&mut state, open));
        assert!(state.session_picker.is_none());
        assert!(state.pending_session_import.is_some());
        paint(&mut state, vec![]);
        assert!(!paint(&mut state, vec![egui::Event::Key {
            key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]).0);
        assert!(state.pending_session_import.is_none());
        assert_eq!(runtime.snapshot().revision, snapshot.revision);

        assert!(!state.begin_session_import(path.clone(), &snapshot, &runtime));
        paint(&mut state, vec![]);
        let (_, shapes) = paint(&mut state, vec![]);
        let import = crate::plot::tests::shape_label(&shapes, "导入").expect("import button");
        assert!(click(&mut state, import));
        let replaced = wait(&runtime, snapshot.revision);
        assert!(replaced.modal_document.is_some());
        assert_eq!(replaced.datasets.len(), 1);
        assert!(!previous.contains(&replaced.datasets[0].id));
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn batch_modal_load_search_save_and_reopen_preserves_all_source_spectra() {
        let (runtime, initial, source) = sample_snapshot();
        let base = std::env::temp_dir().join(format!("vna-modal-batch-{}", std::process::id()));
        let files: Vec<_> = (1..65).map(|index| {
            let path = base.with_extension(format!("{index}.vna"));
            std::fs::copy(&source, &path).unwrap();
            path
        }).collect();
        runtime.request(Request::LoadModalFiles { files: FilesToLoad::Paths(files.clone()) });
        let wait_for_batch = |runtime: &Runtime, revision| wait_for(runtime, revision, Duration::from_secs(120));
        let loaded = wait_for_batch(&runtime, initial.revision);
        assert_eq!(loaded.datasets.len(), 65, "{}", loaded.status);
        assert!(loaded.load_report.as_ref().unwrap().outcomes.iter().all(|row| row.result.is_ok()));
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&loaded);
        assert_eq!(state.file_paths().len(), 65);
        state.search_new_sources(&runtime, &loaded);
        let searched = wait(&runtime, loaded.revision);
        state.sync_from_snapshot(&searched);
        assert_eq!(state.visible_candidates(&searched).unwrap().labels.len(), 195);

        let archive = base.with_extension("vnamodal");
        runtime.request(Request::SaveModalSession {
            path: archive.clone(), draft: state.for_project().unwrap(),
            lines: state.active_lines(), source_paths: state.file_paths(),
        });
        wait_for_batch(&runtime, searched.revision);
        for file in files {
            std::fs::remove_file(file).unwrap();
        }
        let unrelated = base.with_extension("unrelated.vna");
        std::fs::copy(source, &unrelated).unwrap();
        let importer = Runtime::start_three_plot_analysis();
        importer.request(Request::LoadModalFiles { files: FilesToLoad::Paths(vec![unrelated.clone()]) });
        let existing = wait(&importer, 0);
        importer.request(Request::LoadModalSession { path: archive.clone(), previous_dataset_ids: vec![] });
        let restored = wait_for_batch(&importer, existing.revision);
        assert_eq!(restored.datasets.len(), 66);
        let session = restored.modal_document.as_ref().unwrap();
        assert_eq!(session.measurements.len(), 195);
        assert_eq!(session.embedded_sources.len(), 65 * 14);
        assert!(session.embedded_autospectra.len() > 256);
        assert_eq!(session.measurements[0].values, state.rows[0].measurement.values);
        let retained = existing.datasets[0].id;
        let previous_dataset_ids = restored.datasets.iter().filter(|entry| entry.id != retained)
            .map(|entry| entry.id).collect();
        importer.request(Request::LoadModalSession { path: archive.clone(), previous_dataset_ids });
        let replaced = wait_for_batch(&importer, restored.revision);
        assert_eq!(replaced.datasets.len(), restored.datasets.len());
        assert_eq!(replaced.workspace.curves.len(), restored.workspace.curves.len());
        assert!(replaced.datasets.iter().any(|entry| entry.id == retained));
        std::fs::remove_file(unrelated).unwrap();
        std::fs::remove_file(archive).unwrap();
    }

    #[test]
    fn automatic_search_failure_keeps_the_successful_modal_import() {
        let (runtime, loaded, _) = sample_snapshot();
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&loaded);
        state.settings.minimum_hz = 0.;
        state.settings.maximum_hz = f64::MIN_POSITIVE;
        state.search_new_sources(&runtime, &loaded);
        let searched = wait(&runtime, loaded.revision);
        assert!(searched.status.starts_with("数据已加载 · 自动找峰未完成"), "{}", searched.status);
        assert_eq!(searched.datasets.len(), loaded.datasets.len());
        assert!(searched.load_report.as_ref().unwrap().outcomes.iter().all(|row| row.result.is_ok()));

        runtime.request(Request::ModalCandidates { request: state.candidate_request() });
        let limit = Instant::now() + Duration::from_secs(20);
        loop {
            let snapshot = runtime.snapshot();
            if !snapshot.busy && snapshot.revision > searched.revision {
                assert!(snapshot.error.unwrap_or_default().contains("没有可搜索的复数 FRF"));
                break;
            }
            assert!(Instant::now() < limit, "{}", snapshot.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn recorded_vna_preview_uses_stored_frf_and_identification_keeps_calibration() {
        let base = std::env::temp_dir().join(format!("vna-modal-calibrated-{}", std::process::id()));
        let source = base.with_extension("vna");
        let mapping = base.with_extension("csv");
        let mut session = vna_core::SessionConfig::default();
        session.ai_channels.truncate(3);
        session.ai_channels[0].engineering_unit = "N".into();
        session.ai_channels[0].sensitivity = 2.;
        for (channel, sensitivity) in session.ai_channels[1..].iter_mut().zip([4., 10.]) {
            channel.engineering_unit = "m/s^2".into();
            channel.sensitivity = sensitivity;
        }
        session.acquisition.sample_rate = 200.;
        session.acquisition.frame_size = 20;
        let frame = vna_core::Frame {
            sample_rate: 200.,
            channel_names: session.ai_channels.iter().map(|channel| channel.name.clone()).collect(),
            volts: vec![vec![1.; 20]; 3], frame_index: 0, start_unix_ns: 0, metadata: Default::default(),
        };
        let mut measured = vna_core::dsp::Processor::new(session.clone(), true).unwrap().process(&frame).unwrap();
        measured.frequencies = (0..11).map(|bin| f64::from(bin) * 10.).collect();
        let stored = Complex64::new(2., -1.);
        measured.frf = vec![vec![stored; 11]; 3];
        vna_formats::legacy_vna::write(&source, &session, &frame, Some(&measured)).unwrap();
        point_map::save(&mapping, &[Row {
            point: "P1".into(), file_name: source.to_string_lossy().into_owned(),
            channels: [2, 3, 0], factors: [1., -1., 1.], coordinates: [0.; 3],
            blank_coordinates: [false; 3], enabled: true,
        }]).unwrap();
        let runtime = Runtime::start_three_plot_analysis();
        runtime.request(Request::LoadModalFiles { files: FilesToLoad::Paths(vec![source.clone()]) });
        let snapshot = wait(&runtime, 0);
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&snapshot);
        state.load_mapping(&mapping, &snapshot).unwrap();
        std::fs::remove_file(mapping).unwrap();
        std::fs::remove_file(source).unwrap();
        state.frequency_draft_hz = 30.;
        state.extract_frequency_shape(&snapshot).unwrap();
        assert_eq!(state.preview_shape.as_ref().unwrap().points[0].displacement,
            [1., -1., 0.].map(|re| Complex64::new(re, 0.)));
        let request = state.active_modal_request().unwrap();
        assert_eq!(request.measurements[0].values[3], Some(stored * 2.));
        assert_eq!(request.measurements[1].values[3], Some(stored * 5.));
        assert_eq!(request.measurements[1].response_factor, -1.);
    }

    #[test]
    fn modal_autospectrum_vna_can_preview_again_after_source_free_session_and_project() {
        let folder = std::env::temp_dir();
        let name = format!("vna-modal-autospectrum-{}", std::process::id());
        let source = folder.join(format!("{name}.vna"));
        let archive = folder.join(format!("{name}.vnamodal"));
        let project = folder.join(format!("{name}.vnaproject"));
        let mut session = vna_core::SessionConfig::default();
        session.ai_channels.truncate(3);
        session.ai_channels[0].sensitivity = 2.;
        session.ai_channels[1].sensitivity = 5.;
        session.acquisition.sample_rate = 200.;
        session.acquisition.frame_size = 20;
        let frame = vna_core::Frame {
            sample_rate: 200., channel_names: session.ai_channels.iter().map(|channel| channel.name.clone()).collect(),
            volts: vec![vec![1.; 20]; 3], frame_index: 0, start_unix_ns: 0, metadata: Default::default(),
        };
        let mut measured = vna_core::dsp::Processor::new(session.clone(), true).unwrap().process(&frame).unwrap();
        measured.frequencies = (0..11).map(|bin| f64::from(bin) * 10.).collect();
        measured.autospectrum = vec![vec![2.; 11], vec![4.; 11], vec![6.; 11]];
        measured.frf.clear();
        measured.coherence.clear();
        measured.cross_spectrum.clear();
        measured.metadata.insert("window_power_correction".into(), 1.0.into());
        vna_formats::legacy_vna::write(&source, &session, &frame, Some(&measured)).unwrap();

        let runtime = Runtime::start_three_plot_analysis();
        runtime.request(Request::LoadModalFiles { files: FilesToLoad::Paths(vec![source.clone()]) });
        let loaded = wait(&runtime, 0);
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&loaded);
        assert!(state.rows.is_empty());
        assert_eq!(state.geometry_points[0].channels, [1, 2, 3]);
        assert!(state.candidate_request().curves.is_empty());
        assert!(state.active_modal_request().is_none());
        state.geometry_points[0].factors[1] = -2.;
        state.frequency_draft_hz = 5.;
        state.extract_frequency_shape(&loaded).unwrap();
        let shape = state.preview_shape.as_ref().unwrap();
        assert_eq!(shape.frequency_hz, 0.);
        let expected = [0.5_f64.sqrt() / 2., 1., 1.5_f64.sqrt() / 2.].map(|value| Complex64::new(value, 0.));
        for (actual, expected) in shape.points[0].displacement.iter().zip(expected) {
            assert!((*actual - expected).norm() < 1e-12);
        }
        assert!(state.single_frequency.as_ref().unwrap().quality.amplitude_only);
        assert!(!state.can_export_gif());

        runtime.request(Request::SaveModalSession {
            path: archive.clone(), draft: state.for_project().unwrap(), lines: vec![], source_paths: state.file_paths(),
        });
        wait(&runtime, loaded.revision);
        std::fs::remove_file(&source).unwrap();

        let offline_runtime = Runtime::start_three_plot_analysis();
        offline_runtime.request(Request::LoadModalSession { path: archive.clone(), previous_dataset_ids: vec![] });
        let offline = wait(&offline_runtime, 0);
        let mut restored = ModalViewState::default();
        restored.sync_from_snapshot(&offline);
        assert_eq!(offline.datasets.len(), 1);
        assert_eq!(offline.datasets[0].source, source);
        assert_eq!(offline.datasets[0].dataset.values, frame.volts);
        assert_eq!(offline.datasets[0].archived_spectra.len(), 6);
        assert_eq!(restored.sources.autospectra.len(), 3);
        assert_eq!(restored.preview_shape.as_ref().unwrap().points[0].displacement,
            state.preview_shape.as_ref().unwrap().points[0].displacement);
        assert!(restored.single_frequency.as_ref().unwrap().quality.amplitude_only);
        restored.frequency_draft_hz = 26.;
        restored.apply_frequency().unwrap();
        restored.extract_frequency_shape(&offline).unwrap();
        assert_eq!(restored.preview_shape.as_ref().unwrap().frequency_hz, 30.);
        assert!(restored.candidate_request().curves.is_empty());

        offline_runtime.request(Request::SaveProject {
            path: project.clone(), display: Default::default(),
            modal_draft: restored.for_project().map(Arc::new),
        });
        let saved = wait(&offline_runtime, offline.revision);
        offline_runtime.request(Request::Load { path: project.clone() });
        let loaded_project = wait(&offline_runtime, saved.revision);
        let mut from_project = ModalViewState::default();
        from_project.restore_project(loaded_project.project_modal_draft.as_deref(), &loaded_project);
        assert_eq!(from_project.file_paths().len(), 1);
        from_project.frequency_draft_hz = 26.;
        from_project.apply_frequency().unwrap();
        from_project.extract_frequency_shape(&loaded_project).unwrap();
        assert_eq!(from_project.preview_shape.as_ref().unwrap().points[0].displacement, expected);
        std::fs::remove_file(archive).unwrap();
        std::fs::remove_file(project).unwrap();
    }

    #[test]
    fn mixed_modal_preview_uses_the_common_frf_grid_without_mixing_autospectra() {
        let first = Row {
            point: "自谱点".into(), file_name: "spectrum.vna".into(),
            channels: [1, 0, 0], factors: [-1., 1., 1.], blank_coordinates: [false; 3], coordinates: [0.; 3], enabled: true,
        };
        let second = Row {
            point: "传函点".into(), file_name: "transfers.vna".into(),
            channels: [2, 3, 4], factors: [1.; 3], blank_coordinates: [false; 3], coordinates: [2., 0., 0.], enabled: true,
        };
        let spectrum_grid: Vec<_> = (0..11).map(|bin| 10. * f64::from(bin)).collect();
        let transfer_grid: Vec<_> = spectrum_grid.iter().map(|bin| bin + 14.).collect();
        let transfers: Vec<_> = (0..3).map(|axis| Measurement {
            label: format!("ai0->ai{}", axis + 1),
            file_name: second.file_name.clone(), force_key: "ai0".into(),
            response_key: format!("ai{}", axis + 1), point: second.point.clone(), axis,
            coordinates: second.coordinates, frequency_hz: transfer_grid.clone(),
            values: vec![Some(Complex64::new(2. * axis as f64, 2.)); 11],
            response_unit: "m/s^2".into(), force_unit: "N".into(),
            response_factor: 1., force_factor: 1., coherence: vec![Some(0.9); 11],
            force_axis: Some(0), mass_warning: String::new(),
        }).collect();
        let document = vna_formats::modal::Document {
            measurements: transfers.clone(), included: vec![true; 3],
            embedded_sources: Arc::new(transfers),
            embedded_autospectra: Arc::new(vec![
                Autospectrum { file_name: first.file_name.clone(), channel: 1,
                    frequency_hz: spectrum_grid, values: vec![Some(2.0.into()); 11] },
                Autospectrum { file_name: second.file_name.clone(), channel: 2,
                    frequency_hz: transfer_grid, values: vec![Some(100.0.into()); 11] },
            ]),
            geometry_points: vec![first.clone()],
            point_order: vec![first.order_key(), second.order_key()],
            lines: vec![[first.point.clone(), second.point.clone()]],
            ..Default::default()
        };
        let archive = std::env::temp_dir().join(format!("vna-modal-mixed-{}.vnamodal", std::process::id()));
        vna_formats::modal::save(&archive, &document).unwrap();
        let mut snapshot = Snapshot::default();
        snapshot.modal_document = Some(Arc::new(vna_formats::modal::load(&archive).unwrap()));
        let mut state = ModalViewState::default();
        state.sync_from_snapshot(&snapshot);
        state.frequency_draft_hz = 26.;
        state.extract_frequency_shape(&snapshot).unwrap();
        let shape = state.preview_shape.as_ref().unwrap();
        assert_eq!(shape.frequency_hz, 24.);
        assert_eq!(shape.points.len(), 1);
        assert_eq!(shape.points[0].label, second.point);
        assert_eq!(shape.points[0].displacement, [1.0.into(), Complex64::new(1., -1.), Complex64::new(1., -2.)]);
        assert!(shape.lines.is_empty());
        let quality = &state.single_frequency.as_ref().unwrap().quality;
        assert_eq!(quality.missing_directions, [format!("{} X", first.point)]);
        assert!(!quality.amplitude_only);
        let context = egui::Context::default();
        let _ = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                super::super::render_candidate_indicator(ui, &mut state, &snapshot, theme::Palette::of(false), 200., &mut None);
            });
        });
        let aggregate = state.aggregate_frf.as_ref().unwrap();
        assert_eq!(aggregate.points[0], [10., 20. * 2.0_f64.log10()]);
        let mean = (2. + 2. + 8.0_f64.sqrt() + 20.0_f64.sqrt()) / 4.;
        assert!((aggregate.points[1][1] - 20. * mean.log10()).abs() < 1e-10);
        let draft = state.for_project().unwrap();
        state.restore_project(Some(&draft), &Snapshot::default());
        assert_eq!(state.point_mappings().map(|(row, _)| row.point).collect::<Vec<_>>(), [first.point, second.point]);
        std::fs::remove_file(archive).unwrap();
    }

    #[test]
    fn modal_session_switches_embedded_force_channels_without_source_file() {
        let archive = std::env::temp_dir().join(format!("vna-modal-force-catalog-{}.vnamodal", std::process::id()));
        let source = archive.with_extension("vna");
        assert!(!source.exists());
        let name = source.to_string_lossy().into_owned();
        let transfer = |force: &str, response: &str, gain, scale, unit: &str| Measurement {
            label: format!("{force}->{response}"), file_name: name.clone(),
            force_key: force.into(), response_key: response.into(),
            point: String::new(), axis: 0, coordinates: [0.; 3],
            frequency_hz: vec![10., 11.],
            values: vec![Some(num_complex::Complex64::new(gain, -1.)), None],
            response_unit: "m/s^2".into(), force_unit: unit.into(),
            response_factor: 4., force_factor: scale,
            coherence: vec![Some(0.92), None], force_axis: None, mass_warning: String::new(),
        };
        let first = transfer("ai0", "ai1", 1., 2., "N");
        let second = transfer("ai0", "ai2", 2., 2., "N");
        let alternate = transfer("ai3", "ai1", 4., 5., "kN");
        let point = Row {
            enabled: true, point: "激励点".into(), file_name: name.clone(),
            channels: [2, 3, 0], factors: [0.5, -0.25, 1.], blank_coordinates: [false; 3], coordinates: [1., 2., 3.],
        };
        let mut mapped = bind_embedded_available(&point, &[first.clone(), second.clone()]).unwrap();
        let document = vna_formats::modal::Document {
            measurements: mapped.drain(..).map(|row| row.measurement).collect(),
            included: vec![true, true],
            embedded_sources: Arc::new(vec![first, second, alternate]),
            file_options: BTreeMap::from([(key(&name), FileOptions {
                force_key: Some("ai0".into()), force_factor: 3., response_factor: 2., force_axis: Some(0),
                ..Default::default()
            })]),
            identification_controls: Some(vna_formats::modal::IdentificationControls {
                driver: Some(point.point.clone()), force_confirmed: true, driver_confirmed: true,
            }),
            reference_axis: Some(0),
            ..Default::default()
        };
        vna_formats::modal::save(&archive, &document).unwrap();
        let runtime = Runtime::start_three_plot_analysis();
        runtime.request(Request::LoadModalSession { path: archive.clone(), previous_dataset_ids: vec![] });
        let snapshot = wait(&runtime, 0);
        assert_eq!(snapshot.datasets.len(), 1);
        assert_eq!(snapshot.datasets[0].source, source);
        assert_eq!(snapshot.datasets[0].archived_channels().len(), 4);
        assert!(!snapshot.datasets[0].attached_lower.is_empty());
        let mut view = ModalViewState::default();
        view.sync_from_snapshot(&snapshot);
        assert_eq!(view.point_mappings().next().unwrap().0, point);
        let mut options = document.file_options[&key(&name)].clone();
        options.force_key = Some("ai3".into());
        view.set_file_options(&snapshot, &name, options.clone()).unwrap();
        assert_eq!(view.point_mappings().next().unwrap().0, point);
        let request = view.confirmed_modal_request(&snapshot).unwrap();
        let [response] = request.measurements.as_slice() else { panic!("only X has a FRF for ai3") };
        assert_eq!((&*response.force_key, &*response.force_unit), ("ai3", "kN"));
        assert_eq!(response.values, [Some(num_complex::Complex64::new(4., -1.)), None]);
        assert_eq!(response.coherence, [Some(0.92), None]);
        assert_eq!((response.response_factor, response.force_factor), (4., 15.));
        let project = archive.with_extension("vnaproject");
        runtime.request(Request::SaveProject {
            path: project.clone(), display: Default::default(), modal_draft: view.for_project().map(Arc::new),
        });
        wait(&runtime, snapshot.revision);
        let project_runtime = Runtime::start_three_plot_analysis();
        project_runtime.request(Request::Load { path: project.clone() });
        let project_snapshot = wait(&project_runtime, 0);
        let mut restored = ModalViewState::default();
        restored.restore_project(project_snapshot.project_modal_draft.as_deref(), &project_snapshot);
        assert_eq!(restored.confirmed_modal_request(&project_snapshot).unwrap().measurements[0].values, response.values);
        options.force_key = Some("ai0".into());
        restored.set_file_options(&project_snapshot, &name, options).unwrap();
        assert_eq!(restored.confirmed_modal_request(&project_snapshot).unwrap().measurements.len(), 2);
        project_runtime.request(Request::SaveModalSession {
            path: archive.clone(), draft: restored.for_project().unwrap(), lines: Vec::new(),
            source_paths: restored.file_paths(),
        });
        wait(&project_runtime, project_snapshot.revision);
        assert_eq!(vna_formats::modal::load(&archive).unwrap().embedded_sources.len(), 3);
        std::fs::remove_file(archive).unwrap();
        std::fs::remove_file(project).unwrap();
    }

    #[test]
    fn modal_mapping_import_retains_partial_and_offline_rows_in_csv_and_excel() {
        let (_runtime, snapshot, path) = sample_snapshot();
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&snapshot);
        let first = Row {
            point: "支架 A".into(), file_name: "SAMPLE".into(), channels: [2, 99, 0],
            factors: [1.5, 2., 1.], blank_coordinates: [false; 3], coordinates: [0., 0., 0.], enabled: true,
        };
        let future = Row {
            point: "待加载 B".into(), file_name: "future".into(), channels: [3, 0, 0],
            blank_coordinates: [false; 3], coordinates: [1., 0., 0.], enabled: false, ..first.clone()
        };
        let prefix = std::env::temp_dir().join(format!("vna-modal-import-{}", std::process::id()));
        for ext in ["csv", "xlsx"] {
            let path = prefix.with_extension(ext);
            point_map::save(&path, &[first.clone(), future.clone()]).unwrap();
            let imported = state.load_mapping(&path, &snapshot);
            std::fs::remove_file(path).unwrap();
            let (responses, diagnostics, conflicts) = imported.unwrap();
            assert!(conflicts.is_empty());
            assert_eq!(responses, 1);
            assert_eq!(diagnostics.len(), 2);
            assert!(diagnostics[0].contains("第 2 行") && diagnostics[0].contains("y_ch=99"));
            let rows: Vec<_> = state.point_mappings().map(|(row, _)| row).collect();
            assert_eq!(rows.len(), 2);
            assert_eq!(rows[0].channels, first.channels);
            assert_eq!(rows[0].factors, first.factors);
            assert_eq!(rows[1], future);
        }
        assert_eq!(state.file_paths(), [path.to_string_lossy()]);
        assert_eq!(state.candidate_request().curves.len(), 1);

        let mut refreshed = snapshot.clone();
        let mut new_entry = refreshed.datasets[0].clone();
        new_entry.id += 1;
        new_entry.source = path.with_file_name("future.vna");
        refreshed.datasets.push(new_entry);
        refreshed.revision += 1;
        state.sync_modal_sources(&refreshed);
        assert_eq!(state.rows.len(), 2);
        assert_eq!(state.point_count(), 2);
        assert_eq!(state.rows[1].measurement.point, future.point);
        assert!(!state.rows[1].enabled);
        assert!(state.rows[1].measurement.file_name.ends_with("future.vna"));
    }

    #[test]
    fn modal_mapping_uses_first_nonzero_coordinates_in_layout_and_preview() {
        let (_runtime, snapshot, _) = sample_snapshot();
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&snapshot);
        let first = Row {
            point: "P1".into(), file_name: "SAMPLE".into(), channels: [2, 3, 0],
            factors: [1., -2., 1.], blank_coordinates: [true, false, false], coordinates: [0., -2., 0.], enabled: true,
        };
        let second = Row {
            point: "p1".into(), channels: [0, 0, 4], factors: [1.; 3],
            coordinates: [6., 8., 0.], blank_coordinates: [false; 3], ..first.clone()
        };
        let disabled = Row {
            channels: [2, 0, 0], factors: [1.; 3], blank_coordinates: [false; 3], coordinates: [300.; 3], enabled: false, ..first.clone()
        };
        let endpoint = Row {
            point: "P2".into(), file_name: String::new(), channels: [0; 3],
            coordinates: [12., 0., 0.], blank_coordinates: [false; 3], ..first.clone()
        };
        let input = [first, second, disabled, endpoint];
        let prefix = std::env::temp_dir().join(format!("vna-modal-mixed-coordinates-{}", std::process::id()));
        for extension in ["csv", "xlsx"] {
            let path = prefix.with_extension(extension);
            point_map::save(&path, &input).unwrap();
            let result = state.load_mapping(&path, &snapshot);
            std::fs::remove_file(path).unwrap();
            let (matched, missing, conflicts) = result.unwrap();
            assert_eq!(matched, 4);
            assert!(missing.is_empty());
            assert_eq!(conflicts.len(), 1);
            assert!(conflicts[0].contains("第 2 行 -2，第 3 行 8"));
            let rows: Vec<_> = state.point_mappings().map(|(row, _)| row).collect();
            assert_eq!(rows.len(), input.len());
            for input in &input {
                assert!(rows.iter().any(|row| row.point == input.point && row.coordinates == input.coordinates
                    && row.channels == input.channels && row.factors == input.factors && row.enabled == input.enabled
                    && row.blank_coordinates == input.blank_coordinates),
                    "{extension}: missing mapping {input:?} in {rows:?}");
            }
            let skeleton = state.skeleton.as_ref().unwrap();
            assert_eq!(skeleton.points.len(), 2);
            assert_eq!(skeleton.points[0].label, "P1");
            assert_eq!(skeleton.points[0].coordinates, [6., -2., 0.]);
            assert_eq!(skeleton.lines, [[0, 1]]);

            state.frequency_draft_hz = 10.;
            state.extract_frequency_shape(&snapshot).unwrap();
            let preview = state.preview_shape.as_ref().unwrap();
            assert_eq!(preview.points.len(), 1);
            assert_eq!(preview.points[0].coordinates, [6., -2., 0.]);
            assert!(preview.points[0].displacement.iter().all(|value| value.norm() > 0.));
        }
    }

    #[test]
    fn imported_complementary_rows_stay_separate_and_keep_their_order_after_restore() {
        let (_runtime, snapshot, path) = sample_snapshot();
        let row = Row {
            point: "P1".into(), file_name: path.to_string_lossy().into_owned(), channels: [2, 0, 0],
            factors: [1., 2., 3.], blank_coordinates: [false; 3], coordinates: [0., 1., 0.], enabled: true,
        };
        let mappings = vec![
            row.clone(),
            Row { point: "P2".into(), channels: [0; 3], file_name: String::new(), ..row.clone() },
            Row { channels: [0, 3, 0], ..row.clone() },
            row.clone(),
        ];
        let file = std::env::temp_dir().join(format!("vna-modal-rows-{}.csv", std::process::id()));
        point_map::save(&file, &mappings).unwrap();
        let mut state = ModalViewState::default();
        assert_eq!(state.load_mapping(&file, &snapshot).unwrap(), (3, vec![], vec![]));
        let draft = state.for_project().unwrap();
        let mut restored = ModalViewState::default();
        restored.restore_project(Some(&draft), &snapshot);
        let rows: Vec<_> = restored.point_mappings().map(|(row, _)| row).collect();
        assert_eq!(rows, mappings);
        point_map::save(&file, &rows).unwrap();
        assert_eq!(point_map::load(&file).unwrap(), mappings);
        std::fs::remove_file(file).unwrap();

        let mut ambiguous = snapshot.clone();
        let mut second = ambiguous.datasets[0].clone();
        second.id += 1;
        second.source = path.with_file_name("another-folder").join(path.file_name().unwrap());
        let other = second.source.to_string_lossy().into_owned();
        ambiguous.datasets.push(second);
        let alias = Row { file_name: path.file_name().unwrap().to_string_lossy().into_owned(), ..row.clone() };
        let (responses, retained, diagnostics) = state.resolve_mapping([(2, alias.clone()), (3, row)], &ambiguous).unwrap();
        assert_eq!(responses.len(), 1);
        assert_eq!(retained[0], alias);
        assert!(diagnostics[0].contains("第 2 行") && diagnostics[0].contains(&other));
        assert!(diagnostics[0].contains(&path.to_string_lossy().into_owned()));
    }

    #[test]
    fn single_frequency_preview_interpolates_the_same_frequency_and_reports_missing_axes() {
        let runtime = Runtime::start_three_plot_analysis();
        let snapshot = runtime.snapshot();
        let transfer = |axis, frequency_hz: Vec<f64>, values: &[(f64, f64)], coherence| Measurement {
            label: format!("P1-{axis}"), point: "P1".into(), axis, coordinates: [0.; 3],
            file_name: "fixture.vna".into(), force_key: "ai0".into(), response_key: format!("ai{}", axis + 1),
            frequency_hz, values: values.iter().map(|&(re, im)| Some(Complex64::new(re, im))).collect(),
            response_unit: "m/s^2".into(), force_unit: "N".into(), response_factor: 4. + axis as f64,
            force_factor: 7. + axis as f64, coherence, force_axis: None, mass_warning: String::new(),
        };
        let transfers = vec![
            transfer(0, vec![1., 10., 20.], &[(1., 1.), (2., 1.), (9., 9.)], vec![Some(0.6), Some(0.7), Some(0.8)]),
            transfer(1, vec![1., 17.], &[(8., 0.), (4., 3.)], vec![Some(0.5), Some(0.9)]),
        ];
        let mut state = ModalViewState::default();
        state.rows = transfers.iter().cloned().map(|measurement| ModalRow { measurement, enabled: true }).collect();
        state.sources.embedded = Arc::new(transfers);
        state.geometry_points.push(Row {
            point: "P1".into(), file_name: "fixture.vna".into(), channels: [2, 3, 0],
            factors: [-2., 3., 1.], blank_coordinates: [false; 3], coordinates: [0.; 3], enabled: true,
        });
        state.frequency_draft_hz = 16.;
        state.extract_frequency_shape(&snapshot).unwrap();
        let shape = state.preview_shape.as_ref().unwrap();
        assert_eq!(shape.frequency_hz, 16.);
        let [x, y, z] = shape.points[0].displacement;
        assert!((x + 1.).norm() < 1e-12);
        assert!((y - 3. * Complex64::new(4.25, 2.8125) / (2. * Complex64::new(6.2, 5.8))).norm() < 1e-12);
        assert_eq!(z, Complex64::default());
        state.set_target_frequency(19.);
        state.extract_frequency_shape(&snapshot).unwrap();
        assert_eq!(state.single_frequency.as_ref().unwrap().quality.missing_directions, ["P1 Y"]);
        assert_eq!(state.preview_shape.as_ref().unwrap().points[0].displacement[1], Complex64::default());
        state.set_target_frequency(16.);
        Arc::make_mut(&mut state.sources.embedded)[1].values[0] = None;
        state.extract_frequency_shape(&snapshot).unwrap();
        assert_eq!(state.single_frequency.as_ref().unwrap().quality.missing_directions, ["P1 Y"]);
    }

    #[test]
    fn modal_peak_search_groups_force_references_and_animation_uses_all_mapped_directions() {
        let (runtime, initial, path) = sample_snapshot();
        let prefix = std::env::temp_dir().join(format!("vna-modal-direction-groups-{}", std::process::id()));
        let mut paths = Vec::with_capacity(59);
        let mut mappings = Vec::with_capacity(60);
        for (axis, direction) in ["X", "Y", "Z"].into_iter().enumerate() {
            for point in 1..=20 {
                let source = if axis == 0 && point == 1 {
                    path.clone()
                } else {
                    let file = prefix.with_extension(format!("{direction}-P{point}.vna"));
                    std::fs::copy(&path, &file).unwrap();
                    paths.push(file.clone());
                    file
                };
                let mut channels = [0; 3];
                let mut factors = [1.; 3];
                channels[axis] = 2;
                if point == 2 {
                    factors[axis] = -2.;
                }
                mappings.push(Row {
                    point: format!("P{point}"), file_name: source.to_string_lossy().into_owned(),
                    channels, factors, blank_coordinates: [false; 3],
                    coordinates: [f64::from(point - 1), 0., 0.], enabled: true,
                });
            }
        }
        runtime.request(Request::LoadModalFiles { files: FilesToLoad::Paths(paths.clone()) });
        let loaded = wait(&runtime, initial.revision);
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
        assert_eq!(loaded.datasets.len(), 60);
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&loaded);
        let table = prefix.with_extension("csv");
        point_map::save(&table, &mappings).unwrap();
        let mapped = state.load_mapping(&table, &loaded);
        std::fs::remove_file(table).unwrap();
        let (responses, missing, conflicts) = mapped.unwrap();
        assert_eq!(responses, 60);
        assert!(missing.is_empty() && conflicts.is_empty());
        let mut snapshot = loaded;
        for axis in 0..3 {
            state.set_reference_axis(axis);
            assert!(state.preview_shape.is_none());
            assert_eq!(state.candidate_request().curves.len(), 20);
            assert_eq!(state.active_modal_request().unwrap().measurements.len(), 20);
            state.check_file_references(&snapshot, false).unwrap();
            runtime.request(Request::ModalCandidates { request: state.candidate_request() });
            snapshot = wait(&runtime, snapshot.revision);
            state.sync_from_snapshot(&snapshot);
            assert!(!state.automatic_candidates().is_empty());
            assert_eq!(state.target_freq_hz, state.automatic_candidates()[0]);
            state.start_animation(&snapshot).unwrap();
            assert!(state.playing && state.can_export_gif());
            let preview = state.single_frequency.as_ref().unwrap();
            assert!(preview.quality.is_empty());
            assert_eq!(preview.shape.points.len(), 20);
            for point in &preview.shape.points {
                let expected = Complex64::new(if point.label == "P2" { -2. } else { 1. }, 0.);
                for actual in point.displacement {
                    assert!((actual - expected).norm() < 1e-12);
                }
            }
        }
        // An old draft may already hold an amplitude-only preview.
        state.single_frequency.as_mut().unwrap().quality.amplitude_only = true;
        state.start_animation(&snapshot).unwrap();
        assert!(state.single_frequency.as_ref().unwrap().quality.is_empty());

        // A saved preview from v0.1.17 may contain only the selected force direction.
        let preview = state.single_frequency.as_mut().unwrap();
        for point in &mut preview.shape.points {
            point.displacement[0] = Complex64::default();
            point.displacement[1] = Complex64::default();
        }
        state.preview_shape = Some(preview.shape.clone());
        state.refresh_restored_frequency_preview = true;
        state.start_animation(&snapshot).unwrap();
        let point = &state.single_frequency.as_ref().unwrap().shape.points[0];
        assert!(point.displacement.iter().all(|value| (*value - 1.).norm() < 1e-12));
    }

    #[test]
    fn modal_force_selection_preserves_partial_mapping_and_applies_calibration_once() {
        let (runtime, mut snapshot, path) = sample_snapshot();
        let path = path.to_string_lossy();
        let entry = &mut snapshot.datasets[0];
        let workspace = Arc::make_mut(&mut snapshot.workspace);
        let mut extra = workspace.curves.iter().find(|curve| {
            entry.source_curve_ids.contains(&curve.id) && curve.has_transfer_phase()
                && curve.provenance.metadata["vna_channel_number"].as_u64() == Some(2)
        }).unwrap().clone();
        extra.id = workspace.curves.iter().map(|curve| curve.id).max().unwrap() + 1;
        extra.provenance.metadata.insert("vna_reference_number".into(), 4.into());
        extra.provenance.metadata.insert("source_reference_number".into(), 4.into());
        extra.provenance.metadata.insert("source_reference_unit".into(), "V".into());
        entry.source_curve_ids.push(extra.id);
        workspace.curves.push(extra.clone());

        let mut state = ModalViewState::default();
        state.sync_modal_sources(&snapshot);
        assert_eq!(state.point_mappings().next().unwrap().0.channels, [2, 3, 4]);
        assert!(state.check_file_references(&snapshot, false).unwrap_err().to_string().contains("多个力参考"));
        assert!(matches!(state.checked_modal_request(&snapshot), Err(error) if error.to_string().contains("选择力通道")));
        state.set_reference_axis(0);
        let options = FileOptions { force_key: Some("ai3".into()), ..FileOptions::default() };
        state.left_tab = super::super::ModalLeftTab::Identify;
        let ctx = egui::Context::default();
        theme::apply_theme(&ctx, false);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut status = None;
        let mut paint = |events| {
            ctx.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    super::super::render_modal_page(
                        ui, &mut state, &snapshot, &runtime, theme::Palette::of(false), &mut status,
                    );
                });
            })
        };
        let positions = |frame: &egui::FullOutput, label: &str| -> Vec<egui::Pos2> {
            frame.shapes.iter().filter_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None };
                let center = text.pos + text.galley.size() / 2.;
                (text.galley.job.text == label && shape.clip_rect.contains(center)).then_some(center)
            }).collect()
        };
        let click = |position, pressed| vec![
            egui::Event::PointerMoved(position),
            egui::Event::PointerButton {
                pos: position, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
            },
        ];
        let _ = paint(vec![]);
        let frame = paint(vec![]);
        assert!(positions(&frame, "sample.vna").is_empty());
        assert!(positions(&frame, "追加力系数").is_empty());
        let sources = positions(&frame, "输入与标定…")[0];
        let _ = paint(click(sources, true));
        let _ = paint(click(sources, false));
        let _ = paint(vec![]);
        let frame = paint(vec![]);
        assert_eq!(positions(&frame, "sample.vna").len(), 1);
        assert!(positions(&frame, "追加力系数").is_empty());
        let force_picker = positions(&frame, "请选择")[1];
        let _ = paint(click(force_picker, true));
        let _ = paint(click(force_picker, false));
        let reference = positions(&paint(vec![]), "ai3 (V)")[0];
        let _ = paint(click(reference, true));
        let _ = paint(click(reference, false));
        assert_eq!(state.file_options[&key(&path)], options);
        assert_eq!(state.point_mappings().next().unwrap().0.channels, [2, 3, 4]);
        assert_eq!(state.candidate_request().curves.len(), 1);
        assert!(matches!(state.checked_modal_request(&snapshot), Err(error) if error.to_string().contains("力单位")));

        let calibrated = FileOptions {
            force_unit: Some("kN".into()), force_factor: 2., response_factor: 3.,
            response_unit: Some("mm/s".into()), ..options
        };
        state.set_file_options(&snapshot, &path, calibrated.clone()).unwrap();
        let request = state.checked_modal_request(&snapshot).unwrap();
        let [response] = request.measurements.as_slice() else { panic!("expected one matching response") };
        assert_eq!((&*response.force_key, &*response.force_unit, &*response.response_unit), ("ai3", "kN", "mm/s"));
        assert_eq!((response.response_factor, response.force_factor), (3., 2.));
        assert_eq!(state.rows[0].measurement.response_factor, 1.);
        assert_eq!(state.rows[0].measurement.force_factor, 1.);

        assert!(state.confirmed_modal_request(&snapshot).is_err());
        state.identification.force_confirmed = true;
        state.identification.driver_confirmed = true;
        assert!(matches!(state.confirmed_modal_request(&snapshot),
            Err(error) if error.to_string().contains("请选择并确认同点同向驱动点响应")));
        state.identification.driver = Some("P1".into());
        assert!(state.confirmed_modal_request(&snapshot).is_ok());

        let draft = state.for_project().unwrap();
        let mut restored = ModalViewState::default();
        restored.restore_project(Some(&draft), &snapshot);
        let request = restored.confirmed_modal_request(&snapshot).unwrap();
        assert_eq!(request.measurements[0].response_factor, 3.);
        assert_eq!(request.measurements[0].force_factor, 2.);

        state.set_file_options(&snapshot, &path, FileOptions { force_axis: Some(1), ..calibrated.clone() }).unwrap();
        assert!(state.candidate_request().curves.is_empty());
        state.set_file_options(&snapshot, &path, calibrated).unwrap();
        assert_eq!(state.candidate_request().curves.len(), 1);

        let workspace = Arc::make_mut(&mut snapshot.workspace);
        extra.id += 1;
        snapshot.datasets[0].source_curve_ids.push(extra.id);
        workspace.curves.push(extra);
        assert!(matches!(state.checked_modal_request(&snapshot), Err(error) if error.to_string().contains("无法唯一匹配")));
    }

    #[test]
    fn modal_file_controls_load_sample_search_candidates_and_delete_only_local_view() {
        let (runtime, loaded, path) = sample_snapshot();
        assert_eq!(loaded.datasets.len(), 1, "{}", loaded.status);
        let mut state = ModalViewState::default();
        state.sync_modal_sources(&loaded);
        assert_eq!(state.file_paths(), [path.to_string_lossy()]);
        let draft = state.for_project().unwrap();
        let mappings = point_map::from_measurements(&draft.measurements, &draft.included).unwrap();
        assert_eq!(mappings.len(), 1);
        assert_eq!(mappings[0].point, "P1");
        assert_eq!(mappings[0].channels, [2, 3, 4]);
        assert_eq!(state.skeleton.as_ref().unwrap().points.len(), 1);
        let archive = std::env::temp_dir().join(format!("vna-modal-live-source-{}.vnamodal", std::process::id()));
        runtime.request(Request::SaveModalSession {
            path: archive.clone(), draft, lines: Vec::new(), source_paths: state.file_paths(),
        });
        let loaded = wait(&runtime, loaded.revision);
        let portable = vna_formats::modal::load(&archive).unwrap();
        assert_eq!(portable.measurements.len(), 3);
        assert_eq!(portable.embedded_sources.len(), 14);
        assert!(portable.embedded_sources.iter().any(|source| source.force_key == "ai3" && source.response_key == "ai7"));
        assert!(portable.embedded_sources.iter().all(|source| source.frequency_hz.len() == 201));
        let offline_runtime = Runtime::start_three_plot_analysis();
        offline_runtime.request(Request::LoadModalSession { path: archive.clone(), previous_dataset_ids: vec![] });
        let offline = wait(&offline_runtime, 0);
        assert_eq!(offline.datasets.len(), 1);
        assert_eq!(offline.datasets[0].source, path);
        assert_eq!(offline.datasets[0].dataset.values, loaded.datasets[0].dataset.values);
        assert_eq!(offline.datasets[0].dataset.sample_rate, loaded.datasets[0].dataset.sample_rate);
        assert!(!offline.datasets[0].attached_lower.is_empty());
        let mut restored = ModalViewState::default();
        restored.sync_from_snapshot(&offline);
        restored.set_file_options(&offline, &path.to_string_lossy(), FileOptions {
            force_key: Some("ai3".into()), ..Default::default()
        }).unwrap();
        let mut remapped = mappings[0].clone();
        remapped.channels = [5, 6, 7];
        let (responses, _, missing) = restored.resolve_mapping([(2, remapped)], &offline).unwrap();
        assert!(missing.is_empty());
        assert_eq!(responses.len(), 3);
        assert!(responses.iter().all(|row| row.measurement.force_key == "ai3"));
        std::fs::remove_file(archive).unwrap();
        state.search_new_sources(&runtime, &loaded);
        let searched = wait(&runtime, loaded.revision);
        state.sync_from_snapshot(&searched);
        let result = state.visible_candidates(&searched).unwrap();
        assert_eq!(result.labels.len(), 3);
        assert_eq!(
            result
                .candidates
                .iter()
                .map(|peak| peak.frequency_hz)
                .collect::<Vec<_>>(),
            [900., 1925., 2425., 3425., 4800.],
        );

        let ctx = egui::Context::default();
        theme::apply_theme(&ctx, false);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let _ = ctx.run(
            egui::RawInput {
                screen_rect: Some(rect),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    super::super::render_candidate_indicator(
                        ui,
                        &mut state,
                        &searched,
                        theme::Palette::of(false),
                        240.,
                        &mut None,
                    );
                });
            },
        );
        let aggregate = &state.aggregate_frf.as_ref().unwrap().points;
        assert_eq!(aggregate.len(), 200);
        assert_eq!(aggregate[0][0], 25.);
        assert!(
            (aggregate[0][1] - (-3.480720351748508)).abs() < 1e-6,
            "{:?}",
            aggregate[0]
        );

        let mut status = None;
        let mut paint = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui(egui::vec2(355., 300.), |ui| {
                            state.render_files(
                                ui,
                                &runtime,
                                &searched,
                                theme::Palette::of(false),
                                &mut status,
                            );
                        });
                    });
                },
            )
        };
        let find = |frame: &egui::FullOutput, label: &str| {
            frame
                .shapes
                .iter()
                .find_map(|shape| {
                    if let egui::Shape::Text(text) = &shape.shape {
                        let center = text.pos + text.galley.size() / 2.;
                        (text.galley.job.text == label && shape.clip_rect.contains(center))
                            .then_some(center)
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| panic!("{label} not visible"))
        };
        let _ = paint(vec![]);
        let frame = paint(vec![]);
        for label in [
            "加载文件",
            "加载文件夹",
            "删除文件",
            "导入模态会话",
            "导出模态会话",
        ] {
            find(&frame, label);
        }
        let selected_file = find(&frame, "sample.vna");
        for pressed in [true, false] {
            paint(vec![
                egui::Event::PointerMoved(selected_file),
                egui::Event::PointerButton {
                    pos: selected_file,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ]);
        }
        assert_eq!(state.sources.current, Some(key(&path.to_string_lossy())));
        state.add_selected_point(&searched, state.point_count());
        assert_eq!(state.point_count(), 2);
        assert_eq!(state.delete_selected_sources(), 1);
        assert!(state.visible_candidates(&searched).is_none());
        assert!(state.rows.is_empty());
        assert!(state.file_paths().is_empty());
        assert_eq!(runtime.snapshot().datasets.len(), 1);

        let files = FilesToLoad::Paths(vec![path.clone()]);
        state.reopen_sources(&files);
        runtime.request(Request::LoadModalFiles { files });
        let loaded_again = wait(&runtime, searched.revision);
        state.sync_modal_sources(&loaded_again);
        assert_eq!(loaded_again.datasets.len(), 1);
        assert_eq!(state.rows.len(), 3);
        assert_eq!(state.file_paths(), [path.to_string_lossy()]);
        state.clear_modal_sources();
        assert!(state.for_project().is_none());
        assert_eq!(runtime.snapshot().datasets.len(), 1);
    }
}
