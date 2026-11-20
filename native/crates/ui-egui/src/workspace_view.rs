use crate::{
    dialogs,
    plot::format_eng,
    theme::{self, Palette},
};
use egui_plot::{Legend, Line, LineStyle, Plot, PlotPoint, PlotPoints, Points};
use std::{collections::BTreeSet, sync::Arc};
use vna_core::{
    curves::{self, DerivationOptions, Direction as DeriveDir},
    ground::RealCurve,
    traces::TraceKind,
    vc,
    workspace::{
        verification::{self, MetricKind},
        BatchDerivation, Command as WsCommand, CurveData, Provenance, PsdResult, WorkspaceCurve,
    },
};
use vna_ui::runtime::{DatasetCurveSource, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest};
use vna_formats::workspace::{CurveReference, DerivationRecipe};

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
    add_dataset: Option<u64>,
    add_archive: Option<u64>,
    add_use_archive: bool,
    pub op_name: String,
    pub op_unit: String,
    pub left_id: Option<u64>,
    pub right_id: Option<u64>,
    pub coh_id: Option<u64>,
    pub derive_dir: DeriveDir,
    pub derive_result: PsdResult,
    pub derive_trace: TraceKind,
    pub derive_batch: bool,
    pub derive_floor: f64,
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
    edit_curve_id: Option<u64>,
    control_points: Vec<[f64; 2]>,
    committed_points: Option<Vec<[f64; 2]>>,
    original_editor_curve: RealCurve,
    original_editor_points: Vec<Vec<[f64; 2]>>,
    editor_frequencies: Vec<f64>,
    editor_workspace: std::sync::Weak<vna_core::workspace::Document>,
    selected_point: Option<usize>,
    dragging_point: Option<usize>,
    manual_text: String,
    recipe: Option<Arc<DerivationRecipe>>,
    recipe_options: Option<(u64, DeriveDir, DerivationOptions)>,
}

impl Default for WorkspaceViewState {
    fn default() -> Self {
        Self {
            selected_ids: BTreeSet::new(),
            right_tab: WsRightTab::Operations,
            add_channel: 0,
            add_trace: TraceKind::Psd,
            add_dataset: None,
            add_archive: None,
            add_use_archive: false,
            op_name: "派生曲线".into(),
            op_unit: "(m/s^2)^2/Hz".into(),
            left_id: None,
            right_id: None,
            coh_id: None,
            derive_dir: DeriveDir::BaseToTop,
            derive_result: PsdResult::Psd,
            derive_trace: TraceKind::Psd,
            derive_batch: false,
            derive_floor: DerivationOptions::default().regularization_floor,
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
            committed_points: None,
            original_editor_curve: RealCurve { x: vec![], y: vec![] },
            original_editor_points: Vec::new(),
            editor_frequencies: Vec::new(),
            editor_workspace: Default::default(),
            selected_point: None,
            dragging_point: None,
            manual_text: String::new(),
            recipe: None,
            recipe_options: None,
        }
    }
}

impl WorkspaceViewState {
    fn sync_control_points(&mut self, curve: &WorkspaceCurve, document: &Arc<vna_core::workspace::Document>) -> vna_core::Result<()> {
        let changed_curve = self.edit_curve_id != Some(curve.id);
        if !changed_curve && self.editor_workspace.upgrade().is_some_and(|previous| Arc::ptr_eq(&previous, document)) {
            return Ok(());
        }
        let committed = curve.db_control_points().map(point_pairs);
        let original = curve.db_profile_source()?;
        let basis = original.as_ref().unwrap_or(&curve.data);
        self.original_editor_curve = db_values(basis);
        let multiplier = if is_power(curve.trace) { 10.0 } else { 20.0 };
        let scale = |value: &f64| if *value > 0.0 { multiplier * value.log10() } else { f64::NAN };
        let db: Vec<_> = self.original_editor_curve.y.iter().map(scale).collect();
        self.original_editor_points = crate::plot::draw_segments(&self.original_editor_curve.x, &db, [true, false], 1600);
        self.editor_frequencies = self.original_editor_curve.x.iter()
            .step_by((self.original_editor_curve.x.len() / 1600).max(1)).copied().collect();
        if changed_curve || committed != self.committed_points {
            self.control_points = committed.clone().unwrap_or_else(|| self.sample_control_points(curve.trace));
            self.selected_point = None;
            self.dragging_point = None;
        }
        self.committed_points = committed;
        self.edit_curve_id = Some(curve.id);
        self.editor_workspace = Arc::downgrade(document);
        Ok(())
    }

    fn sample_control_points(&self, trace: TraceKind) -> Vec<[f64; 2]> {
        curves::sample_db_points(&self.original_editor_curve, 8, is_power(trace), None, None)
            .map(point_pairs).unwrap_or_default()
    }

    fn restore_recipe(&mut self, recipe: &DerivationRecipe, snapshot: &Snapshot) -> vna_core::Result<()> {
        let transfer = recipe.transfer.resolve(&snapshot.workspace, TraceKind::Frf)?;
        let targets = recipe.resolve_targets(&snapshot.workspace)?;
        let coherence = recipe.coherence.as_ref().map(|reference| reference.resolve(&snapshot.workspace, TraceKind::Coherence)).transpose()?;
        self.right_id = Some(transfer);
        self.left_id = targets.first().copied();
        self.selected_ids = targets.into_iter().collect();
        self.coh_id = coherence;
        self.op_name.clone_from(&recipe.name_template);
        self.op_unit.clone_from(&recipe.output_unit);
        self.derive_trace = recipe.trace;
        self.derive_result = recipe.result;
        self.derive_batch = recipe.batch;
        self.derive_dir = recipe.options.direction;
        self.derive_floor = recipe.options.regularization_floor;
        self.derive_input_factor = recipe.options.input_factor;
        self.derive_transfer_factor = recipe.options.transfer_factor;
        self.derive_fmin = recipe.options.frequency_min_hz.unwrap_or(0.);
        self.derive_fmax = recipe.options.frequency_max_hz.unwrap_or(0.);
        self.recipe_options = Some((transfer, self.derive_dir, recipe.options.clone()));
        self.right_tab = WsRightTab::Operations;
        Ok(())
    }

    fn derivation_options(&self, transfer: u64) -> DerivationOptions {
        let mut options = self.recipe_options.as_ref()
            .filter(|(id, direction, _)| *id == transfer && *direction == self.derive_dir)
            .map_or_else(DerivationOptions::default, |(_, _, options)| options.clone());
        options.direction = self.derive_dir;
        options.regularization_floor = self.derive_floor;
        options.input_factor = self.derive_input_factor;
        options.transfer_factor = self.derive_transfer_factor;
        options.frequency_min_hz = (self.derive_fmin > 0.).then_some(self.derive_fmin);
        options.frequency_max_hz = (self.derive_fmax > 0.).then_some(self.derive_fmax);
        options
    }
}

const CURVE_FILTERS: &[(&str, &str)] = &[
    ("CSV 曲线 (*.csv)", "*.csv"),
    ("Excel 曲线 (*.xlsx)", "*.xlsx"),
];

fn render_dataset_curve_picker(ui: &mut egui::Ui, state: &mut WorkspaceViewState, snapshot: &Snapshot, runtime: &Runtime) {
    if snapshot.datasets.is_empty() { return; }
    if state.add_dataset.is_some_and(|id| !snapshot.datasets.iter().any(|entry| entry.id == id)) {
        state.add_dataset = None;
    }
    let label = |id: u64| snapshot.datasets.iter().find(|entry| entry.id == id)
        .map(|entry| format!("#{} {}", entry.id, entry.dataset.title));
    ui.add_enabled_ui(!snapshot.busy, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("数据源");
            egui::ComboBox::from_id_source("ws_add_dataset").width(148.)
                .selected_text(state.add_dataset.and_then(label).unwrap_or_else(|| "当前数据源".into()))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.add_dataset, None, "当前数据源");
                    for entry in &snapshot.datasets {
                        ui.selectable_value(&mut state.add_dataset, Some(entry.id), format!("#{} {}", entry.id, entry.dataset.title))
                            .on_hover_text(entry.source.display().to_string());
                    }
                });
        });
        let target = state.add_dataset.or(snapshot.active_dataset);
        let entry = snapshot.datasets.iter().find(|entry| Some(entry.id) == target)
            .unwrap_or(&snapshot.datasets[0]);
        let archives: Vec<_> = snapshot.workspace.curves.iter().filter(|curve| entry.owns_archive_curve(curve)).collect();
        if entry.analysis.is_some() && !archives.is_empty() {
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut state.add_use_archive, false, "分析重算");
                ui.selectable_value(&mut state.add_use_archive, true, "存档谱");
            });
        }
        ui.horizontal_wrapped(|ui| {
            let source = if !archives.is_empty() && (entry.analysis.is_none() || state.add_use_archive) {
                let selected = archives.iter().find(|curve| Some(curve.id) == state.add_archive).copied().unwrap_or(archives[0]);
                state.add_archive = Some(selected.id);
                egui::ComboBox::from_id_source("ws_add_archive").width(150.).selected_text(&selected.name).show_ui(ui, |ui| {
                    for curve in &archives {
                        ui.selectable_value(&mut state.add_archive, Some(curve.id), &curve.name);
                    }
                });
                state.add_archive.map(|id| DatasetCurveSource::Archived { id })
            } else if let Some(analysis) = entry.analysis.as_ref().filter(|analysis| !analysis.channels.is_empty()) {
                state.add_channel = state.add_channel.min(analysis.channels.len() - 1);
                let ch_name = entry.channel_label(&analysis.channels[state.add_channel].name);
                egui::ComboBox::from_id_source("ws_add_ch").selected_text(ch_name).width(78.).show_ui(ui, |ui| {
                    for (index, channel) in analysis.channels.iter().enumerate() {
                        ui.selectable_value(&mut state.add_channel, index, entry.channel_label(&channel.name));
                    }
                });
                let trace_label = crate::plot::ALL_TRACES.iter().find(|(trace, _)| *trace == state.add_trace)
                    .map_or("", |&(_, label)| label);
                egui::ComboBox::from_id_source("ws_add_tr").selected_text(trace_label).width(74.).show_ui(ui, |ui| {
                    for &(trace, label) in crate::plot::ALL_TRACES.iter().filter(|(trace, _)| *trace != TraceKind::Xy) {
                        ui.selectable_value(&mut state.add_trace, trace, label);
                    }
                });
                Some(DatasetCurveSource::Analyzed { channel: state.add_channel, trace: state.add_trace })
            } else {
                ui.label("该数据源没有可加入的曲线");
                None
            };
            if let Some(source) = source {
                if ui.small_button("加入工作区").clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::AddDatasetCurve { dataset: entry.id, source }));
                }
            }
        });
    });
    ui.separator();
}

pub fn render_workspace_page(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    if let Some(recipe) = &snapshot.restored_derivation_recipe {
        if !state.recipe.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, recipe)) {
            if let Err(error) = state.restore_recipe(recipe, snapshot) {
                *status_toast = Some(error.to_string());
            }
            state.recipe = Some(recipe.clone());
        }
    } else {
        state.recipe = None;
    }
    let curves = &snapshot.workspace.curves;
    let curve_label = |id: Option<u64>| -> String {
        id.and_then(|id| curves.iter().find(|c| c.id == id))
            .map_or("(未选择)".into(), |c| format!("#{} {}", c.id, c.name))
    };

    let render_left_panel = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, status_toast: &mut Option<String>| {
        // 1. 数据 (matches py_vi_p1.png)
        theme::group_label_above(ui, "1. 数据", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.columns(2, |cols| {
                if cols[0].add_sized([cols[0].available_width(), 24.0],
                    egui::Button::new(egui::RichText::new("打开工作区").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked()
                {
                    if let Some(path) = dialogs::open_file("打开曲线工作区", dialogs::WORKSPACE_FILTERS) {
                        runtime.request(Request::Workspace(WorkspaceRequest::Open { path }));
                    }
                }
                if cols[1].add_sized([cols[1].available_width(), 24.0], egui::Button::new("导入曲线")).clicked() {
                    if let Some(path) = dialogs::open_file("导入曲线", CURVE_FILTERS) {
                        runtime.request(Request::Workspace(WorkspaceRequest::ImportCurve { path }));
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("保存工作区").clicked() {
                    if let Some(path) = dialogs::save_file("保存曲线工作区", "workspace.vnaworkspace", "vnaworkspace", dialogs::WORKSPACE_FILTERS) {
                        runtime.request(Request::Workspace(WorkspaceRequest::Save { path }));
                    }
                }
                ui.add_enabled_ui(snapshot.workspace_can_undo, |ui| {
                    if ui.small_button("撤销").clicked() {
                        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Undo)));
                    }
                });
                ui.add_enabled_ui(snapshot.workspace_can_redo, |ui| {
                    if ui.small_button("重做").clicked() {
                        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Redo)));
                    }
                });
                ui.menu_button("+ VC PSD", |ui| {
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
            });
        });

        ui.add_space(5.0);

        // 2. 当前选择 (matches py_vi_p1.png)
        theme::group_label_above(ui, "2. 当前选择", p);
        theme::group_box_frame(p).show(ui, |ui| {
            egui::Grid::new("ws_slot_select").spacing([6.0, 4.0]).show(ui, |ui| {
                theme::gray_cell_label(ui, "传递率曲线", p);
                egui::ComboBox::from_id_source("ws_slot_right")
                    .selected_text(curve_label(state.right_id))
                    .width(142.0)
                    .show_ui(ui, |ui| {
                        for c in curves {
                            ui.selectable_value(&mut state.right_id, Some(c.id), format!("#{} {}", c.id, c.name));
                        }
                    });
                ui.end_row();
                theme::gray_cell_label(ui, "待换算数据", p);
                egui::ComboBox::from_id_source("ws_slot_left")
                    .selected_text(curve_label(state.left_id))
                    .width(142.0)
                    .show_ui(ui, |ui| {
                        for c in curves {
                            ui.selectable_value(&mut state.left_id, Some(c.id), format!("#{} {}", c.id, c.name));
                        }
                    });
                ui.end_row();
            });
            ui.add_space(3.0);
            ui.checkbox(&mut state.derive_batch, "批量待换算目标");
        });

        ui.add_space(5.0);

        // 3. 工作区曲线 (matches py_vi_p1.png)
        theme::group_label_above(ui, &format!("3. 工作区曲线 ({})", curves.len()), p);
        theme::group_box_frame(p).show(ui, |ui| {
            render_dataset_curve_picker(ui, state, snapshot, runtime);
            theme::white_list_frame(p).show(ui, |ui| {
                egui::ScrollArea::vertical().id_source("ws_curve_list").max_height(175.0).auto_shrink([false, false]).show(ui, |ui| {
                    if curves.is_empty() {
                        ui.label(egui::RichText::new("工作区为空，可从分析加入或打开文件。").size(11.0).color(p.muted_text));
                    } else {
                        egui::Grid::new("ws_table").striped(true).spacing([6.0, 4.0]).show(ui, |ui| {
                            ui.strong("选");
                            ui.strong("名称");
                            ui.strong("类型");
                            ui.strong("点数");
                            ui.end_row();
                            for c in curves {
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
                                ui.label(format!("#{} {}", c.id, c.name));
                                theme::pill_badge(ui, &format!("{:?}", c.trace), p.accent_soft, p.accent);
                                ui.label(format!("{}", c.data.axis().len()));
                                ui.end_row();
                            }
                        });
                    }
                });
            });
            ui.add_space(4.0);
            let has_sel = !state.selected_ids.is_empty();
            ui.columns(2, |cols| {
                if cols[0].add_enabled(has_sel, egui::Button::new("投送上图").min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Plot {
                        ids: state.selected_ids.iter().copied().collect(),
                        slot: PlotSlot::Upper,
                    }));
                    *status_toast = Some("已投送到主图窗".into());
                }
                if cols[1].add_enabled(has_sel, egui::Button::new(egui::RichText::new("绘制选中").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                    runtime.request(Request::Workspace(WorkspaceRequest::Plot {
                        ids: state.selected_ids.iter().copied().collect(),
                        slot: PlotSlot::Lower,
                    }));
                }
            });
            ui.add_space(3.0);
            if ui.add_enabled(has_sel, egui::Button::new(egui::RichText::new("删除选中").color(egui::Color32::WHITE).strong()).fill(p.danger).min_size(egui::vec2(ui.available_width(), 24.0))).clicked() {
                let ids: Vec<_> = state.selected_ids.iter().copied().collect();
                state.selected_ids.clear();
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::Delete { ids })));
            }
            if ui.add_enabled(has_sel && !snapshot.busy, egui::Button::new("投送图窗 3")).clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Plot {
                    ids: state.selected_ids.iter().copied().collect(),
                    slot: PlotSlot::Third,
                }));
            }
            if PlotSlot::ALL.into_iter().any(|slot| !snapshot.plot_curves(slot).is_empty()) {
                if ui.small_button("清投送").clicked() {
                    for slot in PlotSlot::ALL {
                        runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
                    }
                }
            }
        });

        ui.add_space(5.0);

        // 4. 批量与配方 (matches py_vi_p1.png)
        theme::group_label_above(ui, "4. 批量与配方", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("加载配方").clicked() {
                    if let Some(path) = dialogs::open_file("打开派生配方", &[("JSON", "*.json")]) {
                        runtime.request(Request::Workspace(WorkspaceRequest::OpenRecipe { path }));
                    }
                }
                if !state.selected_ids.is_empty() && ui.button("全部导出").clicked() {
                    if let Some(dir) = dialogs::pick_folder("选择曲线导出目录") {
                        runtime.request(Request::Workspace(WorkspaceRequest::ExportCurves {
                            ids: state.selected_ids.iter().copied().collect(),
                            directory: dir,
                        }));
                    }
                }
                if let Some(&id) = state.selected_ids.iter().next().filter(|_| state.selected_ids.len() == 1 && !snapshot.busy) {
                    ui.menu_button("导出单条", |ui| {
                        for (label, extension, name, filter) in [
                            ("CSV", "csv", "curve.csv", CURVE_FILTERS[0]),
                            ("Excel", "xlsx", "curve.xlsx", CURVE_FILTERS[1]),
                        ] {
                            if ui.button(label).clicked() {
                                if let Some(path) = dialogs::save_file("导出单条曲线", name, extension, &[filter]) {
                                    runtime.request(Request::Workspace(WorkspaceRequest::ExportCurve { id, path }));
                                }
                                ui.close_menu();
                            }
                        }
                    });
                }
                if !snapshot.last_derivation_ids.is_empty()
                    && ui.add_enabled(!snapshot.busy, egui::Button::new("导出最近派生")).clicked()
                {
                    if let Some(directory) = dialogs::pick_folder("选择派生结果导出目录") {
                        runtime.request(Request::Workspace(WorkspaceRequest::ExportCurves {
                            ids: snapshot.last_derivation_ids.clone(), directory,
                        }));
                    }
                }
            });
            ui.horizontal(|ui| {
                theme::gray_cell_label(ui, "输出命名", p);
                ui.add(egui::TextEdit::singleline(&mut state.op_name).desired_width(ui.available_width().max(80.0)));
            });
        });
    };

    let render_workflow_card = |ui: &mut egui::Ui, state: &mut WorkspaceViewState| {
        theme::group_label_above(ui, "处理流程", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                theme::gray_cell_label(ui, "传递率", p);
                egui::ComboBox::from_id_source("wf_transfer_combo")
                    .selected_text(curve_label(state.right_id))
                    .width(180.0)
                    .show_ui(ui, |ui| {
                        for c in curves {
                            ui.selectable_value(&mut state.right_id, Some(c.id), format!("#{} {}", c.id, c.name));
                        }
                    });
                theme::gray_cell_label(ui, "方向", p);
                egui::ComboBox::from_id_source("wf_dir")
                    .selected_text(match state.derive_dir {
                        DeriveDir::BaseToTop => "地基 -> 顶部",
                        DeriveDir::TopToBase => "顶部 -> 地基",
                    })
                    .width(110.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut state.derive_dir, DeriveDir::BaseToTop, "地基 -> 顶部");
                        ui.selectable_value(&mut state.derive_dir, DeriveDir::TopToBase, "顶部 -> 地基");
                    });
                let can_run = state.right_id.is_some()
                    && !snapshot.busy
                    && (if state.derive_batch { !state.selected_ids.is_empty() } else { state.left_id.is_some() });
                if ui.add_enabled(can_run, egui::Button::new(egui::RichText::new("计算 / 更新结果").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked() {
                    if let Some(transfer) = state.right_id {
                        let targets: Vec<u64> = if state.derive_batch {
                            state.selected_ids.iter().copied().filter(|&id| id != transfer).collect()
                        } else {
                            state.left_id.into_iter().collect()
                        };
                        let result = if state.derive_trace == TraceKind::Time { PsdResult::Psd } else { state.derive_result };
                        let coherence_id = state.coh_id.filter(|_| state.derive_trace == TraceKind::Psd);
                        let options = state.derivation_options(transfer);
                        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::DeriveBatch(BatchDerivation {
                            targets, transfer, name_template: state.op_name.clone(),
                            output_unit: state.op_unit.clone(), trace: state.derive_trace, result,
                            options, coherence_id,
                        }))));
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                theme::gray_cell_label(ui, "待换算数据", p);
                egui::ComboBox::from_id_source("wf_target_combo")
                    .selected_text(if state.derive_batch {
                        format!("批量 {} 条目标", state.selected_ids.len())
                    } else {
                        curve_label(state.left_id)
                    })
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        for c in curves {
                            ui.selectable_value(&mut state.left_id, Some(c.id), format!("#{} {}", c.id, c.name));
                        }
                    });
            });
            ui.add_space(2.0);
            let dir_txt = match state.derive_dir {
                DeriveDir::BaseToTop => "地基 -> 顶部",
                DeriveDir::TopToBase => "顶部 -> 地基",
            };
            let verified_count = curves.iter().filter(|c| verification::has_metrics(c)).count();
            theme::gray_cell_bar(
                ui,
                &format!(
                    "传递率：{}  |  {}  |  目标：{}  |  结果校核：{}",
                    curve_label(state.right_id),
                    dir_txt,
                    curve_label(state.left_id),
                    if verified_count > 0 { format!("已生成 {verified_count} 条结果") } else { "等待计算".into() }
                ),
                p,
            );
        });
    };

    let render_center_plots = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, plot_each_h: f32, status_toast: &mut Option<String>| {
        if state.right_tab == WsRightTab::DbEditor {
            render_ws_db_editor(ui, state, snapshot, runtime, p, status_toast);
            return;
        }
        // Top plot: 传递率曲线 (matches py_vi_p1.png)
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("传递率曲线").strong().color(p.text));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("曲线 dB 编辑").clicked() {
                    state.right_tab = WsRightTab::DbEditor;
                }
            });
        });
        theme::plot_paper_frame(p).show(ui, |ui| {
            Plot::new("ws_transfer_preview_plot")
                .height(plot_each_h)
                .legend(Legend::default())
                .x_axis_label("频率 (Hz)")
                .y_axis_label("幅值")
                .show(ui, |plot_ui| {
                    if let Some(c) = state.right_id.and_then(|id| curves.iter().find(|c| c.id == id)) {
                        let d = vna_ui::plot_data::workspace_curve(c, &Default::default());
                        let pts: Vec<[f64; 2]> = d.x.iter().zip(d.y.iter())
                            .filter(|(x, y)| x.is_finite() && y.is_finite())
                            .map(|(&x, &y)| [x, y])
                            .collect();
                        plot_ui.line(Line::new(PlotPoints::new(pts)).name(&c.name).color(theme::trace_color(0, p.dark)));
                    }
                });
        });

        ui.add_space(6.0);

        // Bottom plot: 换算图窗 (matches py_vi_p1.png)
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("换算图窗").strong().color(p.text));
            let res_label = match state.derive_result {
                PsdResult::Psd => "PSD",
                PsdResult::Cumulative => "CumPSD",
                PsdResult::Foundation => "地基振动",
                PsdResult::ApproximateTime => "近似时域",
            };
            egui::ComboBox::from_id_source("ws_result_plot_mode")
                .selected_text(res_label)
                .width(104.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut state.derive_result, PsdResult::Psd, "PSD");
                    ui.selectable_value(&mut state.derive_result, PsdResult::Cumulative, "CumPSD");
                    ui.selectable_value(&mut state.derive_result, PsdResult::Foundation, "地基振动");
                    ui.selectable_value(&mut state.derive_result, PsdResult::ApproximateTime, "近似时域");
                });
        });
        theme::plot_paper_frame(p).show(ui, |ui| {
            Plot::new("ws_derived_result_plot")
                .height(plot_each_h)
                .legend(Legend::default())
                .x_axis_label("频率 (Hz)")
                .y_axis_label("幅值")
                .show(ui, |plot_ui| {
                    let preview_ids: Vec<u64> = if !snapshot.last_derivation_ids.is_empty() {
                        snapshot.last_derivation_ids.clone()
                    } else if !state.selected_ids.is_empty() {
                        state.selected_ids.iter().copied().collect()
                    } else {
                        state.left_id.into_iter().collect()
                    };
                    for (idx, id) in preview_ids.iter().enumerate() {
                        if let Some(c) = curves.iter().find(|c| c.id == *id) {
                            let d = vna_ui::plot_data::workspace_curve(c, &Default::default());
                            let pts: Vec<[f64; 2]> = d.x.iter().zip(d.y.iter())
                                .filter(|(x, y)| x.is_finite() && y.is_finite())
                                .map(|(&x, &y)| [x, y])
                                .collect();
                            plot_ui.line(Line::new(PlotPoints::new(pts)).name(&c.name).color(theme::trace_color(idx, p.dark)));
                        }
                    }
                });
        });
    };

    let render_right_accordion = |ui: &mut egui::Ui, state: &mut WorkspaceViewState, status_toast: &mut Option<String>| {
        // QToolBox-style accordion (matches py_vi_p1.png right panel: 参数 | 曲线编辑 | 结果校核)
        for (tab, label) in [
            (WsRightTab::Operations, "参数与运算"),
            (WsRightTab::DbEditor, "曲线编辑"),
            (WsRightTab::Verification, "结果校核"),
        ] {
            let active = state.right_tab == tab;
            let bar = egui::Button::new(
                egui::RichText::new(label)
                    .strong()
                    .color(if active { p.accent } else { p.text }),
            )
            .fill(if active { p.card_bg } else { p.cell_bg })
            .stroke(egui::Stroke::new(1.0, p.border))
            .min_size(egui::vec2(ui.available_width(), 24.0));
            if ui.add(bar).clicked() {
                state.right_tab = tab;
            }
            if active {
                theme::group_box_frame(p).show(ui, |ui| {
                    egui::ScrollArea::vertical().id_source(("ws_acc_scroll", label)).max_height(380.0).show(ui, |ui| {
                        match tab {
                            WsRightTab::Operations => render_ws_operations(ui, state, snapshot, runtime, p, status_toast),
                            WsRightTab::DbEditor => {
                                ui.label(egui::RichText::new("已在中间画布打开图形 dB 控制点编辑器。").size(11.5).color(p.muted_text));
                                ui.add_space(4.0);
                                render_ws_operations(ui, state, snapshot, runtime, p, status_toast);
                            }
                            WsRightTab::Verification => render_ws_verification(ui, snapshot, p),
                        }
                    });
                });
            }
            ui.add_space(3.0);
        }
    };

    let total_w = ui.available_width().max(240.0);
    if total_w >= 860.0 {
        let left_w = 276.0;
        let right_area_w = (total_w - left_w - 10.0).max(520.0);
        let col_h = ui.available_height().clamp(360.0, 960.0);
        ui.horizontal_top(|ui| {
            // Left column: 1.数据 / 2.当前选择 / 3.工作区曲线 / 4.批量与配方
            ui.allocate_ui_with_layout(egui::vec2(left_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                egui::ScrollArea::vertical().id_source("ws_left_scroll").show(ui, |ui| {
                    render_left_panel(ui, state, status_toast);
                });
            });
            ui.add_space(8.0);
            // Right area: full-width top 处理流程 card + bottom (2 stacked plots | QToolBox accordion)
            ui.allocate_ui_with_layout(egui::vec2(right_area_w, col_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                render_workflow_card(ui, state);
                ui.add_space(6.0);
                let rem_h = ui.available_height().max(240.0);
                let toolbox_w = 270.0;
                let plots_w = (right_area_w - toolbox_w - 10.0).max(220.0);
                let plot_each_h = ((rem_h - 80.0) * 0.5).clamp(120.0, 320.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(egui::vec2(plots_w, rem_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        egui::ScrollArea::vertical().id_source("ws_center_plots_scroll").show(ui, |ui| {
                            render_center_plots(ui, state, plot_each_h, status_toast);
                        });
                    });
                    ui.add_space(8.0);
                    ui.allocate_ui_with_layout(egui::vec2(toolbox_w, rem_h), egui::Layout::top_down(egui::Align::Min), |ui| {
                        render_right_accordion(ui, state, status_toast);
                    });
                });
            });
        });
    } else {
        ui.columns(2, |cols| {
            cols[0].vertical(|ui| {
                render_left_panel(ui, state, status_toast);
            });
            cols[1].vertical(|ui| {
                render_workflow_card(ui, state);
                ui.add_space(6.0);
                render_center_plots(ui, state, 160.0, status_toast);
                ui.add_space(6.0);
                render_right_accordion(ui, state, status_toast);
            });
        });
    }
}

fn render_ws_operations(
    ui: &mut egui::Ui,
    state: &mut WorkspaceViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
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
            ui.radio_value(&mut state.derive_trace, TraceKind::Psd, "PSD");
            ui.radio_value(&mut state.derive_trace, TraceKind::Time, "有相位的时程");
            ui.checkbox(&mut state.derive_batch, "批量使用选中曲线");
        });
        if state.derive_trace == TraceKind::Psd {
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
        }
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::DragValue::new(&mut state.derive_input_factor).prefix("数据系数 ").speed(0.1));
            ui.add(egui::DragValue::new(&mut state.derive_transfer_factor).prefix("传递系数 ").speed(0.1));
            ui.add(egui::DragValue::new(&mut state.derive_fmin).prefix("f起 ").clamp_range(0.0..=50000.0));
            ui.add(egui::DragValue::new(&mut state.derive_fmax).prefix("f止 ").clamp_range(0.0..=50000.0));
            ui.add(egui::DragValue::new(&mut state.derive_floor).prefix("正则化 ").speed(1e-6).clamp_range(0.0..=1.0));
        });
        ui.add_space(4.0);
        if let Some(transfer) = state.right_id {
            let targets: Vec<u64> = if state.derive_batch {
                state.selected_ids.iter().copied().filter(|&id| id != transfer).collect()
            } else {
                state.left_id.into_iter().collect()
            };
            let result = if state.derive_trace == TraceKind::Time { PsdResult::Psd } else { state.derive_result };
            let coherence_id = state.coh_id.filter(|_| state.derive_trace == TraceKind::Psd);
            let options = state.derivation_options(transfer);
            if options.transfer_profile.is_some() || options.output_quantity.is_some() {
                if ui.small_button("清除配方专用设置").clicked() { state.recipe_options = None; }
            }
            ui.add_enabled_ui(!snapshot.busy && !targets.is_empty(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    if theme::primary_button(ui, &format!("执行派生 ({} 条目标)", targets.len()), p).clicked() {
                        runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::DeriveBatch(BatchDerivation {
                            targets: targets.clone(), transfer, name_template: state.op_name.clone(),
                            output_unit: state.op_unit.clone(), trace: state.derive_trace, result,
                            options: options.clone(), coherence_id,
                        }))));
                    }
                    if ui.button("保存派生配方").clicked() {
                        let reference = |id| curves.iter().find(|curve| curve.id == id)
                            .map(CurveReference::from_curve).ok_or_else(|| vna_core::Error::Invalid("所选曲线已更改".into()));
                        let recipe = (|| -> vna_core::Result<_> {
                            Ok(DerivationRecipe {
                                format: "pythonvna-native-derivation".into(), version: 1, trace: state.derive_trace, result,
                                transfer: reference(transfer)?,
                                targets: targets.iter().map(|&id| reference(id)).collect::<vna_core::Result<_>>()?,
                                coherence: coherence_id.map(reference).transpose()?, options: options.clone(),
                                output_unit: state.op_unit.clone(), name_template: state.op_name.clone(), batch: state.derive_batch,
                            })
                        })();
                        if let Some(path) = dialogs::save_file("保存派生配方", "derivation.json", "json", &[("JSON", "*.json")]) {
                            *status_toast = Some(match recipe.and_then(|recipe| recipe.save(&path)) {
                                Ok(()) => format!("已保存 {}", path.display()), Err(error) => error.to_string(),
                            });
                        }
                    }
                });
            });
        }
    });

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if let (Some(left), Some(right)) = (state.left_id, state.right_id) {
            if ui.button("PSD 比值传递率 (B/A)").clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::PsdTransfer {
                    base: left, response: right, name: state.op_name.clone(),
                })));
            }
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
    ui.collapsing("手工传递率 (dB)", |ui| {
        ui.add(egui::TextEdit::multiline(&mut state.manual_text).desired_rows(4)
            .hint_text("频率 Hz, dB").desired_width(f32::INFINITY));
        if ui.add_enabled(!snapshot.busy, egui::Button::new("建立传递率")).clicked() {
            match vna_formats::curve_points::parse(&state.manual_text) {
                Ok(control) => runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::ManualTransfer {
                    name: state.op_name.clone(), control,
                }))),
                Err(error) => *status_toast = Some(error.to_string()),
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

fn point_pairs(points: RealCurve) -> Vec<[f64; 2]> {
    points.x.into_iter().zip(points.y).map(|(x, y)| [x, y]).collect()
}

fn point_curve(points: &[[f64; 2]]) -> RealCurve {
    let (x, y) = points.iter().map(|&[x, y]| (x, y)).unzip();
    RealCurve { x, y }
}

fn is_power(trace: TraceKind) -> bool {
    matches!(trace, TraceKind::Psd | TraceKind::Autospectrum)
}

fn db_values(data: &CurveData) -> RealCurve {
    let (x, y) = match data {
        CurveData::Real { x, y } => (x, y.iter().map(|v| v.unwrap_or(f64::NAN)).collect()),
        CurveData::Complex { x, y } => (x, y.iter().map(|v| v.map_or(f64::NAN, |v| v.norm())).collect()),
    };
    RealCurve { x: x.clone(), y }
}

const POINT_SPACING: f64 = 1e-9;

fn insert_point(points: &mut Vec<[f64; 2]>, point: PlotPoint) -> Option<usize> {
    let frequency = 10.0_f64.powf(point.x);
    let index = points.partition_point(|&[freq, _]| freq < frequency);
    if !frequency.is_finite() || !point.y.is_finite() || points.len() >= vna_formats::curve_points::MAX_POINTS
        || index == 0 || index == points.len()
        || point.x - points[index - 1][0].log10() <= POINT_SPACING
        || points[index][0].log10() - point.x <= POINT_SPACING {
        return None;
    }
    points.insert(index, [frequency, point.y]);
    Some(index)
}

fn move_point(points: &mut [[f64; 2]], index: usize, position: PlotPoint) {
    if !position.x.is_finite() || !position.y.is_finite() { return; }
    if index > 0 && index + 1 < points.len() {
        let lower = points[index - 1][0].log10() + POINT_SPACING;
        let upper = points[index + 1][0].log10() - POINT_SPACING;
        if lower < upper {
            points[index][0] = 10.0_f64.powf(position.x.clamp(lower, upper));
        }
    }
    points[index][1] = position.y;
}

fn remove_point(state: &mut WorkspaceViewState, index: usize) {
    if index > 0 && index + 1 < state.control_points.len() {
        state.control_points.remove(index);
        state.selected_point = None;
        state.dragging_point = None;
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
        .filter(|c| (is_power(c.trace) && matches!(c.data, CurveData::Real { .. }))
            || (c.trace == TraceKind::Frf && matches!(c.data, CurveData::Complex { .. })))
        .collect();
    let Some(first) = editable.first() else {
        ui.label("工作区暂无可编辑的 PSD、自谱或复数 FRF。");
        return;
    };
    let mut current = state.edit_curve_id.and_then(|id| editable.iter().copied().find(|c| c.id == id)).unwrap_or(first);
    ui.horizontal_wrapped(|ui| {
        ui.label("目标曲线");
        egui::ComboBox::from_id_source("db_edit_curve")
            .selected_text(format!("#{} {}", current.id, current.name))
            .width(200.0)
            .show_ui(ui, |ui| {
                for curve in editable {
                    if ui.selectable_label(current.id == curve.id, format!("#{} {}", curve.id, curve.name)).clicked() {
                        current = curve;
                    }
                }
            });
    });
    if let Err(error) = state.sync_control_points(current, &snapshot.workspace) {
        ui.label(error.to_string());
        return;
    }
    ui.horizontal_wrapped(|ui| {
        if ui.small_button("重新采样控制点").clicked() {
            state.control_points = state.sample_control_points(current.trace);
            state.selected_point = None;
        }
        if ui.small_button("复制控制点").clicked() {
            match vna_formats::curve_points::text(&point_curve(&state.control_points)) {
                Ok(text) => {
                    ui.output_mut(|output| output.copied_text = text);
                    *status_toast = Some(format!("已复制 {} 个控制点", state.control_points.len()));
                }
                Err(error) => *status_toast = Some(error.to_string()),
            }
        }
        if ui.small_button("粘贴控制点").clicked() {
            let points = clipboard_win::get_clipboard_string().map_err(|error| {
                vna_core::Error::Invalid(format!("读取剪贴板失败：{error}"))
            }).and_then(|text| vna_formats::curve_points::parse(&text));
            match points {
                Ok(points) => {
                    state.control_points = point_pairs(points);
                    state.selected_point = None;
                }
                Err(error) => *status_toast = Some(error.to_string()),
            }
        }
        if ui.button("导入控制点 CSV").clicked() {
            if let Some(path) = dialogs::open_file("导入控制点", &[("控制点表格", "*.csv;*.txt")]) {
                match vna_formats::curve_points::load(&path) {
                    Ok(points) => {
                        state.control_points = point_pairs(points);
                        state.selected_point = None;
                    }
                    Err(error) => *status_toast = Some(error.to_string()),
                }
            }
        }
        if ui.button("导出控制点 CSV").clicked() {
            if let Some(path) = dialogs::save_file("导出控制点 CSV", "control_points.csv", "csv", &[("CSV", "*.csv")]) {
                *status_toast = Some(match vna_formats::curve_points::save(&path, &point_curve(&state.control_points)) {
                    Ok(()) => format!("已导出 {}", path.display()), Err(error) => error.to_string(),
                });
            }
        }
        ui.add_enabled_ui(!snapshot.busy, |ui| {
            if theme::primary_button(ui, "应用 dB 包络", p).clicked() {
                let control = point_curve(&state.control_points);
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::ApplyDbProfile {
                    id: current.id, control,
                })));
            }
            if ui.add_enabled(current.can_reset_db_profile(), egui::Button::new("恢复原曲线")).clicked() {
                runtime.request(Request::Workspace(WorkspaceRequest::Execute(WsCommand::ResetDbProfile { id: current.id })));
            }
        });
    });
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(state.control_points.len() >= 2, egui::Button::new("加点")).clicked() {
            let left = state.selected_point.unwrap_or_else(|| state.control_points.len() - 2).min(state.control_points.len() - 2);
            let [a, b] = &state.control_points[left..=left + 1] else { unreachable!() };
            let x = (a[0].log10() + b[0].log10()) * 0.5;
            let y = (a[1] + b[1]) * 0.5;
            state.selected_point = insert_point(&mut state.control_points, PlotPoint::new(x, y));
        }
        if let Some(index) = state.selected_point {
            if ui.add_enabled(index > 0 && index + 1 < state.control_points.len(), egui::Button::new("删点")).clicked() {
                remove_point(state, index);
            }
        }
    });

    let mut targets: Vec<_> = state.editor_frequencies.iter().copied()
        .chain(state.control_points.iter().map(|point| point[0])).collect();
    targets.sort_by(f64::total_cmp);
    targets.dedup();
    let preview = curves::db_profile(&point_curve(&state.control_points), &targets).ok();
    let mut inserted = None;
    let mut removed = None;
    let mut movement = None;
    Plot::new(("ws_db_editor_plot", current.id))
        .height(220.0)
        .x_axis_label("频率 (Hz)")
        .x_axis_formatter(|mark, _, _| format_eng(10.0_f64.powf(mark.value)))
        .y_axis_label("dB")
        .allow_drag(false)
        .allow_boxed_zoom(false)
        .legend(Legend::default())
        .show(ui, |plot_ui| {
            for segment in &state.original_editor_points {
                plot_ui.line(Line::new(PlotPoints::new(segment.clone())).name("原曲线").color(p.muted_text).width(1.4));
            }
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
            let cp_pts: Vec<[f64; 2]> = state.control_points.iter().map(|&[x, y]| [x.log10(), y]).collect();
            plot_ui.points(
                Points::new(PlotPoints::new(cp_pts))
                    .name("控制点")
                    .radius(5.5)
                    .color(p.warning),
            );
            if let Some(point) = state.selected_point.and_then(|index| state.control_points.get(index)) {
                plot_ui.points(Points::new(vec![[point[0].log10(), point[1]]]).radius(7.0).color(p.accent));
            }
            let response = plot_ui.response();
            let find = |pointer: egui::Pos2| state.control_points.iter().enumerate()
                .map(|(index, &[x, y])| (index, plot_ui.screen_from_plot(PlotPoint::new(x.log10(), y)).distance_sq(pointer)))
                .filter(|(_, distance)| *distance <= 100.0)
                .min_by(|a, b| a.1.total_cmp(&b.1)).map(|(index, _)| index);
            if let Some(pointer) = response.interact_pointer_pos() {
                if response.drag_started_by(egui::PointerButton::Primary) {
                    state.dragging_point = response.ctx.input(|input| input.pointer.press_origin()).and_then(find);
                    state.selected_point = state.dragging_point;
                }
                if response.dragged_by(egui::PointerButton::Primary) {
                    movement = state.dragging_point.map(|index| (index, plot_ui.plot_from_screen(pointer)));
                }
                if response.secondary_clicked() {
                    removed = find(pointer);
                } else if response.double_clicked() && find(pointer).is_none() {
                    inserted = Some(plot_ui.plot_from_screen(pointer));
                } else if response.clicked() {
                    state.selected_point = find(pointer);
                }
            }
            if response.drag_stopped() { state.dragging_point = None; }
        });
    if let Some((index, position)) = movement { move_point(&mut state.control_points, index, position); }
    if let Some(point) = inserted { state.selected_point = insert_point(&mut state.control_points, point); }
    if let Some(index) = removed { remove_point(state, index); }

    ui.add_space(4.0);
    let mut remove_idx: Option<usize> = None;
    egui::ScrollArea::vertical().id_source("db-point-table").max_height(150.0).show(ui, |ui| {
        egui::Grid::new("db_ctrl_pts_grid").striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
            ui.strong("#");
            ui.strong("频率 (Hz)");
            ui.strong("幅值 (dB)");
            ui.strong("操作");
            ui.end_row();
            let total = state.control_points.len();
            for i in 0..total {
                let [frequency, db] = state.control_points[i];
                let mut new_frequency = frequency;
                if ui.selectable_label(state.selected_point == Some(i), format!("{}", i + 1)).clicked() {
                    state.selected_point = Some(i);
                }
                if ui.add(egui::DragValue::new(&mut new_frequency).speed(frequency * 0.005)).changed()
                    && new_frequency.is_finite() && new_frequency > 0.
                    && (i == 0 || new_frequency > state.control_points[i - 1][0])
                    && (i + 1 == total || new_frequency < state.control_points[i + 1][0]) {
                    state.control_points[i][0] = new_frequency;
                }
                let mut new_db = db;
                if ui.add(egui::DragValue::new(&mut new_db).speed(0.25)).changed() && new_db.is_finite() {
                    state.control_points[i][1] = new_db;
                }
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
        remove_point(state, idx);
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
