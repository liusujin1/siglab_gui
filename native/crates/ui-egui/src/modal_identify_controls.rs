use super::{
    frequency_range::{toggle_frequency_range, MAX_FREQUENCY},
    ModalViewState,
};
use crate::dialogs;
use egui::{Align2, Color32, RichText, Vec2};
use std::collections::BTreeSet;
use vna_core::modal::candidates::Method as CandidateMethod;
use vna_formats::modal::IdentificationControls;
use vna_ui::runtime::{Request, Runtime, Snapshot};

const AXES: [&str; 3] = ["X", "Y", "Z"];

#[derive(Clone, Copy)]
enum SettingsDialog {
    Sources,
    Frequency,
    Algorithm,
    Diagnostics,
}

#[derive(Default)]
pub(super) struct Panel {
    dialog: Option<SettingsDialog>,
    formal_tab: bool,
    frequency_limited: bool,
    manual_band: [f64; 2],
    pub(super) show_corrections: bool,
    validation_error: Option<String>,
}

impl Panel {
    pub(super) fn clear_validation(&mut self) {
        self.validation_error = None;
    }
}

impl ModalViewState {
    pub(super) fn selected_driver_index(&self) -> Option<usize> {
        let point = self.identification.driver.as_deref()?;
        let axis = self.identification_axis();
        self.rows.iter().rposition(|row| {
            row.enabled
                && row.measurement.point == point
                && row.measurement.axis == axis
                && self
                    .force_axis_for(&row.measurement)
                    .map_or(true, |force| force == axis)
        })
    }

    pub(super) fn restore_identification_controls(
        &mut self,
        stored: Option<&IdentificationControls>,
    ) {
        self.identification = stored.cloned().unwrap_or_else(|| IdentificationControls {
            driver: self
                .rows
                .get(self.driving_index)
                .map(|row| row.measurement.point.clone()),
            ..Default::default()
        });
        self.identify_panel = Panel {
            frequency_limited: self.settings.minimum_hz != 0. || self.settings.maximum_hz != 0.,
            ..Default::default()
        };
    }

    pub(super) fn settings_dialog_open(&self) -> bool {
        self.identify_panel.dialog.is_some()
    }

    pub(super) fn render_identification_panel(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        runtime: &Runtime,
        accent: Color32,
        status: &mut Option<String>,
    ) {
        ui.add_enabled_ui(!snapshot.busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                if ui.button("输入与标定…").clicked() {
                    self.identify_panel.show_corrections |= self
                        .file_options
                        .values()
                        .any(|options| options.force_factor != 1. || options.response_factor != 1.);
                    self.identify_panel.dialog = Some(SettingsDialog::Sources);
                }
                let method = if self.candidate_settings.method == CandidateMethod::Cmif {
                    "CMIF"
                } else {
                    "自定义"
                };
                if ui.button(format!("算法：{method}…")).clicked() {
                    self.identify_panel.dialog = Some(SettingsDialog::Algorithm);
                }
                let band = self.frequency_band();
                let (label, summary) = if band == [0.; 2] {
                    ("分析频段…", "分析频段：自动取共同有效频段".to_owned())
                } else {
                    let text = band.map(|value| {
                        if value == 0. {
                            "自动".to_owned()
                        } else {
                            value.to_string()
                        }
                    });
                    (
                        "频段（自定义）…",
                        format!("分析频段：{} 至 {} Hz", text[0], text[1]),
                    )
                };
                if ui.button(label).on_hover_text(summary).clicked() {
                    self.identify_panel.dialog = Some(SettingsDialog::Frequency);
                }
            });
            self.render_driver_controls(ui);
            ui.label(self.source_summary(snapshot));
            let mut confirmed =
                self.identification.force_confirmed && self.identification.driver_confirmed;
            if ui
                .checkbox(&mut confirmed, "确认标定及同点同向")
                .on_hover_text("力已标定；施力位置、方向及测试工况一致；驱动点响应与施力同点同向。")
                .changed()
            {
                self.identification.force_confirmed = confirmed;
                self.identification.driver_confirmed = confirmed;
                self.mark_fit_changed();
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    !snapshot.busy,
                    egui::Button::new(RichText::new("识别模态").color(Color32::WHITE)).fill(accent),
                )
                .clicked()
            {
                match self.confirmed_modal_request(snapshot) {
                    Ok(request) => {
                        self.identify_panel.validation_error = None;
                        runtime.request(Request::Modal { request });
                    }
                    Err(error) => {
                        let message = error.to_string();
                        self.identify_panel.validation_error = Some(message.clone());
                        *status = Some(message);
                    }
                }
            }
            if ui
                .add_enabled(snapshot.busy, egui::Button::new("取消"))
                .clicked()
            {
                runtime.request(Request::Stop);
            }
            if ui.button("诊断详情").clicked() {
                self.identify_panel.dialog = Some(SettingsDialog::Diagnostics);
            }
        });
        if !snapshot.busy {
            let text = self
                .identify_panel
                .validation_error
                .clone()
                .unwrap_or_else(|| match (snapshot.modal_result.as_ref(), self.fit_stale) {
                    (Some(_), true) => "结果待更新".into(),
                    (Some(result), false) => format!("识别完成：{} 阶模态", result.modes.len()),
                    (None, _) => "尚未识别".into(),
                });
            ui.label(text);
        }
    }

    fn render_driver_controls(&mut self, ui: &mut egui::Ui) {
        let mut seen = BTreeSet::new();
        let points: Vec<_> = self
            .point_mappings()
            .filter(|(row, location)| row.enabled && location.indices.iter().any(Option::is_some))
            .filter_map(|(row, _)| seen.insert(row.point.clone()).then_some(row.point))
            .collect();
        let mut selected = self
            .identification
            .driver
            .clone()
            .filter(|point| points.contains(point));
        let old_axis = self.identification_axis();
        let mut axis = old_axis;
        ui.horizontal_wrapped(|ui| {
            ui.label("驱动点");
            egui::ComboBox::from_id_source("modal_driver_point")
                .width(94.)
                .selected_text(selected.as_deref().unwrap_or("请选择"))
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut selected, None, "请选择");
                    for point in points {
                        ui.selectable_value(&mut selected, Some(point.clone()), point);
                    }
                });
            ui.label("力参考");
            egui::ComboBox::from_id_source("modal_reference_direction")
                .width(45.)
                .selected_text(AXES[axis])
                .show_ui(ui, |ui| {
                    for (index, label) in AXES.into_iter().enumerate() {
                        ui.selectable_value(&mut axis, index, label);
                    }
                });
        });
        if selected != self.identification.driver {
            self.identification.driver = selected;
            self.mark_fit_changed();
        }
        if axis != old_axis {
            self.set_reference_axis(axis);
        }
    }

    pub(super) fn render_identification_dialog(
        &mut self,
        ctx: &egui::Context,
        snapshot: &Snapshot,
        runtime: &Runtime,
        status: &mut Option<String>,
    ) {
        let Some(dialog) = self.identify_panel.dialog else {
            return;
        };
        let (title, width): (&str, f32) = match dialog {
            SettingsDialog::Sources => ("输入与标定", 840.),
            SettingsDialog::Frequency => ("分析频段", 430.),
            SettingsDialog::Algorithm => ("高级设置", 560.),
            SettingsDialog::Diagnostics => ("诊断详情", 660.),
        };
        let screen = ctx.screen_rect();
        let width = width.min(screen.width() * 0.9);
        let mut open = true;
        let mut done = false;
        egui::Window::new(title)
            .open(&mut open)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .collapsible(false)
            .resizable(true)
            .default_width(width)
            .max_width(screen.width() * 0.92)
            .max_height(screen.height() * 0.85)
            .show(ctx, |ui| {
                ui.set_min_width(width.min(260.));
                match dialog {
                    SettingsDialog::Sources => {
                        ui.add_enabled_ui(!snapshot.busy, |ui| {
                            self.render_identify_sources(ui, snapshot, status)
                        });
                    }
                    SettingsDialog::Frequency => {
                        ui.add_enabled_ui(!snapshot.busy, |ui| self.render_frequency_settings(ui));
                    }
                    SettingsDialog::Algorithm => {
                        self.render_advanced_settings(ui, snapshot, runtime, status)
                    }
                    SettingsDialog::Diagnostics => render_diagnostics(
                        ui,
                        snapshot,
                        self.identify_panel.validation_error.as_deref(),
                    ),
                }
                ui.separator();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    done = ui.button("完成").clicked();
                });
            });
        if done || !open || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            self.identify_panel.dialog = None;
        }
    }

    fn frequency_band(&self) -> [f64; 2] {
        [self.settings.minimum_hz, self.settings.maximum_hz]
    }

    fn render_frequency_settings(&mut self, ui: &mut egui::Ui) {
        let before = self.frequency_band();
        let toggled = ui
            .checkbox(&mut self.identify_panel.frequency_limited, "限定分析频段")
            .on_hover_text("自动模式取各 FRF 的共同有效频段")
            .changed();
        if toggled {
            let (band, saved) = toggle_frequency_range(
                before,
                self.identify_panel.manual_band,
                self.identify_panel.frequency_limited,
            );
            [self.settings.minimum_hz, self.settings.maximum_hz] = band;
            self.identify_panel.manual_band = saved;
        }
        if self.identify_panel.frequency_limited {
            let before_edit = self.frequency_band();
            ui.horizontal_wrapped(|ui| {
                ui.add(frequency_editor(&mut self.settings.minimum_hz));
                ui.label("至");
                ui.add(frequency_editor(&mut self.settings.maximum_hz));
            });
            if before_edit != self.frequency_band() {
                self.identify_panel.frequency_limited = self.frequency_band() != [0.; 2];
            }
        }
        if toggled || before != self.frequency_band() {
            self.mark_fit_changed();
        }
    }

    fn render_advanced_settings(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        runtime: &Runtime,
        status: &mut Option<String>,
    ) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.identify_panel.formal_tab, false, "候选搜索");
            ui.selectable_value(&mut self.identify_panel.formal_tab, true, "正式识别");
        });
        ui.add_enabled_ui(!snapshot.busy, |ui| {
            if self.identify_panel.formal_tab {
                self.render_formal_settings(ui);
            } else {
                self.render_candidate_settings(ui);
                let candidates = self.visible_candidates(snapshot);
                let current =
                    candidates.is_some_and(|result| !result.stale) && !self.candidates_stale;
                ui.label(match (candidates, current) {
                    (None, _) => "候选尚未搜索".to_owned(),
                    (Some(_), false) => "候选待更新".to_owned(),
                    (Some(result), true) => format!("已找到 {} 个候选", result.candidates.len()),
                });
                ui.horizontal_wrapped(|ui| {
                    if ui.button("局部拟合预览").clicked() {
                        match self.confirmed_modal_request(snapshot) {
                            Ok(request) => {
                                runtime.request(Request::ModalLocal {
                                    request,
                                    frequency: self.frequency_draft_hz,
                                });
                            }
                            Err(error) => *status = Some(error.to_string()),
                        }
                    }
                    if ui
                        .add_enabled(current, egui::Button::new("导出候选"))
                        .clicked()
                    {
                        self.export_candidates(runtime);
                    }
                });
            }
            if ui.button("恢复算法默认值").clicked() {
                self.reset_algorithm_settings();
            }
        });
    }

    fn export_candidates(&self, runtime: &Runtime) {
        if let Some(path) = dialogs::save_file(
            "导出候选及来源",
            "modal_candidates.csv",
            "csv",
            dialogs::CSV_FILTERS,
        ) {
            runtime.request(Request::ExportModalCandidates {
                path,
                request: self.candidate_request(),
            });
        }
    }

    fn render_formal_settings(&mut self, ui: &mut egui::Ui) {
        let before = self.settings.clone();
        let settings = &mut self.settings;
        egui::Grid::new("formal_modal_settings").show(ui, |ui| {
            ui.label("最大模型阶次（偶数）");
            even_order(ui, &mut settings.maximum_order, 80);
            ui.end_row();
            for (label, value, range, decimals) in [
                (
                    "频率相对差",
                    &mut settings.frequency_tolerance,
                    0.0001..=0.2,
                    4,
                ),
                (
                    "阻尼相对差",
                    &mut settings.damping_tolerance,
                    0.001..=0.9,
                    3,
                ),
                ("MAC 下限", &mut settings.mac_tolerance, 0.5..=1., 3),
                (
                    "拟合误差上限",
                    &mut settings.maximum_fit_error,
                    0.001..=0.9,
                    3,
                ),
                (
                    "复模态特征上限",
                    &mut settings.maximum_complexity,
                    0.001..=0.9,
                    3,
                ),
            ] {
                ui.label(label);
                ui.add(
                    egui::DragValue::new(value)
                        .speed(0.001)
                        .clamp_range(range)
                        .fixed_decimals(decimals),
                );
                ui.end_row();
            }
        });
        if before != self.settings {
            self.mark_fit_changed();
        }
    }

    fn render_candidate_settings(&mut self, ui: &mut egui::Ui) {
        let before = self.candidate_settings.clone();
        let settings = &mut self.candidate_settings;
        ui.horizontal(|ui| {
            ui.label("候选算法");
            egui::ComboBox::from_id_source("modal_candidate_method")
                .selected_text(method_name(settings.method))
                .show_ui(ui, |ui| {
                    for method in [
                        CandidateMethod::Cmif,
                        CandidateMethod::Prominence,
                        CandidateMethod::Segmented,
                        CandidateMethod::Consensus,
                    ] {
                        ui.selectable_value(&mut settings.method, method, method_name(method));
                    }
                });
        });
        egui::Grid::new("modal_candidate_options").show(ui, |ui| {
            for (label, value, max, decimals) in [
                ("突出度下限 dB", &mut settings.prominence_db, 100., 2),
                ("最小间距 Hz", &mut settings.minimum_spacing_hz, 1e6, 4),
                (
                    "分频段宽度 Hz",
                    &mut settings.band_width_hz,
                    MAX_FREQUENCY,
                    4,
                ),
            ] {
                ui.label(label);
                ui.add(
                    egui::DragValue::new(value)
                        .speed(0.01)
                        .clamp_range(0.0..=max)
                        .fixed_decimals(decimals),
                );
                ui.end_row();
            }
            ui.label("候选上限");
            ui.add(egui::DragValue::new(&mut settings.maximum_candidates).clamp_range(1..=200));
            ui.end_row();
            ui.label("候选极点最大阶次");
            even_order(ui, &mut settings.maximum_order, 40);
            ui.end_row();
        });
        self.candidates_stale |= before != self.candidate_settings;
    }
}

fn method_name(method: CandidateMethod) -> &'static str {
    match method {
        CandidateMethod::Cmif => "CMIF",
        CandidateMethod::Prominence => "突出度",
        CandidateMethod::Segmented => "分频段极点",
        CandidateMethod::Consensus => "谱峰/极点交叉",
    }
}

fn frequency_editor(value: &mut f64) -> egui::DragValue<'_> {
    egui::DragValue::new(value)
        .speed(0.5)
        .clamp_range(0.0..=MAX_FREQUENCY)
        .max_decimals(4)
        .suffix(" Hz")
        .custom_formatter(|value, _| {
            if value == 0. {
                "自动".into()
            } else {
                value.to_string()
            }
        })
}

fn even_order(ui: &mut egui::Ui, value: &mut usize, limit: usize) {
    if ui
        .add(egui::DragValue::new(value).speed(2.).clamp_range(6..=limit))
        .changed()
    {
        *value -= *value % 2;
    }
}

fn render_diagnostics(ui: &mut egui::Ui, snapshot: &Snapshot, validation_error: Option<&str>) {
    let details = if let Some(error) = validation_error {
        error.to_owned()
    } else if let Some(result) = &snapshot.modal_result {
        result
            .diagnostics
            .iter()
            .chain(&result.warnings)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        snapshot.error.clone().unwrap_or_else(|| "尚未识别".into())
    };
    egui::ScrollArea::vertical()
        .max_height(300.)
        .show(ui, |ui| ui.label(&details));
    if ui.button("复制详情").clicked() {
        ui.output_mut(|output| output.copied_text = details);
    }
}
