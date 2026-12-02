use crate::{
    batch_targets::Selection,
    modal_table_input::{normalize_endpoint, row_number},
    theme::Palette,
};
use std::collections::{BTreeMap, BTreeSet};
use vna_core::modal::shape::InferredLine;
use vna_formats::modal::LineRow;

#[derive(Default)]
pub(super) struct LineTable {
    pub rows: Vec<LineRow>,
    selection: Selection<usize>,
    current: Option<usize>,
    delete_row: String,
}

pub(super) enum Action {
    None,
    Changed,
    Auto,
}

pub(super) const BRIDGE_SOURCE: &str = "跨区补线";

fn is_inferred(source: &str) -> bool {
    source.eq_ignore_ascii_case("auto") || source == BRIDGE_SOURCE
}

impl LineTable {
    pub fn replace(&mut self, rows: Vec<LineRow>) {
        *self = Self {
            rows,
            ..Default::default()
        };
    }

    pub fn retain_points(&mut self, points: &BTreeSet<String>) {
        let previous_len = self.rows.len();
        self.rows.retain(|row| {
            row.endpoints
                .iter()
                .all(|point| points.contains(&point.trim().to_uppercase()))
        });
        if self.rows.len() != previous_len {
            self.selection.replace(Vec::new());
            self.current = None;
        }
    }

    pub fn manual_lines(&self) -> Vec<[String; 2]> {
        self.rows.iter().filter(|row| row.enabled && !is_inferred(&row.source))
            .map(|row| row.endpoints.clone()).collect()
    }

    pub fn regenerate(&mut self, inferred: Vec<InferredLine>) {
        let mut manual_keys = BTreeSet::new();
        let mut previous_states = BTreeMap::new();
        self.rows.retain(|row| {
            let [left, right] = row.endpoints.each_ref().map(|point| point.trim().to_uppercase());
            if left.is_empty() || right.is_empty() || left == right { return false; }
            let key = edge_key([left, right]);
            if is_inferred(&row.source) {
                previous_states.insert(key, row.enabled);
                return false;
            }
            manual_keys.insert(key);
            true
        });
        for InferredLine { endpoints, bridge } in inferred {
            let key = edge_key(endpoints.each_ref().map(|point| point.trim().to_uppercase()));
            if manual_keys.insert(key.clone()) {
                let mut row = LineRow::new(endpoints, if bridge { BRIDGE_SOURCE } else { "auto" });
                row.enabled = previous_states.get(&key).copied().unwrap_or(!bridge);
                self.rows.push(row);
            }
        }
        self.selection.replace(Vec::new());
        self.current = None;
    }

    fn delete(&mut self) -> usize {
        let count = self.rows.len();
        if count == 0 {
            return 0;
        }
        let removed: BTreeSet<_> = if let Some(index) = row_number(&self.delete_row, count) {
            self.delete_row.clear();
            BTreeSet::from([index])
        } else if self.selection.selected().is_empty() {
            BTreeSet::from([self.current.unwrap_or(count - 1)])
        } else {
            self.selection.selected().iter().copied().collect()
        };
        let mut index = 0;
        self.rows.retain(|_| {
            let keep = !removed.contains(&index);
            index += 1;
            keep
        });
        self.selection.replace(Vec::new());
        self.current = (!self.rows.is_empty()).then(|| {
            removed
                .first()
                .copied()
                .unwrap_or(0)
                .min(self.rows.len() - 1)
        });
        count - self.rows.len()
    }

    fn set_enabled(&mut self, rows: &[usize], enabled: bool) -> bool {
        let mut changed = false;
        for index in rows {
            if let Some(row) = self.rows.get_mut(*index) {
                changed |= row.enabled != enabled;
                row.enabled = enabled;
            }
        }
        changed
    }

    fn select(&mut self, ui: &egui::Ui, index: usize) {
        let (control, shift) = ui.input(|input| (input.modifiers.command, input.modifiers.shift));
        let ordered: Vec<_> = (0..self.rows.len()).collect();
        self.selection.click(&ordered, index, control, shift);
        self.current = Some(index);
    }

    pub fn render(
        &mut self,
        ui: &mut egui::Ui,
        points: &[&str],
        enabled_points: &[&str],
        p: Palette,
        status: &mut Option<String>,
    ) -> Action {
        let mut action = Action::None;
        ui.horizontal_wrapped(|ui| {
            if ui.button("自动连线").clicked() {
                action = Action::Auto;
            }
            if ui.button("新增连线").clicked() {
                let endpoints = std::array::from_fn(|index| {
                    enabled_points.get(index).copied().unwrap_or("").to_owned()
                });
                self.rows.push(LineRow::new(endpoints, "manual"));
                action = Action::Changed;
                *status = Some("已新增连线行".into());
            }
            ui.add(egui::Label::new("行号").wrap(false));
            ui.add(
                egui::TextEdit::singleline(&mut self.delete_row)
                    .vertical_align(egui::Align::Center)
                    .desired_width(43.0)
                    .hint_text("行号"),
            );
            if crate::theme::danger_button(ui, "删除连线", p).clicked() {
                let removed = self.delete();
                if removed > 0 {
                    action = Action::Changed;
                }
                *status = Some(format!("已删除连线行：{removed} 行"));
            }
        });

        ui.scope(|ui| {
            use crate::modal_table_input::{table_header, COLUMN_GAP};
            let source_width = (ui.available_width() - 36. - 36. - 70. - 70. - 4. * COLUMN_GAP).max(64.);
            let headers = [
                ("", 36.),
                ("启用", 36.),
                ("起点", 70.),
                ("终点", 70.),
                ("来源", source_width),
            ];
            let height = ui.spacing().interact_size.y.max(22.0);
            ui.spacing_mut().interact_size.y = height;
            ui.spacing_mut().item_spacing.y = 3.0;
            let table_height = ui.available_height().clamp(64., 180.);
            table_header(ui, &headers, height, p);
            egui::ScrollArea::vertical()
                .id_source("modal-lines-body")
                .max_height(table_height - height - ui.spacing().item_spacing.y)
                .auto_shrink([false, false])
                .show_rows(ui, height, self.rows.len(), |ui, rows| {
                    let visible_count = rows.len();
                    let grid_resp = egui::Grid::new("modal_line_rows")
                        .striped(true)
                        .spacing([COLUMN_GAP, 3.0])
                        .start_row(rows.start)
                        .show(ui, |ui| {
                            for index in rows {
                                let selected = self.selection.selected().contains(&index);
                                let mut response = ui.add_sized(
                                    [headers[0].1, height],
                                    egui::SelectableLabel::new(selected, (index + 1).to_string()),
                                );
                                let row = &mut self.rows[index];
                                let mut checked = row.enabled;
                                let checkbox = ui.add_sized(
                                    [headers[1].1, height],
                                    egui::Checkbox::without_text(&mut checked),
                                );
                                let checkbox_changed = checkbox.changed();
                                response |= checkbox;
                                for (column, endpoint) in row.endpoints.iter_mut().enumerate() {
                                    let edit = ui.add_sized(
                                        [headers[2 + column].1, height],
                                        egui::TextEdit::singleline(endpoint)
                                            .vertical_align(egui::Align::Center)
                                            .desired_width(0.)
                                            .id_source(("modal_line_endpoint", index, column)),
                                    );
                                    if edit.changed() {
                                        if is_inferred(&row.source) {
                                            row.source = "manual".into();
                                        }
                                        action = Action::Changed;
                                    }
                                    if edit.lost_focus() {
                                        *endpoint = normalize_endpoint(endpoint, points);
                                        action = Action::Changed;
                                    }
                                    response |= edit;
                                }
                                response |= ui.add_sized(
                                    [headers[4].1, height],
                                    egui::TextEdit::singleline(&mut row.source)
                                        .vertical_align(egui::Align::Center)
                                        .desired_width(0.)
                                        .id_source(("modal_line_source", index)),
                                );
                                if checkbox_changed {
                                    let rows = if selected {
                                        self.selection.selected().to_vec()
                                    } else {
                                        self.select(ui, index);
                                        vec![index]
                                    };
                                    if self.set_enabled(&rows, checked) {
                                        action = Action::Changed;
                                    }
                                } else if response.clicked() {
                                    self.select(ui, index);
                                }
                                if response.secondary_clicked() && !selected {
                                    self.selection.replace(vec![index]);
                                    self.current = Some(index);
                                }
                                response.context_menu(|ui| {
                                    for (label, enabled) in
                                        [("启用所选行", true), ("取消启用所选行", false)]
                                    {
                                        if ui
                                            .add_enabled(
                                                !self.selection.selected().is_empty(),
                                                egui::Button::new(label),
                                            )
                                            .clicked()
                                        {
                                            let rows = self.selection.selected().to_vec();
                                            if self.set_enabled(&rows, enabled) {
                                                action = Action::Changed;
                                                let verb =
                                                    if enabled { "启用" } else { "取消启用" };
                                                *status = Some(format!(
                                                    "已{verb}所选连线：{} 行",
                                                    rows.len()
                                                ));
                                            }
                                            ui.close_menu();
                                        }
                                    }
                                });
                                ui.end_row();
                            }
                        });
                    crate::modal_table_input::paint_grid_dividers(
                        ui,
                        grid_resp.response.rect,
                        &headers,
                        height,
                        3.0,
                        visible_count,
                        p,
                    );
                });
        });
        action
    }
}

fn edge_key(mut endpoints: [String; 2]) -> [String; 2] {
    endpoints.sort();
    endpoints
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(left: &str, right: &str, source: &str) -> LineRow {
        LineRow::new([left.into(), right.into()], source)
    }

    #[test]
    fn line_table_centers_labels_and_editors_in_their_rows() {
        for scale in [1., 1.5, 2.] {
            let ctx = egui::Context::default();
            crate::theme::install_cjk_fonts(&ctx);
            crate::theme::apply_theme(&ctx, false);
            let mut table = LineTable {
                rows: vec![line("P01", "P02", "manual")],
                delete_row: "999".into(),
                ..Default::default()
            };
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(480., 280.))),
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let mut render = |ctx: &egui::Context| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    table.render(ui, &["P01", "P02"], &["P01", "P02"], Palette::of(false), &mut None);
                });
            };
            let _ = ctx.run(input.clone(), &mut render);
            let output = ctx.run(input, render);
            let text_y = |label: &str| {
                crate::plot::tests::shape_label(&output.shapes, label)
                    .unwrap_or_else(|| panic!("missing {label} at {scale}x")).y
            };
            for (first, second) in [("1", "P01"), ("1", "P02"), ("1", "manual"), ("行号", "999")] {
                let delta = (text_y(first) - text_y(second)).abs();
                assert!(delta <= 1., "{first} and {second} differ by {delta} pt at {scale}x");
            }
        }
    }

    #[test]
    fn modal_line_table_regenerates_auto_edges_and_keeps_manual_rows_first() {
        let mut table = LineTable::default();
        let mut manual = line("P2", "P1", "user");
        manual.enabled = false;
        table.replace(vec![line("P1", "P3", "auto"), manual]);
        table.regenerate(vec![
            InferredLine { endpoints: ["P1".into(), "P2".into()], bridge: false },
            InferredLine { endpoints: ["P2".into(), "P3".into()], bridge: true },
        ]);
        let mut bridge = line("P2", "P3", BRIDGE_SOURCE);
        bridge.enabled = false;
        let mut manual = line("P2", "P1", "user");
        manual.enabled = false;
        assert_eq!(
            table.rows,
            [manual, bridge]
        );
    }

    #[test]
    fn modal_line_table_applies_row_number_before_selection_and_falls_back() {
        let rows = vec![
            line("P1", "P2", "manual"),
            line("P2", "P3", "manual"),
            line("P3", "P4", "auto"),
        ];
        let mut table = LineTable::default();
        table.replace(rows.clone());
        table.selection.replace(vec![0, 2]);
        assert!(table.set_enabled(&[0, 2], false));
        table.delete_row = "２.９".into();
        assert_eq!(table.delete(), 1);
        assert!(table.delete_row.is_empty());
        assert_eq!(table.rows[0].endpoints, rows[0].endpoints);
        assert_eq!(table.rows[1].endpoints, rows[2].endpoints);
        assert!(table.rows.iter().all(|row| !row.enabled));
        table.delete_row = "6".into();
        assert_eq!(table.delete(), 1);
        assert_eq!(table.rows[0].endpoints, rows[0].endpoints);
        assert_eq!(table.delete_row, "6");
    }

    #[test]
    fn modal_line_table_context_menu_applies_to_multiple_rows() {
        let mut table = LineTable::default();
        table.replace(vec![line("P1", "P2", "manual"), line("P2", "P3", "auto")]);
        let ctx = egui::Context::default();
        crate::theme::apply_theme(&ctx, false);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 600.0));
        let mut status = None;
        let mut paint = |events, modifiers| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    modifiers,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui(egui::vec2(365.0, 285.0), |ui| {
                            table.render(
                                ui,
                                &["P1", "P2", "P3"],
                                &["P1", "P2"],
                                Palette::of(false),
                                &mut status,
                            );
                        });
                    });
                },
            )
        };
        let find = |output: &egui::FullOutput, label| {
            output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        Some(text.pos + text.galley.size() / 2.0)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{label} not visible"))
        };
        let none = egui::Modifiers::NONE;
        paint(vec![], none);
        let output = paint(vec![], none);
        for column in ["启用", "起点", "终点", "来源"] {
            find(&output, column);
        }
        let first = find(&output, "1");
        let second = find(&output, "2");
        for (pos, button, modifiers) in [
            (first, egui::PointerButton::Primary, none),
            (
                second,
                egui::PointerButton::Primary,
                egui::Modifiers {
                    ctrl: true,
                    command: true,
                    ..none
                },
            ),
            (first, egui::PointerButton::Secondary, none),
        ] {
            paint(
                vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button,
                        pressed: true,
                        modifiers,
                    },
                ],
                modifiers,
            );
            paint(
                vec![egui::Event::PointerButton {
                    pos,
                    button,
                    pressed: false,
                    modifiers,
                }],
                modifiers,
            );
        }
        let disable = find(&paint(vec![], none), "取消启用所选行");
        for pressed in [true, false] {
            paint(
                vec![
                    egui::Event::PointerMoved(disable),
                    egui::Event::PointerButton {
                        pos: disable,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: none,
                    },
                ],
                none,
            );
        }
        assert!(table.rows.iter().all(|row| !row.enabled));
        assert_eq!(table.selection.selected(), &[0, 1]);
    }
}
