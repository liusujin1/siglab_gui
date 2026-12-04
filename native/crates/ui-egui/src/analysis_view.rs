use std::collections::BTreeSet;
use vna_core::{
    analysis::AnalysisOptions,
    Dataset, Error, Result,
};
use vna_formats::external_import::{apply_ide_factors, is_ide_trace, IDE_SUFFIXES};
use vna_formats::recording::{sample_range_from_seconds, RecordingClock};
use vna_ui::runtime::{Request, Runtime, Snapshot};
use vna_ui::workspace_input::sample_at_time;
pub(crate) use vna_ui::workspace_input::options_for_selected_source;

#[derive(Default)]
pub struct TimeWindowEdit {
    fields: [String; 2],
    displayed: [Option<f64>; 2],
    clock: Option<RecordingClock>,
    invalid: bool,
}

fn parse_time(text: &str) -> Result<Option<f64>> {
    let text = text.trim();
    if text.is_empty() { return Ok(None); }
    let invalid = || Error::Invalid("时间请输入秒数或 HH:MM:SS（可带小数秒）".into());
    let seconds = if text.contains(':') {
        let (sign, clock) = text.strip_prefix('-').map_or((1., text), |clock| (-1., clock));
        let mut fields = clock.split(':');
        let hours = fields.next().and_then(|value| value.parse::<u64>().ok()).ok_or_else(invalid)?;
        let minutes = fields.next().and_then(|value| value.parse::<u32>().ok())
            .filter(|value| *value < 60).ok_or_else(invalid)?;
        let seconds = fields.next().and_then(|value| value.parse::<f64>().ok())
            .filter(|value| (0. ..60.).contains(value)).ok_or_else(invalid)?;
        if fields.next().is_some() { return Err(invalid()); }
        sign * (hours as f64 * 3600. + f64::from(minutes) * 60. + seconds)
    } else {
        text.parse::<f64>().map_err(|_| invalid())?
    };
    if !seconds.is_finite() { return Err(invalid()); }
    Ok(Some(seconds))
}

impl TimeWindowEdit {
    pub(crate) fn is_valid(&self) -> bool {
        !self.invalid
    }

    pub(crate) fn columns(ui: &egui::Ui) -> (f32, f32) {
        let width = ui.available_width();
        let label_width = if width >= 270. { 72. } else { 60. };
        let fields = width - 2. * label_width - 3. * ui.spacing().item_spacing.x;
        (label_width, (fields / 2.).floor().max(32.))
    }

    pub fn render(
        &mut self, ui: &mut egui::Ui, dataset: Option<&Dataset>, options: &mut AnalysisOptions,
        other_segments: &[&Dataset], busy: bool, message: &mut Option<String>,
    ) {
        let axis = dataset.and_then(|dataset| {
            let count = dataset.values.first()?.len();
            let rate = dataset.sample_rate;
            let origin = dataset.time_origin_seconds();
            (count >= 2 && rate.is_finite() && rate > 0. && origin.is_finite()).then_some((count, origin, rate))
        });
        let bounds = |count: usize, origin: f64, rate: f64, options: &AnalysisOptions| {
            let last = options.sample_end.filter(|end| *end > 0).map(|end| end.min(count) - 1);
            [
                (options.sample_start > 0).then(|| origin + options.sample_start as f64 / rate),
                last.map(|index| origin + index as f64 / rate),
            ]
        };
        let current = axis.map_or([None; 2], |(count, origin, rate)| {
            options.time_window_seconds.unwrap_or_else(|| bounds(count, origin, rate, options))
        });
        let clock = dataset.and_then(RecordingClock::for_dataset).map(|clock| {
            other_segments.iter().filter_map(|segment| RecordingClock::for_dataset(segment))
                .fold(clock, RecordingClock::covering)
        });
        let recording = dataset.filter(|data| data.metadata.contains_key("recording_source"));
        if self.displayed != current || self.clock != clock || axis.is_none() {
            self.fields = current.map(|value| value.map_or_else(String::new, |value| {
                clock.and_then(|clock| clock.format(value)).unwrap_or_else(|| value.to_string())
            }));
            self.displayed = current;
            self.clock = clock;
            self.invalid = false;
        }
        let instructions = if let Some(clock) = clock {
            format!("输入采集时钟 HH:MM:SS（可带小数秒），跨日可加日期。留空使用记录边界。\n{}",
                clock.extent_label().unwrap_or_default())
        } else if recording.is_some() {
            "此记录没有采集时间基准，可输入图上的秒数。留空使用记录边界。".into()
        } else {
            "输入图上的秒数或 HH:MM:SS。留空使用数据边界。".into()
        };
        let commit = ui.add_enabled_ui(axis.is_some() && !busy, |ui| {
            let (label_width, field_width) = Self::columns(ui);
            ui.horizontal(|ui| {
                let [start, end] = &mut self.fields;
                let row_height = ui.spacing().interact_size.y;
                let label_size = egui::vec2(label_width, row_height);
                ui.allocate_ui_with_layout(label_size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_size(label_size);
                    ui.label("起始时间");
                });
                let start = ui.add_sized([field_width, row_height],
                    egui::TextEdit::singleline(start).id(egui::Id::new("analysis_time_start"))
                        .hint_text(if clock.is_some() { "时:分:秒" } else { "" })
                        .min_size(egui::vec2(field_width, row_height)).vertical_align(egui::Align::Center))
                    .on_hover_text(&instructions);
                ui.allocate_ui_with_layout(label_size, egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_size(label_size);
                    ui.label("结束时间");
                });
                let end = ui.add_sized([field_width, row_height],
                    egui::TextEdit::singleline(end).id(egui::Id::new("analysis_time_end"))
                        .hint_text(if clock.is_some() { "时:分:秒" } else { "auto" })
                        .min_size(egui::vec2(field_width, row_height)).vertical_align(egui::Align::Center))
                    .on_hover_text(&instructions);
                let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                let has_focus = start.has_focus() || end.has_focus();
                (enter && has_focus) || (!has_focus && (start.lost_focus() || end.lost_focus()))
            }).inner
        }).inner;
        if !commit || busy { return; }
        let Some((count, origin, rate)) = axis else { return; };
        let [start_text, end_text] = self.fields.each_ref().map(String::as_str);
        let parsed = if let Some(clock) = clock {
            clock.elapsed_window([start_text, end_text])
        } else if recording.is_some() && [start_text, end_text].iter().any(|text| text.contains(':')) {
            Err(Error::Invalid("此记录没有采集时间基准，请输入图上的秒数".into()))
        } else {
            parse_time(start_text).and_then(|start| Ok([start, parse_time(end_text)?]))
        };
        let seconds @ [start, end] = match parsed {
            Ok(seconds) => seconds,
            Err(error) => {
                self.invalid = true;
                *message = Some(error.to_string());
                return;
            }
        };
        if let Some(dataset) = recording {
            match sample_range_from_seconds(dataset, seconds) {
                Ok(range) if range.end - range.start >= 2 || other_segments.iter().any(|segment| {
                    sample_range_from_seconds(segment, seconds).is_ok_and(|range| range.end - range.start >= 2)
                }) => {
                    options.time_window_seconds = Some(seconds);
                    self.displayed = seconds;
                    self.invalid = false;
                }
                Ok(_) => {
                    self.invalid = true;
                    *message = Some(clock.and_then(RecordingClock::extent_label)
                        .map_or_else(|| "所选时间区间至少需要两个样本".into(), |extent| {
                            format!("所选区间内少于两个样本。{extent}")
                        }));
                }
                Err(error) => {
                    self.invalid = true;
                    *message = Some(error.to_string());
                }
            }
            return;
        }
        let start = start.map_or(0, |time| sample_at_time(count, origin, rate, time, false));
        let end = end.map(|time| sample_at_time(count, origin, rate, time, true));
        if end.unwrap_or(count).saturating_sub(start) < 2 {
            self.invalid = true;
            *message = Some("所选时间区间至少需要两个样本".into());
            return;
        }
        options.sample_start = start;
        options.sample_end = end;
        options.time_window_seconds = Some(seconds);
        self.displayed = seconds;
        self.invalid = false;
    }
}

pub(crate) fn render_time_filter(ui: &mut egui::Ui, options: &mut AnalysisOptions, busy: bool) {
    ui.add_enabled_ui(!busy, |ui| {
        let filter = &mut options.filter;
        for (label, enabled, frequency) in [
            ("高通", &mut filter.highpass_enabled, &mut filter.highpass_hz),
            ("低通", &mut filter.lowpass_enabled, &mut filter.lowpass_hz),
        ] {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(enabled, label);
                ui.add(egui::DragValue::new(frequency).suffix(" Hz")
                    .clamp_range(crate::analysis_main_controls::FILTER_FREQUENCY_RANGE)
                    .update_while_editing(false));
            });
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("滤波阶数");
            ui.add(egui::DragValue::new(&mut filter.order)
                .clamp_range(1..=12).update_while_editing(false));
        });
        ui.checkbox(&mut filter.detrend_enabled, "线性去趋势");
        ui.checkbox(&mut options.trim_filter_edges, "裁剪滤波边缘");
    });
}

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
    pub fn render(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot, row: Option<&crate::analysis_series::Row>,
        draft: &AnalysisOptions, runtime: &Runtime, message: &mut Option<String>) {
        let target = row.and_then(|row| {
            let key = &row.key;
            let entry = snapshot.datasets.iter().find(|entry| entry.id == key.dataset)?;
            let (index, channel) = entry.dataset.channel_names.iter().enumerate().find(|(_, channel)| *channel == &key.channel)?;
            let config = entry.session.ai_channels.iter().find(|config| &config.name == channel)?;
            let factor = entry.options.editable_calibrations(&entry.dataset).ok()
                .and_then(|values| values.get(index).map(|value| value.factor)).unwrap_or(1.);
            let base_label = if config.label.is_empty() || config.label == *channel {
                entry.readme.as_ref().and_then(|readme| readme.condition.as_deref())
                    .filter(|label| !label.is_empty()).unwrap_or(&row.base_label)
            } else {
                &row.base_label
            };
            Some((entry, index, channel, config, factor, base_label))
        });
        if let Some((entry, _, channel, _, factor, base_label)) = target {
            let previous = self.applied.as_ref().filter(|(id, name, _, _)| {
                *id == entry.id && name == channel
            });
            let alias_changed = previous.map(|(_, _, label, _)| label.as_str()) != Some(base_label);
            let factor_changed = previous.map(|(_, _, _, factor)| *factor) != Some(factor);
            if alias_changed {
                self.alias = base_label.to_owned();
            }
            if factor_changed {
                self.factor = factor.to_string();
            }
            if alias_changed || factor_changed {
                self.applied = Some((entry.id, channel.clone(), base_label.to_owned(), factor));
            }
        } else {
            self.applied = None;
            self.alias.clear();
            self.factor = "1".into();
        }
        ui.add_enabled_ui(target.is_some() && !snapshot.busy, |ui| {
            ui.horizontal(|ui| {
                let height = 26.;
                let label_width = 36.;
                let factor_label_width = 24.;
                let factor_width = 64.;
                let alias_width = (ui.available_width() - label_width - factor_label_width - factor_width
                    - 3. * ui.spacing().item_spacing.x - 2.).max(48.);
                ui.add_sized([label_width, height], egui::Label::new("重命名"));
                let rename = ui.add_sized([alias_width, height],
                    egui::TextEdit::singleline(&mut self.alias).id(egui::Id::new("analysis_channel_alias"))
                        .desired_width(alias_width).min_size(egui::vec2(alias_width, height))
                        .hint_text("selected channel name").char_limit(256)
                        .vertical_align(egui::Align::Center));
                ui.add_sized([factor_label_width, height], egui::Label::new("系数"));
                let scale = ui.add_sized([factor_width, height],
                    egui::TextEdit::singleline(&mut self.factor).id(egui::Id::new("analysis_channel_factor"))
                        .desired_width(factor_width).min_size(egui::vec2(factor_width, height))
                        .vertical_align(egui::Align::Center));
                let Some((entry, index, channel, config, factor, base_label)) = target else { return; };
                if snapshot.busy { return; }

                let enter = ui.input(|input| input.key_pressed(egui::Key::Enter));
                let mut alias = config.label.clone();
                if rename.lost_focus() || (enter && rename.has_focus()) {
                    let name = crate::analysis_series::strip_factor(&self.alias);
                    if name.is_empty() {
                        self.alias = base_label.to_owned();
                    } else if name != base_label {
                        alias = name.to_owned();
                    }
                }
                let mut options = None;
                if scale.lost_focus() || (enter && scale.has_focus()) {
                    match self.factor.trim().parse::<f64>() {
                        Ok(value) if value.is_finite() => {
                            self.factor = value.to_string();
                            if value != factor {
                                let mut edited = if entry.analysis.is_some() && Some(entry.id) == snapshot.active_dataset {
                                    let mut edited = draft.clone();
                                    edited.calibrations.clone_from(&entry.options.calibrations);
                                    edited
                                } else {
                                    entry.options.clone()
                                };
                                match edited.editable_calibrations(&entry.dataset) {
                                    Ok(mut calibrations) if index < calibrations.len() => {
                                        calibrations[index].factor = value;
                                        edited.calibrations = calibrations;
                                        options = Some(edited);
                                    }
                                    Ok(_) => *message = Some("通道标定与当前数据不匹配".into()),
                                    Err(error) => *message = Some(error.to_string()),
                                }
                                if options.is_none() { self.factor = factor.to_string(); }
                            }
                        }
                        _ => {
                            self.factor = factor.to_string();
                            *message = Some("通道系数必须为有限数值".into());
                        }
                    }
                }
                if alias != config.label || options.is_some() {
                    runtime.request(Request::EditAnalysisChannel {
                        id: entry.id, channel: channel.clone(), alias, options,
                    });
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
                draft.time_window_seconds = None;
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
                draft.time_window_seconds = None;
            }
            if ui.small_button("全段").clicked() {
                draft.sample_start = 0;
                draft.sample_end = None;
                draft.time_window_seconds = None;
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
    fn time_window_matches_python_inclusive_filter_on_the_displayed_axis() {
        // Reference: apply_time_window(origin + arange(6) / 10, arange(6), start, end).
        for (origin, start, end, expected) in [
            (0., None, None, [0, 6]),
            (0., Some(0.11), Some(0.4), [2, 5]),
            (0., Some(0.20), Some(0.4), [2, 5]),
            (2.5, Some(2.61), Some(2.9), [2, 5]),
            (-0.2, None, Some(0.), [0, 3]),
            (0., Some(0.51), Some(0.6), [6, 6]),
        ] {
            let first = start.map_or(0, |time| sample_at_time(6, origin, 10., time, false));
            let end = end.map_or(6, |time| sample_at_time(6, origin, 10., time, true));
            assert_eq!([first, end], expected, "{origin} {start:?}");
        }
    }

    #[test]
    fn time_window_editor_submits_seconds_and_can_restore_an_open_end() {
        let dataset = Dataset {
            title: "Time window".into(), sample_rate: 10., channel_names: vec!["ai0".into()],
            values: vec![vec![0., 1., 2., 3., 4., 5.]], units: vec!["V".into()],
            metadata: [("time_origin_seconds".into(), 2.5.into())].into(),
        };
        let ctx = egui::Context::default();
        let paint = |editor: &mut TimeWindowEdit, dataset: &Dataset, options: &mut AnalysisOptions, focus, events| {
            let _ = ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if let Some(source) = focus {
                        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(source)));
                    }
                    editor.render(ui, Some(dataset), options, &[], false, &mut None);
                });
            });
        };
        let mut editor = TimeWindowEdit::default();
        let mut options = AnalysisOptions::default();
        let enter = || vec![egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        }];
        paint(&mut editor, &dataset, &mut options, Some("analysis_time_start"), vec![]);
        editor.fields = ["2.61".into(), "2.9".into()];
        paint(&mut editor, &dataset, &mut options, None, enter());
        assert_eq!((options.sample_start, options.sample_end), (2, Some(5)));
        paint(&mut editor, &dataset, &mut options, Some("analysis_time_end"), vec![]);
        editor.fields[1].clear();
        paint(&mut editor, &dataset, &mut options, None, enter());
        assert_eq!((options.sample_start, options.sample_end), (2, None));
        assert_eq!(editor.fields[0], "2.61");

        let mut recording = dataset;
        recording.metadata.extend([
            ("recording_source".into(), "manifest.json".into()),
            ("recording_sample_start".into(), 25.into()),
            ("recording_start_unix_ns".into(), 1_790_000_000_000_000_000_u64.into()),
            ("total_samples".into(), 100.into()),
        ]);
        let clock = RecordingClock::for_dataset(&recording).unwrap();
        let mut options = AnalysisOptions::default();
        paint(&mut editor, &recording, &mut options, Some("analysis_time_start"), vec![]);
        editor.fields = [4.12, 4.83].map(|seconds| clock.format(seconds).unwrap());
        paint(&mut editor, &recording, &mut options, None, enter());
        assert_eq!(options.time_window_seconds, Some([Some(4.12), Some(4.83)]));
        assert_eq!((options.sample_start, options.sample_end), (0, None));
        assert!(editor.is_valid());

        paint(&mut editor, &recording, &mut options, Some("analysis_time_end"), vec![]);
        editor.fields[1] = "00:60:00".into();
        paint(&mut editor, &recording, &mut options, None, enter());
        assert!(!editor.is_valid());
        assert_eq!(options.time_window_seconds, Some([Some(4.12), Some(4.83)]));
        assert_eq!(parse_time("25:01:02.5").unwrap(), Some(90_062.5));
    }

    #[test]
    fn channel_edit_applies_on_focus_loss_and_restores_invalid_factor() {
        let data = Dataset {
            title: "Channel edit".into(), sample_rate: 10., channel_names: vec!["ai0".into()],
            values: vec![(0..64).map(|index| (0.2 * index as f64).sin()).collect()],
            units: vec!["V".into()], metadata: Default::default(),
        };
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("vna-channel-edit-{}-{id}.json", std::process::id()));
        std::fs::write(&path, serde_json::to_vec(&data).unwrap()).unwrap();
        let runtime = Runtime::start_three_plot_analysis();
        runtime.request(Request::Load { path: path.clone() });
        let wait_for = |done: &dyn Fn(&Snapshot) -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            loop {
                let snapshot = runtime.snapshot();
                if !snapshot.busy && done(&snapshot) { break snapshot; }
                assert!(std::time::Instant::now() < deadline, "{}: {:?}", snapshot.status, snapshot.error);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let snapshot = wait_for(&|snapshot| snapshot.analysis.is_some());
        std::fs::remove_file(path).unwrap();
        let ctx = egui::Context::default();
        let paint = |editor: &mut ChannelEdit, status: &mut Option<String>, snapshot: &Snapshot,
                     focus: Option<&str>, blur: Option<&str>| {
            ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    if let Some(source) = focus {
                        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(source)));
                    }
                    if let Some(source) = blur {
                        ctx.memory_mut(|memory| memory.surrender_focus(egui::Id::new(source)));
                    }
                    let rows = crate::analysis_series::rows(&snapshot.datasets);
                    editor.render(ui, snapshot, rows.first(), &snapshot.datasets[0].options, &runtime, status);
                });
            })
        };
        let mut editor = ChannelEdit::default();
        let mut status = None;
        let rename = "analysis_channel_alias";
        let factor = "analysis_channel_factor";
        paint(&mut editor, &mut status, &snapshot, Some(rename), None);
        editor.alias = "测点一".into();
        paint(&mut editor, &mut status, &snapshot, None, Some(rename));
        let snapshot = wait_for(&|snapshot| snapshot.session.ai_channels[0].label == "测点一");
        paint(&mut editor, &mut status, &snapshot, Some(factor), None);
        editor.factor = "2.5".into();
        paint(&mut editor, &mut status, &snapshot, None, Some(factor));
        let snapshot = wait_for(&|snapshot| snapshot.datasets[0].options.calibrations.first()
            .is_some_and(|calibration| calibration.factor == 2.5));
        assert_eq!(snapshot.session.ai_channels[0].label, "测点一");
        paint(&mut editor, &mut status, &snapshot, Some(factor), None);
        editor.factor = "NaN".into();
        paint(&mut editor, &mut status, &snapshot, None, Some(factor));
        assert_eq!(editor.factor, "2.5");
        assert_eq!(status.as_deref(), Some("通道系数必须为有限数值"));
    }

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
