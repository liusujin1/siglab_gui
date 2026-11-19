use crate::theme::{self, Palette};
use std::collections::BTreeSet;
use vna_core::{
    coupling::{Direction, MatrixGroup},
    curves::DerivationOptions,
    mimo::EstimateOptions,
    traces::TraceKind,
    workspace::Command as WsCommand,
};
use vna_ui::runtime::{MimoRequest, MimoTarget, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest};

pub struct WorkspaceViewState {
    pub selected_ids: BTreeSet<u64>,
    pub add_channel: usize,
    pub add_trace: TraceKind,
    pub op_name: String,
    pub op_unit: String,
    pub left_id: Option<u64>,
    pub right_id: Option<u64>,
    pub split_hz: f64,
    pub synth_rate: f64,
    pub synth_count: usize,
    pub synth_seed: u64,
    pub rename_text: String,
}

impl Default for WorkspaceViewState {
    fn default() -> Self {
        Self {
            selected_ids: BTreeSet::new(),
            add_channel: 0,
            add_trace: TraceKind::Psd,
            op_name: "派生曲线".into(),
            op_unit: "(m/s^2)^2/Hz".into(),
            left_id: None,
            right_id: None,
            split_hz: 50.0,
            synth_rate: 1024.0,
            synth_count: 4096,
            synth_seed: 42,
            rename_text: String::new(),
        }
    }
}

pub fn render_workspace_page(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    // Top action bar
    theme::card_frame(p).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            theme::section_title(
                ui,
                "曲线工作区",
                Some(&format!("共 {} 条曲线", snapshot.workspace.curves.len())),
                p,
            );
            ui.separator();
            ui.add_enabled_ui(snapshot.workspace_can_undo, |ui| {
                if ui.button("↩ 撤销").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Undo)));
                }
            });
            ui.add_enabled_ui(snapshot.workspace_can_redo, |ui| {
                if ui.button("↪ 重做").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Redo)));
                }
            });
            if ui.button("打开工作区").clicked() {
                if let Some(path) = crate::dialogs::open_file("打开曲线工作区", crate::dialogs::WORKSPACE_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::Open { path }));
                }
            }
            if ui.button("保存工作区").clicked() {
                if let Some(path) = crate::dialogs::save_file("保存曲线工作区", "workspace.vnaworkspace", "vnaworkspace", crate::dialogs::WORKSPACE_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::Save { path }));
                }
            }
            if ui.button("导入曲线 CSV").clicked() {
                if let Some(path) = crate::dialogs::open_file("导入曲线", crate::dialogs::CSV_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::ImportCurve { path }));
                }
            }
            if !state.selected_ids.is_empty() {
                if theme::primary_button(ui, "投送到上图", p).clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Plot {
                        ids: state.selected_ids.iter().copied().collect(),
                        slot: PlotSlot::Upper,
                    }));
                    *status_toast = Some("已将选中曲线投送到「振动分析」上图".into());
                }
                if ui.button("投送到下图").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Plot {
                        ids: state.selected_ids.iter().copied().collect(),
                        slot: PlotSlot::Lower,
                    }));
                    *status_toast = Some("已将选中曲线投送到「振动分析」下图".into());
                }
                if ui.button("批量导出 CSV").clicked() {
                    if let Some(dir) = crate::dialogs::pick_folder("选择曲线导出目录") {
                        runtime.request(Request::Workspace(WorkspaceRequest::ExportCurves {
                            ids: state.selected_ids.iter().copied().collect(),
                            directory: dir,
                        }));
                    }
                }
                if theme::danger_button(ui, "删除选中", p).clicked() {
                    let ids: Vec<_> = state.selected_ids.iter().copied().collect();
                    state.selected_ids.clear();
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Delete { ids })));
                }
            }
            if !snapshot.workspace_upper.is_empty() || !snapshot.workspace_lower.is_empty() {
                if ui.small_button("清除主图投送").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot: PlotSlot::Upper }));
                    runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot: PlotSlot::Lower }));
                }
            }
        });
    });

    ui.add_space(8.0);

    ui.columns(2, |cols| {
        // Left: Curve table
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                // Quick add from current analysis
                if let Some(analysis) = &snapshot.analysis {
                    theme::soft_panel_frame(p).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong("从当前分析加入:");
                            let ch_name = analysis
                                .channels
                                .get(state.add_channel)
                                .map_or("通道", |c| c.name.as_str());
                            egui::ComboBox::from_id_source("ws_add_ch")
                                .selected_text(ch_name)
                                .width(100.0)
                                .show_ui(ui, |ui| {
                                    for (idx, ch) in analysis.channels.iter().enumerate() {
                                        ui.selectable_value(&mut state.add_channel, idx, &ch.name);
                                    }
                                });
                            egui::ComboBox::from_id_source("ws_add_tr")
                                .selected_text(format!("{:?}", state.add_trace))
                                .width(110.0)
                                .show_ui(ui, |ui| {
                                    for &(kind, label) in crate::plot::ALL_TRACES {
                                        if kind != TraceKind::Xy {
                                            ui.selectable_value(&mut state.add_trace, kind, label);
                                        }
                                    }
                                });
                            if theme::primary_button(ui, "+ 加入工作区", p).clicked() {
                                runtime.request(Request::Workspace(WorkspaceRequest::AddAnalysis {
                                    channel: state.add_channel.min(analysis.channels.len().saturating_sub(1)),
                                    trace: state.add_trace,
                                }));
                            }
                        });
                    });
                    ui.add_space(6.0);
                }

                egui::ScrollArea::vertical().id_source("ws_curve_list").max_height(460.0).show(ui, |ui| {
                    if snapshot.workspace.curves.is_empty() {
                        ui.label(egui::RichText::new("工作区为空。可在上方将当前分析通道加入工作区，或打开已保存的 .vnaworkspace / .vna 文件。").color(p.muted_text));
                    } else {
                        egui::Grid::new("ws_table").striped(true).spacing([8.0, 5.0]).show(ui, |ui| {
                            ui.strong("选");
                            ui.strong("ID");
                            ui.strong("名称");
                            ui.strong("类型");
                            ui.strong("单位");
                            ui.strong("点数");
                            ui.end_row();
                            for c in &snapshot.workspace.curves {
                                let mut checked = state.selected_ids.contains(&c.id);
                                if ui.checkbox(&mut checked, "").changed() {
                                    if checked {
                                        state.selected_ids.insert(c.id);
                                        if state.left_id.is_none() {
                                            state.left_id = Some(c.id);
                                        } else if state.right_id.is_none() && state.left_id != Some(c.id) {
                                            state.right_id = Some(c.id);
                                        }
                                    } else {
                                        state.selected_ids.remove(&c.id);
                                    }
                                }
                                ui.label(format!("#{}", c.id));
                                ui.label(&c.name);
                                theme::pill_badge(ui, &format!("{:?}", c.trace), p.accent_soft, p.accent);
                                ui.label(if c.unit.is_empty() { "-" } else { &c.unit });
                                ui.label(format!("{}", c.data.axis().len()));
                                ui.end_row();
                            }
                        });
                    }
                });
            });
        });

        // Right: Operations (PSD add/sub/stitch, FRF derive, PSD time synthesis)
        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "工作区曲线运算", Some("所有运算均支持一键撤销 / 重做"), p);
                ui.add_space(6.0);

                let curves = &snapshot.workspace.curves;
                let curve_label = |id: Option<u64>| -> String {
                    id.and_then(|id| curves.iter().find(|c| c.id == id))
                        .map_or("请选择曲线".into(), |c| format!("#{} {}", c.id, c.name))
                };

                egui::Grid::new("ws_op_select").spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("曲线 A / 目标:");
                    egui::ComboBox::from_id_source("ws_left")
                        .selected_text(curve_label(state.left_id))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for c in curves {
                                ui.selectable_value(&mut state.left_id, Some(c.id), format!("#{} {} [{:?}]", c.id, c.name, c.trace));
                            }
                        });
                    ui.end_row();

                    ui.label("曲线 B / 传递率:");
                    egui::ComboBox::from_id_source("ws_right")
                        .selected_text(curve_label(state.right_id))
                        .width(240.0)
                        .show_ui(ui, |ui| {
                            for c in curves {
                                ui.selectable_value(&mut state.right_id, Some(c.id), format!("#{} {} [{:?}]", c.id, c.name, c.trace));
                            }
                        });
                    ui.end_row();

                    ui.label("结果名称:");
                    ui.add(egui::TextEdit::singleline(&mut state.op_name).desired_width(240.0));
                    ui.end_row();

                    ui.label("输出单位:");
                    ui.add(egui::TextEdit::singleline(&mut state.op_unit).desired_width(140.0));
                    ui.end_row();
                });

                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    if let (Some(left), Some(right)) = (state.left_id, state.right_id) {
                        if ui.button("PSD 相加 (A+B)").clicked() {
                            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::AddPower {
                                left,
                                right,
                                name: state.op_name.clone(),
                                subtract: false,
                            })));
                        }
                        if ui.button("PSD 相减 (A-B)").clicked() {
                            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::AddPower {
                                left,
                                right,
                                name: state.op_name.clone(),
                                subtract: true,
                            })));
                        }
                        if ui.button("FRF 正向派生 PSD").clicked() {
                            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::DerivePower {
                                psd: left,
                                transfer: right,
                                name: state.op_name.clone(),
                                output_unit: state.op_unit.clone(),
                                options: DerivationOptions::default(),
                                coherence_id: None,
                            })));
                        }
                        if ui.button("PSD 拼合").clicked() {
                            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Stitch {
                                left,
                                right,
                                name: state.op_name.clone(),
                                split_hz: state.split_hz,
                                blend_width_hz: None,
                            })));
                        }
                    } else {
                        ui.label(egui::RichText::new("选择曲线 A 和 B 以启用加减 / 拼合 / FRF 派生。").color(p.muted_text));
                    }
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("拼合分界频率 (Hz):");
                    ui.add(egui::DragValue::new(&mut state.split_hz).speed(1.0).clamp_range(0.01..=100000.0));
                });

                ui.separator();
                ui.strong("PSD 合成随机相位时程（基于曲线 A）");
                ui.horizontal_wrapped(|ui| {
                    ui.label("采样率:");
                    ui.add(egui::DragValue::new(&mut state.synth_rate).speed(10.0).clamp_range(10.0..=200000.0));
                    ui.label("点数:");
                    ui.add(egui::DragValue::new(&mut state.synth_count).speed(64.0).clamp_range(64..=262144));
                    ui.label("种子:");
                    ui.add(egui::DragValue::new(&mut state.synth_seed));
                    if let Some(id) = state.left_id {
                        if theme::primary_button(ui, "合成时程", p).clicked() {
                            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Synthesize {
                                id,
                                name: state.op_name.clone(),
                                sample_rate: state.synth_rate,
                                count: state.synth_count,
                                seed: state.synth_seed,
                            })));
                        }
                    }
                });

                if state.selected_ids.len() == 1 {
                    ui.separator();
                    let target_id = *state.selected_ids.iter().next().unwrap();
                    ui.horizontal(|ui| {
                        ui.label(format!("重命名 #{target_id}:"));
                        ui.add(egui::TextEdit::singleline(&mut state.rename_text).desired_width(160.0));
                        if ui.button("应用重命名").clicked() && !state.rename_text.trim().is_empty() {
                            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Rename {
                                id: target_id,
                                name: state.rename_text.trim().to_string(),
                            })));
                        }
                    });
                }
            });
        });
    });
}

pub struct MimoViewState {
    pub inputs: Vec<usize>,
    pub outputs: Vec<usize>,
    pub targets: Vec<usize>,
    pub options: EstimateOptions,
    pub direction: Direction,
    pub floor: f64,
    pub synth_rate: f64,
    pub synth_count: usize,
    pub synth_seed: u64,
}

impl Default for MimoViewState {
    fn default() -> Self {
        Self {
            inputs: vec![0],
            outputs: vec![1],
            targets: vec![0],
            options: EstimateOptions::default(),
            direction: Direction::Forward,
            floor: 1e-6,
            synth_rate: 1024.0,
            synth_count: 4096,
            synth_seed: 7,
        }
    }
}

pub fn render_mimo_page(
    ui: &mut egui::Ui,
    state: &mut MimoViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
) {
    ui.columns(2, |cols| {
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "三轴耦合 / MIMO 模型建立", Some("支持 1~3 轴联合传递矩阵估计"), p);
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    if ui.button("打开已有模型").clicked() {
                        if let Some(path) = crate::dialogs::open_file("打开 MIMO 模型", crate::dialogs::MIMO_FILTERS) {
                            runtime.request(Request::Mimo(MimoRequest::Open { path }));
                        }
                    }
                    if snapshot.mimo_model.is_some() {
                        if ui.button("保存当前模型").clicked() {
                            if let Some(path) = crate::dialogs::save_file("保存 MIMO 模型", "coupling.vnamimo", "vnamimo", crate::dialogs::MIMO_FILTERS) {
                                runtime.request(Request::Mimo(MimoRequest::Save { path }));
                            }
                        }
                    }
                });

                ui.add_space(6.0);
                if let Some(analysis) = &snapshot.analysis {
                    ui.strong("选择输入通道（1~3 个）:");
                    ui.horizontal_wrapped(|ui| {
                        for (idx, ch) in analysis.channels.iter().enumerate() {
                            let mut checked = state.inputs.contains(&idx);
                            if ui.checkbox(&mut checked, format!("{} [{}]", ch.name, ch.unit)).changed() {
                                if checked && state.inputs.len() < 3 {
                                    state.inputs.push(idx);
                                } else {
                                    state.inputs.retain(|&v| v != idx);
                                }
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.strong("选择输出通道（1~3 个）:");
                    ui.horizontal_wrapped(|ui| {
                        for (idx, ch) in analysis.channels.iter().enumerate() {
                            let mut checked = state.outputs.contains(&idx);
                            if ui.checkbox(&mut checked, format!("{} [{}]", ch.name, ch.unit)).changed() {
                                if checked && state.outputs.len() < 3 {
                                    state.outputs.push(idx);
                                } else {
                                    state.outputs.retain(|&v| v != idx);
                                }
                            }
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("块长:");
                        ui.add(egui::DragValue::new(&mut state.options.block_size).clamp_range(64..=65536));
                        ui.label("重叠 %:");
                        ui.add(egui::DragValue::new(&mut state.options.overlap_percent).clamp_range(0.0..=95.0));
                        ui.label("正则化下限:");
                        ui.add(egui::DragValue::new(&mut state.options.regularization_floor).speed(1e-7).clamp_range(0.0..=1.0));
                    });
                    ui.add_space(6.0);
                    if theme::primary_button(ui, "估计联合传递矩阵", p).clicked() {
                        runtime.request(Request::Mimo(MimoRequest::Estimate {
                            inputs: state.inputs.clone(),
                            outputs: state.outputs.clone(),
                            options: state.options.clone(),
                        }));
                    }
                } else {
                    ui.label(egui::RichText::new("请先在「振动分析」打开多通道时域数据以估计 MIMO 模型，或直接打开已保存模型。").color(p.muted_text));
                }
            });
        });

        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "正向预测 / 逆向反推与校核", None, p);
                ui.add_space(6.0);
                if let Some(model) = &snapshot.mimo_model {
                    theme::soft_panel_frame(p).show(ui, |ui| {
                        ui.label(egui::RichText::new(format!("当前模型：{}", model.title)).strong());
                        ui.label(format!("输入轴: {:?}  单位: {:?}", model.input_names, model.input_units));
                        ui.label(format!("输出轴: {:?}  单位: {:?}", model.output_names, model.output_units));
                        let phase_text = if model.has_complete_phase() { "完整复数相位" } else { "仅幅值（部分/全部）" };
                        theme::pill_badge(ui, phase_text, p.accent_soft, p.accent);
                    });

                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.radio_value(&mut state.direction, Direction::Forward, "正向预测 PSD");
                        ui.radio_value(&mut state.direction, Direction::Inverse, "完整相关矩阵反推");
                        ui.radio_value(&mut state.direction, Direction::InverseIndependent, "独立输入反推");
                    });
                    ui.horizontal(|ui| {
                        ui.label("反推正则化:");
                        ui.add(egui::DragValue::new(&mut state.floor).speed(1e-7).clamp_range(0.0..=1.0));
                    });

                    if let Some(analysis) = &snapshot.analysis {
                        ui.label("目标时域通道:");
                        ui.horizontal_wrapped(|ui| {
                            for (idx, ch) in analysis.channels.iter().enumerate() {
                                let mut checked = state.targets.contains(&idx);
                                if ui.checkbox(&mut checked, &ch.name).changed() {
                                    if checked && state.targets.len() < 3 {
                                        state.targets.push(idx);
                                    } else {
                                        state.targets.retain(|&v| v != idx);
                                    }
                                }
                            }
                        });
                        ui.add_space(6.0);
                        if theme::primary_button(ui, "执行耦合计算", p).clicked() {
                            runtime.request(Request::Mimo(MimoRequest::Evaluate {
                                target: MimoTarget::Channels(state.targets.clone()),
                                direction: state.direction,
                                floor: state.floor,
                            }));
                        }
                    }

                    if let Some(eval) = &snapshot.mimo_result {
                        ui.separator();
                        ui.label(egui::RichText::new(format!("计算结果已就绪 · {} 个频点", eval.spectrum.frequencies.len())).color(p.success).strong());
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("导出矩阵和校核结果").clicked() {
                                if let Some(path) = crate::dialogs::save_file("导出 MIMO 结果", "mimo_result.json", "json", &[("JSON (*.json)", "*.json")]) {
                                    runtime.request(Request::Mimo(MimoRequest::SaveResult { path }));
                                }
                            }
                            if ui.button("合成相关多通道时程").clicked() {
                                runtime.request(Request::Mimo(MimoRequest::Synthesize {
                                    group: MatrixGroup::Primary,
                                    sample_rate: state.synth_rate,
                                    count: state.synth_count,
                                    seed: state.synth_seed,
                                }));
                            }
                        });
                    }
                } else {
                    ui.label(egui::RichText::new("尚未加载或建立耦合模型。").color(p.muted_text));
                }
            });
        });
    });
}
