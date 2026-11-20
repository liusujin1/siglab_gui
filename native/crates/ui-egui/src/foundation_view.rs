use crate::{dialogs, plot, theme::{self, Palette}};
use egui_plot::{Legend, Line, LineStyle, Plot, PlotPoints};
use std::collections::BTreeSet;
use vna_core::{traces::TraceKind, vc, workspace::WorkspaceCurve};
use vna_ui::{
    foundation::{self, Selection, Source, SourceKey},
    runtime::{Request, Runtime, Snapshot, WorkspaceRequest},
};

pub struct State {
    vibration: Option<SourceKey>,
    stiffness: Option<SourceKey>,
    vibration_channels: BTreeSet<usize>,
    responses: BTreeSet<usize>,
    reference: Option<usize>,
    trace: TraceKind,
    levels: [bool; 6],
    reference_line: bool,
    detached: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            vibration: None, stiffness: None, vibration_channels: BTreeSet::new(),
            responses: BTreeSet::new(), reference: None, trace: TraceKind::ThirdOctave,
            levels: [false; 6], reference_line: true, detached: false,
        }
    }
}

impl State {
    pub fn restore(&mut self, report: Option<&foundation::Report>) {
        *self = Self::default();
        if let Some(report) = report {
            let selection = &report.selection;
            self.vibration.clone_from(&selection.vibration_source);
            self.stiffness.clone_from(&selection.stiffness_source);
            self.vibration_channels.extend(selection.vibration_channels.iter().copied());
            self.responses.extend(selection.response_channels.iter().copied());
            self.reference = self.stiffness.as_ref().map(|_| selection.reference_channel);
            self.trace = if !report.vibration.is_empty() {
                TraceKind::ThirdOctave
            } else if !report.stiffness.is_empty() {
                TraceKind::DynamicStiffness
            } else {
                TraceKind::Coherence
            };
        }
    }

    fn selection(&self) -> Selection {
        let vibration_source = self.vibration.clone().filter(|_| !self.vibration_channels.is_empty());
        let responses: Vec<_> = self.responses.iter().copied().filter(|&index| Some(index) != self.reference).collect();
        let stiffness_source = self.stiffness.clone().filter(|_| self.reference.is_some() && !responses.is_empty());
        Selection {
            vibration_channels: vibration_source.as_ref().map_or_else(Vec::new, |_| {
                self.vibration_channels.iter().copied().collect()
            }),
            response_channels: if stiffness_source.is_some() { responses } else { Vec::new() },
            reference_channel: if stiffness_source.is_some() { self.reference.unwrap_or_default() } else { 0 },
            vibration_source,
            stiffness_source,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restored_foundation_selection_keeps_sparse_channels_and_reference() {
        let selection = Selection {
            vibration_source: Some(SourceKey::Archive("vibration".into())),
            stiffness_source: Some(SourceKey::Dataset(5)),
            vibration_channels: vec![2, 5],
            response_channels: vec![1, 4],
            reference_channel: 3,
        };
        let report = foundation::Report {
            selection: selection.clone(),
            vibration: Vec::new(), stiffness: Vec::new(), coherence: Vec::new(), warnings: Vec::new(),
        };
        let mut state = State::default();
        state.restore(Some(&report));
        assert_eq!(state.selection(), selection);
        state.vibration_channels.clear();
        let stiffness_only = state.selection();
        assert!(stiffness_only.vibration_source.is_none());
        assert_eq!(stiffness_only.response_channels, [1, 4]);
        assert_eq!(stiffness_only.reference_channel, 3);
        state.restore(None);
        assert!(state.selection().stiffness_source.is_none());
    }
}

fn choose_source(ui: &mut egui::Ui, id: &str, sources: &[Source], key: &mut Option<SourceKey>) -> bool {
    let original = key.clone();
    if key.as_ref().is_some_and(|key| !sources.iter().any(|source| &source.key == key)) {
        *key = None;
    }
    let name = key.as_ref().and_then(|key| sources.iter().find(|source| &source.key == key))
        .map_or("不使用", |source| source.label.split("  ·  ").next().unwrap_or(&source.label));
    egui::ComboBox::from_id_source(id).selected_text(name).show_ui(ui, |ui| {
        ui.selectable_value(key, None, "不使用");
        for source in sources {
            let label = source.label.split("  ·  ").next().unwrap_or(&source.label);
            ui.selectable_value(key, Some(source.key.clone()), label).on_hover_text(&source.label);
        }
    });
    original != *key
}

fn choose_channels(ui: &mut egui::Ui, source: &Source, selected: &mut BTreeSet<usize>, exclude: Option<usize>) {
    ui.horizontal_wrapped(|ui| {
        for (&index, name) in &source.channels {
            if exclude == Some(index) { continue; }
            let mut checked = selected.contains(&index);
            if ui.checkbox(&mut checked, name).changed() {
                if checked { selected.insert(index); } else { selected.remove(&index); }
            }
        }
    });
}

fn draw(ui: &mut egui::Ui, id: &str, data: &[WorkspaceCurve], references: &[(String, vna_core::ground::RealCurve)], trace: TraceKind, p: Palette, height: f32) {
    let log_y = trace != TraceKind::Coherence;
    let y_axis = match trace { TraceKind::ThirdOctave => "速度 (µm/s)", TraceKind::DynamicStiffness => "动刚度 (N/m)", _ => "相干性" };
    Plot::new(id).height(height).legend(Legend::default())
        .x_axis_label("频率 (Hz)").y_axis_label(y_axis)
        .x_axis_formatter(|mark, _, _| plot::format_eng(10_f64.powf(mark.value)))
        .y_axis_formatter(move |mark, _, _| plot::format_eng(if log_y { 10_f64.powf(mark.value) } else { mark.value }))
        .show(ui, |graph| {
            for (index, curve) in data.iter().enumerate() {
                let data = vna_ui::plot_data::workspace_curve(curve, &Default::default());
                for points in plot::draw_segments(&data.x, &data.y, [true, log_y], 6000) {
                    graph.line(Line::new(PlotPoints::new(points)).name(&curve.name).color(theme::trace_color(index, p.dark)));
                }
            }
            for (index, (name, curve)) in references.iter().enumerate() {
                let points = plot::decimate_preserve_peaks(&curve.x, &curve.y, true, log_y, 6000);
                graph.line(Line::new(points).name(name).color(theme::vc_color(index)).style(LineStyle::Dashed { length: 7. }));
            }
        });
}

pub fn render(ui: &mut egui::Ui, state: &mut State, snapshot: &Snapshot, runtime: &Runtime, p: Palette, toast: &mut Option<String>) {
    let vibration = foundation::sources(snapshot, true);
    let stiffness = foundation::sources(snapshot, false);
    if ui.add_enabled(!snapshot.busy, egui::Button::new("导入地面振动数据")).clicked() {
        let mut paths = dialogs::open_files("打开地面振动数据", dialogs::DATA_FILTERS, true);
        if paths.len() == 1 {
            runtime.request(Request::Load { path: paths.remove(0) });
        } else if !paths.is_empty() {
            runtime.request(Request::LoadMany { paths });
        }
    }
    ui.add_enabled_ui(!snapshot.busy, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.label("振动数据");
            if choose_source(ui, "foundation-vibration", &vibration, &mut state.vibration) {
                state.vibration_channels.clear();
                if let Some(source) = vibration.iter().find(|source| Some(&source.key) == state.vibration.as_ref()) {
                    state.vibration_channels.extend(source.channels.keys().copied());
                }
            }
        });
        if let Some(source) = vibration.iter().find(|source| Some(&source.key) == state.vibration.as_ref()) {
            choose_channels(ui, source, &mut state.vibration_channels, None);
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("动刚度数据");
            if choose_source(ui, "foundation-stiffness", &stiffness, &mut state.stiffness) {
                state.reference = None;
                state.responses.clear();
                if let Some(source) = stiffness.iter().find(|source| Some(&source.key) == state.stiffness.as_ref()) {
                    state.reference = source.references.keys().next().copied();
                    state.responses.extend(source.channels.keys().copied().filter(|index| Some(*index) != state.reference));
                }
            }
            if let Some(source) = stiffness.iter().find(|source| Some(&source.key) == state.stiffness.as_ref()) {
                let label = state.reference.and_then(|key| source.references.get(&key)).map_or("选择参考通道", String::as_str);
                egui::ComboBox::from_id_source("foundation-reference").selected_text(label).show_ui(ui, |ui| {
                    for (&key, name) in &source.references {
                        ui.selectable_value(&mut state.reference, Some(key), name);
                    }
                });
            }
        });
        if let Some(source) = stiffness.iter().find(|source| Some(&source.key) == state.stiffness.as_ref()) {
            choose_channels(ui, source, &mut state.responses, state.reference);
        }
        let selection = state.selection();
        let can_compute = selection.vibration_source.is_some() || selection.stiffness_source.is_some();
        if ui.add_enabled(can_compute, egui::Button::new("计算")).clicked() {
            runtime.request(Request::Foundation(selection));
        }
    });
    let Some(report) = &snapshot.foundation_report else { return };
    let current = state.selection();
    if current != report.selection || snapshot.error.is_some() || snapshot.busy {
        ui.colored_label(p.warning, "显示上一次计算结果");
    }
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.trace, TraceKind::ThirdOctave, "1/3 倍频程速度");
        ui.selectable_value(&mut state.trace, TraceKind::DynamicStiffness, "动刚度");
        ui.selectable_value(&mut state.trace, TraceKind::Coherence, "相干性");
        if state.trace == TraceKind::ThirdOctave {
            ui.menu_button("VC 参考线", |ui| {
                for (enabled, level) in state.levels.iter_mut().zip(vc::LEVELS) { ui.checkbox(enabled, level.name()); }
            });
        } else if state.trace == TraceKind::DynamicStiffness {
            ui.checkbox(&mut state.reference_line, "动刚度参考线");
        }
    });
    for warning in &report.warnings {
        ui.colored_label(p.warning, warning);
    }
    let curves = report.curves(state.trace);
    if curves.is_empty() {
        ui.label("当前结果没有此类曲线");
        return;
    }
    let levels: Vec<_> = state.levels.iter().zip(vc::LEVELS).filter_map(|(&enabled, level)| enabled.then_some(level)).collect();
    let references = if state.trace != TraceKind::DynamicStiffness || state.reference_line {
        foundation::reference_curves(state.trace, curves, &levels)
    } else { vec![] };
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(!snapshot.busy, egui::Button::new("加入工作区")).clicked() {
            runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(curves.to_vec())));
        }
        if ui.button("独立图窗").clicked() { state.detached = true; }
        if ui.button("导出 CSV").clicked() {
            if let Some(path) = dialogs::save_file("导出地面振动", "foundation.csv", "csv", &[("CSV", "*.csv")]) {
                let columns: Vec<_> = curves.iter().enumerate().map(|(index, curve)| {
                    (curve.name.clone(), index, vna_ui::plot_data::workspace_curve(curve, &Default::default()))
                }).collect();
                *toast = Some(match vna_ui::plot_interactions::export(&path, &columns, &Default::default(), Default::default()) {
                    Ok(()) => format!("已导出 {}", path.display()), Err(error) => error.to_string(),
                });
            }
        }
    });
    draw(ui, "foundation-main", curves, &references, state.trace, p, 360.);
    if state.detached {
        let mut open = true;
        let trace = state.trace;
        ui.ctx().show_viewport_immediate(egui::ViewportId::from_hash_of("foundation-plot"),
            egui::ViewportBuilder::default().with_title("地面振动").with_inner_size([760., 500.]),
            |ctx, class| {
                if class == egui::ViewportClass::Embedded {
                    egui::Window::new("地面振动").open(&mut open).show(ctx, |ui| {
                        draw(ui, "foundation-embedded", curves, &references, trace, p, 400.);
                    });
                } else {
                    open = !ctx.input(|input| input.viewport().close_requested());
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let height = ui.available_height();
                        draw(ui, "foundation-detached", curves, &references, trace, p, height);
                    });
                }
            });
        state.detached = open;
    }
}
