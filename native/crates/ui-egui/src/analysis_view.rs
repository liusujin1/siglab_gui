use std::collections::BTreeSet;
use vna_core::{
    analysis::AnalysisOptions,
    Dataset, Error, Result,
};
use vna_formats::external_import::{apply_ide_factors, is_ide_trace, IDE_SUFFIXES};
use vna_ui::runtime::{Request, Runtime, Snapshot};

#[derive(Default)]
pub struct IdeCalibrationDraft {
    factors: [String; 4],
    datasets: BTreeSet<u64>,
}

fn parse_factors(factors: &[String; 4]) -> Result<[Option<f64>; 4]> {
    let mut parsed = [None; 4];
    for ((text, suffix), value) in factors.iter().zip(IDE_SUFFIXES).zip(&mut parsed) {
        let text = text.trim();
        if !text.is_empty() {
            *value = Some(
                text.parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite() && *value != 0.)
                    .ok_or_else(|| {
                        Error::Invalid(format!("{suffix} 工程系数必须为有限且非零的数值"))
                    })?,
            );
        }
    }
    if parsed.iter().all(Option::is_none) {
        return Err(Error::Invalid("请填写至少一个后缀系数".into()));
    }
    Ok(parsed)
}

#[derive(Default)]
pub struct ChannelEdit {
    applied: Option<(u64, String, String, f64)>,
    alias: String,
    factor: String,
}

impl ChannelEdit {
    pub fn render(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot, visible: &[bool],
        draft: &AnalysisOptions, runtime: &Runtime, message: &mut Option<String>) {
        let mut selected = snapshot.channels.iter().enumerate()
            .filter(|(index, _)| visible.get(*index).copied().unwrap_or(true));
        let (Some((index, channel)), None) = (selected.next(), selected.next()) else {
            self.applied = None;
            return;
        };
        let Some(entry) = snapshot.datasets.iter().find(|entry| Some(entry.id) == snapshot.active_dataset) else { return };
        let Some(config) = entry.session.ai_channels.iter().find(|config| &config.name == channel) else { return };
        let factor = entry.options.calibrations.get(index).map_or(1., |calibration| calibration.factor);
        let previous = (entry.id, channel.clone(), config.label.clone(), factor);
        if self.applied.as_ref() != Some(&previous) {
            self.alias.clone_from(&previous.2);
            self.factor = factor.to_string();
            self.applied = Some(previous);
        }
        ui.add_enabled_ui(!snapshot.busy, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("重命名");
                let rename = ui.add(egui::TextEdit::singleline(&mut self.alias).desired_width(84.)
                    .hint_text(channel).char_limit(256));
                ui.label("系数");
                let scale = ui.add(egui::TextEdit::singleline(&mut self.factor).desired_width(70.));
                let enter = (rename.lost_focus() || scale.lost_focus()) && ui.input(|input| input.key_pressed(egui::Key::Enter));
                let changed = self.alias.trim() != config.label || self.factor.trim() != factor.to_string();
                if ui.add_enabled(changed, egui::Button::new("应用")).clicked() || (enter && changed) {
                    let prepared = (|| -> Result<_> {
                        let replacement = self.factor.trim().parse::<f64>().ok().filter(|value| value.is_finite())
                            .ok_or_else(|| Error::Invalid("通道系数必须为有限数值".into()))?;
                        let options = if replacement != factor {
                            let mut options = if entry.analysis.is_some() { draft.clone() } else { entry.options.clone() };
                            options.calibrations = options.editable_calibrations(&entry.dataset)?;
                            options.calibrations.get_mut(index)
                                .ok_or_else(|| Error::Invalid("通道标定与当前数据不匹配".into()))?.factor = replacement;
                            Some(options)
                        } else { None };
                        Ok(Request::EditAnalysisChannel {
                            id: entry.id, channel: channel.clone(), alias: self.alias.trim().to_owned(), options,
                        })
                    })();
                    match prepared {
                        Ok(request) => runtime.request(request),
                        Err(error) => *message = Some(error.to_string()),
                    }
                }
            });
        });
    }
}

pub fn render_data_options(
    ui: &mut egui::Ui,
    draft: &mut AnalysisOptions,
    dataset: &Dataset,
    message: &mut Option<String>,
) {
    let count = dataset.values.first().map_or(0, Vec::len);
    if count >= 2 {
        ui.horizontal_wrapped(|ui| {
            ui.label("样本区间");
            let mut first = draft.sample_start + 1;
            if ui
                .add(
                    egui::DragValue::new(&mut first)
                        .update_while_editing(false)
                        .clamp_range(1..=count - 1)
                        .prefix("起 "),
                )
                .changed()
            {
                draft.sample_start = first - 1;
            }
            let mut last = draft.sample_end.unwrap_or(count);
            if ui
                .add(
                    egui::DragValue::new(&mut last)
                        .update_while_editing(false)
                        .clamp_range(2..=count)
                        .prefix("止 "),
                )
                .changed()
            {
                draft.sample_end = Some(last);
            }
            if ui.small_button("全段").clicked() {
                draft.sample_start = 0;
                draft.sample_end = None;
            }
        });
        ui.horizontal_wrapped(|ui| {
            let ceiling = dataset.sample_rate / 2.;
            let mut enabled = draft.integration_highpass_hz.is_some();
            if ui.checkbox(&mut enabled, "积分低频保护").changed() {
                draft.integration_highpass_hz = enabled.then_some(1.0_f64.min(ceiling * 0.1));
            }
            if let Some(frequency) = &mut draft.integration_highpass_hz {
                ui.add(
                    egui::DragValue::new(frequency)
                        .update_while_editing(false)
                        .speed(0.1)
                        .suffix(" Hz")
                        .clamp_range((ceiling * 1e-6).min(0.001)..=ceiling * 0.999),
                );
            }
        });
    }
    egui::CollapsingHeader::new("通道标定").show(ui, |ui| {
        if draft.calibrations.is_empty() || ui.button("恢复源文件标定").clicked() {
            match AnalysisOptions::default().editable_calibrations(dataset) {
                Ok(calibrations) => draft.calibrations = calibrations,
                Err(error) => *message = Some(error.to_string()),
            }
        }
        egui::ScrollArea::both()
            .id_source("channel-calibrations")
            .max_height(220.)
            .show(ui, |ui| {
                egui::Grid::new("channel-calibration-grid")
                    .striped(true)
                    .show(ui, |ui| {
                        ui.strong("通道");
                        ui.strong("工程系数");
                        ui.strong("单位");
                        ui.end_row();
                        for (name, calibration) in
                            dataset.channel_names.iter().zip(&mut draft.calibrations)
                        {
                            ui.label(name);
                            ui.add(
                                egui::DragValue::new(&mut calibration.factor)
                                    .speed(0.01)
                                    .max_decimals(12),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut calibration.unit)
                                    .desired_width(88.),
                            );
                            ui.end_row();
                        }
                    });
            });
    });
}

pub fn render_ide_calibration(
    ui: &mut egui::Ui,
    state: &mut IdeCalibrationDraft,
    draft: &mut AnalysisOptions,
    snapshot: &Snapshot,
    runtime: &Runtime,
    message: &mut Option<String>,
) {
    let targets: Vec<_> = snapshot
        .datasets
        .iter()
        .filter(|entry| is_ide_trace(&entry.dataset))
        .collect();
    if targets.is_empty() {
        state.datasets.clear();
        return;
    }
    state
        .datasets
        .retain(|id| targets.iter().any(|entry| entry.id == *id));
    egui::CollapsingHeader::new("IDE Trace 后缀标定").show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            for (suffix, value) in IDE_SUFFIXES.into_iter().zip(&mut state.factors) {
                ui.label(suffix);
                ui.add(
                    egui::TextEdit::singleline(value)
                        .desired_width(80.)
                        .hint_text("保留原值"),
                );
            }
        });
        if let Some(dataset) = snapshot
            .dataset
            .as_ref()
            .filter(|dataset| is_ide_trace(dataset))
        {
            if ui.button("应用到当前参数").clicked() {
                *message = Some(
                    match parse_factors(&state.factors)
                        .and_then(|factors| apply_ide_factors(dataset, draft, factors))
                    {
                        Ok(0) => "当前数据没有匹配的通道后缀".into(),
                        Ok(count) => format!("已调整 {count} 个通道的待计算参数"),
                        Err(error) => error.to_string(),
                    },
                );
            }
        }

        ui.horizontal_wrapped(|ui| {
            ui.strong("批量标定数据集");
            if ui.small_button("全选").clicked() {
                state.datasets = targets.iter().map(|entry| entry.id).collect();
            }
            if ui.small_button("清空").clicked() {
                state.datasets.clear();
            }
        });
        egui::ScrollArea::both()
            .id_source("ide-calibration-targets")
            .max_height(160.)
            .show(ui, |ui| {
                for entry in targets {
                    let mut selected = state.datasets.contains(&entry.id);
                    let name = entry
                        .source
                        .file_name()
                        .unwrap_or(entry.source.as_os_str())
                        .to_string_lossy();
                    let response = ui
                        .checkbox(&mut selected, name)
                        .on_hover_text(entry.source.display().to_string());
                    if response.changed() {
                        if selected {
                            state.datasets.insert(entry.id);
                        } else {
                            state.datasets.remove(&entry.id);
                        }
                    }
                }
            });
        if ui
            .add_enabled(
                !state.datasets.is_empty() && !snapshot.busy,
                egui::Button::new("校准并重算选中数据集"),
            )
            .clicked()
        {
            match parse_factors(&state.factors) {
                Ok(factors) => runtime.request(Request::ApplyIdeFactors {
                    ids: state.datasets.iter().copied().collect(),
                    factors,
                }),
                Err(error) => *message = Some(error.to_string()),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ide_factor_drafts_accept_sparse_signed_values_and_reject_invalid_values() {
        let factors = |value: &str| [String::new(), value.into(), " 2.5 ".into(), String::new()];
        assert_eq!(
            parse_factors(&factors("-2")).unwrap(),
            [None, Some(-2.), Some(2.5), None]
        );
        for invalid in ["0", "NaN", "inf", "xyz"] {
            assert!(parse_factors(&factors(invalid)).is_err(), "{invalid}");
        }
        assert!(parse_factors(&Default::default()).is_err());
    }
}
