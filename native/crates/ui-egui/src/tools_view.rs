use crate::{dialogs, host_frequency, plot::PlotPanelState, theme::{self, Palette}};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}, sync::{Arc, Weak}};
use vna_core::logs;
use vna_formats::{
    external_import::{self, FrfEncoding, Imported, Kind as ImportKind, Options as ImportOptions},
    sdm::{self, Sampling},
    tables::Table,
};
use vna_ui::{host_logs, runtime::{PlotSlot, Request, Runtime, Snapshot}};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolsTab {
    TableImport,
    RecordingRange,
    LogGroups,
    LogRouting,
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
    // Recording range
    pub rec_path: Option<PathBuf>,
    pub rec_start: u64,
    pub rec_end: u64,
    // Log groups
    pub selected_log_key: String,
    pub log_opts: logs::Options,
    log_panel: PlotPanelState,
    rendered_log: Option<Weak<host_logs::Plot>>,
    host_files: crate::batch_targets::Selection<HostFileId>,
    host_file_order: Vec<HostFileId>,
    current_host_file: Option<HostFileId>,
    log_channels: crate::batch_targets::Selection<usize>,
    log_ranges: BTreeMap<String, (usize, Option<usize>)>,
    log_range_text: [String; 2],
    log_range_edited: bool,
    log_labels: Vec<String>,
    preferred_log_group: Option<String>,
    closed_logs: BTreeSet<String>,
    frequency: host_frequency::View,
    replace_log: bool,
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
            rec_path: None,
            rec_start: 0,
            rec_end: 262_144,
            selected_log_key: String::new(),
            log_opts: logs::Options::default(),
            log_panel: PlotPanelState::host_log(),
            rendered_log: None,
            host_files: Default::default(),
            host_file_order: Vec::new(),
            current_host_file: None,
            log_channels: Default::default(),
            log_ranges: Default::default(),
            log_range_text: ["1".into(), "1".into()],
            log_range_edited: false,
            log_labels: Vec::new(),
            preferred_log_group: None,
            closed_logs: Default::default(),
            frequency: Default::default(),
            replace_log: false,
            log_revision: 0,
            log_needs_replot: false,
            vibration_controls_width: 310.,
        }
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
    runtime: &Runtime,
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
    if files.iter().any(|file| file.log_key.is_some()) {
        state.replace_log = true;
        runtime.request(Request::ClearLogPage);
    }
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
    let hold = state.hold_curves && !state.plot_mode_subplot && !state.replace_log;
    runtime.request(Request::PlotLogPage { selections, files: names, hold });
    state.replace_log = false;
    state.log_needs_replot = false;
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
        state.log_panel.labels.title = snapshot.log_page.as_ref().map(|plot| {
            let source = match plot.files.as_slice() {
                [name] => name.clone(),
                files => format!("{} 个文件", files.len()),
            };
            format!("日志 / 传感器 - {source}")
        });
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
    let mut files = host_file_rows(state, snapshot, &frequency_files);
    if !snapshot.busy && !state.current_host_file.as_ref().is_some_and(|id| state.host_file_order.contains(id)) {
        let selected = files.first().map(|file| file.id.clone());
        activate_host_file(state, snapshot, &frequency_files, selected.clone());
        state.host_files.replace(selected.into_iter().collect());
    }
    sync_log_plot(state, snapshot);
    if snapshot.busy {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(&snapshot.status);
            if ui.button("取消").clicked() { runtime.request(Request::Stop); }
        });
    }

    let total_w = ui.available_width();

    if total_w >= 540.0 {
        let max_controls = (total_w - 234.).clamp(260., 520.);
        let left_w = state.vibration_controls_width.clamp(260., max_controls);
        let log_before = (state.tab, state.selected_log_key.clone(), state.log_opts.clone(), state.plot_mode_subplot);
        let col_h = ui.available_height().clamp(320.0, 920.0);
        let mut plot_clicked = false;
        let mut file_selection_changed = false;
        ui.horizontal_top(|ui| {
            // Left column: 1. 数据 / 2. 分析设置 / 3. 操作 (matches py_vi_p3.png)
            ui.allocate_ui_with_layout(egui::vec2(left_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().id_source("vib_left_scroll")
                    .max_height((col_h - 90.).max(160.)).auto_shrink([false, false]).show(ui, |ui| {
                    theme::group_label_above(ui, "1. 数据", p);
                    theme::group_box_frame(p).show(ui, |ui| {
                        ui.columns(3, |cols| {
                            let load = cols[0].add_enabled(!snapshot.busy, egui::Button::new(egui::RichText::new("加载文件").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[0].available_width(), 24.0)));
                            let file_types = &[("表格与 SDM", "*.csv;*.txt;*.dat;*.xlsx;*.xls;*.xlsb;*.ods;*.sdm;*.rpt;*.para"), ("所有文件 (*.*)", "*.*")];
                            if load.clicked() {
                                let paths = dialogs::open_files("加载上位机数据文件", file_types, true);
                                if !paths.is_empty() {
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
                            let can_delete = state.current_host_file.is_some() && !snapshot.busy;
                            if cols[1].add_enabled(can_delete, egui::Button::new(egui::RichText::new("删除").color(egui::Color32::WHITE).strong()).fill(p.danger).min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                                let selected: Vec<_> = selected_host_files(state, &files).into_iter().cloned().collect();
                                let current = state.current_host_file.clone();
                                let row = files.iter().position(|file| Some(&file.id) == current.as_ref()).unwrap_or(0);
                                close_host_files(state, &selected, &frequency_files, runtime);
                                files = host_file_rows(state, snapshot, &frequency_files);
                                let remaining = current.filter(|id| state.host_file_order.contains(id))
                                    .or_else(|| files.get(row.min(files.len().saturating_sub(1))).map(|file| file.id.clone()));
                                activate_host_file(state, snapshot, &frequency_files, remaining.clone());
                                state.host_files.replace(remaining.into_iter().collect());
                                state.frequency.replace = true;
                                state.frequency.pending = !files.is_empty();
                                file_selection_changed = !files.is_empty();
                            }
                            if cols[2].add_enabled(!snapshot.busy && !files.is_empty(), egui::Button::new("清空全部").min_size(egui::vec2(cols[2].available_width(), 24.0))).clicked() {
                                close_host_files(state, &files, &frequency_files, runtime);
                                files.clear();
                                state.frequency.clear();
                                state.log_ranges.clear();
                                state.log_labels.clear();
                                state.log_channels.replace(Vec::new());
                                state.preferred_log_group = None;
                                state.host_files.replace(Vec::new());
                                activate_host_file(state, snapshot, &frequency_files, None);
                            }
                        });
                        ui.add_space(4.0);
                        theme::white_list_frame(p).show(ui, |ui| {
                            egui::ScrollArea::vertical().id_source("vib_file_list").max_height(100.0).auto_shrink([false, false]).show(ui, |ui| {
                                for file in &files {
                                    let selected = state.host_files.selected().contains(&file.id);
                                    let row = egui::SelectableLabel::new(selected, file.name());
                                    if ui.add_enabled(!snapshot.busy, row).on_hover_text(file.path.display().to_string()).clicked() {
                                        let modifiers = ui.input(|input| input.modifiers);
                                        let before = state.host_files.selected().to_vec();
                                        if let Some(index) = state.host_file_order.iter().position(|id| *id == file.id) {
                                            state.host_files.click(&state.host_file_order, index, modifiers.command, modifiers.shift);
                                        }
                                        file_selection_changed |= state.current_host_file.as_ref() != Some(&file.id)
                                            || before != state.host_files.selected();
                                        activate_host_file(state, snapshot, &frequency_files, Some(file.id.clone()));
                                        state.frequency.pending |= file_selection_changed && state.tab == ToolsTab::TableImport;
                                    }
                                }
                                if files.is_empty() {
                                    ui.allocate_space(egui::vec2(ui.available_width(), 72.0));
                                }
                            });
                        });
                    });

                    ui.add_space(5.0);
                    theme::group_label_above(ui, "2. 分析设置", p);
                    theme::group_box_frame(p).show(ui, |ui| {
                        egui::Grid::new("vib_settings_grid").spacing([6.0, 4.0]).show(ui, |ui| {
                            theme::gray_cell_label(ui, "绘图模式", p);
                            egui::ComboBox::from_id_source("vib_plot_mode")
                                .width(156.0)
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
                            egui::ComboBox::from_id_source("vib_log_grp").width(156.0).selected_text(cur_group).show_ui(ui, |ui| {
                                if let Some(src) = snapshot.workspace.log_sources.get(&state.selected_log_key) {
                                    for (idx, g) in src.groups.iter().enumerate() {
                                        if ui.selectable_value(&mut state.log_opts.group, idx, &g.name).changed() {
                                            state.log_opts.channels.clone_from(&g.indices);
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
                                    .id(egui::Id::new(id)).desired_width(68.).char_limit(10).hint_text(hint);
                                let response = ui.add_enabled(source.is_some(), edit);
                                state.log_range_edited |= response.changed();
                                submit |= response.lost_focus();
                            }
                            if submit { commit_log_range(state, snapshot); }
                        });
                        theme::gray_cell_label(ui, "日志通道", p);
                        theme::white_list_frame(p).show(ui, |ui| {
                            egui::ScrollArea::vertical().id_source("vib_log_ch_list").max_height(88.0).auto_shrink([false, false]).show(ui, |ui| {
                                if let Some(src) = snapshot.workspace.log_sources.get(&state.selected_log_key) {
                                    if let Some(group) = src.groups.get(state.log_opts.group) {
                                        for (index, (&col_idx, label)) in group.indices.iter().zip(&group.labels).enumerate() {
                                            let selected = state.log_channels.selected().contains(&col_idx);
                                            if ui.selectable_label(selected, label).clicked() {
                                                let modifiers = ui.input(|input| input.modifiers);
                                                state.log_channels.click(&group.indices, index, modifiers.command, modifiers.shift);
                                                state.log_opts.channels = state.log_channels.selected().to_vec();
                                                state.log_labels = group.indices.iter().zip(&group.labels)
                                                    .filter(|(idx, _)| state.log_opts.channels.contains(idx))
                                                    .map(|(_, label)| label.clone()).collect();
                                            }
                                        }
                                    }
                                } else {
                                    ui.allocate_space(egui::vec2(ui.available_width(), 64.0));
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
                        let plot_button = egui::Button::new(egui::RichText::new("绘图").color(egui::Color32::WHITE).strong())
                            .fill(p.accent).min_size(plot_size);
                        plot_clicked = cols[0].add_enabled(can_plot, plot_button).clicked();
                        let has_data = if log_tab { snapshot.log_page.as_ref().is_some_and(|plot| !plot.curves.is_empty()) }
                            else { frequency_tab && state.frequency.panel.foundation_has_data() };
                        let export_size = egui::vec2(cols[1].available_width(), 24.);
                        let export_button = egui::Button::new("导出当前数据").min_size(export_size);
                        if cols[1].add_enabled(has_data && !snapshot.busy, export_button).clicked() {
                            if log_tab {
                                let view = log_display_snapshot(snapshot, state.log_revision);
                                state.log_panel.export_csv(&view, PlotSlot::Upper, &[], p.dark, status_toast);
                            } else if let Some(path) = dialogs::save_file("导出当前上位机数据图", "vibration_plot.csv", "csv", dialogs::CSV_FILTERS) {
                                *status_toast = Some(match vna_formats::session::atomic_write(&path, |file| {
                                    state.frequency.panel.write_host_frequency_csv(file, p.dark)
                                }) {
                                    Ok(()) => format!("已导出 {}", path.display()),
                                    Err(error) => format!("导出失败：{error}"),
                                });
                            }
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
                        let hold = egui::Button::new(label).selected(state.hold_curves).min_size(size);
                        if cols[1].add_enabled(!state.plot_mode_subplot, hold).clicked() {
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
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if theme::tab_button(ui, state.tab == ToolsTab::TableImport, "频响分析", p).clicked() {
                        state.tab = ToolsTab::TableImport;
                        state.import_path = None;
                    }
                    let log_tab = theme::tab_button(ui, state.tab != ToolsTab::TableImport, "日志 / 传感器", p);
                    if log_tab.clicked() {
                        state.tab = ToolsTab::LogGroups;
                    }
                    log_tab.context_menu(|ui| {
                        for (page, name) in [(ToolsTab::LogRouting, "投送到主图"), (ToolsTab::RecordingRange, "连续记录区间")] {
                            if ui.button(name).clicked() {
                                state.tab = page;
                                ui.close_menu();
                            }
                        }
                    });
                });
                ui.add_space(2.0);
                let plot_h = (ui.available_height() - 28.0).clamp(220.0, 680.0);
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
                                let selection = selected_host_files(state, &files);
                                let names: Vec<_> = selection.iter().map(|file| file.name()).collect();
                                let frequencies: Vec<_> = selection.iter().filter_map(|file| match file.id {
                                    HostFileId::Frequency(id) => Some(id),
                                    HostFileId::Log(_) => None,
                                }).collect();
                                if let Err(error) = state.frequency.plot(&frequency_files, &frequencies, &names,
                                    state.hold_curves, state.plot_mode_subplot, p)
                                {
                                    *status_toast = Some(error.to_string());
                                    state.frequency.pending = false;
                                }
                            }
                            state.frequency.panel.retheme_foundation(p.dark);
                            state.frequency.panel.render_workspace_plot(ui, p, plot_h, status_toast);
                        }
                    }
                    ToolsTab::LogGroups => {
                        sync_log_plot(state, snapshot);
                        let view = log_display_snapshot(snapshot, state.log_revision);
                        state.log_panel.render_log_page_plot(ui, &view, p, plot_h, status_toast);
                    }
                    ToolsTab::LogRouting => render_log_groups(ui, state, snapshot, runtime, p, status_toast),
                    ToolsTab::RecordingRange => render_recording_range(ui, state, snapshot, runtime, p, status_toast),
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
    } else {
        theme::card_frame(p).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                theme::section_title(ui, "上位机数据分析工具", None, p);
                ui.separator();
                ui.selectable_value(&mut state.tab, ToolsTab::TableImport, "频响/表格");
                ui.selectable_value(&mut state.tab, ToolsTab::LogGroups, "日志/传感器");
                ui.selectable_value(&mut state.tab, ToolsTab::RecordingRange, "连续记录");
            });
        });
        ui.add_space(6.0);
        match state.tab {
            ToolsTab::TableImport => render_table_import(ui, state, snapshot, runtime, p, status_toast),
            ToolsTab::RecordingRange => render_recording_range(ui, state, snapshot, runtime, p, status_toast),
            ToolsTab::LogGroups | ToolsTab::LogRouting => render_log_groups(ui, state, snapshot, runtime, p, status_toast),
        }
    }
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

fn render_recording_range(
    ui: &mut egui::Ui,
    state: &mut ToolsViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    theme::card_frame(p).show(ui, |ui| {
        theme::section_title(ui, "连续记录任意区间定位与全量流式导出", Some("支持二进制、普通 DAT、ZIP/gzip 与 DASP 目录"), p);
        ui.add_space(8.0);

        if state.rec_path.is_none() {
            if let Some(ds) = snapshot.datasets.iter().find(|d| Some(d.id) == snapshot.active_dataset) {
                state.rec_path = Some(ds.source.clone());
            }
        }

        ui.horizontal_wrapped(|ui| {
            if ui.button("选择记录目录…").clicked() {
                if let Some(dir) = dialogs::pick_folder("选择连续记录目录") {
                    state.rec_path = Some(dir);
                }
            }
            if ui.button("选择单个记录分段…").clicked() {
                if let Some(file) = dialogs::open_file("选择连续记录文件", &[("记录文件 (*.bin;*.dat;*.zip;*.gz;*.json;*.par;*.sts)", "*.bin;*.dat;*.zip;*.gz;*.json;*.par;*.sts")]) {
                    state.rec_path = Some(file);
                }
            }
            if let Some(rp) = &state.rec_path {
                ui.label(egui::RichText::new(rp.display().to_string()).color(p.accent));
            }
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            ui.label("起始样本索引:");
            ui.add(egui::DragValue::new(&mut state.rec_start).speed(1024.0));
            ui.label("结束样本索引:");
            ui.add(egui::DragValue::new(&mut state.rec_end).speed(1024.0));
            if let Some(path) = state.rec_path.clone() {
                if theme::primary_button(ui, "载入所选区间", p).clicked() {
                    let end = state.rec_end.max(state.rec_start + 64);
                    runtime.request(Request::LoadRecordingRange {
                        path: path.clone(),
                        start: state.rec_start,
                        end,
                    });
                    *status_toast = Some(format!("正在定位并读取区间 [{}..{}]", state.rec_start, end));
                }
                if ui.button("流式导出完整原始 CSV").clicked() {
                    if let Some(target) = dialogs::save_file("流式导出完整连续记录 CSV", "recording_full.csv", "csv", dialogs::CSV_FILTERS) {
                        runtime.request(Request::ExportRecording { source: path, target });
                        *status_toast = Some("已启动后台流式 CSV 导出…".into());
                    }
                }
            }
        });
    });
}

fn render_log_groups(
    ui: &mut egui::Ui,
    state: &mut ToolsViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    theme::card_frame(p).show(ui, |ui| {
        theme::section_title(ui, "传感器 / SN / HAC 日志分组与绘图", None, p);
        ui.add_space(6.0);
        if snapshot.workspace.log_sources.is_empty() {
            ui.label(egui::RichText::new("当前工作区尚未加载带分组的传感器/SN 日志文件。请先打开或通过表格向导以「传感器日志」导入。").color(p.muted_text));
            return;
        }
        if state.selected_log_key.is_empty() || !snapshot.workspace.log_sources.contains_key(&state.selected_log_key) {
            if let Some(first) = snapshot.workspace.log_sources.keys().next() {
                state.selected_log_key = first.clone();
                state.log_opts = log_defaults(&snapshot.workspace.log_sources[first]);
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.label("日志数据源:");
            let selected_name = snapshot.workspace.log_sources.get(&state.selected_log_key)
                .map_or("", |source| source.file_name.as_str());
            egui::ComboBox::from_id_source("log_src_combo")
                .selected_text(selected_name)
                .show_ui(ui, |ui| {
                    for (key, src) in &snapshot.workspace.log_sources {
                        if ui.selectable_value(&mut state.selected_log_key, key.clone(), &src.file_name).changed() {
                            state.log_opts = log_defaults(src);
                        }
                    }
                });
            for (plot, label) in [(&snapshot.log_upper, "读取上图设置"), (&snapshot.log_lower, "读取下图设置")] {
                if let Some(plot) = plot {
                    if ui.button(label).clicked() {
                        state.selected_log_key.clone_from(&plot.source);
                        state.log_opts = plot.options.clone();
                    }
                }
            }
        });

        let Some(source) = snapshot.workspace.log_sources.get(&state.selected_log_key) else { return };
        if state.log_opts.group >= source.groups.len() {
            state.log_opts = log_defaults(source);
        }
        if let Some(current) = source.groups.get(state.log_opts.group) {
            ui.horizontal_wrapped(|ui| {
                ui.label("通道分组:");
                egui::ComboBox::from_id_source("log_grp_combo")
                    .selected_text(&current.name)
                    .show_ui(ui, |ui| {
                        for (idx, g) in source.groups.iter().enumerate() {
                            if ui.selectable_value(&mut state.log_opts.group, idx, &g.name).changed() {
                                state.log_opts.channels.clone_from(&g.indices);
                            }
                        }
                    });
            });
        }

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("样本范围 (1..={}):", source.rows));
            ui.add(egui::DragValue::new(&mut state.log_opts.start).clamp_range(1..=source.rows.max(1)).prefix("起 "));
            let mut end_val = state.log_opts.end.unwrap_or(source.rows);
            if ui.add(egui::DragValue::new(&mut end_val).clamp_range(1..=source.rows.max(1)).prefix("止 ")).changed() {
                state.log_opts.end = Some(end_val);
            }
            ui.checkbox(&mut state.log_opts.demean, "去均值 (Demean)");
        });

        if let Some(group) = source.groups.get(state.log_opts.group) {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.small_button("全选本组").clicked() {
                    state.log_opts.channels = group.indices.clone();
                }
                if ui.small_button("清空选择").clicked() {
                    state.log_opts.channels.clear();
                }
            });
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    for (&col_idx, label) in group.indices.iter().zip(&group.labels) {
                        let mut sel = state.log_opts.channels.contains(&col_idx);
                        if ui.checkbox(&mut sel, label).changed() {
                            if sel {
                                state.log_opts.channels.push(col_idx);
                            } else {
                                state.log_opts.channels.retain(|&v| v != col_idx);
                            }
                        }
                    }
                });
            });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(!snapshot.busy && !state.log_opts.channels.is_empty(), |ui| {
                    if theme::primary_button(ui, "投送到上图", p).clicked() {
                        runtime.request(Request::PlotLog {
                            source: state.selected_log_key.clone(),
                            options: state.log_opts.clone(),
                            slot: PlotSlot::Upper,
                        });
                        *status_toast = Some("已投送日志分组曲线到「振动与频谱」上图".into());
                    }
                    if ui.button("投送到下图").clicked() {
                        runtime.request(Request::PlotLog {
                            source: state.selected_log_key.clone(),
                            options: state.log_opts.clone(),
                            slot: PlotSlot::Lower,
                        });
                        *status_toast = Some("已投送日志分组曲线到「振动与频谱」下图".into());
                    }
                    if ui.button("投送图窗 3").clicked() {
                        runtime.request(Request::PlotLog {
                            source: state.selected_log_key.clone(),
                            options: state.log_opts.clone(),
                            slot: PlotSlot::Third,
                        });
                    }
                });
            });
        }
    });
}

fn log_defaults(source: &logs::Source) -> logs::Options {
    logs::Options { channels: source.groups.first().map_or_else(Vec::new, |group| group.indices.clone()), ..Default::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn point(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
        fn text_position(shape: &egui::Shape, label: &str) -> Option<egui::Pos2> {
            match shape {
                egui::Shape::Text(text) if text.galley.text() == label =>
                    Some(text.pos + text.galley.size() / 2.),
                egui::Shape::Vec(shapes) => shapes.iter().find_map(|shape| text_position(shape, label)),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|shape| text_position(&shape.shape, label))
            .unwrap_or_else(|| panic!("missing button {label}"))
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

        click(&mut state, point(&subplots, "删除"), egui::Modifiers::NONE);
        assert!(!state.frequency.panel.foundation_has_data());
        assert!(host_frequency::files(&snapshot).iter().all(|file| !state.frequency.is_open(file.id)));
        assert_eq!(host_frequency::files(&runtime.snapshot()).len(), 2);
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
        let cleared = wait(&|view| view.log_page.is_none());
        frame(&mut state, &cleared, vec![], egui::Modifiers::NONE);
        assert!(state.host_file_order.is_empty());
        assert!(!state.frequency.panel.foundation_has_data());
        assert_eq!(cleared.workspace.log_sources.len(), 2);
        assert_eq!(host_frequency::files(&cleared).len(), 1);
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
            "2026-11-18 09:00:01 20 200\n",
            "2026-11-18 09:00:02 30 300\n",
        )).unwrap();
        std::fs::write(&second, concat!(
            "Time SN_PS_H1(um) SN_PS_H2(um)\n",
            "2026-11-19 12:00:00 100 1000\n",
            "2026-11-19 12:00:01 200 2000\n",
            "2026-11-19 12:00:02 300 3000\n",
        )).unwrap();
        runtime.request(Request::LoadMany { paths: vec![path.clone(), second.clone()] });
        let wait = |ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let snapshot = runtime.snapshot();
                if !snapshot.busy && ready(&snapshot) { return snapshot; }
                assert!(Instant::now() < deadline, "{}: {:?}", snapshot.status, snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let loaded = wait(&|view| view.workspace.log_sources.len() == 2);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(second).unwrap();
        let ctx = egui::Context::default();
        let mut state = ToolsViewState::default();
        let palette = Palette::of(false);
        let frame = |state: &mut ToolsViewState, snapshot: &Snapshot, events: Vec<egui::Event>| {
            let modifiers = events.iter().find_map(|event| {
                if let egui::Event::PointerButton { modifiers, .. } = event { Some(*modifiers) } else { None }
            }).unwrap_or_default();
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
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
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.contains("2026-11-18 09:00:01"));
        assert!(csv.contains("-10"));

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
        let both_frame = frame(&mut state, &together, vec![]);
        let log_view = log_display_snapshot(&together, state.log_revision);
        let mut csv = Vec::new();
        state.log_panel.write_csv(&log_view, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let mut record = csv::Reader::from_reader(csv.as_slice());
        let row = record.records().next().unwrap().unwrap();
        assert_eq!((&row[0], &row[1], &row[6], &row[7]),
            ("2026-11-18 09:00:01", "2", "2026-11-19 12:00:00", "1"));

        let hold = point(&both_frame, "保持曲线:关");
        click(&mut state, &together, hold, egui::Modifiers::NONE);
        click(&mut state, &together, second_row, egui::Modifiers::NONE);
        let held = wait(&|view| view.log_page.as_ref().is_some_and(|plot| plot.curves.len() == 6));
        assert!(Arc::ptr_eq(&together.log_page.as_ref().unwrap().curves[0].data,
            &held.log_page.as_ref().unwrap().curves[0].data));
        let held_frame = frame(&mut state, &held, vec![]);
        click(&mut state, &held, point(&held_frame, "删除"), egui::Modifiers::NONE);
        let remaining = wait(&|view| view.log_page.as_ref().is_some_and(|plot| {
            plot.curves.len() == 2 && !plot.files.contains(&second_name)
        }));
        assert_eq!(remaining.workspace.log_sources.len(), 2);
        assert_eq!(remaining.workspace_upper, loaded.workspace_upper);

        state.plot_mode_subplot = true;
        sync_log_plot(&mut state, &remaining);
        let subplots = crate::plot::collect_series(
            &log_display_snapshot(&remaining, state.log_revision), &state.log_panel, PlotSlot::Upper, &[], false);
        assert_eq!(subplots.2, "Subplots");
        assert_eq!(subplots.0.len(), 2);
        assert!(subplots.0[0].y.iter().all(|&y| (1. ..=2.).contains(&y)));
        assert!(subplots.0[1].y.iter().all(|&y| (0. ..=1.).contains(&y)));
    }
}
