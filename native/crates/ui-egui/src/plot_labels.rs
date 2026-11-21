use egui::{FontId, Id, Key, Pos2, Rect, Sense, TextStyle, Ui, Vec2};
use vna_formats::project::{LegendSize, PlotLabels, LEGEND_POINT_RANGE};

pub(super) const DEFAULT_LEGEND_POINTS: u8 = 7;

pub(super) fn legend_points(size: LegendSize) -> u8 {
    match size {
        LegendSize::Auto | LegendSize::Hidden => DEFAULT_LEGEND_POINTS,
        LegendSize::Small => 8,
        LegendSize::Normal => 11,
        LegendSize::Large => 15,
        LegendSize::Points(points) => points.clamp(*LEGEND_POINT_RANGE.start(), *LEGEND_POINT_RANGE.end()),
    }
}

pub(super) fn legend_font(points: u8) -> FontId {
    FontId::proportional(f32::from(points) * (96. / 72.))
}

pub(super) fn scroll_legend(input: &mut egui::InputState, size: &mut LegendSize) {
    // The window backend sends a raw wheel event and a synthesized scroll or zoom.
    let raw_wheel = input.events.iter().any(|event| matches!(event, egui::Event::MouseWheel { .. }));
    let deltas = input.events.iter().filter_map(|event| match event {
        egui::Event::MouseWheel { delta, .. } => Some(delta.y),
        egui::Event::Scroll(delta) if !raw_wheel && delta.y != 0. => Some(delta.y),
        _ => None,
    });
    for delta in deltas {
        *size = LegendSize::Points(super::wheel::legend_step(
            legend_points(*size), delta, LEGEND_POINT_RANGE,
        ));
    }
    input.smooth_scroll_delta = egui::Vec2::ZERO;
}

#[derive(Clone, Copy, Debug, Hash)]
pub(super) enum TextTarget {
    Title,
    X,
    Y,
}

impl TextTarget {
    fn name(self) -> &'static str {
        match self {
            Self::Title => "图窗标题",
            Self::X => "X 轴标签",
            Self::Y => "Y 轴标签",
        }
    }

    fn set(self, labels: &mut PlotLabels, text: String) {
        let slot = match self {
            Self::Title => &mut labels.title,
            Self::X => &mut labels.x,
            Self::Y => &mut labels.y,
        };
        *slot = Some(text);
    }
}

#[derive(Clone)]
pub(super) enum Editor {
    Text { target: TextTarget, draft: String, focus: bool },
    Legend(u8),
}

impl Editor {
    pub(super) fn text(target: TextTarget, current: &str) -> Self {
        Self::Text { target, draft: current.to_owned(), focus: true }
    }
}

pub(super) fn edit_axis_on_double_click(
    ui: &Ui, id: Id, plot: Rect, frame: Rect, labels: [&str; 2], editor: &mut Option<Editor>,
) {
    let font = TextStyle::Body.resolve(ui.style());
    for (target, text) in [TextTarget::X, TextTarget::Y].into_iter().zip(labels) {
        let size = ui.painter().layout_no_wrap(text.to_owned(), font.clone(), ui.visuals().text_color()).size();
        // egui_plot places the labels at the outer left and bottom of its default axes.
        let height = size.y.max(12.);
        let rect = match target {
            TextTarget::X => Rect::from_min_size(
                Pos2::new(frame.center().x - size.x.max(20.) / 2., plot.bottom() - height * 1.25),
                Vec2::new(size.x.max(20.), height),
            ),
            TextTarget::Y => Rect::from_center_size(
                Pos2::new(plot.left() + height / 2., frame.center().y),
                Vec2::new(height, size.x.max(20.)),
            ),
            TextTarget::Title => continue,
        };
        let margin = match target {
            TextTarget::X => Rect::from_min_max(Pos2::new(frame.left(), frame.bottom()), plot.max),
            _ => Rect::from_min_max(plot.min, Pos2::new(frame.left(), frame.bottom())),
        };
        let hit = rect.intersect(margin).intersect(ui.clip_rect());
        if hit.is_positive() && ui.interact(hit, id.with(target), Sense::click())
            .on_hover_cursor(egui::CursorIcon::Text).on_hover_text("双击编辑").double_clicked()
        {
            *editor = Some(Editor::text(target, text));
        }
    }
}

pub(super) fn render_editor(
    ui: &Ui, id: Id, editor: &mut Option<Editor>, labels: &mut PlotLabels, legend: &mut LegendSize,
) {
    let Some(mut draft) = editor.take() else { return; };
    let title = match &draft {
        Editor::Text { target, .. } => target.name(),
        Editor::Legend(_) => "图例大小",
    };
    let mut open = true;
    let mut accepted = false;
    let mut cancelled = false;
    egui::Window::new(title).id(id).open(&mut open).collapsible(false).resizable(false)
        .show(ui.ctx(), |ui| {
            ui.horizontal(|ui| match &mut draft {
                Editor::Text { draft, focus, .. } => {
                    ui.label("文字：");
                    let field = ui.add(egui::TextEdit::singleline(draft).desired_width(240.).char_limit(512));
                    if std::mem::take(focus) {
                        field.request_focus();
                    }
                }
                Editor::Legend(points) => {
                    ui.label("字号 (pt)：");
                    ui.add(egui::DragValue::new(points).clamp_range(LEGEND_POINT_RANGE));
                }
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                cancelled = ui.button("取消").clicked() || ui.input(|input| input.key_pressed(Key::Escape));
                accepted = ui.button("确定").clicked() || ui.input(|input| input.key_pressed(Key::Enter));
            });
        });
    if accepted && !cancelled {
        match draft {
            Editor::Text { target, draft, .. } => target.set(labels, draft),
            Editor::Legend(points) => *legend = LegendSize::Points(points),
        }
    } else if open && !cancelled {
        *editor = Some(draft);
    }
}
