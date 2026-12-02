use crate::{
    analysis_series::display_file_name,
    table_selection::{Navigation, Selection},
};
use std::path::Path;
use vna_ui::runtime::{Request, Runtime, Snapshot};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Dataset(u64),
    Table(u64),
}

struct Row<'a> {
    source: Source,
    id: u64,
    name: String,
    channels: usize,
    path: &'a Path,
}

pub(crate) struct DataManager {
    sources: Vec<Source>,
    selection: Selection,
    focus_table: bool,
}

impl Default for DataManager {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            selection: Selection::default(),
            focus_table: true,
        }
    }
}

impl DataManager {
    pub(crate) fn show(
        &mut self,
        ctx: &egui::Context,
        snapshot: &Snapshot,
        runtime: &Runtime,
    ) -> bool {
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            return false;
        }
        let rows: Vec<_> = snapshot
            .datasets
            .iter()
            .map(|entry| Row {
                source: Source::Dataset(entry.id),
                id: entry.id,
                name: display_file_name(&entry.source, &entry.dataset.title).to_owned(),
                channels: entry.archived_channels().len(),
                path: &entry.source,
            })
            .chain(snapshot.tables.iter().map(|entry| Row {
                source: Source::Table(entry.id),
                id: entry.id,
                name: entry.title(),
                channels: entry.imported.0.curves.len(),
                path: &entry.source,
            }))
            .collect();
        if !self
            .sources
            .iter()
            .copied()
            .eq(rows.iter().map(|row| row.source))
        {
            self.sources = rows.iter().map(|row| row.source).collect();
            self.selection.reset(None);
        }

        let screen = ctx.screen_rect();
        let size = egui::vec2(
            (screen.width() - 32.).clamp(320., 720.),
            (screen.height() - 32.).clamp(240., 360.),
        );
        let dialog = egui::Rect::from_center_size(screen.center(), size);
        egui::Area::new(egui::Id::new("analysis_data_manager"))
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
                            ui.strong("管理数据");
                            ui.separator();
                            self.render_table(ui, &rows, size.y - 104.);
                            ui.separator();
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let close = ui.button("关闭").clicked();
                                if ui
                                    .add_enabled(!snapshot.busy, egui::Button::new("删除选中数据"))
                                    .clicked()
                                {
                                    let (mut datasets, mut tables) = (Vec::new(), Vec::new());
                                    for source in self
                                        .selection
                                        .selected
                                        .iter()
                                        .filter_map(|&index| self.sources.get(index))
                                    {
                                        match source {
                                            Source::Dataset(id) => datasets.push(*id),
                                            Source::Table(id) => tables.push(*id),
                                        }
                                    }
                                    runtime.request(Request::DeleteAnalysisSources {
                                        datasets,
                                        tables,
                                    });
                                    self.selection.reset(None);
                                }
                                !close
                            })
                            .inner
                        })
                        .inner
                })
                .inner
            })
            .inner
    }

    fn render_table(&mut self, ui: &mut egui::Ui, rows: &[Row<'_>], height: f32) {
        const ROW_HEIGHT: f32 = 26.;
        let text_width =
            (ui.available_width() - 100. - 3. * ui.spacing().item_spacing.x - 16.).max(0.);
        let file_width = text_width / 3.;
        let widths = [file_width, 45., 55., text_width - file_width];
        ui.horizontal(|ui| {
            for (label, width) in ["文件", "ID", "通道数", "路径"].into_iter().zip(widths) {
                ui.add_sized(
                    [width, 22.],
                    egui::Label::new(egui::RichText::new(label).strong()),
                );
            }
        });

        let table_id = ui.id().with("source_table");
        let previous = self.selection.current;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .max_height(height)
            .show_viewport(ui, |ui, viewport| {
                ui.spacing_mut().item_spacing.y = 2.;
                let table_rect = egui::Rect::from_min_size(
                    ui.min_rect().min + viewport.min.to_vec2(),
                    viewport.size(),
                );
                let table = ui.interact(
                    table_rect,
                    table_id,
                    egui::Sense::focusable_noninteractive(),
                );
                if std::mem::take(&mut self.focus_table) {
                    table.request_focus();
                }
                if table.has_focus() {
                    ui.memory_mut(|memory| {
                        memory.set_focus_lock_filter(
                            table_id,
                            egui::EventFilter {
                                tab: true,
                                horizontal_arrows: true,
                                vertical_arrows: true,
                                escape: true,
                            },
                        )
                    });
                    let page = ((viewport.height() / (ROW_HEIGHT + ui.spacing().item_spacing.y))
                        as usize)
                        .saturating_sub(1)
                        .max(1);
                    ui.input_mut(|input| {
                        input.events.retain(|event| {
                            let egui::Event::Key {
                                key,
                                modifiers,
                                pressed: true,
                                ..
                            } = event
                            else {
                                return true;
                            };
                            let Some(action) = navigation(*key, *modifiers) else {
                                return true;
                            };
                            self.selection.dialog_key(
                                action,
                                rows.len(),
                                widths.len(),
                                page,
                                modifiers.ctrl,
                                modifiers.shift,
                            );
                            false
                        });
                    });
                }
                for (index, row) in rows.iter().enumerate() {
                    let fill = if self.selection.selected.binary_search(&index).is_ok() {
                        ui.visuals().selection.bg_fill
                    } else {
                        egui::Color32::TRANSPARENT
                    };
                    let path = row.path.to_string_lossy();
                    let cells = [
                        row.name.as_str(),
                        &row.id.to_string(),
                        &row.channels.to_string(),
                        path.as_ref(),
                    ];
                    let row = egui::Frame::none().fill(fill).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            for (column, (text, width)) in cells.into_iter().zip(widths).enumerate()
                            {
                                let label = egui::Label::new(text)
                                    .truncate(true)
                                    .sense(egui::Sense::click());
                                let cell =
                                    ui.add_sized([width, ROW_HEIGHT], label).on_hover_text(text);
                                if cell.is_pointer_button_down_on() && !table.has_focus() {
                                    table.request_focus();
                                }
                                if cell.clicked() {
                                    let modifiers = ui.input(|input| input.modifiers);
                                    self.selection.click(
                                        index,
                                        column,
                                        modifiers.ctrl,
                                        modifiers.shift,
                                    );
                                }
                                if table.has_focus()
                                    && self.selection.current == Some((index, column))
                                {
                                    ui.painter().rect_stroke(
                                        cell.rect.shrink(1.),
                                        0.,
                                        ui.visuals().widgets.active.fg_stroke,
                                    );
                                }
                            }
                        });
                    });
                    if self
                        .selection
                        .current
                        .is_some_and(|(current, _)| current == index)
                        && self.selection.current != previous
                        && !ui.clip_rect().contains_rect(row.response.rect)
                    {
                        ui.scroll_to_rect(row.response.rect, None);
                    }
                }
            });
    }
}

fn navigation(key: egui::Key, modifiers: egui::Modifiers) -> Option<Navigation> {
    use egui::Key;
    if modifiers.alt {
        return None;
    }
    Some(match key {
        Key::ArrowUp => Navigation::Up,
        Key::ArrowDown => Navigation::Down,
        Key::ArrowLeft => Navigation::Left,
        Key::ArrowRight => Navigation::Right,
        Key::Home => Navigation::Home,
        Key::End => Navigation::End,
        Key::PageUp => Navigation::PageUp,
        Key::PageDown => Navigation::PageDown,
        Key::Tab if !modifiers.ctrl => Navigation::Tab,
        Key::Space => Navigation::Space,
        Key::A if modifiers.ctrl => Navigation::All,
        _ => return None,
    })
}
