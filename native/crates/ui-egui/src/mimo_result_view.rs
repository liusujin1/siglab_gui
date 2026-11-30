use crate::{plot::{workspace_plot_buttons, PlotPanelState}, theme::Palette, workspace_view::curve_combo};
use std::sync::{Arc, Weak};
use vna_core::{
    coupling::{Evaluation, MatrixGroup, Model},
    traces::TraceKind,
};
use vna_ui::{
    mimo_display::{MimoDisplay, PlotOptions, ResultMode, ResultScope},
    runtime::{PlotSlot, Request, Runtime, Snapshot},
};

pub(super) struct ResultView {
    result: Option<Weak<Evaluation>>,
    mode: ResultMode,
    scope: ResultScope,
    requested: Option<PlotOptions>,
    panel: PlotPanelState,
    status: Option<String>,
}

impl Default for ResultView {
    fn default() -> Self {
        Self {
            result: None,
            mode: ResultMode::Psd,
            scope: ResultScope::All,
            requested: None,
            panel: PlotPanelState::new("mimo-result", "PSD", TraceKind::Psd),
            status: None,
        }
    }
}

impl ResultView {
    pub(super) fn render(
        &mut self,
        ui: &mut egui::Ui,
        result: &Arc<Evaluation>,
        snapshot: &Snapshot,
        runtime: &Runtime,
        p: Palette,
        display: MimoDisplay,
        plot_bottom: f32,
        transfer_ready: bool,
    ) {
        self.set_result(result);
        let options = |mode, scope| PlotOptions {
            mode,
            scope,
            display,
        };
        let preview = |options| {
            snapshot
                .mimo_plot
                .as_ref()
                .filter(|plot| plot.options == options && plot.belongs_to(result))
        };
        let compact = ui.available_width() < 160.;
        let mut action = None;
        self.controls(ui, p, |ui, mode, scope| {
            let enabled = !snapshot.busy
                && preview(options(mode, scope)).is_some_and(|plot| !plot.curves.is_empty());
            action = workspace_plot_buttons(ui, enabled, true, true, compact);
        });
        let height = (plot_bottom - ui.next_widget_position().y).max(66.0);
        let options = options(self.mode, self.scope);
        if let Some(data) = preview(options) {
            self.requested = Some(options);
            if data.curves.is_empty() {
                ui.label(format!("当前结果没有可绘制的 {} 曲线", self.mode.title()));
                return;
            }
            self.panel.install_mimo(data);
            if let Some(action) = action {
                self.panel.apply_workspace_plot_action(action, p.dark, &mut self.status);
            }
            self.panel.render_workspace_plot(ui, p, height, &mut self.status, compact);
        } else {
            ui.allocate_space(egui::vec2(ui.available_width(), height));
            if transfer_ready && !snapshot.busy && self.requested != Some(options) {
                self.requested = Some(options);
                runtime.request(Request::PreviewMimo {
                    expected: result.clone(),
                    options,
                });
            }
        }
    }

    fn set_result(&mut self, result: &Arc<Evaluation>) {
        if super::source_changed(&mut self.result, Some(result)) {
            self.mode = ResultMode::Psd;
            self.scope = ResultScope::All;
            self.requested = None;
        }
    }

    pub(super) fn render_detached(
        &mut self,
        ctx: &egui::Context,
        p: Palette,
        status: &mut Option<String>,
    ) {
        if let Some(message) = self.status.take() {
            *status = Some(message);
        }
        self.panel.render_detached(ctx, PlotSlot::Upper, p, status);
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        actions: impl FnOnce(&mut egui::Ui, ResultMode, ResultScope),
    ) {
        let compact = ui.available_width() < 160.;
        ui.horizontal_wrapped(|ui| {
            let render_mode = |ui: &mut egui::Ui, state: &mut Self| {
                let title = state.mode.title();
                let combo = if compact {
                    curve_combo(ui, "mimo-result-mode", title, 78.)
                } else {
                    egui::ComboBox::from_id_source("mimo-result-mode").selected_text(title)
                };
                combo.show_ui(ui, |ui| {
                    for mode in ResultMode::ALL {
                        if ui.selectable_value(&mut state.mode, mode, mode.title()).clicked() {
                            state.requested = None;
                        }
                    }
                });
            };
            if compact {
                let spacing = ui.spacing_mut();
                spacing.item_spacing = egui::vec2(2., 2.);
                spacing.button_padding = egui::vec2(1., 2.);
                spacing.interact_size = egui::vec2(0., 18.);
            }
            ui.label(egui::RichText::new("换算图窗").strong().color(p.text));
            if compact {
                actions(ui, self.mode, self.scope);
                ui.end_row();
                render_mode(ui, self);
            } else {
                render_mode(ui, self);
                actions(ui, self.mode, self.scope);
            }
        });
    }

    pub(super) fn render_scope(
        &mut self,
        ui: &mut egui::Ui,
        model: &Model,
        result: &Arc<Evaluation>,
    ) {
        self.set_result(result);
        let label = |group, name| {
            let branch = match (group, result.verification.is_some()) {
                (MatrixGroup::Reconstructed, _) => "响应校核",
                (_, true) => "反推输入",
                _ => "响应",
            };
            format!("{branch} · {name}")
        };
        ui.horizontal_wrapped(|ui| {
            ui.label("显示结果");
            let selection = match self.scope {
                ResultScope::All => "全部结果".into(),
                ResultScope::Axis(group, axis) => label(group, &result.axes(model, group).0[axis]),
            };
            egui::ComboBox::from_id_source("mimo-result-scope")
                .selected_text(selection)
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_value(&mut self.scope, ResultScope::All, "全部结果")
                        .clicked()
                    {
                        self.requested = None;
                    }
                    for group in [MatrixGroup::Primary, MatrixGroup::Reconstructed] {
                        if result.matrix(group).is_none() {
                            continue;
                        }
                        for (axis, name) in result.axes(model, group).0.iter().enumerate() {
                            if ui
                                .selectable_value(
                                    &mut self.scope,
                                    ResultScope::Axis(group, axis),
                                    label(group, name),
                                )
                                .clicked()
                            {
                                self.requested = None;
                            }
                        }
                    }
                });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{
        epaint::ClippedShape, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2,
    };
    #[test]
    fn mimo_result_mode_switch_preserves_selected_scope() {
        let mut view = ResultView::default();
        assert_eq!(view.scope, ResultScope::All);
        view.scope = ResultScope::Axis(MatrixGroup::Primary, 0);

        let context = egui::Context::default();
        context.set_visuals(egui::Visuals::dark());
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.));
        let mut paint = |events| {
            context
                .run(
                    RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            view.controls(ui, Palette::of(false), |_, _, _| {});
                        });
                    },
                )
                .shapes
        };
        let find_text = |shapes: &[ClippedShape], title| {
            shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.job.text == title => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
        };
        let pointer = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        paint(vec![]);
        let shapes = paint(vec![]);
        let button = find_text(&shapes, "PSD").expect("mode selector");
        paint(vec![Event::PointerMoved(button), pointer(button, true)]);
        paint(vec![pointer(button, false)]);
        // The popup uses its first frame to measure its contents.
        let shapes = paint(vec![]);
        let option = find_text(&shapes, "近似时域").expect("time mode");
        paint(vec![Event::PointerMoved(option), pointer(option, true)]);
        paint(vec![pointer(option, false)]);
        assert_eq!(view.mode, ResultMode::Time);
        assert_eq!(view.scope, ResultScope::Axis(MatrixGroup::Primary, 0));
    }
}
