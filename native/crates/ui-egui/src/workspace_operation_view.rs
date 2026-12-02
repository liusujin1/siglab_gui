use crate::plot::PlotPanelState;
use crate::theme::Palette;
use std::sync::mpsc;
use vna_core::{
    traces::TraceKind,
    workspace::{power_operation::Operation, WorkspaceCurve},
};
use vna_ui::{
    mimo_display::MimoDisplay,
    runtime::{Request, Runtime, Snapshot, WorkspacePowerSource, WorkspaceRequest},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Mode {
    #[default]
    Stitch,
    Add,
    Subtract,
}

impl Mode {
    const OPTIONS: [(Self, &'static str); 3] = [
        (Self::Stitch, "拼合"),
        (Self::Add, "相加"),
        (Self::Subtract, "相减"),
    ];

    fn label(self) -> &'static str {
        Self::OPTIONS
            .iter()
            .find(|(mode, _)| *mode == self)
            .map_or("", |(_, label)| label)
    }
}

struct SourceRow {
    source: WorkspacePowerSource,
    kind: &'static str,
    name: String,
}

#[derive(Debug, PartialEq, Eq)]
enum Input {
    PlotLabel(String),
    Source(WorkspacePowerSource),
}

impl Input {
    fn from_row(row: &SourceRow) -> Self {
        match row.source {
            WorkspacePowerSource::CurrentResult(_) | WorkspacePowerSource::HeldResult(_) => {
                Self::PlotLabel(row.name.clone())
            }
            source => Self::Source(source),
        }
    }

    fn matches(&self, row: &SourceRow) -> bool {
        match self {
            Self::PlotLabel(label) => row.kind == "当前结果" && row.name == *label,
            Self::Source(source) => row.source == *source,
        }
    }
}

struct Picker {
    input: usize,
    filter: String,
    selected: Option<WorkspacePowerSource>,
}

struct Submission {
    receipt: mpsc::Receiver<u64>,
    name: String,
    revision: Option<u64>,
}

pub(crate) struct OperationView {
    inputs: [Option<Input>; 2],
    mode: Mode,
    name: String,
    split: String,
    reverse: bool,
    blend: bool,
    width: f64,
    picker: Option<Picker>,
    submitted: Option<Submission>,
}

impl Default for OperationView {
    fn default() -> Self {
        Self {
            inputs: [None, None],
            mode: Mode::default(),
            name: String::new(),
            split: "30".into(),
            reverse: false,
            blend: false,
            width: 2.,
            picker: None,
            submitted: None,
        }
    }
}

impl OperationView {
    pub(crate) fn reset_sources(&mut self) {
        self.inputs = [None, None];
        self.picker = None;
        self.submitted = None;
    }

    pub(crate) fn render(
        &mut self,
        ui: &mut egui::Ui,
        view: &Snapshot,
        runtime: &Runtime,
        palette: Palette,
        mut plot: Option<&mut PlotPanelState>,
        display: MimoDisplay,
        toast: &mut Option<String>,
    ) {
        let current = plot
            .as_mut()
            .map_or_else(Vec::new, |plot| plot.workspace_power_curves(palette.dark));
        let rows = source_rows(view, current);
        egui::Grid::new("workspace_operations")
            .num_columns(2)
            .show(ui, |ui| {
                for (index, label) in ["输入A", "输入B"].into_iter().enumerate() {
                    ui.label(label);
                    ui.horizontal(|ui| {
                        if ui.button("选择").clicked() {
                            self.picker = Some(Picker {
                                input: index,
                                filter: String::new(),
                                selected: None,
                            });
                        }
                        let name = rows
                            .iter()
                            .find(|row| {
                                self.inputs[index]
                                    .as_ref()
                                    .is_some_and(|input| input.matches(row))
                            })
                            .map_or("(未选择)", |row| row.name.as_str());
                        let width = (ui.available_width() - 12.).max(0.);
                        ui.add_sized([width, 18.], egui::Label::new(name).truncate(true))
                            .on_hover_text(name);
                    });
                    ui.end_row();
                }
                ui.label("操作");
                egui::ComboBox::from_id_source("workspace_operation")
                    .selected_text(self.mode.label())
                    .width(82.)
                    .show_ui(ui, |ui| {
                        for (mode, label) in Mode::OPTIONS {
                            ui.selectable_value(&mut self.mode, mode, label);
                        }
                    });
                ui.end_row();
                ui.label("输出名");
                ui.add(
                    egui::TextEdit::singleline(&mut self.name)
                        .hint_text("自动命名")
                        .desired_width(104.),
                );
                ui.end_row();
                if self.mode == Mode::Stitch {
                    ui.label("顺序");
                    egui::ComboBox::from_id_source("workspace_order")
                        .width(100.)
                        .selected_text(if self.reverse {
                            "B在前，A在后"
                        } else {
                            "A在前，B在后"
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.reverse, false, "A在前，B在后");
                            ui.selectable_value(&mut self.reverse, true, "B在前，A在后");
                        });
                    ui.end_row();
                    ui.label("分界Hz");
                    ui.add(egui::TextEdit::singleline(&mut self.split).desired_width(66.));
                    ui.end_row();
                    ui.checkbox(&mut self.blend, "平滑过渡");
                    ui.add_enabled(
                        self.blend,
                        egui::DragValue::new(&mut self.width)
                            .clamp_range(0.01..=1e6)
                            .suffix(" Hz"),
                    );
                    ui.end_row();
                }
            });
        if ui
            .add_enabled(
                !view.busy && self.submitted.is_none(),
                egui::Button::new(
                    egui::RichText::new("执行并保存到工作区")
                        .color(egui::Color32::WHITE)
                        .strong(),
                )
                .fill(palette.accent),
            )
            .clicked()
        {
            let (committed, receipt) = mpsc::channel();
            let result = |id| {
                plot.as_mut()
                    .and_then(|plot| plot.workspace_power_curve(id, palette.dark))
            };
            match self.request(&rows, result, display, committed) {
                Ok(request) => {
                    self.submitted = Some(Submission {
                        receipt,
                        name: self.name.clone(),
                        revision: None,
                    });
                    runtime.request(Request::Workspace(request));
                }
                Err(error) => *toast = Some(error.into()),
            }
        }
        self.render_picker(ui.ctx(), &rows);
    }

    pub(crate) fn poll_commit(&mut self, snapshot: &Snapshot) -> bool {
        let Some(submission) = self.submitted.as_mut() else {
            return false;
        };
        if submission.revision.is_none() {
            match submission.receipt.try_recv() {
                Ok(revision) => submission.revision = Some(revision),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.submitted = None;
                    return false;
                }
                Err(mpsc::TryRecvError::Empty) => return false,
            }
        }
        if submission
            .revision
            .is_some_and(|revision| revision > snapshot.revision)
        {
            return false;
        }
        if submission.name == self.name {
            self.name.clear();
        }
        self.submitted = None;
        true
    }

    fn request(
        &self,
        rows: &[SourceRow],
        mut plot_curve: impl FnMut(WorkspacePowerSource) -> Option<WorkspaceCurve>,
        display: MimoDisplay,
        committed: mpsc::Sender<u64>,
    ) -> Result<WorkspaceRequest, &'static str> {
        let missing = "请先为输入A和输入B选择有效曲线";
        let [Some(mut left), Some(mut right)] = self.inputs.each_ref().map(|input| {
            let input = input.as_ref()?;
            rows.iter()
                .find(|row| input.matches(row))
                .map(|row| row.source)
        }) else {
            return Err(missing);
        };
        let operation = match self.mode {
            Mode::Add => Operation::Add,
            Mode::Subtract => Operation::Subtract,
            Mode::Stitch => {
                let split_hz = self
                    .split
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite() && *value > 0.)
                    .ok_or("请输入有效的拼合分界频率")?;
                if self.reverse {
                    std::mem::swap(&mut left, &mut right);
                }
                Operation::Stitch {
                    split_hz,
                    blend_width_hz: self.blend.then_some(self.width),
                }
            }
        };
        let mut current_results = Vec::new();
        for source in [left, right] {
            if matches!(
                source,
                WorkspacePowerSource::CurrentResult(_) | WorkspacePowerSource::HeldResult(_)
            ) && !current_results.iter().any(|(key, _)| *key == source)
            {
                current_results.push((source, plot_curve(source).ok_or(missing)?));
            }
        }
        Ok(WorkspaceRequest::OperatePower {
            sources: [left, right],
            current_results,
            display,
            operation,
            name: self.name.clone(),
            committed,
        })
    }

    fn render_picker(&mut self, ctx: &egui::Context, rows: &[SourceRow]) {
        let Some(picker) = &mut self.picker else {
            return;
        };
        let mut open = true;
        let mut accepted = None;
        let mut cancelled = false;
        crate::theme::dialog_window(ctx, "选择工作区输入")
            .open(&mut open)
            .collapsible(true)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .default_size([480., 320.])
            .show(ctx, |ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut picker.filter)
                        .hint_text("搜索名称、类型或来源")
                        .desired_width(f32::INFINITY),
                );
                let pattern = picker.filter.trim().to_lowercase();
                let filtered: Vec<_> = rows
                    .iter()
                    .filter(|row| {
                        format!("{} {}", row.kind, row.name)
                            .to_lowercase()
                            .contains(&pattern)
                    })
                    .collect();
                if !filtered
                    .iter()
                    .any(|row| Some(row.source) == picker.selected)
                {
                    picker.selected = filtered.first().map(|row| row.source);
                }
                ui.label("类型        数据");
                egui::ScrollArea::vertical()
                    .max_height(250.)
                    .show(ui, |ui| {
                        for row in filtered {
                            let label = format!("{}    {}", row.kind, row.name);
                            let response =
                                ui.selectable_label(picker.selected == Some(row.source), &label);
                            if response.clicked() {
                                picker.selected = Some(row.source);
                            }
                            if response.double_clicked() {
                                accepted = Some(row.source);
                            }
                        }
                    });
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(picker.selected.is_some(), egui::Button::new("选择"))
                        .clicked()
                    {
                        accepted = picker.selected;
                    }
                    cancelled = ui.button("取消").clicked();
                });
            });
        if let Some(row) = rows.iter().find(|row| Some(row.source) == accepted) {
            self.inputs[picker.input] = Some(Input::from_row(row));
        }
        if accepted.is_some()
            || !open
            || cancelled
            || ctx.input(|input| input.key_pressed(egui::Key::Escape))
        {
            self.picker = None;
        }
    }
}

fn source_rows(view: &Snapshot, current: Vec<(WorkspacePowerSource, String)>) -> Vec<SourceRow> {
    let mut rows: Vec<_> = current
        .into_iter()
        .map(|(source, name)| SourceRow {
            source,
            kind: "当前结果",
            name,
        })
        .collect();
    for entry in &view.datasets {
        rows.extend(
            entry
                .dataset
                .channel_names
                .iter()
                .enumerate()
                .map(|(channel, name)| SourceRow {
                    source: WorkspacePowerSource::Dataset {
                        id: entry.id,
                        channel,
                    },
                    kind: "导入PSD",
                    name: format!("{} · {}", entry.dataset.title, entry.channel_label(name)),
                }),
        );
    }
    rows.extend(
        view.workspace
            .curves
            .iter()
            .filter(|curve| curve.trace == TraceKind::Psd)
            .map(|curve| SourceRow {
                source: WorkspacePowerSource::Workspace(curve.id),
                kind: "工作区",
                name: curve.name.clone(),
            }),
    );
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme;
    use vna_core::{ground::RealCurve, workspace::CurveData};

    #[test]
    fn workspace_operation_waits_for_committed_snapshot_and_keeps_failed_name() {
        let mut operation = OperationView {
            name: "结果".into(),
            ..Default::default()
        };
        let mut view = Snapshot::default();
        let (sender, receipt) = mpsc::channel();
        operation.submitted = Some(Submission {
            receipt,
            name: operation.name.clone(),
            revision: None,
        });
        sender.send(view.revision + 1).unwrap();
        assert!(!operation.poll_commit(&view));
        assert_eq!(operation.name, "结果");
        view.revision += 1;
        assert!(operation.poll_commit(&view));
        assert!(operation.name.is_empty());
        assert!(!operation.poll_commit(&view));

        operation.name = "重试".into();
        let (sender, receipt) = mpsc::channel();
        operation.submitted = Some(Submission {
            receipt,
            name: operation.name.clone(),
            revision: None,
        });
        drop(sender);
        assert!(!operation.poll_commit(&view));
        assert_eq!(operation.name, "重试");
        assert!(operation.submitted.is_none());
    }

    #[test]
    fn operation_selector_uses_independent_inputs_and_stitch_order() {
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let mut view = Snapshot::default();
        let workspace = std::sync::Arc::make_mut(&mut view.workspace);
        workspace.curves = [("曲线甲", 1), ("曲线乙", 2)]
            .map(|(name, id)| WorkspaceCurve {
                id,
                name: name.into(),
                trace: TraceKind::Psd,
                unit: "V^2/Hz".into(),
                data: CurveData::real(RealCurve {
                    x: vec![10., 40.],
                    y: vec![id as f64; 2],
                }),
                provenance: Default::default(),
                nonpositive_clipped: false,
            })
            .into();
        let mut operation = OperationView::default();
        let display = MimoDisplay {
            quantity: vna_core::ground::Quantity::Original,
            highpass: None,
        };
        let context = egui::Context::default();
        theme::install_cjk_fonts(&context);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut time = 0.;
        let mut paint = |events| {
            time += 0.1;
            context.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui(egui::vec2(220., 520.), |ui| {
                            operation.render(
                                ui,
                                &view,
                                &runtime,
                                Palette::of(false),
                                None,
                                display,
                                &mut None,
                            );
                            assert!(ui.min_rect().width() <= 220.5);
                        });
                    });
                },
            )
        };
        let positions = |output: &egui::FullOutput, label: &str| {
            output
                .shapes
                .iter()
                .filter_map(|clipped| {
                    let egui::Shape::Text(text) = &clipped.shape else {
                        return None;
                    };
                    let center = text.pos + text.galley.size() / 2.;
                    (text.galley.job.text == label && clipped.clip_rect.contains(center))
                        .then_some(center)
                })
                .collect::<Vec<_>>()
        };
        let click = |paint: &mut dyn FnMut(Vec<egui::Event>) -> egui::FullOutput, pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            paint(vec![egui::Event::PointerMoved(pos)]);
            paint(vec![button(true)]);
            paint(vec![button(false)]);
        };
        for index in 0..2 {
            paint(vec![]);
            let select = positions(&paint(vec![]), "选择")[index];
            click(&mut paint, select);
            for _ in 0..5 {
                paint(vec![]);
            }
            let label = ["工作区    曲线甲", "工作区    曲线乙"][index];
            let input = positions(&paint(vec![]), label)[0];
            click(&mut paint, input);
            for _ in 0..5 {
                paint(vec![]);
            }
            let dialog = paint(vec![]);
            let buttons = positions(&dialog, "选择");
            let cancel = positions(&dialog, "取消");
            let confirm = buttons.iter().copied()
                .find(|position| cancel.iter().any(|other| (position.y - other.y).abs() < 1.))
                .unwrap_or_else(|| panic!("picker confirmation: input {input:?}, buttons {buttons:?}, cancel {cancel:?}"));
            click(&mut paint, confirm);
            for _ in 0..20 {
                paint(vec![]);
            }
            assert!(
                positions(&paint(vec![]), label).is_empty(),
                "picker {index} stayed open"
            );
        }
        drop(paint);
        assert_eq!(
            operation.inputs,
            [
                Some(Input::Source(WorkspacePowerSource::Workspace(1))),
                Some(Input::Source(WorkspacePowerSource::Workspace(2))),
            ]
        );
        assert_eq!(operation.split, "30");
        operation.reverse = true;
        operation.blend = true;
        let (committed, _) = mpsc::channel();
        let request = operation
            .request(&source_rows(&view, vec![]), |_| None, display, committed)
            .unwrap();
        assert!(matches!(request, WorkspaceRequest::OperatePower {
            sources: [WorkspacePowerSource::Workspace(2), WorkspacePowerSource::Workspace(1)],
            operation: Operation::Stitch { split_hz, blend_width_hz: Some(width) },
            ..
        } if split_hz == 30. && width == 2.));
    }
}
