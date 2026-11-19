use crate::{
    dialogs,
    plot::format_eng,
    theme::{self, Palette},
};
use egui_plot::{Corner, Legend, Line, LineStyle, MarkerShape, Plot, PlotPoints, Points};
use std::collections::BTreeSet;
use vna_core::{
    coupling::{Direction, MatrixGroup},
    curves::{self, DerivationOptions, Direction as DeriveDir},
    ground::RealCurve,
    mimo::EstimateOptions,
    traces::TraceKind,
    vc,
    workspace::{
        verification::{self, MetricKind},
        BatchDerivation, Command as WsCommand, CurveData, Provenance, PsdResult, WorkspaceCurve,
    },
};
use vna_ui::runtime::{MimoRequest, MimoTarget, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WsRightTab {
    Operations,
    DbEditor,
    Verification,
}

pub struct WorkspaceViewState {
    pub selected_ids: BTreeSet<u64>,
    pub right_tab: WsRightTab,
    pub add_channel: usize,
    pub add_trace: TraceKind,
    pub op_name: String,
    pub op_unit: String,
    pub left_id: Option<u64>,
    pub right_id: Option<u64>,
    pub coh_id: Option<u64>,
    pub derive_dir: DeriveDir,
    pub derive_result: PsdResult,
    pub derive_input_factor: f64,
    pub derive_transfer_factor: f64,
    pub derive_fmin: f64,
    pub derive_fmax: f64,
    pub split_hz: f64,
    pub blend_hz: f64,
    pub interp_step: f64,
    pub synth_rate: f64,
    pub synth_count: usize,
    pub synth_seed: u64,
    pub rename_text: String,
    // Graphical dB control point editor
    pub edit_curve_id: Option<u64>,
    pub control_points: Vec<[f64; 2]>, // [freq_hz, db]
}

impl Default for WorkspaceViewState {
    fn default() -> Self {
        Self {
            selected_ids: BTreeSet::new(),
            right_tab: WsRightTab::Operations,
            add_channel: 0,
            add_trace: TraceKind::Psd,
            op_name: "派生曲线".into(),
            op_unit: "(m/s^2)^2/Hz".into(),
            left_id: None,
            right_id: None,
            coh_id: None,
            derive_dir: DeriveDir::BaseToTop,
            derive_result: PsdResult::Psd,
            derive_input_factor: 1.0,
            derive_transfer_factor: 1.0,
            derive_fmin: 0.0,
            derive_fmax: 0.0,
            split_hz: 50.0,
            blend_hz: 0.0,
            interp_step: 1.0,
            synth_rate: 1024.0,
            synth_count: 4096,
            synth_seed: 42,
            rename_text: String::new(),
            edit_curve_id: None,
            control_points: Vec::new(),
        }
    }
}

impl WorkspaceViewState {
    fn seed_control_points(&mut self, curve: &WorkspaceCurve) {
        self.edit_curve_id = Some(curve.id);
        let (x, db_vals): (Vec<f64>, Vec<f64>) = match &curve.data {
            CurveData::Real { x, y } => {
                let scale = if matches!(curve.trace, TraceKind::Psd | TraceKind::Autospectrum) { 10.0 } else { 20.0 };
                x.iter()
                    .zip(y)
                    .filter_map(|(&f, v)| {
                        let v = (*v)?;
                        (f > 0.0 && v.is_finite() && v.abs() > 0.0).then_some((f, scale * v.abs().log10()))
                    })
                    .unzip()
            }
            CurveData::Complex { x, y } => x
                .iter()
                .zip(y)
                .filter_map(|(&f, v)| {
                    let c = (*v)?;
                    let m = c.norm();
                    (f > 0.0 && m.is_finite() && m > 0.0).then_some((f, 20.0 * m.log10()))
                })
                .unzip(),
        };
        self.control_points.clear();
        if x.len() >= 2 {
            let count = 7usize.min(x.len());
            let log_min = x[0].log10();
            let log_max = x[x.len() - 1].log10();
            for k in 0..count {
                let target = 10.0_f64.powf(log_min + (log_max - log_min) * k as f64 / (count - 1) as f64);
                let idx = x.partition_point(|&v| v < target).min(x.len() - 1);
                self.control_points.push([x[idx], db_vals[idx]]);
            }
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
                if ui.button("撤销").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Undo)));
                }
            });
            ui.add_enabled_ui(snapshot.workspace_can_redo, |ui| {
                if ui.button("重做").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Redo)));
                }
            });
            if ui.button("打开工作区").clicked() {
                if let Some(path) = dialogs::open_file("打开曲线工作区", dialogs::WORKSPACE_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::Open { path }));
                }
            }
            if ui.button("保存工作区").clicked() {
                if let Some(path) = dialogs::save_file("保存曲线工作区", "workspace.vnaworkspace", "vnaworkspace", dialogs::WORKSPACE_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::Save { path }));
                }
            }
            if ui.button("导入曲线 CSV").clicked() {
                if let Some(path) = dialogs::open_file("导入曲线", dialogs::CSV_FILTERS) {
                    runtime.request(Request::Workspace(WorkspaceRequest::ImportCurve { path }));
                }
            }
            ui.menu_button("+ VC 加速度 PSD", |ui| {
                for level in vc::LEVELS {
                    if ui.button(level.name()).clicked() {
                        let psd = level.acceleration_psd();
                        let curve = WorkspaceCurve {
                            id: 0,
                            name: format!("{} 加速度 PSD", level.name()),
                            trace: TraceKind::Psd,
                            unit: "(m/s^2)^2/Hz".into(),
                            data: CurveData::real(psd),
                            provenance: Provenance {
                                description: format!("{} 标准参考加速度 PSD", level.name()),
                                ..Default::default()
                            },
                            nonpositive_clipped: false,
                        };
                        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Add { curve })));
                        ui.close_menu();
                    }
                }
            });
            if !state.selected_ids.is_empty() {
                if theme::primary_button(ui, "投送到上图", p).clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Plot {
                        ids: state.selected_ids.iter().copied().collect(),
                        slot: PlotSlot::Upper,
                    }));
                    *status_toast = Some("已将选中曲线投送到「振动与频谱」上图".into());
                }
                if ui.button("投送到下图").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Plot {
                        ids: state.selected_ids.iter().copied().collect(),
                        slot: PlotSlot::Lower,
                    }));
                    *status_toast = Some("已将选中曲线投送到「振动与频谱」下图".into());
                }
                if ui.button("批量导出 CSV").clicked() {
                    if let Some(dir) = dialogs::pick_folder("选择曲线导出目录") {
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

                egui::ScrollArea::vertical().id_source("ws_curve_list").max_height(490.0).show(ui, |ui| {
                    if snapshot.workspace.curves.is_empty() {
                        ui.label(egui::RichText::new("工作区为空。可在上方将当前分析通道或 VC 参考加入工作区，或打开 .vnaworkspace / .vna 文件。").color(p.muted_text));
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

        // Right: Tabbed Workbench (Operations | Graphical dB Editor | Derivation Verification)
        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut state.right_tab, WsRightTab::Operations, "派生与合成运算");
                    ui.selectable_value(&mut state.right_tab, WsRightTab::DbEditor, "图形 dB 控制点编辑");
                    ui.selectable_value(&mut state.right_tab, WsRightTab::Verification, "派生结果校核");
                });
                ui.separator();

                match state.right_tab {
                    WsRightTab::Operations => render_ws_operations(ui, state, snapshot, runtime, p),
                    WsRightTab::DbEditor => render_ws_db_editor(ui, state, snapshot, runtime, p, status_toast),
                    WsRightTab::Verification => render_ws_verification(ui, snapshot, p),
                }
            });
        });
    });
}

fn render_ws_operations(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
) {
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

        ui.label("相干性修正（可选）:");
        egui::ComboBox::from_id_source("ws_coh")
            .selected_text(state.coh_id.map_or("不使用".into(), |id| curve_label(Some(id))))
            .width(240.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.coh_id, None, "不使用");
                for c in curves {
                    if c.trace == TraceKind::Coherence {
                        ui.selectable_value(&mut state.coh_id, Some(c.id), format!("#{} {}", c.id, c.name));
                    }
                }
            });
        ui.end_row();

        ui.label("结果名称 / 单位:");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut state.op_name).desired_width(140.0));
            ui.add(egui::TextEdit::singleline(&mut state.op_unit).desired_width(110.0));
        });
        ui.end_row();
    });

    ui.add_space(6.0);
    theme::soft_panel_frame(p).show(ui, |ui| {
        ui.strong("FRF 传递派生设置");
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut state.derive_dir, DeriveDir::BaseToTop, "正向 (乘 |H|²)");
            ui.radio_value(&mut state.derive_dir, DeriveDir::TopToBase, "逆向 (除 |H|²)");
            egui::ComboBox::from_id_source("ws_derive_res")
                .width(120.0)
                .selected_text(match state.derive_result {
                    PsdResult::Psd => "输出 PSD",
                    PsdResult::Cumulative => "输出累积谱 3σ",
                    PsdResult::Foundation => "地基 1/3 倍频程",
                    PsdResult::ApproximateTime => "近似合成时域",
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.derive_result, PsdResult::Psd, "输出 PSD");
                    ui.selectable_value(&mut state.derive_result, PsdResult::Cumulative, "输出累积谱 3σ");
                    ui.selectable_value(&mut state.derive_result, PsdResult::Foundation, "地基 1/3 倍频程");
                    ui.selectable_value(&mut state.derive_result, PsdResult::ApproximateTime, "近似合成时域");
                });
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::DragValue::new(&mut state.derive_input_factor).prefix("数据系数 ").speed(0.1));
            ui.add(egui::DragValue::new(&mut state.derive_transfer_factor).prefix("传递系数 ").speed(0.1));
            ui.add(egui::DragValue::new(&mut state.derive_fmin).prefix("f起 ").clamp_range(0.0..=50000.0));
            ui.add(egui::DragValue::new(&mut state.derive_fmax).prefix("f止 ").clamp_range(0.0..=50000.0));
        });
        ui.add_space(4.0);
        if let Some(transfer) = state.right_id {
            let targets: Vec<u64> = if !state.selected_ids.is_empty() {
                state.selected_ids.iter().copied().filter(|&id| id != transfer).collect()
            } else {
                state.left_id.into_iter().collect()
            };
            ui.add_enabled_ui(!targets.is_empty(), |ui| {
                if theme::primary_button(ui, &format!("执行 FRF 批量派生 ({} 条目标)", targets.len()), p).clicked() {
                    let mut options = DerivationOptions::default();
                    options.direction = state.derive_dir;
                    options.input_factor = state.derive_input_factor;
                    options.transfer_factor = state.derive_transfer_factor;
                    options.frequency_min_hz = (state.derive_fmin > 0.0).then_some(state.derive_fmin);
                    options.frequency_max_hz = (state.derive_fmax > 0.0).then_some(state.derive_fmax);
                    runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::DeriveBatch(BatchDerivation {
                        targets,
                        transfer,
                        name_template: state.op_name.clone(),
                        output_unit: state.op_unit.clone(),
                        trace: TraceKind::Psd,
                        result: state.derive_result,
                        options,
                        coherence_id: state.coh_id,
                    }))));
                }
            });
        }
    });

    ui.add_space(6.0);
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
            if ui.button("PSD 拼合").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Stitch {
                    left,
                    right,
                    name: state.op_name.clone(),
                    split_hz: state.split_hz,
                    blend_width_hz: (state.blend_hz > 0.0).then_some(state.blend_hz),
                })));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::DragValue::new(&mut state.split_hz).prefix("拼合分界 Hz ").clamp_range(0.01..=100000.0));
        ui.add(egui::DragValue::new(&mut state.blend_hz).prefix("过渡宽 Hz ").clamp_range(0.0..=10000.0));
    });

    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.strong("等步长插值 & PSD 合成时程（曲线 A）:");
        ui.add(egui::DragValue::new(&mut state.interp_step).prefix("步长 ").speed(0.1).clamp_range(1e-6..=1e5));
        if let Some(id) = state.left_id {
            if ui.button("等步长插值").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Interpolate {
                    id,
                    name: format!("{} · 插值", state.op_name),
                    step: state.interp_step,
                })));
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.add(egui::DragValue::new(&mut state.synth_rate).prefix("采样率 ").speed(10.0).clamp_range(10.0..=200000.0));
        ui.add(egui::DragValue::new(&mut state.synth_count).prefix("点数 ").speed(64.0).clamp_range(64..=262144));
        ui.add(egui::DragValue::new(&mut state.synth_seed).prefix("种子 "));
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
            if ui.button("应用").clicked() && !state.rename_text.trim().is_empty() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Rename {
                    id: target_id,
                    name: state.rename_text.trim().to_string(),
                })));
            }
        });
    }
}

fn render_ws_db_editor(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    let editable: Vec<&WorkspaceCurve> = snapshot
        .workspace
        .curves
        .iter()
        .filter(|c| matches!(c.trace, TraceKind::Psd | TraceKind::Autospectrum | TraceKind::Frf | TraceKind::Fft))
        .collect();
    if editable.is_empty() {
        ui.label(egui::RichText::new("工作区中暂无可编辑的频域曲线（PSD / 自谱 / FRF / FFT）。").color(p.muted_text));
        return;
    }

    let current = state
        .edit_curve_id
        .and_then(|id| editable.iter().copied().find(|c| c.id == id))
        .unwrap_or(editable[0]);
    if state.edit_curve_id != Some(current.id) || state.control_points.is_empty() {
        state.seed_control_points(current);
    }

    ui.horizontal_wrapped(|ui| {
        ui.label("目标曲线:");
        egui::ComboBox::from_id_source("db_edit_curve")
            .selected_text(format!("#{} {}", current.id, current.name))
            .width(200.0)
            .show_ui(ui, |ui| {
                for c in &editable {
                    if ui.selectable_label(state.edit_curve_id == Some(c.id), format!("#{} {}", c.id, c.name)).clicked() {
                        state.seed_control_points(c);
                    }
                }
            });
        if ui.small_button("重新采样控制点").clicked() {
            state.seed_control_points(current);
        }
        if theme::primary_button(ui, "应用 dB 包络（保留相位）", p).clicked() {
            let mut pts = state.control_points.clone();
            pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
            let control = RealCurve {
                x: pts.iter().map(|v| v[0]).collect(),
                y: pts.iter().map(|v| v[1]).collect(),
            };
            runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::ApplyDbProfile {
                id: current.id,
                control,
            })));
            *status_toast = Some("已应用 dB 控制点包络（支持撤销）".into());
        }
    });

    ui.add_space(4.0);
    // Plot original vs PCHIP control profile; click plot to add a new control point
    let (orig_x, orig_db): (Vec<f64>, Vec<f64>) = match &current.data {
        CurveData::Real { x, y } => {
            let scale = if matches!(current.trace, TraceKind::Psd | TraceKind::Autospectrum) { 10.0 } else { 20.0 };
            x.iter()
                .zip(y)
                .filter_map(|(&f, v)| {
                    let v = (*v)?;
                    (f > 0.0 && v.is_finite() && v.abs() > 0.0).then_some((f, scale * v.abs().log10()))
                })
                .unzip()
        }
        CurveData::Complex { x, y } => x
            .iter()
            .zip(y)
            .filter_map(|(&f, v)| {
                let c = (*v)?;
                let m = c.norm();
                (f > 0.0 && m.is_finite() && m > 0.0).then_some((f, 20.0 * m.log10()))
            })
            .unzip(),
    };

    let mut sorted_ctrl = state.control_points.clone();
    sorted_ctrl.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let ctrl_curve = RealCurve {
        x: sorted_ctrl.iter().map(|v| v[0]).collect(),
        y: sorted_ctrl.iter().map(|v| v[1]).collect(),
    };
    let preview = curves::db_profile(&ctrl_curve, &orig_x).ok();

    let mut add_point: Option<[f64; 2]> = None;
    Plot::new("ws_db_editor_plot")
        .height(220.0)
        .x_axis_label("频率 (log10 Hz) · 单击添加控制点")
        .y_axis_label("dB")
        .legend(Legend::default().position(Corner::RightTop))
        .show(ui, |plot_ui| {
            let orig_pts: Vec<[f64; 2]> = orig_x.iter().zip(&orig_db).map(|(&f, &d)| [f.log10(), d]).collect();
            plot_ui.line(Line::new(PlotPoints::new(orig_pts)).name("原曲线").color(p.muted_text).width(1.4));
            if let Some(prof) = &preview {
                let env_pts: Vec<[f64; 2]> = prof.x.iter().zip(&prof.y).map(|(&f, &d)| [f.log10(), d]).collect();
                plot_ui.line(
                    Line::new(PlotPoints::new(env_pts))
                        .name("PCHIP 目标包络")
                        .color(p.accent)
                        .style(LineStyle::Dashed { length: 6.0 })
                        .width(2.0),
                );
            }
            let cp_pts: Vec<[f64; 2]> = sorted_ctrl.iter().map(|v| [v[0].max(1e-6).log10(), v[1]]).collect();
            plot_ui.points(
                Points::new(PlotPoints::new(cp_pts))
                    .name("控制点")
                    .shape(MarkerShape::Circle)
                    .radius(5.5)
                    .color(p.warning),
            );
            if plot_ui.response().clicked() {
                if let Some(pos) = plot_ui.pointer_coordinate() {
                    let freq = 10.0_f64.powf(pos.x);
                    if freq.is_finite() && freq > 0.0 {
                        add_point = Some([freq, pos.y]);
                    }
                }
            }
        });

    if let Some(pt) = add_point {
        state.control_points.push(pt);
        state.control_points.sort_by(|a, b| a[0].total_cmp(&b[0]));
    }

    ui.add_space(4.0);
    let mut remove_idx: Option<usize> = None;
    egui::ScrollArea::vertical().max_height(150.0).show(ui, |ui| {
        egui::Grid::new("db_ctrl_pts_grid").striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
            ui.strong("#");
            ui.strong("频率 (Hz)");
            ui.strong("幅值 (dB)");
            ui.strong("操作");
            ui.end_row();
            let total = state.control_points.len();
            for (i, pt) in state.control_points.iter_mut().enumerate() {
                ui.label(format!("{}", i + 1));
                ui.add(egui::DragValue::new(&mut pt[0]).speed(0.5).clamp_range(1e-4..=1e6));
                ui.add(egui::DragValue::new(&mut pt[1]).speed(0.25).clamp_range(-300.0..=300.0));
                if total > 2 && i > 0 && i + 1 < total {
                    if ui.small_button("删除").clicked() {
                        remove_idx = Some(i);
                    }
                } else {
                    ui.label(egui::RichText::new("端点").size(10.5).color(p.muted_text));
                }
                ui.end_row();
            }
        });
    });
    if let Some(idx) = remove_idx {
        state.control_points.remove(idx);
    }
}

fn render_ws_verification(ui: &mut egui::Ui, snapshot: &Snapshot, p: Palette) {
    let rows: Vec<_> = snapshot
        .workspace
        .curves
        .iter()
        .filter(|c| verification::has_metrics(c))
        .collect();
    if rows.is_empty() {
        ui.label(egui::RichText::new("当前工作区暂无带派生校核指标的曲线。执行 FRF 派生或 PSD 合成时程后将自动记录 PSD RMS、时程 RMS、累计 3σ 与 1/3 倍频程峰值。").color(p.muted_text));
        return;
    }
    egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
        egui::Grid::new("ws_verify_grid").striped(true).spacing([10.0, 6.0]).show(ui, |ui| {
            ui.strong("曲线");
            ui.strong("校核指标");
            ui.strong("数值");
            ui.strong("单位");
            ui.end_row();
            for c in rows {
                for m in verification::metrics(c) {
                    let kind_label = match m.kind {
                        MetricKind::PsdRms => "PSD RMS",
                        MetricKind::TimeRms => "直接时程 RMS",
                        MetricKind::SyntheticTimeRms => "近似合成时程 RMS",
                        MetricKind::CumulativeThreeSigma => "累计 3σ",
                        MetricKind::ThirdOctavePeak => "1/3 倍频程峰值",
                    };
                    ui.label(&c.name);
                    theme::pill_badge(ui, kind_label, p.accent_soft, p.accent);
                    ui.strong(format_eng(m.value));
                    ui.label(&m.unit);
                    ui.end_row();
                }
            }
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
                        if let Some(path) = dialogs::open_file("打开 MIMO 模型", dialogs::MIMO_FILTERS) {
                            runtime.request(Request::Mimo(MimoRequest::Open { path }));
                        }
                    }
                    if snapshot.mimo_model.is_some() {
                        if ui.button("保存当前模型").clicked() {
                            if let Some(path) = dialogs::save_file("保存 MIMO 模型", "coupling.vnamimo", "vnamimo", dialogs::MIMO_FILTERS) {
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
                    ui.label(egui::RichText::new("请先在「振动与频谱」打开多通道时域数据以估计 MIMO 模型，或直接打开已保存模型。").color(p.muted_text));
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
                                if let Some(path) = dialogs::save_file("导出 MIMO 结果", "mimo_result.json", "json", &[("JSON (*.json)", "*.json")]) {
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
