use super::{sources::find_entry, ModalViewState};
use std::collections::{BTreeMap, BTreeSet};
use vna_core::{modal::Measurement, Error, Result};
use vna_formats::modal::{file_key, selected_force, FileOptions};
use vna_ui::{
    modal_inputs::file_transfer_endpoints,
    runtime::Snapshot,
};

const RESPONSE_UNITS: [&str; 9] = [
    "g", "m/s^2", "mm/s^2", "m/s", "mm/s", "um/s", "m", "mm", "um",
];
const AXES: [&str; 3] = ["X", "Y", "Z"];

impl ModalViewState {
    fn identify_endpoints(&self, snapshot: &Snapshot, path: &str) -> Vec<(String, usize, String)> {
        if let Some(embedded) = self.embedded_path(path) {
            self.embedded_transfers(embedded).filter_map(|source| {
                Some((source.force_key.clone(), vna_formats::point_map::channel_number(&source.response_key)?, source.force_unit.clone()))
            }).collect()
        } else if let Some(entry) = find_entry(snapshot, path) {
            file_transfer_endpoints(snapshot, entry)
                .map(|(force, response, unit)| (force, response, unit.to_owned())).collect()
        } else {
            Vec::new()
        }
    }

    fn identify_source_choices(&self, snapshot: &Snapshot) -> Vec<(String, BTreeMap<String, String>)> {
        self.file_paths()
            .into_iter()
            .filter_map(|path| {
                let endpoints = self.identify_endpoints(snapshot, &path);
                let choices: BTreeMap<_, _> = if endpoints.is_empty() {
                    self.rows.iter().map(|row| &row.measurement)
                        .filter(|row| file_key(&row.file_name) == file_key(&path))
                        .map(|source| (source.force_key.clone(), source.force_unit.clone()))
                        .collect()
                } else {
                    endpoints.into_iter().map(|(force, _, unit)| (force, unit)).collect()
                };
                (!choices.is_empty()).then_some((path, choices))
            })
            .collect()
    }

    pub(super) fn source_summary(&self, snapshot: &Snapshot) -> String {
        let files = self.identify_source_choices(snapshot);
        if files.is_empty() {
            return "尚未加载 FRF".into();
        }
        let axis = self.identification_axis();
        let mapped_axes = self.mapped_force_axes();
        let active = files.iter().filter(|(path, _)| {
            let key = file_key(path);
            let manual = self
                .file_options
                .get(&key)
                .and_then(|options| options.force_axis);
            manual
                .or_else(|| mapped_axes.get(&key).copied())
                .map_or(true, |value| value == axis)
        });
        let ready = active
            .clone()
            .filter(|(path, choices)| {
                let fallback = FileOptions::default();
                let options = self.file_options.get(&file_key(path)).unwrap_or(&fallback);
                let keys: Vec<_> = choices.keys().map(String::as_str).collect();
                selected_force(&keys, options.force_key.as_deref()).is_some_and(|force| {
                    options
                        .force_unit
                        .as_deref()
                        .or_else(|| choices.get(force).map(String::as_str))
                        .is_some_and(is_force_unit)
                })
            })
            .count();
        let mut summary = format!(
            "{} 参考就绪 {ready}/{} | 共 {} 文件",
            AXES[axis],
            active.count(),
            files.len()
        );
        let corrections = self.file_options.values()
            .filter(|options| options.force_factor != 1. || options.response_factor != 1.)
            .count();
        if corrections > 0 {
            summary.push_str(&format!(" | {corrections} 项系数修正"));
        }
        summary
    }

    pub(super) fn render_identify_sources(
        &mut self,
        ui: &mut egui::Ui,
        snapshot: &Snapshot,
        status: &mut Option<String>,
    ) {
        ui.checkbox(&mut self.identify_panel.show_corrections, "显示追加系数");
        let show_factors = self.identify_panel.show_corrections;
        let mapped_axes = self.mapped_force_axes();
        let files = self.identify_source_choices(snapshot);
        let mut change = None;
        egui::ScrollArea::both()
            .id_source("modal_force_files")
            .max_height((ui.available_height() - 40.).clamp(100., 360.))
            .auto_shrink([false, true])
            .drag_to_scroll(false)
            .show(ui, |ui| {
                egui::Grid::new("modal_force_file_options")
                    .striped(true)
                    .spacing([8., 4.])
                    .show(ui, |ui| {
                        for label in [
                            "文件",
                            "力通道",
                            "力单位",
                            "追加力系数",
                            "响应单位",
                            "追加响应系数",
                            "敲击方向",
                            "相位参考",
                        ] {
                            if show_factors || !label.starts_with("追加") {
                                ui.strong(label);
                            }
                        }
                        ui.end_row();
                        for (path, choices) in &files {
                            let key = file_key(path);
                            let before = self.file_options.get(&key).cloned().unwrap_or_default();
                            let mut options = before.clone();
                            let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
                            ui.add(egui::Label::new(name).wrap(false))
                                .on_hover_text(path);
                            render_force(ui, &key, &mut options, choices);
                            let label = options.force_unit.as_deref().map_or_else(
                                || {
                                    let keys: Vec<_> = choices.keys().map(String::as_str).collect();
                                    selected_force(&keys, options.force_key.as_deref())
                                        .and_then(|key| choices.get(key))
                                        .filter(|unit| is_force_unit(unit))
                                        .map_or("请选择", String::as_str)
                                },
                                |unit| unit,
                            );
                            egui::ComboBox::from_id_source((&key, "unit"))
                                .width(94.)
                                .selected_text(label)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut options.force_unit, None, "自动");
                                    for unit in ["N", "kN", "mN"] {
                                        ui.selectable_value(
                                            &mut options.force_unit,
                                            Some(unit.into()),
                                            unit,
                                        );
                                    }
                                });
                            if show_factors {
                                factor(ui, &mut options.force_factor);
                            }
                            egui::ComboBox::from_id_source((&key, "response"))
                                .width(104.)
                                .selected_text(
                                    options.response_unit.as_deref().unwrap_or("按通道单位"),
                                )
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut options.response_unit,
                                        None,
                                        "按通道单位",
                                    );
                                    for unit in RESPONSE_UNITS {
                                        ui.selectable_value(
                                            &mut options.response_unit,
                                            Some(unit.into()),
                                            unit,
                                        );
                                    }
                                });
                            if show_factors {
                                factor(ui, &mut options.response_factor);
                            }
                            let automatic = mapped_axes.get(&key).map_or_else(
                                || "沿当前参考".into(),
                                |&axis| format!("自动：{}", AXES[axis]),
                            );
                            egui::ComboBox::from_id_source((&key, "axis"))
                                .width(86.)
                                .selected_text(
                                    options
                                        .force_axis
                                        .and_then(|axis| AXES.get(axis).copied())
                                        .unwrap_or(&automatic),
                                )
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut options.force_axis, None, &automatic);
                                    for (axis, label) in AXES.into_iter().enumerate() {
                                        ui.selectable_value(
                                            &mut options.force_axis,
                                            Some(axis),
                                            label,
                                        );
                                    }
                                });
                            if before.force_key != options.force_key || before.force_axis != options.force_axis {
                                options.phase_reference = None;
                            }
                            let mut reference = options.phase_reference.clone().unwrap_or_default();
                            if ui.add(egui::TextEdit::singleline(&mut reference).desired_width(90.)
                                .char_limit(32).id_source((&key, "phase_reference")))
                                .on_hover_text("仅对使用同一物理力参考、极性和相位基准的文件填写相同标识")
                                .changed()
                            {
                                options.phase_reference = (!reference.trim().is_empty()).then(|| reference.trim().into());
                            }
                            if before != options {
                                change = Some((path.clone(), options));
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some((path, options)) = change {
            if let Err(error) = self.set_file_options(snapshot, &path, options) {
                *status = Some(error.to_string());
            }
        }
    }

    pub(super) fn set_file_options(
        &mut self,
        snapshot: &Snapshot,
        path: &str,
        options: FileOptions,
    ) -> Result<()> {
        let key = file_key(path);
        let before = self.file_options.get(&key).cloned();
        let changed_channel =
            before.as_ref().and_then(|old| old.force_key.as_ref()) != options.force_key.as_ref();
        let changed_reference = before.as_ref().and_then(|old| old.phase_reference.as_deref()) != options.phase_reference.as_deref();
        let changed_axis = before.as_ref().and_then(|old| old.force_axis) != options.force_axis;
        if options == FileOptions::default() {
            self.file_options.remove(&key);
        } else {
            self.file_options.insert(key.clone(), options);
        }
        if changed_channel {
            let result = if let Some(path) = self.embedded_path(path).map(str::to_owned) {
                self.rebind_embedded_file(&path)
            } else if let Some(entry) = find_entry(snapshot, path) {
                self.rebind_file(snapshot, entry)
            } else {
                self.mark_input_changed();
                Ok(())
            };
            if let Err(error) = result {
                if let Some(before) = before {
                    self.file_options.insert(key, before);
                } else {
                    self.file_options.remove(&key);
                }
                return Err(error);
            }
        } else if changed_axis {
            self.mark_input_changed();
        } else if changed_reference {
            if self.single_frequency.is_some() {
                self.drop_preview();
            }
        } else {
            self.mark_fit_changed();
        }
        Ok(())
    }

    fn mapped_force_axes(&self) -> BTreeMap<String, usize> {
        let mut mapped_axes: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
        for (row, _) in self
            .point_mappings()
            .filter(|(row, _)| row.enabled && !row.file_name.is_empty())
        {
            let axes = mapped_axes.entry(file_key(&row.file_name)).or_default();
            axes.extend(
                row.channels
                    .into_iter()
                    .enumerate()
                    .filter_map(|(axis, channel)| (channel > 0).then_some(axis)),
            );
        }
        mapped_axes
            .into_iter()
            .filter_map(|(key, axes)| (axes.len() == 1).then(|| (key, *axes.first().unwrap())))
            .collect()
    }

    pub(super) fn update_configured_force_axes(&mut self) {
        let mapped_axes = self.mapped_force_axes();
        for row in &mut self.rows {
            let key = file_key(&row.measurement.file_name);
            // Older embedded sessions retain their per-response reference metadata.
            if self.sources.is_shared(&key) {
                row.measurement.force_axis = mapped_axes.get(&key).copied();
            }
        }
    }

    pub(super) fn identification_axis(&self) -> usize {
        self.reference_axis
            .or_else(|| {
                self.rows
                    .get(self.driving_index)
                    .map(|row| row.measurement.axis)
            })
            .unwrap_or(0)
    }

    pub(super) fn force_axis_for(&self, measurement: &Measurement) -> Option<usize> {
        self.file_options
            .get(&file_key(&measurement.file_name))
            .and_then(|options| options.force_axis)
            .or(measurement.force_axis)
    }

    pub(super) fn check_file_references(
        &self,
        snapshot: &Snapshot,
        identification: bool,
    ) -> Result<()> {
        let mapped_axes = self.mapped_force_axes();
        let axis = self.identification_axis();
        let mut catalogs = BTreeMap::new();
        for (row, location) in self
            .point_mappings()
            .filter(|(row, _)| row.enabled && !row.is_geometry_only())
        {
            let key = file_key(&row.file_name);
            let options = self.file_options.get(&key);
            let force_axis = options
                .and_then(|options| options.force_axis)
                .or_else(|| mapped_axes.get(&key).copied());
            if force_axis.is_some_and(|force_axis| force_axis != axis) {
                continue;
            }
            let (choices, catalog) = catalogs.entry(key).or_insert_with(|| {
                let catalog = self.identify_endpoints(snapshot, &row.file_name);
                let choices = catalog.iter().map(|(force, _, unit)| (force.clone(), unit.clone())).collect::<BTreeMap<_, _>>();
                (choices, catalog)
            });
            if catalog.is_empty() {
                if identification && location.indices == [None; 3] {
                    return Err(Error::Invalid(format!("{}：找不到映射文件 {}", row.point, row.file_name)));
                }
                continue;
            }
            let names: Vec<_> = choices.keys().map(String::as_str).collect();
            let force = selected_force(
                &names,
                options.and_then(|options| options.force_key.as_deref()),
            );
            let name = row
                .file_name
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&row.file_name);
            if identification {
                let force = force
                    .ok_or_else(|| Error::Invalid(format!("{name}：请在识别设置选择力通道")))?;
                let unit = options
                    .and_then(|options| options.force_unit.as_deref())
                    .or_else(|| choices.get(force).map(String::as_str));
                if !unit.is_some_and(is_force_unit) {
                    return Err(Error::Invalid(format!("{name}：请选择经过标定的力单位")));
                }
            }
            for (axis, channel) in row
                .channels
                .into_iter()
                .enumerate()
                .filter(|&(_, channel)| channel > 0)
            {
                if catalog
                    .iter()
                    .filter(|(key, response, _)| {
                        *response == channel && force.map_or(true, |force| force == key)
                    })
                    .nth(1)
                    .is_some()
                {
                    let issue = if force.is_none() {
                        "存在多个力参考，请先在识别设置选择力通道"
                    } else {
                        "响应通道存在多个 FRF，无法唯一匹配"
                    };
                    return Err(Error::Invalid(format!(
                        "{}-{}：{issue}",
                        row.point, AXES[axis]
                    )));
                }
            }
        }
        Ok(())
    }
}

fn is_force_unit(unit: &str) -> bool {
    matches!(unit, "N" | "kN" | "mN")
}

fn render_force(
    ui: &mut egui::Ui,
    key: &str,
    options: &mut FileOptions,
    choices: &BTreeMap<String, String>,
) {
    let keys: Vec<_> = choices.keys().map(String::as_str).collect();
    let selected = selected_force(&keys, options.force_key.as_deref());
    let old = selected.map(String::from);
    let mut value = old.clone();
    egui::ComboBox::from_id_source((key, "force"))
        .width(88.)
        .selected_text(selected.unwrap_or("请选择"))
        .show_ui(ui, |ui| {
            if keys.len() > 1 {
                ui.selectable_value(&mut value, None, "请选择");
            }
            for (key, unit) in choices {
                let unit = if unit.is_empty() {
                    "单位未知"
                } else {
                    unit
                };
                ui.selectable_value(&mut value, Some(key.clone()), format!("{key} ({unit})"));
            }
        });
    if old != value {
        options.force_key = value;
    }
}

fn factor(ui: &mut egui::Ui, value: &mut f64) {
    ui.add_sized(
        [66., 20.],
        egui::DragValue::new(value)
            .speed(0.01)
            .max_decimals(12)
            .clamp_range(1e-12..=1e12),
    );
}
