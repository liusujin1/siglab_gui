use crate::{dialogs, theme::{self, Palette}};
use std::path::PathBuf;
use vna_core::logs;
use vna_formats::external_import::{FrfEncoding, Kind as ImportKind, Options as ImportOptions};
use vna_ui::runtime::{PlotSlot, Request, Runtime, Snapshot};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ToolsTab {
    TableImport,
    RecordingRange,
    LogGroups,
    BatchAndReadme,
}

pub struct ToolsViewState {
    pub tab: ToolsTab,
    // Table import state
    pub import_path: Option<PathBuf>,
    pub import_opts: ImportOptions,
    pub sdm_sample_freq: f64,
    pub sdm_update_rate: u32,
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
            import_path: None,
            import_opts: ImportOptions::default(),
            sdm_sample_freq: 2560.0,
            sdm_update_rate: 1,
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
    theme::card_frame(p).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            theme::section_title(ui, "数据导入、连续记录与日志工具", None, p);
            ui.separator();
            ui.selectable_value(&mut state.tab, ToolsTab::TableImport, "表格 / Excel / SDM 向导");
            ui.selectable_value(&mut state.tab, ToolsTab::RecordingRange, "连续记录区间与导出");
            ui.selectable_value(&mut state.tab, ToolsTab::LogGroups, "传感器 / SN 日志分组");
            ui.selectable_value(&mut state.tab, ToolsTab::BatchAndReadme, "批量导入报告 & Readme");
        });
    });

    ui.add_space(8.0);

    match state.tab {
        ToolsTab::TableImport => render_table_import(ui, state, snapshot, runtime, p, status_toast),
        ToolsTab::RecordingRange => render_recording_range(ui, state, snapshot, runtime, p, status_toast),
        ToolsTab::LogGroups => render_log_groups(ui, state, snapshot, runtime, p, status_toast),
        ToolsTab::BatchAndReadme => render_batch_readme(ui, snapshot, p),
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
            if theme::primary_button(ui, "选择表格 / Excel / SDM 文件", p).clicked() {
                if let Some(path) = dialogs::open_file(
                    "选择表格/Excel/SDM 文件",
                    &[
                        ("表格与 SDM (*.csv;*.txt;*.dat;*.xlsx;*.xls;*.sdm;*.rpt;*.para)", "*.csv;*.txt;*.dat;*.xlsx;*.xls;*.sdm;*.rpt;*.para"),
                        ("所有文件 (*.*)", "*.*"),
                    ],
                ) {
                    state.import_path = Some(path.clone());
                    state.import_opts.value_columns.clear();
                    runtime.request(Request::InspectImport { path, sheet: None });
                }
            }
            if snapshot.imported.is_some() {
                if ui.button("导出当前原始表格为 Excel").clicked() {
                    if let Some(path) = dialogs::save_file("导出 Excel 表格", "exported_table.xlsx", "xlsx", &[("Excel (*.xlsx)", "*.xlsx")]) {
                        runtime.request(Request::ExportImportedTable { path });
                    }
                }
            }
            if let Some(path) = &state.import_path {
                ui.label(egui::RichText::new(path.display().to_string()).size(11.5).color(p.muted_text));
            }
        });

        ui.add_space(8.0);

        if let Some(table) = &snapshot.import_preview {
            ui.horizontal_wrapped(|ui| {
                if !snapshot.import_sheets.is_empty() {
                    let cur_sheet = state
                        .import_opts
                        .sheet
                        .clone()
                        .unwrap_or_else(|| snapshot.import_sheets[0].clone());
                    ui.label("工作表:");
                    egui::ComboBox::from_id_source("imp_sheet")
                        .selected_text(&cur_sheet)
                        .show_ui(ui, |ui| {
                            for sh in &snapshot.import_sheets {
                                if ui.selectable_label(cur_sheet == *sh, sh).clicked() {
                                    state.import_opts.sheet = Some(sh.clone());
                                    if let Some(path) = state.import_path.clone() {
                                        runtime.request(Request::InspectImport { path, sheet: Some(sh.clone()) });
                                    }
                                }
                            }
                        });
                }

                ui.label("类型:");
                egui::ComboBox::from_id_source("imp_kind")
                    .selected_text(format!("{:?}", state.import_opts.kind))
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        for (k, l) in [
                            (ImportKind::Auto, "自动识别"),
                            (ImportKind::Time, "时域数据"),
                            (ImportKind::Psd, "PSD 功率谱"),
                            (ImportKind::Frf, "FRF 传递函数"),
                            (ImportKind::Xy, "普通 XY"),
                            (ImportKind::Log, "传感器日志"),
                        ] {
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
            ui.horizontal_wrapped(|ui| {
                ui.strong("选择数据列（空表示全部）:");
                for (idx, header) in table.headers.iter().enumerate() {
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
                if theme::primary_button(ui, "按以上配置导入数据集 / 工作区", p).clicked() {
                    runtime.request(Request::Import {
                        path,
                        options: state.import_opts.clone(),
                    });
                    *status_toast = Some("已提交表格导入任务…".into());
                }
            }

            ui.add_space(8.0);
            ui.label(egui::RichText::new(format!("数据预览（共 {} 列 × {} 行，显示前 25 行）", table.headers.len(), table.rows.len())).color(p.muted_text));
            egui::ScrollArea::both().max_height(290.0).show(ui, |ui| {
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
        } else {
            ui.label(egui::RichText::new("点击「选择表格 / Excel / SDM 文件」预览表头与行数据，支持中文 GB18030/UTF-16 文本与多工作表 Excel。").color(p.muted_text));
        }

        // SDM live rate override for currently active dataset
        if let Some(active_id) = snapshot.active_dataset {
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                ui.strong("已打开 SDM 采样率修正:");
                ui.add(egui::DragValue::new(&mut state.sdm_sample_freq).prefix("采样率 ").suffix(" Hz").clamp_range(1.0..=1e6));
                ui.add(egui::DragValue::new(&mut state.sdm_update_rate).prefix("更新倍率 ").clamp_range(1..=1000));
                if ui.button("应用到当前 SDM 数据集").clicked() {
                    runtime.request(Request::AdjustSdm {
                        id: active_id,
                        sampling: vna_formats::sdm::Sampling {
                            sample_frequency_hz: state.sdm_sample_freq,
                            update_rate: state.sdm_update_rate,
                        },
                    });
                }
            });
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
            }
        }
        let Some(source) = snapshot.workspace.log_sources.get(&state.selected_log_key) else {
            return;
        };

        ui.horizontal_wrapped(|ui| {
            ui.label("日志数据源:");
            egui::ComboBox::from_id_source("log_src_combo")
                .selected_text(&source.file_name)
                .show_ui(ui, |ui| {
                    for (key, src) in &snapshot.workspace.log_sources {
                        if ui.selectable_value(&mut state.selected_log_key, key.clone(), &src.file_name).changed() {
                            state.log_opts = logs::Options::default();
                        }
                    }
                });

            if !source.groups.is_empty() {
                let g_idx = state.log_opts.group.min(source.groups.len() - 1);
                ui.label("通道分组:");
                egui::ComboBox::from_id_source("log_grp_combo")
                    .selected_text(&source.groups[g_idx].name)
                    .show_ui(ui, |ui| {
                        for (idx, g) in source.groups.iter().enumerate() {
                            if ui.selectable_value(&mut state.log_opts.group, idx, &g.name).changed() {
                                state.log_opts.channels.clear();
                            }
                        }
                    });
            }
        });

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
            ui.horizontal(|ui| {
                ui.add_enabled_ui(!state.log_opts.channels.is_empty(), |ui| {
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
                });
            });
        }
    });
}

fn render_batch_readme(ui: &mut egui::Ui, snapshot: &Snapshot, p: Palette) {
    ui.columns(2, |cols| {
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "批量导入结果报告", None, p);
                ui.add_space(6.0);
                if let Some(rep) = &snapshot.load_report {
                    ui.label(egui::RichText::new(rep.summary()).strong().color(p.accent));
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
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
                    egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                        ui.add(egui::TextEdit::multiline(&mut text).desired_width(f32::INFINITY).interactive(false));
                    });
                } else {
                    ui.label(egui::RichText::new("当前打开的数据未匹配到同目录工况 readme.txt。").color(p.muted_text));
                }
            });
        });
    });
}
