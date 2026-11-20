use crate::{dialogs, theme::{self, Palette}};
use egui_plot::{Legend, Line, Plot, PlotPoints};
use std::{path::PathBuf, sync::{Arc, Weak}};
use vna_core::logs;
use vna_formats::{
    external_import::{self, FrfEncoding, Imported, Kind as ImportKind, Options as ImportOptions},
    sdm::{self, Sampling},
    tables::Table,
};
use vna_ui::runtime::{PlotSlot, Request, Runtime, Snapshot};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolsTab {
    TableImport,
    RecordingRange,
    LogGroups,
    BatchAndReadme,
}

const TRACE_SUBTABS: [&str; 5] = [
    "IDE Trace",
    "HAC Trace",
    "Cangfu Trace",
    "IDE Trans",
    "HAC Trans",
];

pub struct ToolsViewState {
    pub tab: ToolsTab,
    pub trace_subtab: usize,
    pub plot_mode_subplot: bool,
    pub hold_curves: bool,
    pub trace_x_time: bool,
    pub trace_rename: String,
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
}

impl Default for ToolsViewState {
    fn default() -> Self {
        Self {
            tab: ToolsTab::TableImport,
            trace_subtab: 0,
            plot_mode_subplot: false,
            hold_curves: false,
            trace_x_time: false,
            trace_rename: String::new(),
            import_path: None,
            import_opts: ImportOptions::default(),
            sdm_source: None,
            sdm_draft: None,
            rec_path: None,
            rec_start: 0,
            rec_end: 262_144,
            selected_log_key: String::new(),
            log_opts: logs::Options::default(),
        }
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
    if snapshot.busy {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(&snapshot.status);
            if ui.button("取消").clicked() { runtime.request(Request::Stop); }
        });
    }

    let total_w = ui.available_width().max(200.0);
    let left_w = if total_w >= 680.0 { 280.0 } else { total_w };

    if total_w >= 680.0 {
        let col_h = ui.available_height().clamp(320.0, 920.0);
        ui.horizontal_top(|ui| {
            // Left column: 1. 数据 / 2. 分析设置 / 3. 操作 (matches py_vi_p3.png)
            ui.allocate_ui_with_layout(egui::vec2(left_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().id_source("vib_left_scroll").show(ui, |ui| {
                    theme::group_label_above(ui, "1. 数据", p);
                    theme::group_box_frame(p).show(ui, |ui| {
                        ui.columns(3, |cols| {
                            if cols[0].add_enabled(!snapshot.busy, egui::Button::new(egui::RichText::new("加载文件").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                                if let Some(path) = dialogs::open_file(
                                    "选择表格/Excel/SDM/测试文件",
                                    &[("表格与 SDM", "*.csv;*.txt;*.dat;*.xlsx;*.xls;*.xlsb;*.ods;*.sdm;*.rpt;*.para"), ("所有文件 (*.*)", "*.*")],
                                ) {
                                    state.import_path = Some(path.clone());
                                    state.import_opts = ImportOptions::default();
                                    state.tab = ToolsTab::TableImport;
                                    runtime.request(Request::InspectImport { path, sheet: None });
                                }
                            }
                            if cols[1].add_enabled(!snapshot.busy && snapshot.active_table.is_some(), egui::Button::new(egui::RichText::new("删除").color(egui::Color32::WHITE).strong()).fill(p.danger).min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                                if let Some(id) = snapshot.active_table {
                                    runtime.request(Request::RemoveTable { id });
                                }
                            }
                            if cols[2].add_enabled(!snapshot.busy && (!snapshot.tables.is_empty() || !snapshot.workspace.log_sources.is_empty()), egui::Button::new("清空全部").min_size(egui::vec2(cols[2].available_width(), 24.0))).clicked() {
                                runtime.request(Request::CloseDataSources);
                            }
                        });
                        ui.add_space(4.0);
                        theme::white_list_frame(p).show(ui, |ui| {
                            egui::ScrollArea::vertical().id_source("vib_file_list").max_height(100.0).auto_shrink([false, false]).show(ui, |ui| {
                                for entry in &snapshot.tables {
                                    let active = snapshot.active_table == Some(entry.id);
                                    if ui.selectable_label(active, entry.title()).clicked() && !active {
                                        runtime.request(Request::SelectTable { id: entry.id });
                                    }
                                }
                                for (key, src) in &snapshot.workspace.log_sources {
                                    let active = state.selected_log_key == *key;
                                    if ui.selectable_label(active, &src.file_name).clicked() {
                                        state.selected_log_key = key.clone();
                                        state.log_opts = log_defaults(src);
                                    }
                                }
                                if snapshot.tables.is_empty() && snapshot.workspace.log_sources.is_empty() {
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
                                if let Some(imported) = &snapshot.imported {
                                    for c in &imported.curves {
                                        ui.label(egui::RichText::new(&c.name).size(11.0));
                                    }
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
                                        }
                                    }
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            theme::gray_cell_label(ui, "样本范围", p);
                            ui.add(egui::DragValue::new(&mut state.log_opts.start).clamp_range(1..=10_000_000));
                            ui.label("至");
                            let mut end_v = state.log_opts.end.unwrap_or(1);
                            if ui.add(egui::DragValue::new(&mut end_v).clamp_range(1..=10_000_000)).changed() {
                                state.log_opts.end = Some(end_v);
                            }
                        });
                        theme::gray_cell_label(ui, "日志通道", p);
                        theme::white_list_frame(p).show(ui, |ui| {
                            egui::ScrollArea::vertical().id_source("vib_log_ch_list").max_height(88.0).auto_shrink([false, false]).show(ui, |ui| {
                                if let Some(src) = snapshot.workspace.log_sources.get(&state.selected_log_key) {
                                    if let Some(group) = src.groups.get(state.log_opts.group) {
                                        for &col_idx in &group.indices {
                                            let label = src.headers.get(col_idx).map_or("通道", String::as_str);
                                            let mut on = state.log_opts.channels.contains(&col_idx);
                                            if ui.checkbox(&mut on, label).changed() {
                                                if on { state.log_opts.channels.push(col_idx); }
                                                else { state.log_opts.channels.retain(|&v| v != col_idx); }
                                            }
                                        }
                                    }
                                } else {
                                    ui.allocate_space(egui::vec2(ui.available_width(), 64.0));
                                }
                            });
                        });
                    });

                    ui.add_space(5.0);
                    theme::group_label_above(ui, "3. 操作", p);
                    theme::group_box_frame(p).show(ui, |ui| {
                        ui.columns(2, |cols| {
                            let can_plot = !snapshot.busy && !state.log_opts.channels.is_empty() && !state.selected_log_key.is_empty();
                            if cols[0].add_enabled(can_plot, egui::Button::new(egui::RichText::new("绘图").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                                runtime.request(Request::PlotLog {
                                    source: state.selected_log_key.clone(),
                                    options: state.log_opts.clone(),
                                    slot: PlotSlot::Upper,
                                });
                                *status_toast = Some("已投送日志曲线到主图窗".into());
                            }
                            if cols[1].add_enabled(snapshot.imported.is_some() && !snapshot.busy, egui::Button::new("导出当前数据").min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                                if let Some(path) = dialogs::save_file("导出 Excel 表格", "exported_table.xlsx", "xlsx", &[("Excel (*.xlsx)", "*.xlsx")]) {
                                    runtime.request(Request::ExportImportedTable { path });
                                }
                            }
                        });
                        ui.add_space(4.0);
                        ui.columns(2, |cols| {
                            let dm_txt = if state.log_opts.demean { "去均值:开" } else { "去均值:关" };
                            if cols[0].add_sized([cols[0].available_width(), 24.0], egui::Button::new(dm_txt)).clicked() {
                                state.log_opts.demean = !state.log_opts.demean;
                            }
                            let hold_txt = if state.hold_curves { "保持曲线:开" } else { "保持曲线:关" };
                            if cols[1].add_sized([cols[1].available_width(), 24.0], egui::Button::new(hold_txt)).clicked() {
                                state.hold_curves = !state.hold_curves;
                            }
                        });
                    });
                });
            });
            ui.add_space(8.0);
            let right_w = ui.available_width().max(200.0);
            ui.allocate_ui_with_layout(egui::vec2(right_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if theme::tab_button(ui, state.tab == ToolsTab::TableImport, "频响分析", p).clicked() {
                        state.tab = ToolsTab::TableImport;
                    }
                    if theme::tab_button(ui, state.tab == ToolsTab::LogGroups, "日志 / 传感器", p).clicked() {
                        state.tab = ToolsTab::LogGroups;
                    }
                    if theme::tab_button(ui, state.tab == ToolsTab::RecordingRange, "连续记录区间", p).clicked() {
                        state.tab = ToolsTab::RecordingRange;
                    }
                    if theme::tab_button(ui, state.tab == ToolsTab::BatchAndReadme, "批量报告", p).clicked() {
                        state.tab = ToolsTab::BatchAndReadme;
                    }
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
                            theme::plot_paper_frame(p).show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.label(egui::RichText::new("频响曲线").size(12.0).strong().color(p.text));
                                });
                                Plot::new("vib_frf_canvas").height(plot_h).legend(Legend::default())
                                    .x_axis_label("频率 (Hz)").y_axis_label("幅值")
                                    .show(ui, |plot_ui| {
                                        if let Some(imported) = &snapshot.imported {
                                            for (idx, c) in imported.curves.iter().enumerate() {
                                                let d = vna_ui::plot_data::workspace_curve(c, &Default::default());
                                                let pts: Vec<[f64; 2]> = d.x.iter().zip(d.y.iter())
                                                    .filter(|(x, y)| x.is_finite() && y.is_finite())
                                                    .map(|(&x, &y)| [x, y]).collect();
                                                plot_ui.line(Line::new(PlotPoints::new(pts)).name(&c.name).color(theme::trace_color(idx, p.dark)));
                                            }
                                        }
                                    });
                            });
                        }
                    }
                    ToolsTab::LogGroups => {
                        if !snapshot.workspace.log_sources.is_empty() {
                            egui::ScrollArea::vertical().id_source("vib_log_scroll").show(ui, |ui| {
                                render_log_groups(ui, state, snapshot, runtime, p, status_toast);
                            });
                        } else {
                            theme::plot_paper_frame(p).show(ui, |ui| {
                                ui.vertical_centered(|ui| {
                                    ui.label(egui::RichText::new("日志 / 传感器时程").size(12.0).strong().color(p.text));
                                });
                                Plot::new("vib_log_canvas").height(plot_h).legend(Legend::default())
                                    .x_axis_label("样本 / 时间").y_axis_label("数值")
                                    .show(ui, |_plot_ui| {});
                            });
                        }
                    }
                    ToolsTab::RecordingRange => render_recording_range(ui, state, snapshot, runtime, p, status_toast),
                    ToolsTab::BatchAndReadme => render_batch_readme(ui, snapshot, p),
                }
            });
        });
    } else {
        theme::card_frame(p).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                theme::section_title(ui, "上位机数据分析工具", None, p);
                ui.separator();
                ui.selectable_value(&mut state.tab, ToolsTab::TableImport, "频响/表格");
                ui.selectable_value(&mut state.tab, ToolsTab::LogGroups, "日志/传感器");
                ui.selectable_value(&mut state.tab, ToolsTab::RecordingRange, "连续记录");
                ui.selectable_value(&mut state.tab, ToolsTab::BatchAndReadme, "报告&Readme");
            });
        });
        ui.add_space(6.0);
        match state.tab {
            ToolsTab::TableImport => render_table_import(ui, state, snapshot, runtime, p, status_toast),
            ToolsTab::RecordingRange => render_recording_range(ui, state, snapshot, runtime, p, status_toast),
            ToolsTab::LogGroups => render_log_groups(ui, state, snapshot, runtime, p, status_toast),
            ToolsTab::BatchAndReadme => render_batch_readme(ui, snapshot, p),
        }
    }
}

pub fn render_trace_tools_page(
    ui: &mut egui::Ui,
    state: &mut ToolsViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    if snapshot.busy {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(&snapshot.status);
            if ui.button("取消").clicked() { runtime.request(Request::Stop); }
        });
    }

    let total_w = ui.available_width().max(240.0);
    let left_w = if total_w >= 680.0 { 280.0 } else { total_w };
    let col_h = ui.available_height().clamp(340.0, 920.0);
    let active_tab_name = TRACE_SUBTABS[state.trace_subtab.min(TRACE_SUBTABS.len() - 1)];

    let render_trace_left = |ui: &mut egui::Ui, state: &mut ToolsViewState| {
        // 1. 数据 (matches py_vi_p4.png)
        theme::group_label_above(ui, "1. 数据", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.columns(3, |cols| {
                if cols[0].add_enabled(!snapshot.busy, egui::Button::new(egui::RichText::new("加载文件").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                    if let Some(path) = dialogs::open_file("打开减振器测试文件", dialogs::DATA_FILTERS) {
                        state.import_path = Some(path.clone());
                        runtime.request(Request::Load { path });
                    }
                }
                if cols[1].add_enabled(!snapshot.busy && snapshot.active_table.is_some(), egui::Button::new(egui::RichText::new("删除").color(egui::Color32::WHITE).strong()).fill(p.danger).min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                    if let Some(id) = snapshot.active_table {
                        runtime.request(Request::RemoveTable { id });
                    }
                }
                if cols[2].add_enabled(!snapshot.busy && (!snapshot.tables.is_empty() || !snapshot.workspace.log_sources.is_empty()), egui::Button::new("清空全部").min_size(egui::vec2(cols[2].available_width(), 24.0))).clicked() {
                    runtime.request(Request::CloseDataSources);
                }
            });
            ui.add_space(4.0);
            let cur_file = state.import_path.as_ref()
                .and_then(|fp| fp.file_name()).and_then(|s| s.to_str())
                .unwrap_or("未选择文件");
            theme::gray_cell_bar(ui, cur_file, p);
            ui.horizontal(|ui| {
                theme::gray_cell_label(ui, "重命名", p);
                ui.add(egui::TextEdit::singleline(&mut state.trace_rename).desired_width(ui.available_width().max(80.0)).hint_text("输入别名"));
            });
            theme::white_list_frame(p).show(ui, |ui| {
                egui::ScrollArea::vertical().id_source("trace_file_list").max_height(88.0).auto_shrink([false, false]).show(ui, |ui| {
                    for entry in &snapshot.tables {
                        let active = snapshot.active_table == Some(entry.id);
                        if ui.selectable_label(active, entry.title()).clicked() && !active {
                            runtime.request(Request::SelectTable { id: entry.id });
                        }
                    }
                    for (key, src) in &snapshot.workspace.log_sources {
                        let active = state.selected_log_key == *key;
                        if ui.selectable_label(active, &src.file_name).clicked() {
                            state.selected_log_key = key.clone();
                            state.log_opts = log_defaults(src);
                        }
                    }
                    if snapshot.tables.is_empty() && snapshot.workspace.log_sources.is_empty() {
                        ui.allocate_space(egui::vec2(ui.available_width(), 60.0));
                    }
                });
            });
        });

        ui.add_space(5.0);
        // 2. <Tab> 设置 (matches py_vi_p4.png)
        theme::group_label_above(ui, &format!("2. {active_tab_name} 设置"), p);
        theme::group_box_frame(p).show(ui, |ui| {
            egui::Grid::new("trace_settings_grid").spacing([6.0, 4.0]).show(ui, |ui| {
                theme::gray_cell_label(ui, "X 轴", p);
                egui::ComboBox::from_id_source("trace_xaxis_combo")
                    .width(156.0)
                    .selected_text(if state.trace_x_time { "时间 (s)" } else { "样本序号" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.trace_x_time, false, "样本序号");
                        ui.selectable_value(&mut state.trace_x_time, true, "时间 (s)");
                    });
                ui.end_row();
                theme::gray_cell_label(ui, "绘图模式", p);
                egui::ComboBox::from_id_source("trace_mode_combo")
                    .width(156.0)
                    .selected_text(if state.plot_mode_subplot { "子图" } else { "叠加" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.plot_mode_subplot, false, "叠加");
                        ui.selectable_value(&mut state.plot_mode_subplot, true, "子图");
                    });
                ui.end_row();
                theme::gray_cell_label(ui, "样本范围", p);
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut state.log_opts.start).clamp_range(1..=10_000_000));
                    ui.label("至");
                    let mut end_v = state.log_opts.end.unwrap_or(1);
                    if ui.add(egui::DragValue::new(&mut end_v).clamp_range(1..=10_000_000)).changed() {
                        state.log_opts.end = Some(end_v);
                    }
                });
                ui.end_row();
            });
            ui.add_space(3.0);
            theme::gray_cell_label(ui, "通道", p);
            theme::white_list_frame(p).show(ui, |ui| {
                egui::ScrollArea::vertical().id_source("trace_ch_list").max_height(88.0).auto_shrink([false, false]).show(ui, |ui| {
                    if let Some(src) = snapshot.workspace.log_sources.get(&state.selected_log_key) {
                        if let Some(group) = src.groups.get(state.log_opts.group) {
                            for &col_idx in &group.indices {
                                let label = src.headers.get(col_idx).map_or("通道", String::as_str);
                                let mut on = state.log_opts.channels.contains(&col_idx);
                                if ui.checkbox(&mut on, label).changed() {
                                    if on { state.log_opts.channels.push(col_idx); }
                                    else { state.log_opts.channels.retain(|&v| v != col_idx); }
                                }
                            }
                        }
                    } else if let Some(ds) = &snapshot.dataset {
                        for name in &ds.channel_names {
                            ui.label(egui::RichText::new(name).size(11.0));
                        }
                    } else {
                        ui.allocate_space(egui::vec2(ui.available_width(), 64.0));
                    }
                });
            });
        });

        ui.add_space(5.0);
        // 3. 操作 (2x2 button grid, matches py_vi_p4.png)
        theme::group_label_above(ui, "3. 操作", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.columns(2, |cols| {
                let can_plot = !snapshot.busy && !state.log_opts.channels.is_empty() && !state.selected_log_key.is_empty();
                if cols[0].add_enabled(can_plot, egui::Button::new(egui::RichText::new("绘图").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                    runtime.request(Request::PlotLog {
                        source: state.selected_log_key.clone(),
                        options: state.log_opts.clone(),
                        slot: PlotSlot::Upper,
                    });
                }
                if cols[1].add_enabled(snapshot.imported.is_some() && !snapshot.busy, egui::Button::new("导出当前数据").min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                    if let Some(path) = dialogs::save_file("导出 Excel 表格", "trace_export.xlsx", "xlsx", &[("Excel (*.xlsx)", "*.xlsx")]) {
                        runtime.request(Request::ExportImportedTable { path });
                    }
                }
            });
            ui.add_space(4.0);
            ui.columns(2, |cols| {
                let dm_txt = if state.log_opts.demean { "去均值:开" } else { "去均值:关" };
                if cols[0].add_sized([cols[0].available_width(), 24.0], egui::Button::new(dm_txt)).clicked() {
                    state.log_opts.demean = !state.log_opts.demean;
                }
                let hold_txt = if state.hold_curves { "保持曲线:开" } else { "保持曲线:关" };
                if cols[1].add_sized([cols[1].available_width(), 24.0], egui::Button::new(hold_txt)).clicked() {
                    state.hold_curves = !state.hold_curves;
                }
            });
        });
    };

    let render_trace_right = |ui: &mut egui::Ui, state: &mut ToolsViewState, status_toast: &mut Option<String>| {
        // 5 Underline tabs: IDE Trace | HAC Trace | Cangfu Trace | IDE Trans | HAC Trans (matches py_vi_p4.png)
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            for (idx, name) in TRACE_SUBTABS.iter().enumerate() {
                if theme::tab_button(ui, state.trace_subtab == idx, name, p).clicked() {
                    state.trace_subtab = idx;
                }
            }
        });
        ui.add_space(3.0);
        // Header info row: left 2 summary lines + right [时域图] [PSD图] buttons (matches py_vi_p4.png)
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                let fname = state.import_path.as_ref()
                    .and_then(|fp| fp.file_name()).and_then(|s| s.to_str()).unwrap_or("未选择");
                ui.label(egui::RichText::new(format!("当前 {active_tab_name} 文件：{fname}")).size(11.5).strong().color(p.text));
                ui.label(egui::RichText::new("模式 / X 轴 / 范围 / 采样率").size(10.5).color(p.muted_text));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("PSD图").clicked() {
                    *status_toast = Some("已切换至 PSD 视图".into());
                }
                if ui.button("时域图").clicked() {
                    *status_toast = Some("已切换至时域视图".into());
                }
            });
        });
        ui.add_space(4.0);
        if state.import_path.is_some() && snapshot.import_preview.is_some() {
            render_table_import(ui, state, snapshot, runtime, p, status_toast);
        } else {
            let each_h = ((ui.available_height() - 48.0) * 0.5).clamp(140.0, 340.0);
            theme::plot_paper_frame(p).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(format!("{active_tab_name} 时域图")).size(11.5).strong().color(p.text));
                });
                Plot::new(("trace_time_plot", state.trace_subtab)).height(each_h).legend(Legend::default())
                    .x_axis_label(if state.trace_x_time { "时间 (s)" } else { "样本序号" })
                    .y_axis_label("幅值")
                    .show(ui, |_plot_ui| {});
            });
            ui.add_space(6.0);
            theme::plot_paper_frame(p).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(egui::RichText::new(format!("{active_tab_name} PSD图")).size(11.5).strong().color(p.text));
                });
                Plot::new(("trace_psd_plot", state.trace_subtab)).height(each_h).legend(Legend::default())
                    .x_axis_label("频率 (Hz)")
                    .y_axis_label("PSD")
                    .show(ui, |_plot_ui| {});
            });
        }
    };

    if total_w >= 680.0 {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(egui::vec2(left_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().id_source("trace_left_scroll").show(ui, |ui| {
                    render_trace_left(ui, state);
                });
            });
            ui.add_space(8.0);
            let right_w = ui.available_width().max(200.0);
            ui.allocate_ui_with_layout(egui::vec2(right_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                render_trace_right(ui, state, status_toast);
            });
        });
    } else {
        render_trace_left(ui, state);
        ui.add_space(6.0);
        render_trace_right(ui, state, status_toast);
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

fn render_batch_readme(ui: &mut egui::Ui, snapshot: &Snapshot, p: Palette) {
    ui.columns(2, |cols| {
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                let title = if snapshot.load_report.as_ref().is_some_and(|report| report.refreshing) {
                    "刷新结果报告"
                } else { "批量导入结果报告" };
                theme::section_title(ui, title, None, p);
                ui.add_space(6.0);
                if let Some(rep) = &snapshot.load_report {
                    ui.label(egui::RichText::new(rep.summary()).strong().color(p.accent));
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical().id_source("load-results").max_height(360.0).show(ui, |ui| {
                        for item in &rep.outcomes {
                            ui.horizontal(|ui| {
                                let name = item.path.file_name().unwrap_or_default().to_string_lossy();
                                match &item.result {
                                    Ok(()) => {
                                        theme::pill_badge(ui, "成功", p.success, egui::Color32::WHITE);
                                        ui.label(name);
                                    }
                                    Err(err) => {
                                        theme::pill_badge(ui, "失败", p.danger, egui::Color32::WHITE);
                                        ui.label(format!("{name} — {err}"));
                                    }
                                }
                            });
                        }
                    });
                } else {
                    ui.label(egui::RichText::new("一次打开多个文件后将在此显示逐文件导入结果。").color(p.muted_text));
                }
            });
        });

        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "匹配到的工况 readme.txt 全文", None, p);
                ui.add_space(6.0);
                if let Some(readme) = &snapshot.readme {
                    if let Some(rp) = &readme.path {
                        ui.label(egui::RichText::new(format!("来源：{}", rp.display())).size(11.0).color(p.muted_text));
                    }
                    ui.add_space(4.0);
                    let mut text = readme.text.clone();
                    egui::ScrollArea::vertical().id_source("condition-readme").max_height(360.0).show(ui, |ui| {
                        ui.add(egui::TextEdit::multiline(&mut text).desired_width(f32::INFINITY).interactive(false));
                    });
                } else {
                    ui.label(egui::RichText::new("当前打开的数据未匹配到同目录工况 readme.txt。").color(p.muted_text));
                }
            });
        });
    });
}
