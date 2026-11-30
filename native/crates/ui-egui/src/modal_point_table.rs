use super::{defaults::default_channels, ModalRow, ModalViewState};
use crate::{
    batch_targets::Selection,
    modal_table_input::{row_number, table_header, COLUMN_GAP},
    theme,
};
use std::collections::BTreeSet;
use vna_core::{Error, Result};
use vna_formats::point_map::{self, MeasurementRow, Row};
use vna_ui::{modal_inputs::workspace_measurements, runtime::Snapshot};

const HEADERS: [(&str, f32); 13] = [
    ("", 36.),
    ("启用", 36.),
    ("测点", 54.),
    ("文件", 90.),
    ("X通道", 44.),
    ("Y通道", 44.),
    ("Z通道", 44.),
    ("X系数", 47.),
    ("Y系数", 47.),
    ("Z系数", 47.),
    ("X", 45.),
    ("Y", 45.),
    ("Z", 45.),
];

#[derive(Default)]
pub(super) struct PointTable {
    selection: Selection<usize>,
    current: Option<usize>,
    delete_row: String,
}

#[derive(Clone, Copy)]
pub(super) struct Location {
    pub(super) indices: [Option<usize>; 3],
    pub(super) draft: Option<usize>,
}

impl PointTable {
    fn selected_for_deletion(&mut self, count: usize) -> Vec<usize> {
        if let Some(index) = row_number(&self.delete_row, count) {
            self.delete_row.clear();
            return vec![index];
        }
        if self.selection.selected().is_empty() {
            return (count > 0)
                .then(|| {
                    self.current
                        .filter(|index| *index < count)
                        .unwrap_or(count - 1)
                })
                .into_iter()
                .collect();
        }
        self.selection.selected().to_vec()
    }
}

impl ModalViewState {
    pub(super) fn point_mappings(&self) -> impl Iterator<Item = (Row, Location)> {
        let mut drafts: Vec<_> = self
            .geometry_points
            .iter()
            .enumerate()
            .map(|(index, row)| {
                (
                    row.clone(),
                    Location {
                        indices: [None; 3],
                        draft: Some(index),
                    },
                )
            })
            .collect();
        let mut resolved = Vec::new();
        for MeasurementRow {
            mut mapping,
            indices,
        } in
            point_map::measurement_rows(self.rows.iter().map(|row| (&row.measurement, row.enabled)))
        {
            for (axis, index) in indices.iter().enumerate() {
                if let Some(index) = index {
                    mapping.factors[axis] /=
                        self.embedded_response_factor(&self.rows[*index].measurement);
                }
            }
            let draft = drafts.iter_mut().find(|(row, location)| {
                location.indices == [None; 3]
                    && !row.is_geometry_only()
                    && row.file_name == mapping.file_name
                    && row.point == mapping.point
                    && row.coordinates == mapping.coordinates
                    && row.enabled == mapping.enabled
                    && mapping
                        .channels
                        .iter()
                        .enumerate()
                        .all(|(axis, &channel)| channel == 0 || row.channels[axis] == channel)
            });
            if let Some((row, location)) = draft {
                location.indices = indices;
                resolved.push((row.clone(), *location));
            } else {
                resolved.push((
                    mapping,
                    Location {
                        indices,
                        draft: None,
                    },
                ));
            }
        }
        resolved.extend(
            drafts
                .into_iter()
                .filter(|(_, location)| location.indices == [None; 3]),
        );
        if !self.point_order.is_empty() {
            let positions = point_map::order_positions(&self.point_order);
            resolved.sort_by_cached_key(|(row, _)| {
                positions
                    .get(&row.order_key())
                    .copied()
                    .unwrap_or(usize::MAX)
            });
        }
        resolved.into_iter()
    }

    pub(super) fn point_count(&self) -> usize {
        self.point_mappings().count()
    }

    pub(super) fn add_point(&mut self, count: usize) {
        let row = Row {
            point: format!("P{}", count + 1),
            file_name: String::new(),
            channels: default_channels(-1, false),
            factors: [1.; 3],
            coordinates: [count as f64, 0., 0.],
            enabled: true,
        };
        self.remember_point(&row);
        self.geometry_points.push(row);
        self.points_changed();
    }

    pub(super) fn remember_point(&mut self, row: &Row) {
        if self.point_order.is_empty() {
            self.point_order = self
                .point_mappings()
                .map(|(row, _)| row.order_key())
                .collect();
        }
        let identity = row.order_key();
        if !self.point_order.contains(&identity) {
            self.point_order.push(identity);
        }
    }

    pub(super) fn restore_point_order(&mut self, order: &[[String; 2]]) {
        self.point_order = order.to_vec();
        if self.point_order.is_empty() {
            self.point_order = self
                .point_mappings()
                .map(|(row, _)| row.order_key())
                .collect();
        }
    }

    pub(super) fn points_changed(&mut self) {
        self.mark_input_changed();
        self.rebuild_skeleton(false);
    }

    fn remove_invalid_lines(&mut self) {
        let points: BTreeSet<_> = self
            .rows
            .iter()
            .map(|row| row.measurement.point.trim().to_uppercase())
            .chain(
                self.geometry_points
                    .iter()
                    .map(|row| row.point.trim().to_uppercase()),
            )
            .collect();
        self.line_table.retain_points(&points);
    }

    fn delete_points(&mut self, locations: impl IntoIterator<Item = Location>) {
        let mut measurements = BTreeSet::new();
        let mut geometry = BTreeSet::new();
        for location in locations {
            measurements.extend(location.indices.into_iter().flatten());
            geometry.extend(location.draft);
        }
        self.replace_measurements(&measurements, Vec::new());
        let mut index = 0;
        self.geometry_points.retain(|_| {
            let keep = !geometry.contains(&index);
            index += 1;
            keep
        });
        self.remove_invalid_lines();
        let active: BTreeSet<_> = self
            .point_mappings()
            .map(|(row, _)| row.order_key())
            .collect();
        self.point_order.retain(|key| active.contains(key));
        self.points_changed();
    }

    pub(super) fn remove_file_points(&mut self, matching: impl Fn(&str) -> bool) {
        let locations: Vec<_> = self
            .point_mappings()
            .filter_map(|(row, location)| matching(&row.file_name).then_some(location))
            .collect();
        if !locations.is_empty() {
            self.delete_points(locations);
            self.point_table = PointTable::default();
        }
    }

    pub(super) fn replace_measurements(
        &mut self,
        removed: &BTreeSet<usize>,
        replacements: Vec<ModalRow>,
    ) {
        let previous_driver = self.driving_index;
        let removed_driver = self
            .rows
            .get(previous_driver)
            .filter(|_| removed.contains(&previous_driver))
            .map(|row| (&row.measurement.point, row.measurement.axis));
        let replacement_driver = removed_driver.and_then(|(point, axis)| {
            replacements.iter().position(|row| {
                row.enabled && row.measurement.point == *point && row.measurement.axis == axis
            })
        });
        let start = removed.first().copied().unwrap_or(self.rows.len());
        let mut index = 0;
        let mut kept = 0;
        let mut driver = None;
        self.rows.retain(|_| {
            let keep = !removed.contains(&index);
            if keep && index == previous_driver {
                driver = Some(kept);
            }
            kept += usize::from(keep);
            index += 1;
            keep
        });
        if let Some(index) = driver.as_mut() {
            if *index >= start {
                *index += replacements.len();
            }
        }
        self.rows.splice(start..start, replacements);
        self.driving_index = driver
            .or_else(|| replacement_driver.map(|index| start + index))
            .or_else(|| self.rows.iter().position(|row| row.enabled))
            .unwrap_or(0);
    }

    fn enable_points(&mut self, locations: impl IntoIterator<Item = Location>, enabled: bool) {
        for location in locations {
            for index in location.indices.into_iter().flatten() {
                self.rows[index].enabled = enabled;
            }
            if let Some(index) = location.draft {
                self.geometry_points[index].enabled = enabled;
            }
        }
        self.points_changed();
    }

    fn edit_point(
        &mut self,
        location: Location,
        before: &Row,
        after: Row,
        snapshot: &Snapshot,
    ) -> Result<()> {
        if after.point.trim().is_empty() || after.point.contains(['\t', '\r', '\n']) {
            return Err(Error::Invalid(
                "测点名称不能为空，也不能包含制表符或换行".into(),
            ));
        }
        if after
            .factors
            .iter()
            .chain(&after.coordinates)
            .any(|value| !value.is_finite())
            || after
                .channels
                .iter()
                .zip(after.factors)
                .any(|(&channel, scale)| channel > 0 && scale == 0.)
        {
            return Err(Error::Invalid(
                "坐标和系数必须为有限值，已映射轴的系数不能为零".into(),
            ));
        }
        let previous_order = before.order_key();
        let mut next_order = after.order_key();
        let source_changed =
            before.file_name != after.file_name || before.channels != after.channels;
        if !source_changed {
            for (axis, index) in location.indices.into_iter().enumerate() {
                if let Some(index) = index {
                    let scale = self.embedded_response_factor(&self.rows[index].measurement);
                    let measurement = &mut self.rows[index].measurement;
                    measurement.point.clone_from(&after.point);
                    measurement.coordinates = after.coordinates;
                    measurement.response_factor = after.factors[axis] * scale;
                }
            }
            if let Some(index) = location.draft {
                self.geometry_points[index] = after;
            }
        } else {
            let removed: BTreeSet<_> = location.indices.into_iter().flatten().collect();
            let replacements = if after.is_geometry_only() {
                Vec::new()
            } else if let Some(path) = self.embedded_path(&after.file_name) {
                self.bind_embedded_point(path, &after)?
            } else if let Some(entry) = super::sources::find_entry(snapshot, &after.file_name) {
                self.bind_shared_point(snapshot, entry, &after)?
            } else {
                self.bind_edited_point(location, before, &after, snapshot)?
            };
            if self.rows.len() - removed.len() + replacements.len() > 256 {
                return Err(Error::Invalid("模态识别最多支持 256 条测点响应".into()));
            }
            let mut after = after;
            if let Some(measurement) = replacements.first() {
                after
                    .file_name
                    .clone_from(&measurement.measurement.file_name);
                next_order = after.order_key();
            }
            let keep_draft = after.is_geometry_only()
                || replacements.len()
                    < after.channels.iter().filter(|&&number| number != 0).count();
            self.replace_measurements(&removed, replacements);
            if let Some(index) = location.draft {
                self.geometry_points.remove(index);
            }
            if keep_draft {
                self.geometry_points.push(after);
            }
            self.point_table = PointTable::default();
        }
        if previous_order != next_order && !self.point_order.contains(&next_order) {
            if let Some(index) = self
                .point_order
                .iter()
                .position(|key| *key == previous_order)
            {
                let old_exists = self
                    .point_mappings()
                    .any(|(row, _)| row.order_key() == previous_order);
                if old_exists {
                    self.point_order.insert(index + 1, next_order);
                } else {
                    self.point_order[index] = next_order;
                }
            }
        }
        self.points_changed();
        Ok(())
    }

    fn bind_edited_point(
        &self,
        location: Location,
        before: &Row,
        after: &Row,
        snapshot: &Snapshot,
    ) -> Result<Vec<ModalRow>> {
        let mut mapping = after.clone();
        let mut unchanged = Vec::new();
        if before.file_name == after.file_name {
            for (axis, index) in location.indices.into_iter().enumerate() {
                if let Some(index) = index.filter(|_| before.channels[axis] == after.channels[axis])
                {
                    let mut row = self.rows[index].clone();
                    row.measurement.point.clone_from(&after.point);
                    row.measurement.coordinates = after.coordinates;
                    row.measurement.response_factor = after.factors[axis];
                    unchanged.push(row);
                    mapping.channels[axis] = 0;
                }
            }
        }
        if mapping.channels == [0; 3] {
            return Ok(unchanged);
        }
        let workspace = workspace_measurements(&snapshot.workspace.curves);
        let bound = point_map::bind(std::slice::from_ref(&mapping), &workspace).or_else(
            |workspace_error| {
                let existing = self.measurements().0;
                point_map::bind(std::slice::from_ref(&mapping), &existing)
                    .map_err(|_| workspace_error)
            },
        )?;
        let source_axis = unchanged.first().map(|row| row.measurement.force_axis);
        unchanged.extend(bound.0.into_iter().map(|mut measurement| {
            if let Some(axis) = source_axis {
                measurement.force_axis = axis;
            }
            ModalRow {
                enabled: after.enabled,
                measurement,
            }
        }));
        unchanged.sort_by_key(|row| row.measurement.axis);
        Ok(unchanged)
    }

    pub(super) fn render_points(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        p: theme::Palette,
        status: &mut Option<String>,
    ) {
        ui.set_enabled(!snapshot.busy);
        let mappings: Vec<_> = self.point_mappings().collect();
        let ordered: Vec<_> = (0..mappings.len()).collect();
        self.point_table.selection.retain(&ordered);
        let mut add = false;
        let mut delete = false;
        ui.horizontal(|ui| {
            add = ui.button("新增测点").clicked();
            ui.label("行号");
            ui.add(
                egui::TextEdit::singleline(&mut self.point_table.delete_row)
                    .desired_width(43.)
                    .hint_text("行号"),
            );
            delete = theme::danger_button(ui, "删除测点", p).clicked();
        });
        let mut enabled = None;
        let mut edited = None;
        let height = ui.spacing().interact_size.y.max(22.);
        ui.spacing_mut().item_spacing.y = 3.;
        let table_height = ui.available_height().clamp(64., 240.);
        egui::ScrollArea::horizontal()
            .id_source("modal_point_rows")
            .drag_to_scroll(false)
            .show(ui, |ui| {
                table_header(ui, &HEADERS, height, p);
                egui::ScrollArea::vertical()
                    .id_source("modal-point-body")
                    .max_height(table_height - height - ui.spacing().item_spacing.y)
                    .drag_to_scroll(false)
                    .auto_shrink([false, false])
                    .show_rows(ui, height, mappings.len(), |ui, visible| {
                        let visible_count = visible.len();
                        let grid_resp = egui::Grid::new("modal_point_grid")
                            .striped(true)
                            .spacing([COLUMN_GAP, 3.])
                            .start_row(visible.start)
                            .show(ui, |ui| {
                                for index in visible {
                                    let row = index + 1;
                                    let (before, _) = &mappings[index];
                                    let selected =
                                        self.point_table.selection.selected().contains(&index);
                                    let response = ui
                                        .push_id((row, "number"), |ui| {
                                            ui.add_sized(
                                                [HEADERS[0].1, height],
                                                egui::SelectableLabel::new(
                                                    selected,
                                                    row.to_string(),
                                                ),
                                            )
                                        })
                                        .inner;
                                    let mut checked = before.enabled;
                                    let checkbox = ui.add_sized(
                                        [HEADERS[1].1, height],
                                        egui::Checkbox::without_text(&mut checked),
                                    );
                                    let checkbox_changed = checkbox.changed();
                                    let mut response = response | checkbox;
                                    let mut after = before.clone();
                                    response |= text_cell(
                                        ui,
                                        (row, "point"),
                                        &mut after.point,
                                        HEADERS[2].1,
                                    );
                                    response |= text_cell(
                                        ui,
                                        (row, "file"),
                                        &mut after.file_name,
                                        HEADERS[3].1,
                                    );
                                    for (axis, channel) in after.channels.iter_mut().enumerate() {
                                        response |= ui
                                            .push_id((row, "channel", axis), |ui| {
                                                ui.add_sized(
                                                    [HEADERS[4 + axis].1, height],
                                                    egui::DragValue::new(channel)
                                                        .clamp_range(0..=u32::MAX as usize),
                                                )
                                            })
                                            .inner;
                                    }
                                    for (column, value) in after
                                        .factors
                                        .iter_mut()
                                        .chain(&mut after.coordinates)
                                        .enumerate()
                                    {
                                        response |= ui
                                            .push_id((row, "value", column), |ui| {
                                                ui.add_sized(
                                                    [HEADERS[7 + column].1, height],
                                                    egui::DragValue::new(value).speed(0.01),
                                                )
                                            })
                                            .inner;
                                    }
                                    if response.secondary_clicked() && !selected {
                                        self.point_table.selection.replace(vec![index]);
                                        self.point_table.current = Some(index);
                                    }
                                    if checkbox_changed {
                                        if !selected {
                                            self.point_table.selection.replace(vec![index]);
                                            self.point_table.current = Some(index);
                                        }
                                        enabled = Some(checked);
                                    } else if response.clicked() {
                                        let modifiers = ui.input(|input| input.modifiers);
                                        self.point_table.selection.click(
                                            &ordered,
                                            index,
                                            modifiers.command,
                                            modifiers.shift,
                                        );
                                        self.point_table.current = Some(index);
                                    }
                                    response.context_menu(|ui| {
                                        for (label, value) in
                                            [("启用所选行", true), ("取消启用所选行", false)]
                                        {
                                            if ui.button(label).clicked() {
                                                enabled = Some(value);
                                                ui.close_menu();
                                            }
                                        }
                                    });
                                    if after != *before {
                                        edited = Some((index, after));
                                    }
                                    ui.end_row();
                                }
                            });
                        crate::modal_table_input::paint_grid_dividers(
                            ui,
                            grid_resp.response.rect,
                            &HEADERS,
                            height,
                            3.0,
                            visible_count,
                            p,
                        );
                    });
            });
        if let Some(value) = enabled {
            let selection = self.point_table.selection.selected();
            let locations: Vec<_> = selection.iter().map(|&index| mappings[index].1).collect();
            let verb = if value { "启用" } else { "取消启用" };
            *status = Some(format!("已{verb}所选测点：{} 行", locations.len()));
            self.enable_points(locations, value);
        }
        if delete {
            let indices = self.point_table.selected_for_deletion(mappings.len());
            if !indices.is_empty() {
                self.delete_points(indices.iter().map(|&index| mappings[index].1));
                self.point_table.selection.replace(Vec::new());
                self.point_table.current = indices.into_iter().min().and_then(|index| {
                    let count = self.point_mappings().count();
                    (count > 0).then(|| index.min(count - 1))
                });
                *status = Some("已删除测点行".into());
            }
        } else if let Some((index, mut after)) = edited {
            let (before, location) = &mappings[index];
            if let Some(value) =
                enabled.filter(|_| self.point_table.selection.selected().contains(&index))
            {
                after.enabled = value;
            }
            if let Err(error) = self.edit_point(*location, before, after, snapshot) {
                *status = Some(format!("修改测点失败：{error}"));
            }
        }
        if add {
            self.add_selected_point(snapshot, mappings.len());
            *status = Some("已新增测点行".into());
        }
    }
}

fn text_cell(
    ui: &mut egui::Ui,
    name: (usize, &str),
    value: &mut String,
    width: f32,
) -> egui::Response {
    let id = ui.id().with(name);
    let previous = ui.data(|data| data.get_temp::<String>(id));
    let mut draft = previous.clone().unwrap_or_else(|| {
        if name.1 == "file" {
            value.rsplit(['/', '\\']).next().unwrap_or(value).to_owned()
        } else {
            value.clone()
        }
    });
    let response = ui
        .add_sized(
            [width, ui.spacing().interact_size.y],
            egui::TextEdit::singleline(&mut draft)
                .id(id)
                .desired_width(0.),
        )
        .on_hover_text(value.as_str());
    if response.lost_focus() {
        if previous.is_some() || response.changed() {
            *value = draft.trim().to_owned();
        }
        ui.data_mut(|data| data.remove::<String>(id));
    } else if response.changed() {
        ui.data_mut(|data| data.insert_temp(id, draft));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_core::modal::Measurement;
    use vna_formats::modal::LineRow;

    fn point(name: &str, axis: usize, channel: usize) -> ModalRow {
        ModalRow {
            enabled: true,
            measurement: Measurement {
                label: format!("{name}-{axis}"),
                file_name: "采集.vna".into(),
                point: name.into(),
                axis,
                coordinates: [0.; 3],
                frequency_hz: vec![10., 20.],
                values: vec![Some(1.0.into()); 2],
                force_key: "ai0".into(),
                response_key: format!("ai{channel}"),
                response_unit: "m/s^2".into(),
                force_unit: "N".into(),
                response_factor: 1.,
                force_factor: 1.,
                coherence: vec![],
                force_axis: Some(0),
                mass_warning: String::new(),
            },
        }
    }

    #[test]
    fn modal_point_table_edit_delete_and_project_restore_treat_three_axes_as_one_row() {
        let mut state = ModalViewState::default();
        state.rows = vec![point("P1", 0, 1), point("P1", 1, 2), point("P1", 2, 3)];
        state.add_point(1);
        state
            .line_table
            .rows
            .push(LineRow::new(["P1".into(), "P2".into()], "manual"));
        let mappings: Vec<_> = state.point_mappings().collect();
        assert_eq!(mappings.len(), 2);
        let (before, location) = &mappings[0];
        assert_eq!(before.channels, [2, 3, 4]);
        assert_eq!(mappings[1].0.channels, [2, 3, 4]);
        let mut after = before.clone();
        after.coordinates = [1., 2., 3.];
        after.factors[1] = -2.5;
        let snapshot = Snapshot::default();
        state
            .edit_point(*location, before, after.clone(), &snapshot)
            .unwrap();
        assert_eq!(state.rows[1].measurement.response_factor, -2.5);
        assert!(state
            .rows
            .iter()
            .all(|row| row.measurement.coordinates == after.coordinates));

        let mut invalid = after.clone();
        invalid.channels[1] = 9;
        assert!(state
            .edit_point(*location, &after, invalid, &snapshot)
            .is_err());
        assert_eq!(state.point_mappings().next().unwrap().0, after);

        let mut switched = after.clone();
        switched.channels[1] = 4;
        state
            .edit_point(*location, &after, switched.clone(), &snapshot)
            .unwrap();
        assert_eq!(state.rows[1].measurement.response_key, "ai3");
        assert_eq!(state.rows[1].measurement.response_factor, -2.5);
        let draft = state.for_project().unwrap();
        draft.validate().unwrap();
        state.restore_project(Some(&draft), &snapshot);
        let (restored, restored_location) = state.point_mappings().next().unwrap();
        assert_eq!(restored, switched);
        state.delete_points([restored_location]);
        assert!(state.rows.is_empty());
        assert!(state.line_table.rows.is_empty());
        assert_eq!(state.geometry_points[0].point, "P2");
    }

    #[test]
    fn modal_point_table_add_and_batch_enable_work_in_compact_window() {
        let mut state = ModalViewState::default();
        let ctx = egui::Context::default();
        theme::apply_theme(&ctx, false);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let snapshot = Snapshot::default();
        let mut status = None;
        let mut paint = |events, modifiers| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(rect),
                    events,
                    modifiers,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        ui.allocate_ui(egui::vec2(340., 280.), |ui| {
                            state.render_points(
                                ui,
                                &snapshot,
                                theme::Palette::of(false),
                                &mut status,
                            );
                        });
                    });
                },
            )
        };
        let hover = |output: &egui::FullOutput, label: &str| {
            let row_number = matches!(label, "1" | "2");
            output
                .shapes
                .iter()
                .find_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        let center = text.pos + text.galley.size() / 2.;
                        (clipped.clip_rect.contains(center) && (!row_number || center.x < 42.))
                            .then_some(center)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{label} is clipped"))
        };
        let none = egui::Modifiers::NONE;
        let header = paint(vec![], none);
        for column in ["启用", "测点", "文件", "X通道"] {
            hover(&header, column);
        }
        let mut click = |label, button, modifiers| {
            let pos = hover(&paint(vec![], modifiers), label);
            for pressed in [true, false] {
                paint(
                    vec![
                        egui::Event::PointerMoved(pos),
                        egui::Event::PointerButton {
                            pos,
                            button,
                            pressed,
                            modifiers,
                        },
                    ],
                    modifiers,
                );
            }
        };
        let primary = egui::PointerButton::Primary;
        click("新增测点", primary, none);
        click("新增测点", primary, none);
        click("1", primary, none);
        click(
            "2",
            primary,
            egui::Modifiers {
                command: true,
                ctrl: true,
                ..none
            },
        );
        click("1", egui::PointerButton::Secondary, none);
        click("取消启用所选行", primary, none);
        assert_eq!(state.geometry_points.len(), 2);
        assert_eq!(state.point_table.selection.selected(), &[0, 1]);
        assert!(
            state.geometry_points.iter().all(|row| !row.enabled),
            "{status:?}"
        );
        state.point_table.delete_row = "２.９".into();
        assert_eq!(state.point_table.selected_for_deletion(2), [1]);
    }
}
