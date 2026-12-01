use crate::{
    dialogs, host_frequency, plot::PlotPanelState, theme::{self, Palette},
    workspace_target_selection::{TargetKey, TargetSelection},
};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, sync::{Arc, Weak}};
use vna_core::logs;
use vna_formats::{
    external_import::{self, FrfEncoding, Imported, Kind as ImportKind, Options as ImportOptions},
    project::{HostLogControls, LogSelection},
    sdm::{self, Sampling},
    tables::Table,
};
use vna_ui::{host_logs, runtime::{PlotSlot, Request, Runtime, Snapshot}};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolsTab {
    TableImport,
    LogGroups,
}

const LOG_START_INPUT: &str = "host-log-sample-start";
const LOG_END_INPUT: &str = "host-log-sample-end";

#[derive(Clone, PartialEq, Eq)]
enum HostFileId {
    Frequency(host_frequency::FileId),
    Log(String),
}

#[derive(Clone)]
struct HostFile<'a> {
    id: HostFileId,
    path: &'a Path,
    log_key: Option<String>,
}

impl HostFile<'_> {
    fn name(&self) -> String {
        self.path.file_name().unwrap_or(self.path.as_os_str()).to_string_lossy().into_owned()
    }
}

pub struct ToolsViewState {
    pub tab: ToolsTab,
    pub plot_mode_subplot: bool,
    pub hold_curves: bool,
    // Table import state
    pub import_path: Option<PathBuf>,
    pub import_opts: ImportOptions,
    sdm_source: Option<Weak<Imported>>,
    sdm_draft: Option<Sampling>,
    // Log groups
    pub selected_log_key: String,
    pub log_opts: logs::Options,
    log_panel: PlotPanelState,
    rendered_log: Option<Weak<host_logs::Plot>>,
    host_files: TargetSelection<HostFileId>,
    host_file_order: Vec<HostFileId>,
    current_host_file: Option<HostFileId>,
    last_host_directory: Option<PathBuf>,
    log_channels: TargetSelection<usize>,
    log_ranges: BTreeMap<String, (usize, Option<usize>)>,
    log_range_text: [String; 2],
    log_range_edited: bool,
    log_labels: Vec<String>,
    preferred_log_group: Option<String>,
    closed_logs: BTreeSet<String>,
    frequency: host_frequency::View,
    log_revision: u64,
    log_needs_replot: bool,
    vibration_controls_width: f32,
}

impl Default for ToolsViewState {
    fn default() -> Self {
        Self {
            tab: ToolsTab::TableImport,
            plot_mode_subplot: false,
            hold_curves: false,
            import_path: None,
            import_opts: ImportOptions::default(),
            sdm_source: None,
            sdm_draft: None,
            selected_log_key: String::new(),
            log_opts: logs::Options::default(),
            log_panel: PlotPanelState::host_log(),
            rendered_log: None,
            host_files: Default::default(),
            host_file_order: Vec::new(),
            current_host_file: None,
            last_host_directory: std::env::current_dir().ok(),
            log_channels: Default::default(),
            log_ranges: Default::default(),
            log_range_text: ["1".into(), "1".into()],
            log_range_edited: false,
            log_labels: Vec::new(),
            preferred_log_group: None,
            closed_logs: Default::default(),
            frequency: Default::default(),
            log_revision: 0,
            log_needs_replot: false,
            vibration_controls_width: 310.,
        }
    }
}

impl ToolsViewState {
    pub(crate) fn refresh_log_sources(
        &mut self, previous: &vna_core::workspace::Document, snapshot: &Snapshot,
    ) {
        let sources = &snapshot.workspace.log_sources;
        let remapped: BTreeMap<_, _> = previous.log_sources.iter().filter_map(|(key, old)| {
            if sources.contains_key(key) { return None; }
            let mut matches = sources.iter().filter(|(_, source)| source.file_name == old.file_name);
            let (fresh, _) = matches.next()?;
            matches.next().is_none().then_some((key.as_str(), fresh.as_str()))
        }).collect();
        if remapped.is_empty() { return; }
        let update_key = |key: &mut String| {
            if let Some(&fresh) = remapped.get(key.as_str()) { *key = fresh.to_owned(); }
        };
        let update_file = |file: &mut HostFileId| {
            if let HostFileId::Log(key) = file { update_key(key); }
        };
        self.current_host_file.iter_mut().for_each(update_file);
        self.host_file_order.iter_mut().for_each(update_file);
        let mut selected = self.host_files.selected().to_vec();
        selected.iter_mut().for_each(update_file);
        self.host_files.replace(selected);
        if let Some(current) = self.current_host_file.clone() {
            self.host_files.focus_row(current);
        }
        self.log_ranges = std::mem::take(&mut self.log_ranges).into_iter().map(|(mut key, range)| {
            update_key(&mut key);
            (key, range)
        }).collect();
        self.closed_logs = std::mem::take(&mut self.closed_logs).into_iter().map(|mut key| {
            update_key(&mut key);
            key
        }).collect();
        if remapped.contains_key(self.selected_log_key.as_str()) {
            update_key(&mut self.selected_log_key);
            let rows = sources[&self.selected_log_key].rows;
            self.log_opts.start = self.log_opts.start.clamp(1, rows);
            self.log_opts.end = self.log_opts.end.map(|end| end.clamp(1, rows));
            if !self.log_range_edited { reset_log_range_text(self, rows); }
        }
    }

    pub(crate) fn project_logs(&self, snapshot: &Snapshot, show_page: bool) -> Option<HostLogControls> {
        let sources = &snapshot.workspace.log_sources;
        let current = sources.contains_key(&self.selected_log_key).then(|| LogSelection {
            source: self.selected_log_key.clone(),
            options: self.log_opts.clone(),
        });
        if current.is_none() && snapshot.log_page.is_none() && self.closed_logs.is_empty() { return None; }
        let frequency = host_frequency::files(snapshot);
        let selected = self.host_files.selected().iter().filter_map(|file| {
            let key = match file {
                HostFileId::Log(key) => Some(key.as_str()),
                HostFileId::Frequency(id) => frequency.iter().find(|file| file.id == *id)?.log_key,
            }?;
            sources.contains_key(key).then(|| key.to_owned())
        }).collect();
        Some(HostLogControls {
            current,
            selected,
            ranges: self.log_ranges.iter().filter(|(key, _)| sources.contains_key(*key))
                .map(|(key, &range)| (key.clone(), range)).collect(),
            closed_sources: self.closed_logs.iter().filter(|key| sources.contains_key(*key)).cloned().collect(),
            subplots: self.plot_mode_subplot,
            hold: self.hold_curves,
            show_page: show_page && self.tab == ToolsTab::LogGroups,
        })
    }

    pub(crate) fn restore_project_logs(&mut self, controls: Option<&HostLogControls>, snapshot: &Snapshot) {
        *self = Self::default();
        let Some(controls) = controls else { return; };
        self.plot_mode_subplot = controls.subplots;
        self.hold_curves = controls.hold && !controls.subplots;
        let sources = &snapshot.workspace.log_sources;
        self.closed_logs.extend(controls.closed_sources.iter().filter(|key| sources.contains_key(*key)).cloned());
        self.log_ranges.extend(controls.ranges.iter().filter_map(|(key, &(start, end))| {
            let rows = sources.get(key)?.rows;
            Some((key.clone(), (start.clamp(1, rows), end.map(|end| end.clamp(1, rows)))))
        }));
        let frequency = host_frequency::files(snapshot);
        let files = host_file_rows(self, snapshot, &frequency);
        let selected: Vec<_> = files.iter().filter(|file| {
            file.log_key.as_ref().is_some_and(|key| controls.selected.contains(key))
        }).map(|file| file.id.clone()).collect();
        if let Some(saved) = &controls.current {
            if let Some((source, file)) = sources.get(&saved.source).zip(
                files.iter().find(|file| file.log_key.as_ref() == Some(&saved.source)),
            ) {
                activate_host_file(self, snapshot, &frequency, Some(file.id.clone()));
                let mut options = saved.options.clone();
                options.start = options.start.clamp(1, source.rows);
                options.end = options.end.map(|end| end.clamp(1, source.rows));
                options.normalize_range(source.rows);
                options.group = options.group.min(source.groups.len().saturating_sub(1));
                if let Some(group) = source.groups.get(options.group) {
                    options.channels.retain(|channel| group.indices.contains(channel));
                    self.preferred_log_group = Some(group.name.clone());
                    self.log_labels = group.indices.iter().zip(&group.labels)
                        .filter(|(channel, _)| options.channels.contains(channel))
                        .map(|(_, label)| label.clone()).collect();
                }
                self.log_channels = TargetSelection::default();
                self.log_channels.replace(options.channels.clone());
                self.log_opts = options;
                reset_log_range_text(self, source.rows);
                self.tab = ToolsTab::LogGroups;
            }
        }
        self.host_files.replace(selected);
        if let Some(current) = self.current_host_file.clone() {
            self.host_files.focus_row(current);
        }
        if controls.show_page { self.tab = ToolsTab::LogGroups; }
        sync_log_plot(self, snapshot);
    }

    fn remember_host_paths(&mut self, paths: &[PathBuf]) {
        if let Some(parent) = paths.last().and_then(|path| path.parent()) {
            self.last_host_directory = Some(parent.to_owned());
        }
    }

    fn export_current(
        &mut self, snapshot: &Snapshot, dark: bool, status: &mut Option<String>,
        select: impl FnOnce(&Path) -> Option<PathBuf>,
    ) {
        let suggestion = self.last_host_directory.as_deref().unwrap_or_else(|| Path::new(""))
            .join("vibration_plot.csv");
        let Some(path) = select(&suggestion) else {
            return;
        };
        let view = log_display_snapshot(snapshot, self.log_revision);
        let result = vna_formats::session::atomic_write(&path, |file| match self.tab {
            ToolsTab::LogGroups => self.log_panel.write_csv(&view, PlotSlot::Upper, &[], dark, file),
            ToolsTab::TableImport => self.frequency.panel.write_host_frequency_csv(file, dark),
        });
        *status = Some(match result {
            Ok(()) => format!("已导出 {}", path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()),
            Err(error) => format!("导出失败：{error}"),
        });
    }
}

fn log_display_snapshot(snapshot: &Snapshot, revision: u64) -> Snapshot {
    let mut plot_view = Snapshot::default();
    plot_view.revision = revision;
    plot_view.workspace = Arc::clone(&snapshot.workspace);
    plot_view.log_page = snapshot.log_page.clone();
    plot_view
}

fn ordered_log_keys(state: &ToolsViewState, snapshot: &Snapshot) -> Vec<String> {
    let mut keys = Vec::new();
    for entry in &snapshot.tables {
        let source = entry.imported.0.curves.first().and_then(|curve| {
            curve.provenance.metadata.get("log_source")?.as_str()
        });
        if let Some(key) = source {
            if snapshot.workspace.log_sources.contains_key(key) && !state.closed_logs.contains(key)
                && !keys.iter().any(|existing| existing == key)
            {
                keys.push(key.to_owned());
            }
        }
    }
    for key in snapshot.workspace.log_sources.keys() {
        if !state.closed_logs.contains(key) && !keys.contains(key) {
            keys.push(key.clone());
        }
    }
    keys
}

fn host_file_rows<'a>(
    state: &mut ToolsViewState, snapshot: &'a Snapshot, frequency_files: &[host_frequency::File<'a>],
) -> Vec<HostFile<'a>> {
    let mut files: Vec<_> = frequency_files.iter().filter(|file| state.frequency.is_open(file.id))
        .map(|file| HostFile { id: HostFileId::Frequency(file.id), path: file.path,
            log_key: file.log_key.map(str::to_owned) })
        .chain(ordered_log_keys(state, snapshot).into_iter().filter(|key|
            !frequency_files.iter().any(|file| file.log_key == Some(key.as_str()))).map(|key| {
            let path = Path::new(&snapshot.workspace.log_sources[&key].file_name);
            HostFile { id: HostFileId::Log(key.clone()), path, log_key: Some(key) }
        })).collect();
    files.sort_by_key(|file| {
        if let Some(index) = state.host_file_order.iter().position(|id| *id == file.id) {
            return (false, index);
        }
        (true, snapshot.load_report.as_ref().and_then(|report| report.outcomes.iter()
            .position(|outcome| outcome.path == file.path)).unwrap_or(usize::MAX))
    });
    if !snapshot.busy || !snapshot.load_report.as_ref().is_some_and(|report| !report.finished) {
        state.host_file_order = files.iter().map(|file| file.id.clone()).collect();
    }
    state.host_files.retain(&state.host_file_order);
    files
}

fn activate_host_file(
    state: &mut ToolsViewState, snapshot: &Snapshot, frequency_files: &[host_frequency::File<'_>],
    current: Option<HostFileId>,
) {
    if state.current_host_file == current { return; }
    match &current {
        Some(HostFileId::Frequency(id)) => {
            let file = frequency_files.iter().find(|file| file.id == *id);
            state.frequency.activate(file);
            if let Some(key) = file.and_then(|file| file.log_key)
                .filter(|key| snapshot.workspace.log_sources.contains_key(*key))
            {
                activate_log(state, snapshot, key);
            } else {
                commit_log_range(state, snapshot);
                if !state.selected_log_key.is_empty() {
                    state.log_ranges.insert(state.selected_log_key.clone(), (state.log_opts.start, state.log_opts.end));
                }
                state.selected_log_key.clear();
            }
            state.tab = ToolsTab::TableImport;
            state.import_path = None;
        }
        Some(HostFileId::Log(key)) => {
            activate_log(state, snapshot, key);
            state.frequency.activate(None);
            state.tab = ToolsTab::LogGroups;
        }
        None => {
            state.frequency.activate(None);
            state.selected_log_key.clear();
            state.log_needs_replot = false;
        }
    }
    state.current_host_file = current;
    if state.selected_log_key.is_empty() {
        state.log_range_text = ["1".into(), "1".into()];
        state.log_range_edited = false;
    }
}

fn selected_host_files<'a, 'path>(
    state: &ToolsViewState, files: &'a [HostFile<'path>],
) -> Vec<&'a HostFile<'path>> {
    let selected = state.host_files.selected();
    files.iter().filter(|file| {
        if selected.is_empty() { state.current_host_file.as_ref() == Some(&file.id) }
        else { selected.contains(&file.id) }
    }).collect()
}

fn close_host_files(
    state: &mut ToolsViewState, files: &[HostFile<'_>], frequency_files: &[host_frequency::File<'_>],
    snapshot: &Snapshot, runtime: &Runtime, clear_plot: bool,
) {
    let mut frequencies = Vec::new();
    for file in files {
        match &file.id {
            HostFileId::Frequency(id) => frequencies.push(*id),
            HostFileId::Log(key) => {
                state.closed_logs.insert(key.clone());
            }
        }
        if let Some(key) = &file.log_key {
            state.log_ranges.remove(key);
            if state.selected_log_key == *key {
                state.selected_log_key.clear();
                state.log_range_edited = false;
            }
        }
    }
    state.frequency.close(frequency_files, &frequencies);
    let tables = snapshot.tables.iter().filter(|entry| {
        clear_plot || frequencies.contains(&host_frequency::FileId::Table(entry.id)) ||
            entry.imported.0.curves.first().and_then(|curve| curve.provenance.metadata.get("log_source")?.as_str())
                .is_some_and(|key| files.iter().any(|file| matches!(&file.id, HostFileId::Log(selected) if selected == key)))
    }).map(|entry| entry.id).collect();
    let datasets = snapshot.datasets.iter().filter(|entry|
        clear_plot || frequencies.contains(&host_frequency::FileId::Dataset(entry.id)))
        .map(|entry| entry.id).collect();
    runtime.request(Request::CloseHostFiles { tables, datasets, clear_plot });
}

fn log_group_options(source: &logs::Source, group_name: Option<&str>, labels: &[String]) -> (usize, Vec<usize>) {
    let group = group_name.and_then(|name| source.groups.iter().position(|group| group.name == name)).unwrap_or(0);
    let indices = source.groups.get(group).map_or_else(Vec::new, |group| {
        crate::host_log_selection::matching_channels(&group.labels, labels)
            .into_iter().map(|row| group.indices[row]).collect()
    });
    (group, indices)
}

fn activate_log(state: &mut ToolsViewState, snapshot: &Snapshot, key: &str) {
    if state.selected_log_key == key { return; }
    commit_log_range(state, snapshot);
    if !state.selected_log_key.is_empty() {
        state.log_ranges.insert(state.selected_log_key.clone(), (state.log_opts.start, state.log_opts.end));
    }
    let source = &snapshot.workspace.log_sources[key];
    let (group, channels) = log_group_options(source, state.preferred_log_group.as_deref(), &state.log_labels);
    let (start, end) = state.log_ranges.get(key).copied().unwrap_or((1, None));
    state.log_channels = TargetSelection::default();
    state.log_channels.replace(channels.clone());
    state.log_opts = logs::Options { group, channels, start, end, demean: state.log_opts.demean };
    state.selected_log_key = key.to_owned();
    reset_log_range_text(state, source.rows);
}

fn reset_log_range_text(state: &mut ToolsViewState, rows: usize) {
    state.log_range_text = [
        state.log_opts.start.to_string(),
        state.log_opts.end.unwrap_or(rows).to_string(),
    ];
    state.log_range_edited = false;
}

fn commit_log_range(state: &mut ToolsViewState, snapshot: &Snapshot) {
    if !state.log_range_edited { return; }
    let Some(source) = snapshot.workspace.log_sources.get(&state.selected_log_key) else { return; };
    let [start, end] = &state.log_range_text;
    let (start, end) = crate::host_log_selection::sample_range(start, end, source.rows);
    let changed = state.log_opts.start != start || state.log_opts.end.unwrap_or(source.rows) != end;
    if changed {
        state.log_opts.start = start;
        state.log_opts.end = Some(end);
    }
    state.log_needs_replot |= changed;
    reset_log_range_text(state, source.rows);
}

fn request_log_plot(
    state: &mut ToolsViewState, snapshot: &Snapshot, files: &[HostFile<'_>], runtime: &Runtime, force: bool,
) {
    if !(force || state.log_needs_replot) || state.tab != ToolsTab::LogGroups || snapshot.busy {
        return;
    }
    let group = snapshot.workspace.log_sources.get(&state.selected_log_key).and_then(|source| {
        state.log_opts.normalize_range(source.rows);
        source.groups.get(state.log_opts.group)
    });
    let group_name = group.map(|group| group.name.as_str()).or(state.preferred_log_group.as_deref());
    let labels: Vec<_> = group.into_iter().flat_map(|group| group.indices.iter().zip(&group.labels))
        .filter(|(index, _)| state.log_opts.channels.contains(index))
        .map(|(_, label)| label.clone()).collect();
    let labels = if labels.is_empty() { &state.log_labels } else { &labels };
    let selected = selected_host_files(state, files);
    if selected.is_empty() { return; }
    let names = selected.iter().map(|file| file.name()).collect();
    let selections = selected.iter()
        .filter_map(|file| {
            let key = file.log_key.as_ref()?;
            let source = snapshot.workspace.log_sources.get(key)?;
            let (group, channels) = log_group_options(source, group_name, labels);
            if channels.is_empty() { return None; }
            let (start, end) = if *key == state.selected_log_key {
                (state.log_opts.start, state.log_opts.end)
            } else {
                state.log_ranges.get(key).copied().unwrap_or((1, None))
            };
            Some((key.clone(), logs::Options {
                group, channels, start: start.clamp(1, source.rows),
                end: end.map(|end| end.clamp(1, source.rows)), demean: state.log_opts.demean,
            }))
        }).collect();
    let hold = state.hold_curves && !state.plot_mode_subplot;
    runtime.request(Request::PlotLogPage { selections, files: names, hold });
    state.log_needs_replot = false;
}

fn plot_host_frequency(
    state: &mut ToolsViewState, files: &[HostFile<'_>], frequency_files: &[host_frequency::File<'_>],
    p: Palette, status: &mut Option<String>,
) {
    let selection = selected_host_files(state, files);
    let names: Vec<_> = selection.iter().map(|file| file.name()).collect();
    let frequencies: Vec<_> = selection.iter().filter_map(|file| match file.id {
        HostFileId::Frequency(id) => Some(id),
        HostFileId::Log(_) => None,
    }).collect();
    if let Err(error) = state.frequency.plot(
        frequency_files, &frequencies, &names, state.hold_curves, state.plot_mode_subplot, p,
    ) {
        *status = Some(error.to_string());
    }
    state.frequency.pending = false;
}

fn handle_host_list_keys<T: Clone + Eq>(
    ui: &mut egui::Ui, focus: egui::Id, ordered: &[T], selection: &mut TargetSelection<T>,
) -> bool {
    selection.focus(ordered);
    ui.memory_mut(|memory| memory.set_focus_lock_filter(focus, egui::EventFilter {
        vertical_arrows: true, ..Default::default()
    }));
    let stride = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
    let page = ((ui.clip_rect().height() / stride) as usize).saturating_sub(1).max(1);
    let mut changed = false;
    ui.input_mut(|input| input.events.retain(|event| {
        let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { return true };
        if modifiers.alt { return true; }
        let action = match key {
            egui::Key::ArrowUp => TargetKey::Up,
            egui::Key::ArrowDown => TargetKey::Down,
            egui::Key::Home => TargetKey::Home,
            egui::Key::End => TargetKey::End,
            egui::Key::PageUp => TargetKey::PageUp,
            egui::Key::PageDown => TargetKey::PageDown,
            egui::Key::Space => TargetKey::Space,
            egui::Key::A if modifiers.command && !modifiers.shift => TargetKey::All,
            _ => return true,
        };
        changed |= selection.key(ordered, action, page, modifiers.command, modifiers.shift);
        false
    }));
    changed
}

pub(crate) fn render_host_channel_list<T: Clone + Eq>(
    ui: &mut egui::Ui, id: &'static str, ordered: &[T], labels: &[String],
    selection: &mut TargetSelection<T>,
) -> bool {
    if ordered.is_empty() {
        return false;
    }
    let focus = ui.make_persistent_id(id);
    ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
    let focused = ui.memory(|memory| memory.has_focus(focus));
    let before = selection.current_index(ordered);
    let mut changed = focused && handle_host_list_keys(ui, focus, ordered, selection);
    for (index, (item, label)) in ordered.iter().zip(labels).enumerate() {
        let response = ui.selectable_label(selection.selected().contains(item), label);
        if index + 1 < ordered.len() {
            ui.painter().hline(
                ui.available_rect_before_wrap().x_range(),
                response.rect.bottom() + ui.spacing().item_spacing.y * 0.5,
                egui::Stroke::new(0.75, ui.visuals().widgets.noninteractive.bg_stroke.color),
            );
        }
        if response.clicked() {
            ui.memory_mut(|memory| memory.request_focus(focus));
            let modifiers = ui.input(|input| input.modifiers);
            changed |= selection.click(ordered, index, modifiers.command, modifiers.shift);
        }
        if focused && selection.current_id() == Some(item) {
            ui.painter().rect_stroke(response.rect.shrink(1.), 0., ui.visuals().selection.stroke);
            if before != Some(index) {
                response.scroll_to_me(None);
            }
        }
    }
    changed
}

fn render_host_file_list(
    ui: &mut egui::Ui, state: &mut ToolsViewState, files: &[HostFile<'_>], enabled: bool,
) -> bool {
    let focus = ui.make_persistent_id("host-file-list");
    ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
    let focused = enabled && ui.memory(|memory| memory.has_focus(focus));
    let before = state.host_files.current_index(&state.host_file_order);
    let mut changed = focused && handle_host_list_keys(
        ui, focus, &state.host_file_order, &mut state.host_files,
    );
    let current = state.host_files.current_index(&state.host_file_order);
    for (index, file) in files.iter().enumerate() {
        let selected = state.host_files.selected().contains(&file.id);
        let sense = if enabled { egui::Sense { focusable: false, ..egui::Sense::click() } }
            else { egui::Sense::hover() };
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2(ui.available_width(), ui.spacing().interact_size.y), sense,
        );
        let visual = ui.style().interact_selectable(&response, selected);
        if selected || response.hovered() {
            ui.painter().rect(rect, visual.rounding, visual.weak_bg_fill, visual.bg_stroke);
        } else if index % 2 != 0 {
            ui.painter().rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
        }
        if index + 1 < files.len() {
            ui.painter().hline(
                rect.x_range(),
                rect.bottom() + ui.spacing().item_spacing.y * 0.5,
                egui::Stroke::new(0.75, ui.visuals().widgets.noninteractive.bg_stroke.color),
            );
        }
        let padding = ui.spacing().button_padding.x;
        let mut text = egui::text::LayoutJob::simple(
            file.name(), egui::TextStyle::Button.resolve(ui.style()), visual.text_color(),
            (rect.width() - 2. * padding).max(0.),
        );
        text.wrap.max_rows = 1;
        text.wrap.break_anywhere = true;
        let text = ui.fonts(|fonts| fonts.layout_job(text));
        ui.painter().galley(rect.left_center() + egui::vec2(padding, -text.size().y / 2.), text, visual.text_color());
        let response = response.on_hover_text(file.path.display().to_string());
        if response.clicked() {
            ui.memory_mut(|memory| memory.request_focus(focus));
            ui.ctx().request_repaint();
            let modifiers = ui.input(|input| input.modifiers);
            if let Some(row) = state.host_file_order.iter().position(|id| *id == file.id) {
                changed |= state.host_files.click(&state.host_file_order, row, modifiers.command, modifiers.shift);
            }
        }
        if focused && state.host_files.current_id() == Some(&file.id) {
            ui.painter().rect_stroke(rect.shrink(1.), 0., ui.visuals().selection.stroke);
            if current == Some(index) && current != before {
                response.scroll_to_me(None);
            }
        }
    }
    if files.is_empty() {
        ui.allocate_space(egui::vec2(ui.available_width(), 72.0));
    }
    changed || state.host_files.current_id() != state.current_host_file.as_ref()
}

fn sync_log_plot(state: &mut ToolsViewState, snapshot: &Snapshot) {
    let current = snapshot.log_page.as_ref().map(Arc::downgrade);
    let changed = match (&state.rendered_log, &current) {
        (Some(previous), Some(current)) => !previous.ptr_eq(current),
        (None, None) => false,
        _ => true,
    };
    if changed || state.log_panel.log_subplots != state.plot_mode_subplot {
        let _ = state.log_panel.before_replot(false, false);
        state.log_panel.cleared = false;
        state.log_panel.reset_curve_view();
        state.log_panel.log_subplots = state.plot_mode_subplot;
        if let Some(plot) = &snapshot.log_page {
            let source = match plot.files.as_slice() {
                [name] => name.clone(),
                files => format!("{} 个文件", files.len()),
            };
            state.log_panel.labels.title = Some(format!("日志 / 传感器 - {source}"));
        } else if state.rendered_log.is_some() {
            state.log_panel.labels.title = Some(String::new());
        }
        state.rendered_log = current;
        state.log_revision = state.log_revision.wrapping_add(1);
    }
}

pub fn render_tools_page(
    ui: &mut egui::Ui,
    state: &mut ToolsViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    let frequency_files = host_frequency::files(snapshot);
    state.frequency.sync(&frequency_files);
    state.closed_logs.retain(|key| snapshot.workspace.log_sources.contains_key(key));
    let mut files = host_file_rows(state, snapshot, &frequency_files);
    if !snapshot.busy && !state.current_host_file.as_ref().is_some_and(|id| state.host_file_order.contains(id)) {
        let selected = files.first().map(|file| file.id.clone());
        activate_host_file(state, snapshot, &frequency_files, selected.clone());
        if let Some(id) = selected {
            state.host_files.focus_row(id.clone());
            state.host_files.replace(vec![id]);
        }
    }
    sync_log_plot(state, snapshot);

    let total_w = ui.available_width();

    ui.scope(|ui| {
        let max_controls = (total_w - 234.).clamp(260., 520.);
        let left_w = state.vibration_controls_width.clamp(260., max_controls);
        let log_before = (state.tab, state.selected_log_key.clone(), state.log_opts.clone(), state.plot_mode_subplot);
        let col_h = ui.available_height();
        let mut plot_clicked = false;
        let mut file_selection_changed = false;
        ui.horizontal_top(|ui| {
            let spacing = ui.spacing().item_spacing;
            ui.spacing_mut().item_spacing.x = 3.0;
            // Left column: 1. 数据 / 2. 分析设置 / 3. 操作 (matches py_vi_p3.png)
            ui.allocate_ui_with_layout(egui::vec2(left_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing = spacing;
                const ACTIONS_HEIGHT: f32 = 110.;
                egui::ScrollArea::vertical().id_source("vib_left_scroll")
                    .max_height((col_h - ACTIONS_HEIGHT).max(160.)).auto_shrink([false, false]).show_viewport(ui, |ui, viewport| {
                    let settings_bottom = ui.next_widget_position().y + viewport.height();
                    theme::group_label_above(ui, "1. 数据", p);
                    theme::group_box_frame(p).show(ui, |ui| {
                        ui.columns(3, |cols| {
                            let size = egui::vec2(cols[0].available_width(), 24.);
                            let load = theme::centered_button(&mut cols[0], size, !snapshot.busy,
                                egui::Button::new(egui::RichText::new("加载文件").color(egui::Color32::WHITE).strong()).fill(p.accent));
                            let file_types = &[("表格与 SDM", "*.csv;*.txt;*.dat;*.xlsx;*.xls;*.xlsb;*.ods;*.sdm;*.rpt;*.para"), ("所有文件 (*.*)", "*.*")];
                            if load.clicked() {
                                let paths = dialogs::open_files_in(
                                    "加载上位机数据文件", file_types, true, state.last_host_directory.as_deref(),
                                );
                                if !paths.is_empty() {
                                    state.remember_host_paths(&paths);
                                    state.import_path = None;
                                    state.closed_logs.retain(|key| snapshot.workspace.log_sources.get(key).is_some_and(|source| {
                                        !paths.iter().any(|path| path.to_string_lossy().eq_ignore_ascii_case(&source.file_name))
                                    }));
                                    runtime.request(Request::LoadHostFiles { paths });
                                }
                            }
                            load.context_menu(|ui| {
                                if ui.button("表格导入设置…").clicked() {
                                    ui.close_menu();
                                    let Some(path) = dialogs::open_file("选择表格或 SDM 文件", file_types) else { return; };
                                    state.import_path = Some(path.clone());
                                    state.import_opts = ImportOptions::default();
                                    state.tab = ToolsTab::TableImport;
                                    runtime.request(Request::InspectImport { path, sheet: None });
                                }
                            });
                            let can_delete = !state.host_files.selected().is_empty() && !snapshot.busy;
                            if theme::centered_button(&mut cols[1], size, can_delete,
                                egui::Button::new(egui::RichText::new("删除").color(egui::Color32::WHITE).strong()).fill(p.danger)).clicked() {
                                let selected = selected_host_files(state, &files);
                                let count = selected.len();
                                state.host_files.remove_selected(&mut state.host_file_order);
                                let remaining = state.host_files.current_id().cloned();
                                let selected: Vec<_> = selected.into_iter().cloned().collect();
                                close_host_files(state, &selected, &frequency_files, snapshot, runtime, false);
                                files = host_file_rows(state, snapshot, &frequency_files);
                                activate_host_file(state, snapshot, &frequency_files, remaining);
                                state.frequency.pending = !files.is_empty();
                                if files.is_empty() {
                                    state.frequency.panel.close_detached();
                                    state.frequency.clear_plot();
                                    state.log_panel.close_detached();
                                }
                                file_selection_changed = !files.is_empty();
                                *status_toast = Some(format!("已删除上位机数据文件：{count} 个"));
                            }
                            if theme::centered_button(&mut cols[2], size, !snapshot.busy, egui::Button::new("清空全部")).clicked() {
                                close_host_files(state, &files, &frequency_files, snapshot, runtime, true);
                                files.clear();
                                state.host_file_order.clear();
                                state.frequency.panel.close_detached();
                                state.frequency.clear();
                                state.log_panel.close_detached();
                                state.log_panel.clear_curves();
                                state.log_panel.labels.title = Some(String::new());
                                state.log_ranges.clear();
                                state.log_labels.clear();
                                state.log_channels = TargetSelection::default();
                                state.preferred_log_group = None;
                                state.host_files = TargetSelection::default();
                                activate_host_file(state, snapshot, &frequency_files, None);
                                *status_toast = Some("上位机数据分析已清空".into());
                            }
                        });
                        ui.add_space(4.0);
                        theme::white_list_frame(p).show(ui, |ui| {
                            egui::ScrollArea::vertical().id_source("vib_file_list").max_height(100.0).auto_shrink([false, false]).show(ui, |ui| {
                                if render_host_file_list(ui, state, &files, !snapshot.busy) {
                                    let current = state.host_files.current_id().cloned();
                                    if current.is_some() {
                                        activate_host_file(state, snapshot, &frequency_files, current);
                                        file_selection_changed = true;
                                        state.frequency.pending |= state.tab == ToolsTab::TableImport;
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(5.0);
                    theme::group_label_above(ui, "2. 分析设置", p);
                    let settings_frame = theme::group_box_frame(p);
                    let bottom_margin = settings_frame.inner_margin.bottom;
                    settings_frame.show(ui, |ui| {
                        let field_width = (ui.available_width() - 67.).max(96.);
                        egui::Grid::new("vib_settings_grid").spacing([6.0, 4.0]).show(ui, |ui| {
                            theme::gray_cell_label(ui, "绘图模式", p);
                            egui::ComboBox::from_id_source("vib_plot_mode")
                                .width(field_width)
                                .selected_text(if state.plot_mode_subplot { "子图" } else { "叠加" })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut state.plot_mode_subplot, false, "叠加");
                                    ui.selectable_value(&mut state.plot_mode_subplot, true, "子图");
                                });
                            ui.end_row();
                        });
                        ui.add_space(3.0);
                        theme::gray_cell_label(ui, "频响曲线", p);
                        theme::white_list_frame(p).show(ui, |ui| {
                            egui::ScrollArea::vertical().id_source("vib_frf_list").max_height(88.0).auto_shrink([false, false]).show(ui, |ui| {
                                if state.frequency.active.is_some() {
                                    state.frequency.render_channels(ui);
                                } else {
                                    ui.allocate_space(egui::vec2(ui.available_width(), 64.0));
                                }
                            });
                        });
                        ui.add_space(3.0);
                        ui.horizontal(|ui| {
                            theme::gray_cell_label(ui, "日志分组", p);
                            let cur_group = snapshot.workspace.log_sources.get(&state.selected_log_key)
                                .and_then(|s| s.groups.get(state.log_opts.group))
                                .map_or("未选择", |g| g.name.as_str());
                            egui::ComboBox::from_id_source("vib_log_grp").width(field_width).selected_text(cur_group).show_ui(ui, |ui| {
                                if let Some(src) = snapshot.workspace.log_sources.get(&state.selected_log_key) {
                                    for (idx, g) in src.groups.iter().enumerate() {
                                        if ui.selectable_value(&mut state.log_opts.group, idx, &g.name).changed() {
                                            state.log_opts.channels.clone_from(&g.indices);
                                            state.log_channels = TargetSelection::default();
                                            state.log_channels.replace(g.indices.clone());
                                            state.log_labels.clear();
                                            state.preferred_log_group = Some(g.name.clone());
                                        }
                                    }
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            theme::gray_cell_label(ui, "样本范围", p);
                            let source = snapshot.workspace.log_sources.get(&state.selected_log_key);
                            let end_hint = source.map_or(1, |source| source.rows).to_string();
                            let mut submit = false;
                            for (index, (id, hint)) in [(LOG_START_INPUT, "1"), (LOG_END_INPUT, &end_hint)].into_iter().enumerate() {
                                if index == 1 { ui.label("至"); }
                                let edit = egui::TextEdit::singleline(&mut state.log_range_text[index])
                                    .id(egui::Id::new(id)).desired_width((field_width - 34.) / 2.)
                                    .char_limit(10).hint_text(hint);
                                let response = ui.add_enabled(source.is_some(), edit);
                                state.log_range_edited |= response.changed();
                                submit |= response.lost_focus();
                            }
                            if submit { commit_log_range(state, snapshot); }
                        });
                        theme::gray_cell_label(ui, "日志通道", p);
                        let list_frame = theme::white_list_frame(p);
                        let list_bottom_margin = list_frame.inner_margin.bottom;
                        list_frame.show(ui, |ui| {
                            let height = if state.tab == ToolsTab::LogGroups {
                                (settings_bottom - ui.next_widget_position().y - bottom_margin - list_bottom_margin - 2.).max(88.)
                            } else {
                                88.
                            };
                            egui::ScrollArea::vertical().id_source("vib_log_ch_list").max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                                if let Some(src) = snapshot.workspace.log_sources.get(&state.selected_log_key) {
                                    if let Some(group) = src.groups.get(state.log_opts.group) {
                                        if render_host_channel_list(ui, "host-log-channels", &group.indices,
                                            &group.labels, &mut state.log_channels)
                                        {
                                            state.log_opts.channels = state.log_channels.selected().to_vec();
                                            state.log_labels = group.indices.iter().zip(&group.labels)
                                                .filter(|(idx, _)| state.log_opts.channels.contains(idx))
                                                .map(|(_, label)| label.clone()).collect();
                                        }
                                    }
                                }
                            });
                        });
                    });

                });
                ui.add_space(5.0);
                theme::group_label_above(ui, "3. 操作", p);
                theme::group_box_frame(p).show(ui, |ui| {
                    ui.columns(2, |cols| {
                        let log_tab = state.tab == ToolsTab::LogGroups;
                        let frequency_tab = state.tab == ToolsTab::TableImport && state.import_path.is_none();
                        let can_plot = !snapshot.busy && state.current_host_file.is_some() && (log_tab || frequency_tab);
                        let plot_size = egui::vec2(cols[0].available_width(), 24.);
                        let plot_button = egui::Button::new(egui::RichText::new("绘图").color(egui::Color32::WHITE).strong()).fill(p.accent);
                        plot_clicked = theme::centered_button(&mut cols[0], plot_size, can_plot, plot_button).clicked();
                        let has_data = if log_tab { snapshot.log_page.as_ref().is_some_and(|plot| !plot.curves.is_empty()) }
                            else { frequency_tab && state.frequency.panel.foundation_has_data() };
                        let export_size = egui::vec2(cols[1].available_width(), 24.);
                        let export_button = egui::Button::new("导出当前数据");
                        if theme::centered_button(&mut cols[1], export_size, has_data && !snapshot.busy, export_button).clicked() {
                            state.export_current(snapshot, p.dark, status_toast, |suggestion| {
                                dialogs::save_file_at("导出当前上位机数据图", suggestion, "csv", dialogs::CSV_FILTERS)
                            });
                        }
                    });
                    ui.add_space(4.0);
                    ui.columns(2, |cols| {
                        let label = if state.log_opts.demean { "去均值:开" } else { "去均值:关" };
                        if cols[0].add_sized([cols[0].available_width(), 24.0],
                            egui::Button::new(label).selected(state.log_opts.demean)).clicked() {
                            state.log_opts.demean = !state.log_opts.demean;
                        }
                        if state.plot_mode_subplot {
                            state.hold_curves = false;
                        }
                        let size = egui::vec2(cols[1].available_width(), 24.);
                        let label = if state.hold_curves { "保持曲线:开" } else { "保持曲线:关" };
                        let hold = egui::Button::new(label).selected(state.hold_curves);
                        if theme::centered_button(&mut cols[1], size, !state.plot_mode_subplot, hold).clicked() {
                            state.hold_curves = !state.hold_curves;
                        }
                    });
                });
            });
            let (splitter, drag) = ui.allocate_exact_size(egui::vec2(6., col_h), egui::Sense::drag());
            let drag = drag.on_hover_and_drag_cursor(egui::CursorIcon::ResizeHorizontal);
            if drag.dragged() {
                let delta = ui.input(|input| input.pointer.delta().x);
                state.vibration_controls_width = (left_w + delta).clamp(260., max_controls);
            }
            ui.painter().vline(splitter.center().x, splitter.y_range(),
                egui::Stroke::new(1., if drag.hovered() || drag.dragged() { p.accent } else { p.subtle_border }));
            let right_w = ui.available_width().max(200.0);
            ui.allocate_ui_with_layout(egui::vec2(right_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(spacing.x, 3.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    ui.spacing_mut().interact_size.y = 22.0;
                    state.tab = theme::tab_group(ui, state.tab, [
                        (ToolsTab::TableImport, "频响分析"), (ToolsTab::LogGroups, "日志 / 传感器"),
                    ], p);
                    if state.tab == ToolsTab::TableImport && state.tab != log_before.0 {
                        state.import_path = None;
                    }
                });
                let plot_h = ui.available_height().max(1.0);
                match state.tab {
                    ToolsTab::TableImport => {
                        if state.import_path.is_some() && snapshot.import_preview.is_some() {
                            egui::ScrollArea::vertical().id_source("vib_import_scroll").show(ui, |ui| {
                                render_table_import(ui, state, snapshot, runtime, p, status_toast);
                            });
                        } else {
                            if !snapshot.busy && (plot_clicked || state.frequency.pending
                                || state.tab != log_before.0 || state.plot_mode_subplot != log_before.3)
                            {
                                plot_host_frequency(state, &files, &frequency_files, p, status_toast);
                            }
                            state.frequency.panel.render_diagnostic_plot(ui, p, plot_h, status_toast);
                        }
                    }
                    ToolsTab::LogGroups => {
                        sync_log_plot(state, snapshot);
                        let view = log_display_snapshot(snapshot, state.log_revision);
                        state.log_panel.render_log_page_plot(ui, &view, p, plot_h, status_toast);
                    }
                }
            });
        });
        if state.tab == ToolsTab::LogGroups && state.current_host_file.is_some() && (file_selection_changed || state.tab != log_before.0
            || state.selected_log_key != log_before.1 || state.log_opts != log_before.2
            || state.plot_mode_subplot != log_before.3)
        {
            state.log_needs_replot = true;
        }
        if plot_clicked && state.tab == ToolsTab::LogGroups {
            commit_log_range(state, snapshot);
        }
        if !state.log_range_edited {
            request_log_plot(state, snapshot, &files, runtime, plot_clicked);
        }
    });
}

fn render_table_import(
    ui: &mut egui::Ui,
    state: &mut ToolsViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    theme::card_frame(p).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!snapshot.busy, egui::Button::new("选择表格或 SDM 文件")).clicked() {
                if let Some(path) = dialogs::open_file(
                    "选择表格/Excel/SDM 文件",
                    &[
                        ("表格与 SDM", "*.csv;*.txt;*.dat;*.xlsx;*.xls;*.xlsb;*.ods;*.sdm;*.rpt;*.para"),
                        ("所有文件 (*.*)", "*.*"),
                    ],
                ) {
                    state.import_path = Some(path.clone());
                    state.import_opts = ImportOptions::default();
                    runtime.request(Request::InspectImport { path, sheet: None });
                }
            }
            let export = snapshot.imported.as_ref().map_or_else(
                || "导出已导入的表格".into(),
                |current| format!("导出已导入的表格 · {}", current.table.name),
            );
            if ui.add_enabled(snapshot.imported.is_some() && !snapshot.busy, egui::Button::new(export)).clicked() {
                if let Some(path) = dialogs::save_file("导出 Excel 表格", "exported_table.xlsx", "xlsx", &[("Excel (*.xlsx)", "*.xlsx")]) {
                    runtime.request(Request::ExportImportedTable { path });
                }
            }
            if let Some(path) = &state.import_path {
                ui.label(egui::RichText::new(path.display().to_string()).size(11.5).color(p.muted_text));
            }
        });

        ui.add_space(8.0);

        let preview_is_current = state.import_path.is_some() && snapshot.import_preview_source == state.import_path;
        let mut changed_sheet = false;
        if preview_is_current && !snapshot.import_sheets.is_empty() {
            let current = state.import_opts.sheet.as_ref().unwrap_or(&snapshot.import_sheets[0]).clone();
            ui.add_enabled_ui(!snapshot.busy, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("工作表:");
                    let mut selected = None;
                    egui::ComboBox::from_id_source("imp_sheet")
                        .selected_text(&current)
                        .show_ui(ui, |ui| {
                            for sh in &snapshot.import_sheets {
                                if ui.selectable_label(&current == sh, sh).clicked()
                                    && (&current != sh || snapshot.import_preview.is_none()) {
                                    selected = Some(sh.clone());
                                }
                            }
                        });
                    if let Some((sheet, path)) = selected.zip(state.import_path.clone()) {
                        changed_sheet = true;
                        state.import_opts.sheet = Some(sheet.clone());
                        state.import_opts.axis_column = None;
                        state.import_opts.infer_axis = true;
                        state.import_opts.value_columns.clear();
                        runtime.request(Request::InspectImport { path, sheet: Some(sheet) });
                    }
                });
            });
        }

        if preview_is_current && snapshot.import_preview.is_none() && !snapshot.busy && !changed_sheet {
            if ui.button("重新读取预览").clicked() {
                if let Some(path) = state.import_path.clone() {
                    runtime.request(Request::InspectImport { path, sheet: state.import_opts.sheet.clone() });
                }
            }
        }

        if let Some(table) = snapshot.import_preview.as_ref().filter(|table| {
            preview_is_current && !changed_sheet
                && state.import_opts.sheet.as_ref().map_or(true, |sheet| &table.name == sheet)
        }) {
            ui.horizontal_wrapped(|ui| {
                ui.label("类型:");
                const KINDS: [(ImportKind, &str); 6] = [
                    (ImportKind::Auto, "自动识别"), (ImportKind::Time, "时域数据"),
                    (ImportKind::Psd, "PSD 功率谱密度"), (ImportKind::Frf, "FRF 传递函数"),
                    (ImportKind::Xy, "普通 XY"), (ImportKind::Log, "传感器日志"),
                ];
                let label = KINDS.iter().find(|(kind, _)| *kind == state.import_opts.kind)
                    .map_or("自动识别", |(_, label)| *label);
                egui::ComboBox::from_id_source("imp_kind")
                    .selected_text(label)
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        for (k, l) in KINDS {
                            ui.selectable_value(&mut state.import_opts.kind, k, l);
                        }
                    });

                ui.label("采样率 Hz:");
                ui.add(egui::DragValue::new(&mut state.import_opts.sample_rate).speed(10.0).clamp_range(0.01..=1e6));
                ui.label("单位:");
                ui.add(egui::TextEdit::singleline(&mut state.import_opts.unit).desired_width(80.0));

                if state.import_opts.kind == ImportKind::Frf {
                    ui.label("FRF 编码:");
                    egui::ComboBox::from_id_source("imp_frf_enc")
                        .selected_text(format!("{:?}", state.import_opts.frf_encoding))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut state.import_opts.frf_encoding, FrfEncoding::RealImag, "实部 / 虚部");
                            ui.selectable_value(&mut state.import_opts.frf_encoding, FrfEncoding::MagnitudePhase, "幅值 / 相位");
                            ui.selectable_value(&mut state.import_opts.frf_encoding, FrfEncoding::DecibelsPhase, "dB / 相位");
                            ui.selectable_value(&mut state.import_opts.frf_encoding, FrfEncoding::MagnitudeOnlyDb, "仅幅值 dB");
                        });
                    ui.checkbox(&mut state.import_opts.phase_degrees, "相位为角度°");
                }
            });

            ui.add_space(6.0);
            render_axis_picker(ui, &mut state.import_opts, table);
            let (_, axis) = external_import::infer_columns(table, &state.import_opts);
            state.import_opts.value_columns.retain(|index| Some(*index) != axis);
            ui.horizontal_wrapped(|ui| {
                ui.strong("选择数据列（空表示全部）:");
                for (idx, header) in table.headers.iter().enumerate() {
                    if Some(idx) == axis { continue; }
                    let mut selected = state.import_opts.value_columns.contains(&idx);
                    if ui.selectable_label(selected, format!("[{idx}] {header}")).clicked() {
                        selected = !selected;
                        if selected {
                            state.import_opts.value_columns.push(idx);
                        } else {
                            state.import_opts.value_columns.retain(|&v| v != idx);
                        }
                    }
                }
            });

            ui.add_space(6.0);
            if let Some(path) = state.import_path.clone() {
                if ui.add_enabled(!snapshot.busy, egui::Button::new("按当前配置导入")).clicked() {
                    runtime.request(Request::Import {
                        path,
                        options: state.import_opts.clone(),
                    });
                    *status_toast = Some("已提交表格导入任务…".into());
                }
            }

            ui.add_space(8.0);
            ui.label(egui::RichText::new(format!("数据预览（共 {} 列 × {} 行，显示前 25 行）", table.headers.len(), table.rows.len())).color(p.muted_text));
            egui::ScrollArea::both().max_width(ui.available_width()).max_height(290.0).show(ui, |ui| {
                egui::Grid::new("imp_preview_table").striped(true).spacing([10.0, 4.0]).show(ui, |ui| {
                    for h in &table.headers {
                        ui.strong(h);
                    }
                    ui.end_row();
                    for row in table.rows.iter().take(25) {
                        for cell in row {
                            let s = match cell {
                                vna_formats::tables::Cell::Number(v) => format!("{v:.6}"),
                                vna_formats::tables::Cell::Text(t) => t.clone(),
                                vna_formats::tables::Cell::Bool(b) => b.to_string(),
                                vna_formats::tables::Cell::DateTime(d) => format!("{d:.3}"),
                                vna_formats::tables::Cell::Empty => String::new(),
                            };
                            ui.label(s);
                        }
                        ui.end_row();
                    }
                });
            });
        }
        render_sdm_sampling(ui, state, snapshot, runtime);
    });
}

fn render_axis_picker(ui: &mut egui::Ui, options: &mut ImportOptions, table: &Table) {
    let sample_index_allowed = external_import::infer_columns(table, options).0 == ImportKind::Time;
    if !sample_index_allowed && options.axis_column.is_none() { options.infer_axis = true; }
    let (_, inferred_axis) = external_import::infer_columns(table, options);
    let label = if let Some(header) = inferred_axis.and_then(|index| table.headers.get(index)) {
        if options.infer_axis { format!("自动 · {header}") } else { header.clone() }
    } else if options.infer_axis { "自动识别".into() }
    else { "按采样率生成".into() };
    let mut selection = (options.axis_column, options.infer_axis);
    ui.horizontal_wrapped(|ui| {
        ui.label("横轴");
        egui::ComboBox::from_id_source("import-axis").selected_text(label).show_ui(ui, |ui| {
            ui.selectable_value(&mut selection, (None, true), "自动识别");
            if sample_index_allowed {
                ui.selectable_value(&mut selection, (None, false), "按采样率生成");
            }
            for (index, header) in table.headers.iter().enumerate() {
                ui.selectable_value(&mut selection, (Some(index), false), header);
            }
        });
    });
    (options.axis_column, options.infer_axis) = selection;
}

fn render_sdm_sampling(ui: &mut egui::Ui, state: &mut ToolsViewState, snapshot: &Snapshot, runtime: &Runtime) {
    let active = snapshot.active_dataset.zip(snapshot.imported.as_ref())
        .and_then(|(id, imported)| Some((id, imported, sdm::automatic_sampling(&imported.table)?)));
    let Some((id, imported, automatic)) = active else {
        state.sdm_source = None;
        state.sdm_draft = None;
        return;
    };
    let source = Arc::downgrade(imported);
    if !state.sdm_source.as_ref().is_some_and(|previous| previous.ptr_eq(&source)) {
        state.sdm_source = Some(source);
        state.sdm_draft = Some(imported.table.metadata.get("sdm_sampling")
            .and_then(|text| serde_json::from_str(text).ok()).unwrap_or(automatic));
    }
    let Some(sampling) = &mut state.sdm_draft else { return };
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong("当前 SDM 采样");
        ui.add(egui::DragValue::new(&mut sampling.sample_frequency_hz).prefix("采样频率 ").suffix(" Hz"));
        ui.add(egui::DragValue::new(&mut sampling.update_rate).prefix("更新倍率 "));
        if ui.button("恢复文件值").clicked() { *sampling = automatic; }
        let rate = sampling.effective_rate();
        if let Ok(rate) = rate.as_ref() { ui.label(format!("实际采样率 {rate:.6} Hz")); }
        if ui.add_enabled(!snapshot.busy && rate.is_ok(), egui::Button::new("应用并重算")).clicked() {
            runtime.request(Request::AdjustSdm { id, sampling: *sampling });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn point(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
        rendered_label(output, label).unwrap_or_else(|| panic!("missing button {label}"))
    }

    fn rendered_label(output: &egui::FullOutput, label: &str) -> Option<egui::Pos2> {
        fn text_position(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == label =>
                    Some(text.pos + text.galley.size() / 2.),
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| text_position(shape, label)),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|shape| text_position(&shape.shape, label))
    }

    #[test]
    #[ignore = "requires VNA_FIELD_LOG and VNA_FIELD_PROJECT"]
    fn field_log_append_renders_and_exports_all_samples() {
        let log_path = PathBuf::from(std::env::var_os("VNA_FIELD_LOG").expect("set VNA_FIELD_LOG"));
        let project_path = PathBuf::from(std::env::var_os("VNA_FIELD_PROJECT").expect("set VNA_FIELD_PROJECT"));
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let wait = |runtime: &Runtime, ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(45);
            loop {
                let view = runtime.snapshot();
                assert!(view.error.is_none(), "{:?}", view.error);
                if !view.busy && ready(&view) { break view; }
                assert!(Instant::now() < deadline, "{}", view.status);
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        runtime.request(Request::Load { path: project_path });
        let saved = wait(&runtime, &|view| view.project_display.is_some());
        let previous = saved.workspace.log_sources.len();
        assert_eq!(previous, 2);
        assert!(saved.log_page.is_some());
        let mut state = ToolsViewState::default();
        state.restore_project_logs(saved.project_display.as_ref().unwrap().host_log_controls.as_ref(), &saved);
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(2.);
        let palette = Palette::of(false);
        let frame = |runtime: &Runtime, state: &mut ToolsViewState, view: &Snapshot, events| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events, ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui|
                    render_tools_page(ui, state, view, runtime, palette, &mut None));
            })
        };
        let click = |runtime: &Runtime, state: &mut ToolsViewState, view: &Snapshot, label| {
            let pos = point(&frame(runtime, state, view, vec![]), label);
            for pressed in [true, false] {
                frame(runtime, state, view, vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                }]);
            }
        };
        let fresh_runtime = Runtime::start(vna_ui::Product::Analysis);
        fresh_runtime.request(Request::LoadHostFiles { paths: vec![log_path.clone()] });
        let loaded = wait(&fresh_runtime, &|view| view.load_report.as_ref().is_some_and(|report| report.finished));
        assert!(loaded.load_report.as_ref().unwrap().outcomes.iter().all(|outcome| outcome.result.is_ok()));
        let mut fresh_state = ToolsViewState::default();
        frame(&fresh_runtime, &mut fresh_state, &loaded, vec![]);
        assert!(fresh_state.tab == ToolsTab::LogGroups);
        assert!(loaded.log_page.is_none());
        click(&fresh_runtime, &mut fresh_state, &loaded, "绘图");
        let fresh = wait(&fresh_runtime, &|view| view.log_page.is_some());
        let curves = &fresh.log_page.as_ref().unwrap().curves;
        assert_eq!(curves.len(), 3);
        assert!(curves.iter().all(|curve| curve.data.name.starts_with("INP")
            && curve.data.data.axis().len() == 63_825));
        println!("field_log_fresh: {} curves, {} samples each, no runtime error",
            curves.len(), curves[0].data.data.axis().len());
        let start = Instant::now();
        runtime.request(Request::LoadHostFiles { paths: vec![log_path.clone()] });
        let appended = wait(&runtime, &|view| view.workspace.log_sources.len() == previous + 1);
        let load_ms = start.elapsed().as_millis();
        let name = log_path.file_name().unwrap().to_str().unwrap();
        let (key, source) = appended.workspace.log_sources.iter().find(|(_, source)| {
            Path::new(&source.file_name).file_name().and_then(|value| value.to_str()) == Some(name)
        }).expect("appended log");
        assert_eq!(source.rows, 63_825);
        let group_index = source.groups.iter().position(|group| group.labels.iter()
            .any(|label| label == "INPXFF(um/s)")).unwrap();
        assert!(!source.raw_time_text[0].is_empty() && !source.raw_time_text[63_824].is_empty());
        click(&runtime, &mut state, &appended, name);
        assert_eq!(&state.selected_log_key, key);
        let selected = wait(&runtime, &|view| view.log_page.as_ref().is_some_and(|plot| {
            plot.curves.iter().any(|curve| curve.selection.0 == *key)
        }));
        let group = &source.groups[group_index];
        let channel = group.indices[group.labels.iter().position(|label| label == "INPXFF(um/s)").unwrap()];
        state.log_opts = logs::Options {
            group: group_index, channels: vec![channel], ..Default::default()
        };
        state.log_channels.replace(vec![channel]);
        state.log_labels = vec!["INPXFF(um/s)".into()];
        state.hold_curves = false;
        state.plot_mode_subplot = false;
        click(&runtime, &mut state, &selected, "绘图");
        let drawn = wait(&runtime, &|view| view.log_page.as_ref().is_some_and(|plot| {
            plot.curves.len() == 1 && plot.curves[0].selection.0 == *key
        }));
        frame(&runtime, &mut state, &drawn, vec![]);
        let total_ms = start.elapsed().as_millis();
        let view = log_display_snapshot(&drawn, state.log_revision);
        let mut csv = Vec::new();
        state.log_panel.write_csv(&view, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let mut csv = csv::Reader::from_reader(csv.as_slice());
        assert_eq!(csv.headers().unwrap().iter().collect::<Vec<_>>(),
            ["INPXFF(um/s)_X", "INPXFF(um/s)_Y"]);
        let rows: Vec<_> = csv.records().collect::<Result<_, _>>().unwrap();
        assert_eq!(rows.len(), 63_825);
        assert_eq!((&rows[0][0], &rows[63_824][0]), ("1", "63825"));
        assert!((rows[63_824][1].parse::<f64>().unwrap() - 1.960345).abs() < 1e-8);
        println!("field_log_append: import {load_ms} ms, import to painted plot {total_ms} ms, {} exported rows", rows.len());
    }

    #[test]
    fn host_page_keeps_the_original_two_tabs_in_a_narrow_window() {
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let snapshot = Snapshot::default();
        for width in [500., 960.] {
            let ctx = egui::Context::default();
            let mut state = ToolsViewState::default();
            let mut frame = |events| {
                ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 600.))),
                    events, ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_tools_page(ui, &mut state, &snapshot, &runtime, Palette::of(false), &mut None);
                    });
                })
            };
            let initial = frame(vec![]);
            let frequency = point(&initial, "频响分析");
            let log = point(&initial, "日志 / 传感器");
            assert!(frequency.x < log.x && log.x < width);
            point(&initial, "频率响应");
            point(&initial, "加载文件");
            point(&initial, "导出当前数据");
            assert!(point(&initial, "去均值:关").y + 12. < 600.);
            frame(vec![egui::Event::PointerMoved(log)]);
            for pressed in [true, false] {
                frame(vec![egui::Event::PointerButton {
                    pos: log, button: egui::PointerButton::Secondary, pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            let after = frame(vec![]);
            assert!(rendered_label(&after, "投送到主图").is_none());
            assert!(rendered_label(&after, "连续记录区间").is_none());
            for pressed in [true, false] {
                frame(vec![egui::Event::PointerButton {
                    pos: log, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
            let selected = frame(vec![]);
            assert!(rendered_label(&selected, "频率响应").is_none());
            assert!(rendered_label(&selected, "Time").is_none());
            drop(frame);
            assert!(state.tab == ToolsTab::LogGroups);
            assert_eq!(state.log_panel.labels.title.as_deref(), Some("日志 / 传感器"));
        }
    }

    #[test]
    fn host_channel_keys_update_the_selected_plot_like_qt() {
        use egui::{Event, Key, Modifiers, PointerButton};

        let fixtures = [
            ("csv", "A_X,A_Y,B_X,B_Y,C_X,C_Y\n1,10,2,20,3,30\n4,40,5,50,6,60\n",
                ["A", "B", "C"]),
            ("dat", "Time SN_PS_H1(um) SN_PS_H2(um) SN_PS_H3(um)\n2026-11-18 09:00:00 1 10 100\n2026-11-18 09:00:01 2 20 200\n",
                ["SN_PS_H1(um)", "SN_PS_H2(um)", "SN_PS_H3(um)"]),
        ];
        let control = Modifiers::CTRL | Modifiers::COMMAND;
        for (extension, text, labels) in fixtures {
            let runtime = Runtime::start(vna_ui::Product::Analysis);
            let path = std::env::temp_dir().join(format!("vna-host-channel-test-{}.{extension}", std::process::id()));
            std::fs::write(&path, text).unwrap();
            runtime.request(Request::LoadHostFiles { paths: vec![path.clone()] });
            let wait = |ready: &dyn Fn(&Snapshot) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(4);
                loop {
                    let view = runtime.snapshot();
                    if !view.busy && ready(&view) { return view; }
                    assert!(Instant::now() < deadline, "{}: {:?}", view.status, view.error);
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let mut view = wait(&|view| view.workspace.log_sources.len() + view.tables.len() > 0);
            let ctx = egui::Context::default();
            let wide = std::env::var_os("VNA_HOST_FILE_WORKFLOW_WIDE").is_some();
            let size = if wide { egui::vec2(1366., 768.) } else { egui::vec2(960., 600.) };
            ctx.set_pixels_per_point(if wide { 2. } else { 1. });
            let mut state = ToolsViewState::default();
            let frame = |state: &mut ToolsViewState, view: &Snapshot, events| {
                ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events, ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_tools_page(ui, state, view, &runtime, Palette::of(false), &mut None);
                    });
                })
            };
            let output = frame(&mut state, &view, vec![]);
            let row = point(&output, labels[2]);
            frame(&mut state, &view, vec![Event::PointerMoved(row)]);
            for pressed in [true, false] {
                frame(&mut state, &view, vec![Event::PointerButton {
                    pos: row, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                }]);
            }
            let mut plot_sequence = Vec::new();
            for (event, expected) in [
                (None, &[2][..]),
                (Some((Key::ArrowUp, Modifiers::SHIFT)), &[1, 2]),
                (Some((Key::ArrowUp, control)), &[1, 2]),
                (Some((Key::Space, control)), &[0, 1, 2]),
                (Some((Key::Home, Modifiers::NONE)), &[0, 1, 2]),
                (Some((Key::End, Modifiers::NONE)), &[2]),
                (Some((Key::A, control)), &[0, 1, 2]),
            ] {
                if let Some((key, modifiers)) = event {
                    frame(&mut state, &view, vec![Event::Key {
                        key, physical_key: None, pressed: true, repeat: false, modifiers,
                    }]);
                }
                let names: Vec<_> = expected.iter().map(|&index| labels[index]).collect();
                if extension == "dat" {
                    assert_eq!(state.log_labels, names);
                    view = wait(&|view| view.log_page.as_ref().is_some_and(|plot| {
                        plot.curves.iter().map(|curve| curve.data.name.as_str()).eq(names.iter().copied())
                    }));
                    plot_sequence.push(view.log_page.as_ref().unwrap().curves.iter()
                        .map(|curve| curve.data.name.clone()).collect::<Vec<_>>());
                } else {
                    let mut exported = Vec::new();
                    state.frequency.panel.write_host_frequency_csv(&mut exported, false).unwrap();
                    let mut csv = csv::Reader::from_reader(exported.as_slice());
                    let expected: Vec<_> = names.iter().flat_map(|name| [format!("{name}_X"), format!("{name}_Y")]).collect();
                    let headers = csv.headers().unwrap();
                    assert_eq!(headers.iter().collect::<Vec<_>>(), expected);
                    plot_sequence.push(headers.iter().step_by(2)
                        .map(|name| name.strip_suffix("_X").unwrap().to_owned()).collect::<Vec<_>>());
                }
            }
            println!("host_channel_keys_{extension}={}", serde_json::to_string(&plot_sequence).unwrap());
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn host_file_workflow_matches_qt() {
        use std::fs;
        use egui::{Event, Key, Modifiers, PointerButton};

        let requested = std::env::var("VNA_HOST_FILE_WORKFLOW_CASE").ok();
        let wide = std::env::var_os("VNA_HOST_FILE_WORKFLOW_WIDE").is_some();
        let size = if wide { egui::vec2(1366., 768.) } else { egui::vec2(960., 600.) };
        let recordings: Vec<serde_json::Value> =
            include_str!("../../../docs/parity-evidence/host-file-workflow/cases.jsonl")
                .lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        for case in (0..20).filter(|case| requested.as_ref().map_or(true, |value| *value == case.to_string())) {
            let log = case >= 10;
            let step = case % 10;
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
            let root = std::env::temp_dir().join(format!("vna-host-file-workflow-{}-{stamp}", std::process::id()));
            let source = root.join("采集");
            fs::create_dir_all(&source).unwrap();
            let export = root.join("导出");
            fs::create_dir(&export).unwrap();
            let paths: Vec<_> = ['a', 'b', 'c'].into_iter().enumerate().map(|(index, name)| {
                let path = source.join(format!("{name}.csv"));
                let first = index + 1;
                let second = index + 4;
                let text = if log { format!("Time,ACC_X,ACC_Y\n0,{first},10\n1,{second},20\n") }
                    else { format!("A_X,A_Y,B_X,B_Y\n1,{first},2,10\n2,{second},4,20\n") };
                fs::write(&path, text).unwrap();
                path
            }).collect();
            let runtime = Runtime::start(vna_ui::Product::Analysis);
            let wait = |revision| {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    let view = runtime.snapshot();
                    if !view.busy && view.revision > revision { break view; }
                    assert!(Instant::now() < deadline, "case {case}: {} {:?}", view.status, view.error);
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let mut state = ToolsViewState::default();
            state.remember_host_paths(&paths);
            runtime.request(Request::LoadHostFiles { paths: paths.clone() });
            wait(0);
            let context = egui::Context::default();
            let frame = |state: &mut ToolsViewState, view: &Snapshot, events, modifiers| {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    events, modifiers, ..Default::default()
                };
                if wide {
                    input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(2.);
                }
                context.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        render_tools_page(ui, state, view, &runtime, Palette::of(false), &mut None);
                    });
                })
            };
            let click = |state: &mut ToolsViewState, label, log_update| {
                let view = runtime.snapshot();
                let initial = frame(state, &view, vec![], Modifiers::NONE);
                let pos = point(&initial, label);
                frame(state, &view, vec![Event::PointerMoved(pos)], Modifiers::NONE);
                for pressed in [true, false] {
                    frame(state, &view, vec![Event::PointerButton {
                        pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
                    }], Modifiers::NONE);
                }
                let updated = if (log && log_update) || matches!(label, "删除" | "清空全部") {
                    wait(view.revision)
                } else {
                    runtime.snapshot()
                };
                frame(state, &updated, vec![], Modifiers::NONE);
            };
            let press = |state: &mut ToolsViewState, key, modifiers| {
                let view = runtime.snapshot();
                frame(state, &view, vec![Event::Key {
                    key, physical_key: None, pressed: true, repeat: false, modifiers,
                }], modifiers);
                let updated = if log { wait(view.revision) } else { runtime.snapshot() };
                frame(state, &updated, vec![Event::Key {
                    key, physical_key: None, pressed: false, repeat: false, modifiers,
                }], modifiers);
            };
            const CONTROL: Modifiers = Modifiers { ctrl: true, command: true, ..Modifiers::NONE };
            if step >= 1 {
                click(&mut state, "绘图", true);
                click(&mut state, "a.csv", false);
            }
            if matches!(step, 2..=6) { press(&mut state, Key::ArrowDown, Modifiers::SHIFT); }
            if matches!(step, 3..=5) { press(&mut state, Key::ArrowDown, CONTROL); }
            if matches!(step, 4 | 5) { press(&mut state, Key::Space, CONTROL); }
            if matches!(step, 7 | 8) { press(&mut state, Key::A, CONTROL); }
            if matches!(step, 5..=8) { click(&mut state, "删除", true); }
            if step == 8 { click(&mut state, "清空全部", true); }
            if step == 9 {
                let paths = vec![root.join("missing.csv")];
                state.remember_host_paths(&paths);
                let view = runtime.snapshot();
                runtime.request(Request::LoadHostFiles { paths });
                wait(view.revision);
            }
            let view = runtime.snapshot();
            frame(&mut state, &view, vec![], Modifiers::NONE);
            let has_data = if log { view.log_page.as_ref().is_some_and(|plot| !plot.curves.is_empty()) }
                else { state.frequency.panel.foundation_has_data() };
            let mut suggestions = Vec::new();
            let mut rows = Vec::new();
            let output = export.join("结果.csv");
            if has_data {
                let mut status = None;
                for confirm in [true, false] {
                    state.export_current(&view, false, &mut status, |path| {
                        suggestions.push(path.strip_prefix(&root).unwrap().to_str().unwrap().replace('\\', "/"));
                        confirm.then(|| output.clone())
                    });
                }
                assert_eq!(status.as_deref(), Some("已导出 结果.csv"));
                let mut reader = csv::Reader::from_path(&output).unwrap();
                rows.push(serde_json::json!(reader.headers().unwrap().iter().collect::<Vec<_>>()));
                for row in reader.records() {
                    rows.push(serde_json::json!(row.unwrap().iter().map(|cell| cell.parse::<f64>().ok()).collect::<Vec<_>>()));
                }
                fs::remove_file(output).unwrap();
            }
            let frequency = host_frequency::files(&view);
            let files = host_file_rows(&mut state, &view, &frequency);
            let selected: Vec<_> = files.iter().filter(|file| state.host_files.selected().contains(&file.id))
                .map(HostFile::name).collect();
            let current = files.iter().find(|file| Some(&file.id) == state.current_host_file.as_ref())
                .map_or_else(String::new, HostFile::name);
            let actual = serde_json::json!({
                "current": current, "selected": selected,
                "files": files.iter().map(HostFile::name).collect::<Vec<_>>(),
                "suggestions": suggestions, "csv": rows,
            });
            println!("host_file_workflow_{case}={actual}");
            if requested.is_none() {
                let mut expected = serde_json::from_str::<serde_json::Value>(recordings[case]["ok"].as_str().unwrap()).unwrap();
                if matches!(step, 5 | 7) {
                    assert!(view.tables.is_empty());
                    assert!(view.workspace.log_sources.is_empty());
                    expected["csv"] = serde_json::json!([]);
                    expected["suggestions"] = serde_json::json!([]);
                }
                assert_eq!(actual, expected, "case {case}");
            }
            for path in paths { fs::remove_file(path).unwrap(); }
            for directory in [source, export, root] { fs::remove_dir(directory).unwrap(); }
        }
    }

    #[test]
    fn host_frequency_uses_selected_files_and_exports_the_current_plot() {
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let first_name = format!("vna-host-frf-{stamp}-first.dat");
        let second_name = format!("vna-host-frf-{stamp}-second.dat");
        let first = std::env::temp_dir().join(&first_name);
        let second = std::env::temp_dir().join(&second_name);
        let contents = "FRF_A_X\tFRF_A_Y\tfrf_B_y\tFRF_B_x\n0\t-9\t99\t0\n1\t-6\t1\t2\n2\t0\t2\t4\n4\t3\t4\t8\n";
        std::fs::write(&first, contents).unwrap();
        std::fs::write(&second, contents).unwrap();
        runtime.request(Request::LoadHostFiles { paths: vec![first.clone(), second.clone()] });
        let deadline = Instant::now() + Duration::from_secs(5);
        let snapshot = loop {
            let snapshot = runtime.snapshot();
            if !snapshot.busy && snapshot.load_report.as_ref().is_some_and(|report| report.finished) {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "{:?}", snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        };
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(second).unwrap();
        assert_eq!(host_frequency::files(&snapshot).len(), 2);

        let ctx = egui::Context::default();
        let mut state = ToolsViewState::default();
        let p = Palette::of(false);
        let frame = |state: &mut ToolsViewState, events: Vec<egui::Event>, modifiers| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events, modifiers, ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui|
                    render_tools_page(ui, state, &snapshot, &runtime, p, &mut None));
            })
        };
        let click = |state: &mut ToolsViewState, pos, modifiers| {
            frame(state, vec![egui::Event::PointerMoved(pos)], modifiers);
            for pressed in [true, false] {
                frame(state, vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers,
                }], modifiers);
            }
            frame(state, vec![], egui::Modifiers::NONE)
        };
        let plotted = |state: &ToolsViewState| {
            crate::plot::collect_series(&Snapshot::default(), &state.frequency.panel, PlotSlot::Upper, &[], false)
        };
        let initial = frame(&mut state, vec![], egui::Modifiers::NONE);
        assert!(!state.frequency.panel.foundation_has_data());
        let drawn = click(&mut state, point(&initial, "绘图"), egui::Modifiers::NONE);
        let (curves, x_label, y_label, _) = plotted(&state);
        assert_eq!((&*x_label, &*y_label), ("FRF_A_X", "FRF_A_Y"));
        assert_eq!(state.frequency.panel.log_axes(), [true, false]);
        assert_eq!(curves[0].x, [1., 2., 4.]);
        assert_eq!(curves[0].y, [-6., 0., 3.]);
        assert_eq!(curves[1].x, [2., 4., 8.]);

        let selected = click(&mut state, point(&drawn, "FRF_B"), egui::Modifiers::NONE);
        assert_eq!(plotted(&state).0[0].label, "FRF_B");
        assert_eq!(plotted(&state).0.len(), 1);
        let combined = click(&mut state, point(&selected, &second_name), egui::Modifiers::CTRL | egui::Modifiers::COMMAND);
        let curves = plotted(&state).0;
        assert_eq!(curves.len(), 2);
        assert_eq!(curves[0].label, format!("{first_name} | FRF_B"));
        assert_eq!(curves[1].label, format!("{second_name} | FRF_B"));
        let mut csv = Vec::new();
        state.frequency.panel.write_host_frequency_csv(&mut csv, false).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_slice());
        assert_eq!(&reader.headers().unwrap()[0], format!("{first_name} | FRF_B_X"));
        assert_eq!(&reader.records().next().unwrap().unwrap()[0], "2");
        assert!(runtime.snapshot().log_page.is_none());

        let holding = click(&mut state, point(&combined, "保持曲线:关"), egui::Modifiers::NONE);
        let held = click(&mut state, point(&holding, "绘图"), egui::Modifiers::NONE);
        let curves = plotted(&state).0;
        assert_eq!(curves.len(), 4);
        assert_eq!(curves[2].label, format!("{first_name} | FRF_B (2)"));
        let opened = click(&mut state, point(&held, "叠加"), egui::Modifiers::NONE);
        let subplots = click(&mut state, point(&opened, "子图"), egui::Modifiers::NONE);
        let (curves, _, y_label, _) = plotted(&state);
        assert_eq!(y_label, "Subplots");
        assert_eq!(curves.len(), 2);
        assert!(!state.hold_curves);
        assert!(curves[0].y.iter().all(|&y| (1. ..2.).contains(&y)));
        assert!(curves[1].y.iter().all(|&y| (0. ..1.).contains(&y)));

        let deleted = click(&mut state, point(&subplots, "删除"), egui::Modifiers::NONE);
        assert!(!state.frequency.panel.foundation_has_data());
        click(&mut state, point(&deleted, "清空全部"), egui::Modifiers::NONE);
        assert!(!state.frequency.panel.foundation_has_data());
        assert!(host_frequency::files(&snapshot).iter().all(|file| !state.frequency.is_open(file.id)));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !runtime.snapshot().tables.is_empty() {
            assert!(Instant::now() < deadline, "closed frequency tables were retained");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn host_file_list_mixes_frequency_and_numeric_logs_in_load_order() {
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let log_name = format!("vna-host-mixed-{stamp}-time.csv");
        let frequency_name = format!("vna-host-mixed-{stamp}-frequency.csv");
        let log = std::env::temp_dir().join(&log_name);
        let frequency = std::env::temp_dir().join(&frequency_name);
        std::fs::write(&log, "Time,ACC_H1,ACC_H2\n0,10,20\n1,30,40\n2,50,60\n").unwrap();
        std::fs::write(&frequency, "FRF,Amplitude,Frequency2,Velocity\n1,2,10,20\n2,3,20,30\n4,4,40,40\n").unwrap();
        runtime.request(Request::LoadHostFiles { paths: vec![log.clone(), frequency.clone()] });
        let wait = |ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snapshot = runtime.snapshot();
                if !snapshot.busy && ready(&snapshot) { return snapshot; }
                assert!(Instant::now() < deadline, "{}: {:?}", snapshot.status, snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let initial = wait(&|view| view.load_report.as_ref().is_some_and(|report| report.finished));
        assert_eq!(initial.workspace.log_sources.len(), 2);
        assert_eq!(host_frequency::files(&initial).len(), 1);
        std::fs::remove_file(log).unwrap();
        std::fs::remove_file(frequency).unwrap();

        let ctx = egui::Context::default();
        let mut state = ToolsViewState::default();
        let frame = |state: &mut ToolsViewState, view: &Snapshot, events, modifiers| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events, modifiers, ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui|
                    render_tools_page(ui, state, view, &runtime, Palette::of(false), &mut None));
            })
        };
        let click = |state: &mut ToolsViewState, view: &Snapshot, pos, modifiers| {
            frame(state, view, vec![egui::Event::PointerMoved(pos)], modifiers);
            for pressed in [true, false] {
                frame(state, view, vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers,
                }], modifiers);
            }
            frame(state, view, vec![], egui::Modifiers::NONE)
        };
        let controls = frame(&mut state, &initial, vec![], egui::Modifiers::NONE);
        assert!(state.tab == ToolsTab::LogGroups);
        assert!(point(&controls, &log_name).y < point(&controls, &frequency_name).y);
        assert!(initial.log_page.is_none());
        let selection = click(&mut state, &initial, point(&controls, &frequency_name), egui::Modifiers::SHIFT);
        assert_eq!(state.host_files.selected().len(), 2);
        let (curves, x, y, _) = crate::plot::collect_series(
            &Snapshot::default(), &state.frequency.panel, PlotSlot::Upper, &[], false,
        );
        assert_eq!((&*x, &*y), ("FRF", "Amplitude"));
        assert_eq!(curves.len(), 2);
        assert_eq!(curves[0].label, format!("{frequency_name} | FRF"));
        assert_eq!(curves[0].x, [1., 2., 4.]);
        assert_eq!(curves[1].x, [10., 20., 40.]);
        assert_eq!(curves[1].y, [20., 30., 40.]);
        click(&mut state, &initial, point(&selection, "日志 / 传感器"), egui::Modifiers::NONE);
        let logs = wait(&|view| view.log_page.is_some());
        let plot = logs.log_page.as_ref().unwrap();
        assert_eq!(plot.files, [log_name.clone(), frequency_name]);
        assert_eq!(plot.curves.len(), 5);
        assert_eq!(plot.curves[0].data.name, format!("{log_name} | ACC_H1"));
        assert_eq!(plot.curves[0].data.data.axis(), [1., 2., 3.]);
        assert_eq!(plot.curves[1].data.name, format!("{} | FRF", plot.files[1]));
        let source = &logs.workspace.log_sources[&plot.curves[0].selection.0];
        assert_eq!(source.raw_time_text, ["0", "1", "2"]);
        let controls = frame(&mut state, &logs, vec![], egui::Modifiers::NONE);
        click(&mut state, &logs, point(&controls, "删除"), egui::Modifiers::NONE);
        let cleared = wait(&|view| view.log_page.is_none() && view.tables.is_empty());
        frame(&mut state, &cleared, vec![], egui::Modifiers::NONE);
        assert!(state.host_file_order.is_empty());
        assert!(!state.frequency.panel.foundation_has_data());
        assert!(cleared.workspace.log_sources.is_empty());
        assert!(host_frequency::files(&cleared).is_empty());
    }

    #[test]
    fn host_log_draws_only_after_action_and_updates_in_its_own_plot() {
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("vna-host-log-{stamp}-a.dat"));
        let second_name = format!("vna-host-log-{stamp}-b.dat");
        let second = std::env::temp_dir().join(&second_name);
        std::fs::write(&path, concat!(
            "Time SN_PS_H1(um) SN_PS_H2(um)\n",
            "2026-11-18 09:00:00 10 100\n",
            "2026-11-18 09:00:01 20 NaN\n",
            "2026-11-18 09:00:02 30 300\n",
        )).unwrap();
        std::fs::write(&second, concat!(
            "Time SN_PS_H1(um) SN_PS_H2(um)\n",
            "2026-11-19 12:00:00 100 1000\n",
            "2026-11-19 12:00:01 200 2000\n",
            "2026-11-19 12:00:02 300 3000\n",
        )).unwrap();
        runtime.request(Request::LoadMany { paths: vec![path.clone(), second.clone()] });
        let wait_runtime = |runtime: &Runtime, ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snapshot = runtime.snapshot();
                if !snapshot.busy && ready(&snapshot) { return snapshot; }
                assert!(Instant::now() < deadline, "{}: {:?}", snapshot.status, snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let wait = |ready: &dyn Fn(&Snapshot) -> bool| wait_runtime(&runtime, ready);
        let loaded = wait(&|view| view.workspace.log_sources.len() == 2);
        let ctx = egui::Context::default();
        let mut state = ToolsViewState::default();
        let palette = Palette::of(false);
        let screen_height = std::cell::Cell::new(600.);
        let frame = |state: &mut ToolsViewState, snapshot: &Snapshot, events: Vec<egui::Event>| {
            let modifiers = events.iter().find_map(|event| {
                if let egui::Event::PointerButton { modifiers, .. } = event { Some(*modifiers) } else { None }
            }).unwrap_or_default();
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., screen_height.get()))),
                events, modifiers,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui|
                    render_tools_page(ui, state, snapshot, &runtime, palette, &mut None));
            })
        };
        let click = |state: &mut ToolsViewState, view: &Snapshot, pos, modifiers| {
            frame(state, view, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                frame(state, view, vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed,
                    modifiers,
                }]);
            }
        };
        let initial = frame(&mut state, &loaded, vec![]);
        assert!(state.tab == ToolsTab::LogGroups);
        assert!(!state.log_needs_replot && runtime.snapshot().log_page.is_none());
        let draw = point(&initial, "绘图");
        assert!((0. ..600.).contains(&draw.y));
        click(&mut state, &loaded, draw, egui::Modifiers::NONE);
        let plotted = wait(&|view| view.log_page.is_some());
        assert!(plotted.log_upper.is_none() && plotted.log_lower.is_none());
        let plotted_frame = frame(&mut state, &plotted, vec![]);
        let labels = &plotted.workspace.log_sources[&state.selected_log_key].groups[state.log_opts.group].labels;
        let list_clip = |output: &egui::FullOutput| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == labels[0] => Some(shape.clip_rect),
                _ => None,
            }).unwrap()
        };
        let short_clip = list_clip(&plotted_frame);
        screen_height.set(768.);
        let tall_frame = frame(&mut state, &plotted, vec![]);
        let tall_clip = list_clip(&tall_frame);
        assert!(tall_clip.height() > short_clip.height() + 140., "{short_clip:?} vs {tall_clip:?}");
        assert!((0. ..52.).contains(&(point(&tall_frame, "绘图").y - tall_clip.bottom())));
        screen_height.set(600.);
        let channel = point(&plotted_frame, &labels[0]);
        click(&mut state, &plotted, channel, egui::Modifiers::NONE);
        let single = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves.len() == 1));
        assert_eq!(single.log_page.as_ref().unwrap().curves[0].data.name, labels[0]);
        let single_frame = frame(&mut state, &single, vec![]);
        click(&mut state, &single, point(&single_frame, &labels[1]), egui::Modifiers::CTRL | egui::Modifiers::COMMAND);
        let plotted = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves.len() == 2));
        let plotted_frame = frame(&mut state, &plotted, vec![]);
        let initial_plot_revision = state.log_revision;
        let demean = point(&plotted_frame, "去均值:关");
        click(&mut state, &plotted, demean, egui::Modifiers::NONE);
        let updated = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves[0].selection.1.demean));
        frame(&mut state, &updated, vec![]);
        assert!(state.log_revision > initial_plot_revision);
        let log_view = log_display_snapshot(&updated, state.log_revision);
        let mut csv = Vec::new();
        state.log_panel.write_csv(&log_view, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let mut compatible = csv::Reader::from_reader(csv.as_slice());
        assert_eq!(compatible.headers().unwrap().iter().collect::<Vec<_>>(),
            [format!("{}_X", labels[0]), format!("{}_Y", labels[0]),
             format!("{}_X", labels[1]), format!("{}_Y", labels[1])]);
        let rows: Vec<_> = compatible.records().collect::<Result<_, _>>().unwrap();
        assert_eq!(rows[0].iter().collect::<Vec<_>>(), ["1", "-10", "1", "-100"]);
        assert_eq!(rows[1].iter().collect::<Vec<_>>(), ["2", "0", "3", "100"]);
        assert_eq!(rows[2].iter().collect::<Vec<_>>(), ["3", "10", "", ""]);
        let mut with_times = Vec::new();
        state.log_panel.write_host_log_with_timestamps(&log_view, false, &mut with_times).unwrap();
        let mut timed = csv::Reader::from_reader(with_times.as_slice());
        let rows: Vec<_> = timed.records().collect::<Result<_, _>>().unwrap();
        assert_eq!((&rows[1][0], &rows[1][3]), ("2026-11-18 09:00:01", "2026-11-18 09:00:02"));

        let mut one_row = state.log_opts.clone();
        one_row.start = 2;
        one_row.end = Some(2);
        let at_gap = host_logs::Plot::build(&updated.workspace, vec![(state.selected_log_key.clone(), one_row)],
            vec!["a.dat".into()], None, &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert_eq!(at_gap.curves.len(), 1);
        assert_eq!(at_gap.curves[0].data.name, labels[0]);

        let type_range_value = |state: &mut ToolsViewState, view: &Snapshot, field, text, submit| {
            ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(field)));
            let key = |key, modifiers| egui::Event::Key {
                key, physical_key: None, pressed: true, repeat: false, modifiers,
            };
            let mut events = vec![key(egui::Key::A, egui::Modifiers::CTRL | egui::Modifiers::COMMAND)];
            events.push(if text == "" { key(egui::Key::Backspace, egui::Modifiers::NONE) }
                else { egui::Event::Text(String::from(text)) });
            if submit { events.push(key(egui::Key::Enter, egui::Modifiers::NONE)); }
            frame(state, view, events)
        };
        type_range_value(&mut state, &updated, LOG_START_INPUT, "2", false);
        assert_eq!(state.log_opts.start, 1);
        assert_eq!(state.log_range_text[0], "2");
        type_range_value(&mut state, &updated, LOG_END_INPUT, "1", true);
        assert_eq!(state.log_range_text, ["1", "2"]);
        let clipped = wait(&|view| view.log_page.as_ref().is_some_and(|plot| {
            plot.curves[0].selection.1.end == Some(2)
        }));
        type_range_value(&mut state, &clipped, LOG_START_INPUT, "2", true);
        let one = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves[0].selection.1.start == 2));
        let edited = type_range_value(&mut state, &one, LOG_END_INPUT, "", true);
        assert_eq!(state.log_range_text, ["2", "3"]);
        let updated = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves[0].selection.1.end == Some(3)));
        let second_row = point(&edited, &second_name);
        click(&mut state, &updated, second_row, egui::Modifiers::CTRL | egui::Modifiers::COMMAND);
        let together = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.files.len() == 2));
        assert_eq!(together.log_page.as_ref().unwrap().curves.len(), 4);
        assert!(together.log_page.as_ref().unwrap().curves[2].data.name.starts_with(&second_name));
        std::fs::write(&second, concat!(
            "Time SN_PS_H1(um) SN_PS_H2(um)\n",
            "2026-11-19 12:00:00 150 1500\n",
            "2026-11-19 12:00:01 200 2000\n",
            "2026-11-19 12:00:02 250 2500\n",
        )).unwrap();
        runtime.request(Request::RefreshDataSources);
        let refreshed = wait(&|view| view.load_report.as_ref().is_some_and(|report| report.refreshing && report.finished));
        let old_key = &together.log_page.as_ref().unwrap().curves[2].selection.0;
        let fresh_curve = &refreshed.log_page.as_ref().unwrap().curves[2];
        assert_ne!(*old_key, fresh_curve.selection.0);
        assert!(matches!(&fresh_curve.data.data, vna_core::workspace::CurveData::Real { y, .. }
            if y == &[Some(-50.), Some(0.), Some(50.)]));
        state.refresh_log_sources(&together.workspace, &refreshed);
        assert_eq!(state.host_files.selected().len(), 2);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(second).unwrap();
        let together = refreshed;
        let both_frame = frame(&mut state, &together, vec![]);
        let log_view = log_display_snapshot(&together, state.log_revision);
        let mut csv = Vec::new();
        state.log_panel.write_host_log_with_timestamps(&log_view, false, &mut csv).unwrap();
        let mut record = csv::Reader::from_reader(csv.as_slice());
        let row = record.records().next().unwrap().unwrap();
        assert_eq!((&row[0], &row[1], &row[6], &row[7]),
            ("2026-11-18 09:00:01", "2", "2026-11-19 12:00:00", "1"));

        let verify_round_trip = |state: &mut ToolsViewState, snapshot: &Snapshot, name: &str| {
            let csv_pair = |state: &mut ToolsViewState, snapshot: &Snapshot| {
                let view = log_display_snapshot(snapshot, state.log_revision);
                let mut compatible = Vec::new();
                let mut timed = Vec::new();
                state.log_panel.write_csv(&view, PlotSlot::Upper, &[], false, &mut compatible).unwrap();
                state.log_panel.write_host_log_with_timestamps(&view, false, &mut timed).unwrap();
                (compatible, timed)
            };
            let original_csv = csv_pair(state, snapshot);
            let project = std::env::temp_dir().join(format!("vna-host-log-{stamp}-{name}.vnaproject"));
            let display = vna_formats::project::Display {
                host_log_controls: state.project_logs(snapshot, true),
                ..Default::default()
            };
            runtime.request(Request::SaveProject { path: project.clone(), display, modal_draft: None });
            wait(&|view| view.status == "分析工程已保存" && project.is_file());
            let reopened = Runtime::start(vna_ui::Product::Analysis);
            reopened.request(Request::Load { path: project.clone() });
            let restored = wait_runtime(&reopened, &|view| view.project_display.is_some());
            let mut controls = ToolsViewState::default();
            let layout = restored.project_display.as_ref().unwrap().host_log_controls.as_ref().unwrap();
            assert!(layout.show_page);
            controls.restore_project_logs(Some(layout), &restored);
            assert!(controls.tab == ToolsTab::LogGroups);
            assert_eq!(controls.hold_curves, state.hold_curves);
            assert_eq!(controls.plot_mode_subplot, state.plot_mode_subplot);
            assert_eq!(controls.selected_log_key, state.selected_log_key);
            assert_eq!(controls.log_opts, state.log_opts);
            assert_eq!(controls.log_range_text, state.log_range_text);
            assert_eq!(controls.closed_logs, state.closed_logs);
            assert!(controls.host_files.selected() == state.host_files.selected());
            assert_eq!(restored.log_page.as_ref().unwrap().files, snapshot.log_page.as_ref().unwrap().files);
            assert_eq!(csv_pair(&mut controls, &restored), original_csv);
            std::fs::remove_file(project).unwrap();
        };
        verify_round_trip(&mut state, &together, "combined");
        let hold = point(&both_frame, "保持曲线:关");
        click(&mut state, &together, hold, egui::Modifiers::NONE);
        click(&mut state, &together, second_row, egui::Modifiers::NONE);
        let held = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves.len() == 6));
        assert!(Arc::ptr_eq(&together.log_page.as_ref().unwrap().curves[0].data,
            &held.log_page.as_ref().unwrap().curves[0].data));
        let held_frame = frame(&mut state, &held, vec![]);
        verify_round_trip(&mut state, &held, "held");
        click(&mut state, &held, point(&held_frame, "删除"), egui::Modifiers::NONE);
        let remaining = wait(&|view| view.log_page.as_ref().is_some_and(|plot| {
            plot.curves.len() == 8 && !plot.files.contains(&second_name)
        }));
        assert_eq!(remaining.workspace.log_sources.len(), 2);
        assert_eq!(remaining.workspace_upper, loaded.workspace_upper);
        assert!(Arc::ptr_eq(&held.log_page.as_ref().unwrap().curves[0].data,
            &remaining.log_page.as_ref().unwrap().curves[0].data));

        let controls = frame(&mut state, &remaining, vec![]);
        click(&mut state, &remaining, point(&controls, "叠加"), egui::Modifiers::NONE);
        let modes = frame(&mut state, &remaining, vec![]);
        click(&mut state, &remaining, point(&modes, "子图"), egui::Modifiers::NONE);
        let remaining = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves.len() == 2));
        let subplot_frame = frame(&mut state, &remaining, vec![]);
        let color = crate::theme::trace_color(crate::theme::trace_color_index(&labels[0]), false);
        assert!(subplot_frame.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.text() == labels[0] && text.fallback_color == color)
        }));
        let subplots = crate::plot::collect_series(
            &log_display_snapshot(&remaining, state.log_revision), &state.log_panel, PlotSlot::Upper, &[], false);
        assert_eq!(subplots.2, "Subplots");
        assert_eq!(subplots.0.len(), 2);
        assert!(subplots.0[0].y.iter().all(|&y| (1. ..=2.).contains(&y)));
        assert!(subplots.0[1].y.iter().filter(|y| y.is_finite()).all(|&y| (0. ..=1.).contains(&y)));
        let log_view = log_display_snapshot(&remaining, state.log_revision);
        let mut csv = Vec::new();
        state.log_panel.write_csv(&log_view, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let mut reader = csv::Reader::from_reader(csv.as_slice());
        let mut valid_pairs: Vec<_> = subplots.0.iter().map(|curve| {
            curve.x.iter().copied().zip(curve.y.iter().copied()).filter(|(x, y)| x.is_finite() && y.is_finite())
        }).collect();
        for row in reader.records() {
            let row = row.unwrap();
            for (curve_index, samples) in valid_pairs.iter_mut().enumerate() {
                let expected = samples.next();
                for (offset, value) in [expected.map(|(x, _)| x), expected.map(|(_, y)| y)].into_iter().enumerate() {
                    assert_eq!(row[2 * curve_index + offset].parse::<f64>().ok(), value);
                }
            }
        }
        verify_round_trip(&mut state, &remaining, "subplot");
    }
}
