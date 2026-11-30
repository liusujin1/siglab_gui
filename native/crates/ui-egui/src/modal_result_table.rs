use super::result_selection::{Navigation, Selection};
use crate::theme::Palette;
use egui::{Align2, Event, EventFilter, FontId, Key, Pos2, Rect, ScrollArea, Sense, Ui, Vec2};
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

pub(super) fn render(
    ui: &mut Ui,
    modes: &[Mode],
    selection: &mut Selection,
    p: Palette,
) -> Option<usize> {
    let width = HEADERS.iter().map(|(_, width)| width).sum::<f32>();
    ScrollArea::both()
        .id_source("modal_result_scroll")
        .max_height(210.)
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            let (table, response) = ui.allocate_exact_size(
                Vec2::new(width, (modes.len() + 1) as f32 * ROW_HEIGHT),
                Sense::click(),
            );
            if response.is_pointer_button_down_on() && !response.has_focus() {
                response.request_focus();
            }
            let previous = selection.current;
            let mut preview_row = None;
            if response.clicked() {
                if let Some(pos) = response.interact_pointer_pos() {
                    let row = ((pos.y - table.top()) / ROW_HEIGHT) as usize;
                    if let Some(index) = row.checked_sub(1).filter(|&index| index < modes.len()) {
                        let column = column_at(table, pos.x);
                        let mods = ui.input(|input| input.modifiers);
                        if selection.click(index, column, mods.ctrl, mods.shift) {
                            preview_row = Some(index);
                        }
                    }
                }
            }
            if response.has_focus() {
                ui.memory_mut(|memory| {
                    memory.set_focus_lock_filter(
                        response.id,
                        EventFilter {
                            horizontal_arrows: true,
                            vertical_arrows: true,
                            ..Default::default()
                        },
                    )
                });
                let page = ((viewport.height() / ROW_HEIGHT) as usize)
                    .saturating_sub(1)
                    .max(1);
                ui.input_mut(|input| {
                    input.events.retain(|event| {
                        let Event::Key {
                            key,
                            pressed: true,
                            modifiers,
                            ..
                        } = event
                        else {
                            return true;
                        };
                        let Some(action) = navigation(*key, modifiers.ctrl) else {
                            return true;
                        };
                        if modifiers.alt {
                            return true;
                        }
                        if selection.key(
                            action,
                            modes.len(),
                            HEADERS.len(),
                            page,
                            modifiers.ctrl,
                            modifiers.shift,
                        ) {
                            preview_row = selection.current.map(|(row, _)| row);
                        }
                        false
                    });
                });
            }
            let header = row_rect(table, 0);
            ui.painter().rect_filled(header, 0., p.cell_bg);
            cells(ui, header, HEADERS.map(|(label, _)| label), p);
            ui.painter().hline(header.x_range(), header.bottom(), egui::Stroke::new(1.0, p.border));
            let hovered = response.hover_pos();
            for (index, mode) in modes.iter().enumerate() {
                let rect = row_rect(table, index + 1);
                if !ui.is_rect_visible(rect) {
                    continue;
                }
                let pos = hovered.filter(|&pos| rect.contains(pos));
                let fill = if selection.selected.binary_search(&index).is_ok() {
                    p.accent_soft
                } else if pos.is_some() || index % 2 == 1 {
                    p.panel_bg
                } else {
                    p.card_bg
                };
                ui.painter().rect_filled(rect, 0., fill);
                ui.painter().hline(rect.x_range(), rect.bottom(), egui::Stroke::new(0.75, p.subtle_border));
                let values = row_values(index, mode);
                cells(ui, rect, values.each_ref().map(String::as_str), p);
                if let Some(pos) = pos {
                    response
                        .clone()
                        .on_hover_text(&values[column_at(table, pos.x)]);
                }
            }
            let mut col_x = table.left();
            for (col_idx, &(_, col_w)) in HEADERS.iter().enumerate() {
                if col_idx > 0 {
                    ui.painter().vline(col_x, table.y_range(), egui::Stroke::new(0.75, p.subtle_border));
                }
                col_x += col_w;
            }
            if let Some((row, column)) = selection.current {
                let rect = row_rect(table, row + 1);
                let left = rect.left()
                    + HEADERS[..column]
                        .iter()
                        .map(|(_, width)| width)
                        .sum::<f32>();
                let cell = Rect::from_min_size(
                    Pos2::new(left, rect.top()),
                    Vec2::new(HEADERS[column].1, ROW_HEIGHT),
                );
                if response.has_focus() {
                    ui.painter()
                        .rect_stroke(cell.shrink(1.), 0., egui::Stroke::new(1., p.text));
                }
                if previous != selection.current && !ui.clip_rect().contains_rect(cell) {
                    ui.scroll_to_rect(cell, None);
                }
            }
            preview_row
        })
        .inner
}

fn row_rect(table: Rect, row: usize) -> Rect {
    let top = table.top() + row as f32 * ROW_HEIGHT;
    Rect::from_min_size(
        Pos2::new(table.left(), top),
        Vec2::new(table.width(), ROW_HEIGHT),
    )
}

fn column_at(table: Rect, x: f32) -> usize {
    let mut end = table.left();
    HEADERS
        .iter()
        .position(|(_, width)| {
            end += width;
            x < end
        })
        .unwrap_or(HEADERS.len() - 1)
}

fn navigation(key: Key, control: bool) -> Option<Navigation> {
    Some(match key {
        Key::ArrowUp => Navigation::Up,
        Key::ArrowDown => Navigation::Down,
        Key::ArrowLeft => Navigation::Left,
        Key::ArrowRight => Navigation::Right,
        Key::Home => Navigation::Home,
        Key::End => Navigation::End,
        Key::PageUp => Navigation::PageUp,
        Key::PageDown => Navigation::PageDown,
        Key::Space => Navigation::Space,
        Key::A if control => Navigation::All,
        _ => return None,
    })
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
