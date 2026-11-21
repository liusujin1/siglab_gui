use crate::theme::Palette;
use egui::{Align2, FontId, Pos2, Rect, ScrollArea, Sense, Ui, Vec2};
use vna_core::{modal::Mode, units::format_significant as significant};

const HEADERS: [(&str, f32); 7] = [
    ("阶次", 42.),
    ("频率 Hz", 74.),
    ("阻尼 %", 70.),
    ("质量 kg", 111.),
    ("误差 %", 70.),
    ("状态", 142.),
    ("刚度 N/m / 阻尼 Ns/m", 176.),
];
const ROW_HEIGHT: f32 = 23.;

pub(super) fn render(ui: &mut Ui, modes: &[Mode], selected: &[usize], p: Palette) -> Option<usize> {
    let mut clicked = None;
    let width = HEADERS.iter().map(|(_, width)| width).sum::<f32>();
    ScrollArea::both()
        .id_source("modal_result_scroll")
        .max_height(210.)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.;
            let (header, _) = ui.allocate_exact_size(Vec2::new(width, ROW_HEIGHT), Sense::hover());
            ui.painter().rect_filled(header, 0., p.cell_bg);
            cells(ui, header, HEADERS.map(|(label, _)| label), p);
            for (index, mode) in modes.iter().enumerate() {
                let (rect, response) =
                    ui.allocate_exact_size(Vec2::new(width, ROW_HEIGHT), Sense::click());
                let fill = if selected.contains(&index) {
                    p.accent_soft
                } else if response.hovered() || index % 2 == 1 {
                    p.panel_bg
                } else {
                    p.card_bg
                };
                ui.painter().rect_filled(rect, 0., fill);
                let values = row_values(index, mode);
                cells(ui, rect, values.each_ref().map(String::as_str), p);
                if let Some(pos) = response.hover_pos() {
                    let mut end = rect.left();
                    if let Some((column, _)) = HEADERS.iter().enumerate().find(|(_, (_, width))| {
                        end += width;
                        pos.x < end
                    }) {
                        response.clone().on_hover_text(&values[column]);
                    }
                }
                if response.clicked() {
                    clicked = Some(index);
                }
            }
        });
    clicked
}

fn cells(ui: &Ui, row: Rect, values: [&str; 7], p: Palette) {
    let mut start = row.left();
    for (value, (_, width)) in values.into_iter().zip(HEADERS) {
        let clip = Rect::from_min_size(Pos2::new(start, row.top()), Vec2::new(width, row.height()));
        let painter = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
        painter.text(
            Pos2::new(start + 5., row.center().y),
            Align2::LEFT_CENTER,
            value,
            FontId::proportional(12.),
            p.text,
        );
        start += width;
    }
}

fn row_values(index: usize, mode: &Mode) -> [String; 7] {
    let stiffness_damping = mode
        .mass_kg
        .and(mode.stiffness_n_m.zip(mode.damping_n_s_m))
        .map_or_else(
            || "—".into(),
            |(stiffness, damping)| {
                format!(
                    "{} / {}",
                    significant(stiffness, 6),
                    significant(damping, 6)
                )
            },
        );
    [
        (index + 1).to_string(),
        significant(mode.frequency_hz, 6),
        significant(mode.damping_ratio * 100., 4),
        mode.mass_kg
            .map_or_else(|| "不可可靠估计".into(), |mass| significant(mass, 6)),
        significant(mode.fit_error * 100., 3),
        mode.status.clone(),
        stiffness_damping,
    ]
}
