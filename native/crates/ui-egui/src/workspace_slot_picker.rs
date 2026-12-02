use super::workspace_slot_selection::{Navigation, Row, Selection};

pub(crate) struct Picker<T> {
    rows: Vec<Row<T>>,
    selection: Selection,
    query: String,
    focus_search: bool,
}

pub(crate) enum Outcome<T> {
    Pending,
    Cancelled,
    Selected(T),
}

impl<T: Copy> Picker<T> {
    pub fn new(rows: Vec<Row<T>>) -> Self {
        let mut selection = Selection::default();
        selection.refresh(&rows, "");
        Self {
            rows,
            selection,
            query: String::new(),
            focus_search: true,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Outcome<T> {
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            return Outcome::Cancelled;
        }
        let enter =
            ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Enter));
        let screen = ctx.screen_rect();
        let size = egui::vec2(
            (screen.width() - 32.).min(760.),
            (screen.height() - 32.).min(420.),
        );
        let dialog = egui::Rect::from_center_size(screen.center(), size);
        egui::Area::new(egui::Id::new("workspace_slot_picker"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (backdrop, _) =
                    ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                ui.painter()
                    .rect_filled(backdrop, 0., crate::theme::DIALOG_BACKDROP);
                ui.allocate_ui_at_rect(dialog, |ui| {
                    crate::theme::dialog_frame(ui.style())
                        .inner_margin(egui::Margin::same(12.))
                        .show(ui, |ui| {
                            ui.set_width(size.x - 24.);
                            ui.strong("选择数据");
                            let search = ui.add(
                                egui::TextEdit::singleline(&mut self.query)
                                    .hint_text("搜索文件、通道或类型")
                                    .desired_width(f32::INFINITY),
                            );
                            let first_frame = std::mem::take(&mut self.focus_search);
                            if first_frame {
                                search.request_focus();
                            }
                            let query_changed = search.changed();
                            if query_changed {
                                self.selection.refresh(&self.rows, &self.query);
                            }

                            let kind_width = 72.;
                            ui.horizontal(|ui| {
                                ui.add_sized(
                                    [kind_width, 22.],
                                    egui::Label::new(egui::RichText::new("类型").strong()),
                                );
                                ui.strong("数据");
                            });
                            let mut accepted = enter;
                            let table_id = ui.id().with("slot_table");
                            let previous = self.selection.current;
                            const ROW_HEIGHT: f32 = 24.;
                            let mut rows = egui::ScrollArea::vertical()
                                .auto_shrink([false, false])
                                .max_height((size.y - 126.).max(ROW_HEIGHT));
                            if first_frame || query_changed {
                                rows = rows.vertical_scroll_offset(0.);
                            }
                            rows.show_viewport(ui, |ui, viewport| {
                                let table_rect = egui::Rect::from_min_size(
                                    ui.min_rect().min + viewport.min.to_vec2(),
                                    viewport.size(),
                                );
                                let table = ui.interact(
                                    table_rect,
                                    table_id,
                                    egui::Sense::focusable_noninteractive(),
                                );
                                if table.has_focus() {
                                    ui.memory_mut(|memory| {
                                        memory.set_focus_lock_filter(
                                            table_id,
                                            egui::EventFilter {
                                                vertical_arrows: true,
                                                horizontal_arrows: true,
                                                ..Default::default()
                                            },
                                        );
                                    });
                                    let page = ((viewport.height()
                                        / (ROW_HEIGHT + ui.spacing().item_spacing.y))
                                        as usize)
                                        .max(1);
                                    ui.input_mut(|input| {
                                        input.events.retain(|event| {
                                            use egui::Key;
                                            let egui::Event::Key {
                                                key,
                                                modifiers: egui::Modifiers::NONE,
                                                pressed: true,
                                                ..
                                            } = event
                                            else {
                                                return true;
                                            };
                                            let navigation = match key {
                                                Key::ArrowUp => Navigation::Previous(1),
                                                Key::ArrowDown => Navigation::Next(1),
                                                Key::PageUp => Navigation::Previous(page),
                                                Key::PageDown => Navigation::Next(page),
                                                _ => return true,
                                            };
                                            self.selection.navigate(navigation);
                                            false
                                        });
                                    });
                                }
                                let label_width = (ui.available_width()
                                    - kind_width
                                    - ui.spacing().item_spacing.x
                                    - 14.)
                                    .max(1.);
                                for (index, &row_index) in self.selection.visible.iter().enumerate()
                                {
                                    let row = &self.rows[row_index];
                                    let selected = self.selection.current == Some(index);
                                    let fill = if selected {
                                        ui.visuals().selection.bg_fill
                                    } else {
                                        egui::Color32::TRANSPARENT
                                    };
                                    let row_frame = egui::Frame::none().fill(fill).show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            for (text, width) in [
                                                (row.kind, kind_width),
                                                (row.label.as_str(), label_width),
                                            ] {
                                                let cell = ui
                                                    .add_sized(
                                                        [width, ROW_HEIGHT],
                                                        egui::Label::new(text)
                                                            .truncate(true)
                                                            .sense(egui::Sense::click()),
                                                    )
                                                    .on_hover_text(text);
                                                if cell.clicked() || cell.double_clicked() {
                                                    self.selection.current = Some(index);
                                                    table.request_focus();
                                                    accepted |= cell.double_clicked();
                                                }
                                            }
                                        });
                                    });
                                    if selected
                                        && previous != self.selection.current
                                        && !ui.clip_rect().contains_rect(row_frame.response.rect)
                                    {
                                        row_frame.response.scroll_to_me(None);
                                    }
                                }
                            });
                            ui.separator();
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.button("取消").clicked() {
                                    return Outcome::Cancelled;
                                }
                                if ui.button("选择").clicked() || accepted {
                                    if let Some(row) = self.selection.chosen(&self.rows) {
                                        return Outcome::Selected(row);
                                    }
                                }
                                Outcome::Pending
                            })
                            .inner
                        })
                        .inner
                })
                .inner
            })
            .inner
    }
}

#[cfg(test)]
mod tests {
    use super::{Outcome, Picker, Row};
    use egui::{Event, Key, Modifiers};

    #[test]
    fn keyboard_search_and_table_navigation_apply_the_visible_choice() {
        let context = egui::Context::default();
        let mut picker = Picker::new(
            ["Other", "Top 1", "Top 2", "Top 3"]
                .into_iter()
                .enumerate()
                .map(|(value, label)| Row {
                    kind: "Source",
                    label: label.into(),
                    value,
                })
                .collect(),
        );
        let mut frame = |event: Option<Event>| {
            let mut outcome = Outcome::Pending;
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960., 600.),
                    )),
                    events: event.into_iter().collect(),
                    ..Default::default()
                },
                |ctx| outcome = picker.show(ctx),
            );
            outcome
        };
        let key = |key| {
            Some(Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            })
        };
        frame(None);
        frame(Some(Event::Text("  TOP ".into())));
        frame(key(Key::Tab));
        frame(key(Key::ArrowDown));
        assert!(matches!(frame(key(Key::Enter)), Outcome::Selected(2)));
    }
}
