use crate::{
    dialogs,
    theme::{self, Palette},
};
use std::sync::{Arc, Weak};
use vna_core::{
    coupling::{matches_psd_unit, Direction, Evaluation, MatrixGroup, Model},
    curves::Direction as TransferPath,
    mimo::EstimateOptions,
    traces::TraceKind,
    units, vc, Dataset,
};
use vna_ui::{
    mimo_display::MimoDisplay,
    runtime::{mimo_dataset_psd_unit, MimoAssembly, MimoDatasetPsd, MimoPsdSource, MimoRequest, MimoTarget, Request, Runtime, Snapshot},
};
#[path = "mimo_labels.rs"]
mod labels;
#[path = "mimo_result_view.rs"]
mod result_view;
use result_view::ResultView;

const AXES: [&str; 3] = ["X", "Y", "Z"];
const DEFAULT_PSD_TARGETS: [[Option<MimoPsdSource>; 3]; 2] = [[Some(MimoPsdSource::Vc(vc::Level::C)); 3]; 2];

#[derive(Clone, Copy, PartialEq, Eq)]
enum ModelSource {
    Time,
    Frf,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetSource {
    Time,
    Psd,
    Archived,
}

impl TargetSource {
    const ALL: [Self; 3] = [Self::Time, Self::Psd, Self::Archived];

    fn label(self) -> &'static str {
        match self {
            Self::Time => "当前时域通道",
            Self::Psd => "导入 PSD / 工作区 / VC 参考线",
            Self::Archived => "当前 VNA / HDF5 存档互谱",
        }
    }

    fn supports(self, direction: Direction, complete_phase: bool) -> bool {
        match self {
            Self::Time => complete_phase || direction == Direction::InverseIndependent,
            Self::Psd => true,
            Self::Archived => complete_phase && direction == Direction::Inverse,
        }
    }
}

pub struct MimoViewState {
    configuration_open: bool,
    pending_calculation: Option<u64>,
    observed_result: Option<Weak<Evaluation>>,
    observed_derivation: Vec<u64>,
    show_result: bool,
    dataset: Option<Weak<Dataset>>,
    model: Option<Weak<Model>>,
    model_source: ModelSource,
    transfer_path: TransferPath,
    input_count: usize,
    output_count: usize,
    inputs: [Option<usize>; 3],
    outputs: [Option<usize>; 3],
    title: String,
    input_units: [String; 3],
    output_units: [String; 3],
    frfs: [[Option<u64>; 3]; 3],
    options: EstimateOptions,
    direction: Direction,
    source: TargetSource,
    time: [[Option<usize>; 3]; 2],
    psd: [[Option<MimoPsdSource>; 3]; 2],
    archived: [Option<usize>; 3],
    floor: f64,
    synth_group: MatrixGroup,
    synth_rate: f64,
    synth_count: usize,
    synth_seed: u64,
    result_view: ResultView,
}

impl Default for MimoViewState {
    fn default() -> Self {
        Self {
            configuration_open: false,
            pending_calculation: None,
            observed_result: None,
            observed_derivation: Vec::new(),
            show_result: false,
            dataset: None,
            model: None,
            model_source: ModelSource::Frf,
            transfer_path: TransferPath::BaseToTop,
            input_count: 3,
            output_count: 3,
            inputs: [None; 3],
            outputs: [None; 3],
            title: "FRF 耦合模型".into(),
            input_units: Default::default(),
            output_units: Default::default(),
            frfs: [[None; 3]; 3],
            options: EstimateOptions::default(),
            direction: Direction::Inverse,
            source: TargetSource::Psd,
            time: [[None; 3]; 2],
            psd: DEFAULT_PSD_TARGETS,
            archived: [None; 3],
            floor: 1e-6,
            synth_group: MatrixGroup::Primary,
            synth_rate: 1024.,
            synth_count: 4096,
            synth_seed: 7,
            result_view: ResultView::default(),
        }
    }
}

impl MimoViewState {
    pub(crate) fn open_imported_model(&mut self) {
        self.configuration_open = true;
    }

    pub(crate) fn open_configuration(&mut self, direction: TransferPath, floor: f64) {
        if direction != self.transfer_path {
            self.frfs = [[None; 3]; 3];
            std::mem::swap(&mut self.input_units, &mut self.output_units);
            std::mem::swap(&mut self.input_count, &mut self.output_count);
            self.transfer_path = direction;
        }
        self.floor = floor;
        self.configuration_open = true;
    }

    pub(crate) fn observe_results(&mut self, snapshot: &Snapshot) {
        let mimo_changed = source_changed(&mut self.observed_result, snapshot.mimo_result.as_ref());
        if self.observed_derivation != snapshot.last_derivation_ids {
            self.observed_derivation.clone_from(&snapshot.last_derivation_ids);
            self.show_result = false;
        }
        if mimo_changed {
            self.show_result = snapshot.mimo_result.is_some();
        }
        if self.pending_calculation.is_some_and(|revision| revision != snapshot.revision)
            && !snapshot.busy
        {
            self.pending_calculation = None;
            if mimo_changed && snapshot.mimo_result.is_some() {
                self.configuration_open = false;
            }
        }
    }

    pub(crate) fn show_workspace_result(
        &mut self, ui: &mut egui::Ui, snapshot: &Snapshot, runtime: &Runtime,
        p: Palette, display: MimoDisplay, plot_bottom: f32, transfer_ready: bool,
    ) -> bool {
        let Some(result) = snapshot.mimo_result.as_ref().filter(|_| self.show_result) else { return false; };
        self.result_view.render(ui, result, snapshot, runtime, p, display, plot_bottom, transfer_ready);
        true
    }

    pub(crate) fn has_workspace_result(&self, snapshot: &Snapshot) -> bool {
        self.show_result && snapshot.mimo_result.is_some()
    }

    pub(crate) fn hide_workspace_result(&mut self) {
        self.show_result = false;
    }

    pub(crate) fn render_detached(&mut self, ctx: &egui::Context, p: Palette, status: &mut Option<String>) {
        self.result_view.render_detached(ctx, p, status);
    }
}

fn source_changed<T>(last: &mut Option<Weak<T>>, current: Option<&Arc<T>>) -> bool {
    let current = current.map(Arc::downgrade);
    if match (&*last, &current) {
        (Some(previous), Some(next)) => previous.ptr_eq(next),
        (None, None) => true,
        _ => false,
    } {
        return false;
    }
    *last = current;
    true
}

fn axis_count(ui: &mut egui::Ui, label: &str, count: &mut usize) {
    ui.label(label);
    for axes in 1..=3 {
        ui.selectable_value(count, axes, axes.to_string());
    }
}

fn choose<T: Copy + Eq>(
    ui: &mut egui::Ui,
    id: impl std::hash::Hash,
    value: &mut Option<T>,
    choices: &[(T, String)],
) {
    let width = (ui.available_width() - 10.).clamp(64., 260.);
    choose_at_width(ui, id, value, choices, width);
}

fn choose_at_width<T: Copy + Eq>(
    ui: &mut egui::Ui, id: impl std::hash::Hash, value: &mut Option<T>,
    choices: &[(T, String)], width: f32,
) {
    let current = choices.iter().find(|(key, _)| Some(*key) == *value);
    if current.is_none() {
        *value = None;
    }
    let full_label = current.map_or("请选择", |(_, label)| label);
    let limit = ((width - 23.) / 13.).max(4.) as usize;
    let mut label: String = full_label.chars().take(limit).collect();
    if label.len() < full_label.len() {
        label.push('…');
    }
    egui::ComboBox::from_id_source(id)
        .width(width)
        .selected_text(label)
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, "请选择");
            for (key, label) in choices {
                ui.selectable_value(value, Some(*key), label);
            }
        }).response.on_hover_text(full_label);
}

fn ordered_selection<T: Copy + Eq>(selection: &[Option<T>]) -> Option<Vec<T>> {
    let mut ordered = Vec::with_capacity(selection.len());
    for value in selection {
        let key = (*value)?;
        if ordered.contains(&key) {
            return None;
        }
        ordered.push(key);
    }
    Some(ordered)
}

fn choose_axes<T: Copy + Eq>(
    ui: &mut egui::Ui,
    id: &str,
    axes: &[String],
    selection: &mut [Option<T>],
    choices: &[(T, String)],
) -> Option<Vec<T>> {
    if choices.is_empty() {
        ui.label("当前来源没有可用数据");
        return None;
    }
    for (index, (axis, value)) in axes.iter().zip(selection.iter_mut()).enumerate() {
        ui.label(axis);
        choose(ui, (id, index), value, choices);
    }
    let ordered = ordered_selection(selection);
    if ordered.is_none() && selection.iter().all(Option::is_some) {
        ui.label("各轴需选择不同的通道或曲线");
    }
    ordered
}

fn model_form(
    ui: &mut egui::Ui,
    state: &mut MimoViewState,
    channels: &[(usize, String)],
    snapshot: &Snapshot,
) -> Option<MimoRequest> {
    ui.horizontal_wrapped(|ui| {
        ui.selectable_value(&mut state.model_source, ModelSource::Time, "联合时域估计");
        ui.selectable_value(
            &mut state.model_source,
            ModelSource::Frf,
            "从工作区 FRF 组装",
        );
    });
    if state.model_source == ModelSource::Frf {
        ui.horizontal_wrapped(|ui| {
            ui.label("传递方向");
            let before = state.transfer_path;
            ui.selectable_value(&mut state.transfer_path, TransferPath::BaseToTop, "基底 → 顶部");
            ui.selectable_value(&mut state.transfer_path, TransferPath::TopToBase, "顶部 → 基底");
            if before != state.transfer_path {
                state.frfs = [[None; 3]; 3];
                std::mem::swap(&mut state.input_units, &mut state.output_units);
                std::mem::swap(&mut state.input_count, &mut state.output_count);
            }
        });
    }
    let [input_label, output_label] = labels::endpoints(
        state.model_source == ModelSource::Frf && state.transfer_path == TransferPath::TopToBase,
    );
    ui.horizontal_wrapped(|ui| {
        axis_count(ui, &format!("{input_label}轴数"), &mut state.input_count);
        axis_count(ui, &format!("{output_label}轴数"), &mut state.output_count);
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("块长");
        ui.add(egui::DragValue::new(&mut state.options.block_size).clamp_range(64..=65536));
        ui.label("重叠 %");
        ui.add(egui::DragValue::new(&mut state.options.overlap_percent).clamp_range(0.0..=95.0));
        ui.label("正则化下限");
        ui.add(
            egui::DragValue::new(&mut state.options.regularization_floor)
                .speed(1e-7)
                .clamp_range(0.0..=1.0),
        );
    });
    match state.model_source {
        ModelSource::Time => {
            let inputs: Vec<_> = AXES[..state.input_count]
                .iter()
                .map(|axis| format!("基底 {axis}"))
                .collect();
            let outputs: Vec<_> = AXES[..state.output_count]
                .iter()
                .map(|axis| format!("顶部 {axis}"))
                .collect();
            if channels.is_empty() {
                ui.label("请先打开多通道时域数据");
                return None;
            }
            let input = choose_axes(
                ui,
                "estimate-inputs",
                &inputs,
                &mut state.inputs[..state.input_count],
                channels,
            );
            let output = choose_axes(
                ui,
                "estimate-outputs",
                &outputs,
                &mut state.outputs[..state.output_count],
                channels,
            );
            Some(MimoRequest::Estimate {
                inputs: input?,
                outputs: output?,
                options: state.options.clone(),
            })
        }
        ModelSource::Frf => {
            let curves: Vec<_> = snapshot
                .workspace
                .curves
                .iter()
                .filter(|curve| curve.trace == TraceKind::Frf)
                .map(|curve| {
                    (
                        curve.id,
                        format!(
                            "{} [{}]{}",
                            curve.name,
                            curve.unit,
                            if curve.has_transfer_phase() {
                                ""
                            } else {
                                " · 仅幅值"
                            }
                        ),
                    )
                })
                .collect();
            if curves.is_empty() {
                ui.label("工作区没有 FRF 曲线");
                return None;
            }
            ui.label("模型名称");
            ui.text_edit_singleline(&mut state.title);
            for (prefix, count, values) in [
                (input_label, state.input_count, &mut state.input_units),
                (output_label, state.output_count, &mut state.output_units),
            ] {
                for (axis, unit) in AXES[..count].iter().zip(values.iter_mut()) {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(format!("{prefix} {axis} 单位"));
                        ui.add(egui::TextEdit::singleline(unit).desired_width(100.));
                    });
                }
            }
            ui.strong(format!("{}×{} 传递率矩阵 H", state.output_count, state.input_count));
            let cell_width = ((ui.available_width() - 84.) / state.input_count as f32).clamp(78., 230.);
            egui::Grid::new("mimo-matrix").spacing([6., 4.]).show(ui, |ui| {
                ui.label("");
                for axis in &AXES[..state.input_count] {
                    ui.label(format!("输入{axis}"));
                }
                ui.end_row();
                for (row, axis) in AXES[..state.output_count].iter().enumerate() {
                    ui.label(format!("响应{axis}"));
                    for column in 0..state.input_count {
                        choose_at_width(ui, ("transfer", row, column), &mut state.frfs[row][column], &curves, cell_width);
                    }
                    ui.end_row();
                }
            });
            let input_units: Vec<_> = state.input_units[..state.input_count]
                .iter()
                .map(|unit| unit.trim().into())
                .collect();
            let output_units: Vec<_> = state.output_units[..state.output_count]
                .iter()
                .map(|unit| unit.trim().into())
                .collect();
            let title = state.title.trim();
            if title.is_empty()
                || input_units
                    .iter()
                    .chain(&output_units)
                    .any(String::is_empty)
            {
                return None;
            }
            // The runtime consumes a row-major matrix: one output row per input-axis sequence.
            let ids = state.frfs[..state.output_count]
                .iter()
                .flat_map(|row| row[..state.input_count].iter().copied())
                .collect::<Option<Vec<_>>>()?;
            Some(MimoRequest::Assemble {
                title: title.into(),
                input_units,
                output_units,
                ids,
                path: state.transfer_path,
                options: state.options.clone(),
            })
        }
    }
}

fn archived_choices(snapshot: &Snapshot) -> Vec<(usize, String)> {
    let Some(entry) = snapshot.datasets.iter().find(|entry| {
        Some(entry.id) == snapshot.active_dataset && !entry.archived_spectra.is_empty()
    }) else {
        return Vec::new();
    };
    entry
        .archived_channels()
        .iter()
        .enumerate()
        .filter_map(|(index, name)| {
            let label = entry.channel_label(name);
            entry.archived_channel_number(index).map(|number| (index, format!("#{number} · {label}")))
        })
        .collect()
}

fn psd_choices(
    snapshot: &Snapshot, unit: &str, from_time: bool,
    labels: &std::collections::HashMap<(u64, &str), &str>,
) -> Vec<(MimoPsdSource, String)> {
    let mut choices = Vec::new();
    for entry in &snapshot.datasets {
        for (channel, name) in entry.archived_channels().iter().enumerate() {
            if let Some(source_unit) = mimo_dataset_psd_unit(snapshot, entry, channel, unit, from_time) {
                let label = labels.get(&(entry.id, name.as_str())).copied().unwrap_or(name);
                choices.push((MimoPsdSource::Dataset { id: entry.id, channel },
                    format!("导入PSD | {label} [{}]", units::density(&source_unit))));
            }
        }
    }
    choices.extend(snapshot.workspace.curves.iter()
        .filter(|curve| curve.trace == TraceKind::Psd && matches_psd_unit(&curve.unit, unit))
        .map(|curve| (MimoPsdSource::Workspace(curve.id), format!("工作区 | {} [{}]", curve.name, curve.unit))));
    if units::motion(unit).is_some() {
        choices.extend(vc::LEVELS.map(|level| (MimoPsdSource::Vc(level), level.name().into())));
    }
    choices
}

fn ordered_psd(selection: &[Option<MimoPsdSource>]) -> Option<Vec<MimoPsdSource>> {
    let sources: Vec<_> = selection.iter().copied().collect::<Option<_>>()?;
    for (index, source) in sources.iter().enumerate() {
        if !matches!(source, MimoPsdSource::Vc(_)) && sources[..index].contains(source) {
            return None;
        }
    }
    Some(sources)
}

struct EvaluationAxes<'a> {
    title: &'a str,
    input_names: &'a [String],
    input_units: &'a [String],
    output_names: &'a [String],
    output_units: &'a [String],
    complete_phase: bool,
}

impl<'a> From<&'a Model> for EvaluationAxes<'a> {
    fn from(model: &'a Model) -> Self {
        Self {
            title: &model.title, input_names: &model.input_names, input_units: &model.input_units,
            output_names: &model.output_names, output_units: &model.output_units,
            complete_phase: model.has_complete_phase(),
        }
    }
}

fn evaluation_form(
    ui: &mut egui::Ui,
    state: &mut MimoViewState,
    model: EvaluationAxes<'_>,
    snapshot: &Snapshot,
    channels: &[(usize, String)],
    settings: MimoDatasetPsd,
) -> Option<MimoRequest> {
    let complete_phase = model.complete_phase;
    ui.strong(model.title);
    ui.label(format!(
        "{} → {}",
        model.input_names.join(" / "),
        model.output_names.join(" / ")
    ));
    if !complete_phase {
        ui.label("模型含仅幅值 FRF，可做独立输入反推或使用 PSD / VC 正向预测");
        if state.direction == Direction::Inverse && state.source != TargetSource::Psd {
            state.direction = Direction::InverseIndependent;
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.radio_value(&mut state.direction, Direction::Forward, "正向预测");
        ui.add_enabled_ui(complete_phase || state.source == TargetSource::Psd, |ui| {
            if state.source == TargetSource::Psd {
                ui.radio_value(&mut state.direction, Direction::Inverse, "自动反推")
                    .on_hover_text("同一数据集有完整互谱时使用完整矩阵，否则按独立 PSD 反推。");
            } else {
                ui.radio_value(&mut state.direction, Direction::Inverse, "完整相关矩阵反推");
            }
        });
        ui.radio_value(
            &mut state.direction,
            Direction::InverseIndependent,
            "独立输入反推",
        );
    });

    let forward = state.direction == Direction::Forward;
    let bank = usize::from(!forward);
    let (names, units) = if forward {
        (model.input_names, model.input_units)
    } else {
        (model.output_names, model.output_units)
    };
    let archives = archived_choices(snapshot);
    let rows = crate::analysis_series::rows(&snapshot.datasets);
    let labels = rows.iter().map(|row| ((row.key.dataset, row.key.channel.as_str()), row.label.as_str())).collect();
    let psd: Vec<_> = units.iter().map(|unit| psd_choices(snapshot, unit, settings.from_time, &labels)).collect();
    let direction = state.direction;
    let available = |source: TargetSource| source.supports(direction, complete_phase)
        && match source {
            TargetSource::Time => channels.len() >= names.len(),
            TargetSource::Psd => psd.iter().all(|choices| !choices.is_empty()),
            TargetSource::Archived => archives.len() >= names.len(),
        };
    if !available(state.source) {
        if let Some(source) = TargetSource::ALL
            .into_iter()
            .find(|&source| available(source))
        {
            state.source = source;
        }
    }
    ui.label("计算数据来源");
    egui::ComboBox::from_id_source("mimo-target-source")
        .selected_text(state.source.label())
        .show_ui(ui, |ui| {
            for source in TargetSource::ALL {
                ui.add_enabled_ui(available(source), |ui| {
                    ui.selectable_value(&mut state.source, source, source.label());
                });
            }
        });
    if !available(state.source) {
        ui.label("当前操作没有可用来源");
        return None;
    }
    let axes: Vec<_> = names
        .iter()
        .zip(units)
        .map(|(name, unit)| {
            let unit = if state.source == TargetSource::Psd {
                units::density(unit)
            } else {
                unit.clone()
            };
            format!("{name} [{unit}]")
        })
        .collect();
    let count = axes.len();
    if !forward {
        ui.horizontal_wrapped(|ui| {
            ui.label("反推正则化");
            ui.add(
                egui::DragValue::new(&mut state.floor)
                    .speed(1e-7)
                    .clamp_range(0.0..=1.0),
            );
        });
    }
    let target = match state.source {
        TargetSource::Time => MimoTarget::Channels(choose_axes(
            ui,
            "target-time",
            &axes,
            &mut state.time[bank][..count],
            channels,
        )?),
        TargetSource::Psd => {
            let selected = &mut state.psd[bank][..count];
            for (index, ((axis, choices), value)) in axes.iter().zip(psd).zip(selected.iter_mut()).enumerate() {
                ui.label(axis);
                choose(ui, ("target-psd", bank, index), value, &choices);
            }
            let sources = ordered_psd(selected);
            if sources.is_none() && selected.iter().all(Option::is_some) {
                ui.label("各轴需选择不同的通道或曲线");
            }
            MimoTarget::ImportedPsd { sources: sources?, settings }
        }
        TargetSource::Archived => MimoTarget::ArchivedChannels(choose_axes(
            ui,
            "target-archive",
            &axes,
            &mut state.archived[..count],
            &archives,
        )?),
    };
    Some(MimoRequest::Evaluate {
        target,
        direction: state.direction,
        floor: state.floor,
    })
}

fn render_result_options(
    ui: &mut egui::Ui,
    state: &mut MimoViewState,
    model: &Model,
    result: &Arc<Evaluation>,
    runtime: &Runtime,
    p: Palette,
) {
    ui.separator();
    ui.strong(format!(
        "{} · {:.4}–{:.4} Hz · {} 个频点",
        result_name(result),
        result.spectrum.frequencies[0],
        result.spectrum.frequencies.last().unwrap(),
        result.spectrum.frequencies.len(),
    ));
    if !result.psd_sources.is_empty() {
        ui.label(format!("PSD 来源 · {}", result.psd_sources.join(" / ")));
    }
    if let Some(channels) = &result.archived_channels {
        ui.label(format!("存档通道顺序 · {}", channels.join(" / ")));
    }
    if let Some(verification) = &result.verification {
        match verification.target_psd_adjusted_bins {
            Some(count) if count > 0 => {
                ui.colored_label(p.warning, format!(
                    "目标 PSD 半正定修正 {count}/{} 个频点", verification.target.frequencies.len()
                )).on_hover_text("反推使用修正后的矩阵；响应校核中的目标曲线仍显示原始值。");
            }
            None if result.direction == Some(Direction::Inverse) => {
                ui.label("目标 PSD 修正次数未记录");
            }
            _ => {}
        }
    }
    if ui.button("导出矩阵和校核结果").clicked() {
        if let Some(path) = dialogs::save_file(
            "导出 MIMO 结果",
            "mimo_result.json",
            "json",
            &[("JSON (*.json)", "*.json")],
        ) {
            runtime.request(Request::Mimo(MimoRequest::SaveResult { path }));
        }
    }
    if !state.show_result && ui.button("显示三轴换算结果").clicked() {
        state.show_result = true;
        state.configuration_open = false;
    }
    state.result_view.render_scope(ui, model, result);
    let can_synthesize = |group| result.can_synthesize(model, group);
    if !can_synthesize(state.synth_group) {
        state.synth_group = MatrixGroup::Primary;
    }
    if !can_synthesize(state.synth_group) {
        return;
    }
    ui.horizontal_wrapped(|ui| {
        let primary = if result.verification.is_some() {
            "反推输入"
        } else {
            "输出"
        };
        ui.selectable_value(&mut state.synth_group, MatrixGroup::Primary, primary);
        if can_synthesize(MatrixGroup::Reconstructed) {
            ui.selectable_value(
                &mut state.synth_group,
                MatrixGroup::Reconstructed,
                "重建响应",
            );
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("采样率 Hz");
        ui.add(egui::DragValue::new(&mut state.synth_rate).clamp_range(1.0..=1_000_000.));
        ui.label("点数");
        ui.add(egui::DragValue::new(&mut state.synth_count).clamp_range(2..=1_048_576));
        ui.label("随机种子");
        ui.add(egui::DragValue::new(&mut state.synth_seed));
    });
    if ui.button("合成相关多通道时程").clicked() {
        runtime.request(Request::Mimo(MimoRequest::Synthesize {
            group: state.synth_group,
            sample_rate: state.synth_rate,
            count: state.synth_count,
            seed: state.synth_seed,
        }));
    }
}

fn result_name(result: &Evaluation) -> &'static str {
    match result.direction {
        None => "建模实测响应",
        Some(Direction::Forward) => "正向预测",
        Some(Direction::Inverse) => "完整互谱反推",
        Some(Direction::InverseIndependent) => "独立输入反推",
    }
}

pub(crate) fn render_dialog(
    ctx: &egui::Context,
    state: &mut MimoViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    settings: MimoDatasetPsd,
) {
    if !state.configuration_open {
        return;
    }
    let mut open = true;
    let screen = ctx.screen_rect();
    let width = (screen.width() - 36.).clamp(300., 900.);
    let height = (screen.height() - 100.).clamp(140., 560.);
    egui::Window::new("三轴耦合计算")
        .id(egui::Id::new("mimo-configuration"))
        .open(&mut open)
        .collapsible(false)
        .default_width(width)
        .max_width(width)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical().max_height(height).show(ui, |ui| {
                render_configuration(ui, state, snapshot, runtime, p, settings);
            });
        });
    if !open || ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        state.configuration_open = false;
    }
}

fn render_configuration(
    ui: &mut egui::Ui,
    state: &mut MimoViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    settings: MimoDatasetPsd,
) {
    if source_changed(&mut state.dataset, snapshot.dataset.as_ref()) {
        state.inputs.fill(None);
        state.outputs.fill(None);
        state.time = [[None; 3]; 2];
        state.archived.fill(None);
    }
    if source_changed(&mut state.model, snapshot.mimo_model.as_ref()) {
        state.time = [[None; 3]; 2];
        state.psd = DEFAULT_PSD_TARGETS;
        state.archived.fill(None);
    }
    let channels: Vec<_> = snapshot
        .analysis
        .iter()
        .flat_map(|analysis| analysis.channels.iter())
        .enumerate()
        .map(|(index, channel)| (index, format!("{} [{}]", channel.name, channel.unit)))
        .collect();
    if snapshot.busy {
        ui.horizontal_wrapped(|ui| {
            ui.spinner();
            ui.label(&snapshot.status);
            if ui.button("取消").clicked() {
                runtime.request(Request::Stop);
            }
        });
    }
    ui.add_enabled_ui(!snapshot.busy, |ui| {
        theme::section_title(ui, "耦合模型", None, p);
        ui.horizontal_wrapped(|ui| {
            if ui.button("打开模型").clicked() {
                if let Some(path) = dialogs::open_file("打开 MIMO 模型", dialogs::MIMO_FILTERS)
                {
                    runtime.request(Request::Mimo(MimoRequest::Open { path }));
                }
            }
            if ui
                .add_enabled(snapshot.mimo_model.is_some(), egui::Button::new("保存模型"))
                .clicked()
            {
                if let Some(path) = dialogs::save_file(
                    "保存 MIMO 模型",
                    "coupling.vnamimo",
                    "vnamimo",
                    dialogs::MIMO_FILTERS,
                ) {
                    runtime.request(Request::Mimo(MimoRequest::Save { path }));
                }
            }
        });
        let assembly = egui::CollapsingHeader::new("建立模型")
            .default_open(snapshot.mimo_model.is_none())
            .show(ui, |ui| {
                match model_form(ui, state, &channels, snapshot) {
                    Some(MimoRequest::Assemble { title, input_units, output_units, ids, path, options }) => {
                        Some(MimoAssembly { title, input_units, output_units, ids, path, options })
                    }
                    Some(request) => {
                        if ui.button("建立时域模型").clicked() {
                            runtime.request(Request::Mimo(request));
                        }
                        None
                    }
                    None => None,
                }
            }).body_returned.flatten();
        let (request, standalone_assembly) = if let Some(assembly) = assembly {
            ui.separator();
            let request = evaluate_draft(ui, state, snapshot, &channels, settings, &assembly);
            match request {
                Some(MimoRequest::Evaluate { target, direction, floor }) => (
                    Some(MimoRequest::AssembleAndEvaluate { assembly, target, direction, floor }), None,
                ),
                _ => (None, Some(assembly)),
            }
        } else if let Some(model) = &snapshot.mimo_model {
            ui.separator();
            (evaluation_form(ui, state, model.as_ref().into(), snapshot, &channels, settings), None)
        } else {
            (None, None)
        };
        ui.horizontal(|ui| {
            if ui.add_enabled(request.is_some(), egui::Button::new("计算并绘图")).clicked() {
                if let Some(request) = request {
                    state.pending_calculation = Some(snapshot.revision);
                    runtime.request(Request::Mimo(request));
                }
            }
            if let Some(assembly) = standalone_assembly {
                if ui.button("仅建立模型").clicked() {
                    let MimoAssembly { title, input_units, output_units, ids, path, options } = assembly;
                    runtime.request(Request::Mimo(MimoRequest::Assemble { title, input_units, output_units, ids, path, options }));
                }
            }
            if ui.button("取消").clicked() {
                state.configuration_open = false;
            }
        });
        if let Some((model, result)) = snapshot.mimo_model.as_ref().zip(snapshot.mimo_result.as_ref()) {
            egui::CollapsingHeader::new("结果校核").show(ui, |ui| {
                render_result_options(ui, state, model, result, runtime, p);
            });
        }
    });
}

fn evaluate_draft(
    ui: &mut egui::Ui, state: &mut MimoViewState, snapshot: &Snapshot, channels: &[(usize, String)],
    settings: MimoDatasetPsd, assembly: &MimoAssembly,
) -> Option<MimoRequest> {
    let [input, output] = labels::endpoints(assembly.path == TransferPath::TopToBase);
    let axis_names = |endpoint: &str, count| AXES[..count].iter()
        .map(|axis| format!("{endpoint} {axis}")).collect::<Vec<_>>();
    let input_names = axis_names(input, assembly.input_units.len());
    let output_names = axis_names(output, assembly.output_units.len());
    let complete_phase = assembly.ids.iter().all(|id|
        snapshot.workspace.curves.iter().any(|curve| curve.id == *id && curve.has_transfer_phase()));
    let axes = EvaluationAxes {
        title: &assembly.title, input_names: &input_names, input_units: &assembly.input_units,
        output_names: &output_names, output_units: &assembly.output_units, complete_phase,
    };
    evaluation_form(ui, state, axes, snapshot, channels, settings)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mimo_sources_respect_measured_phase_requirements() {
        use Direction::{Forward, Inverse, InverseIndependent};
        use TargetSource::{Archived, Psd, Time};
        for (direction, phased, expected) in [
            (Forward, true, &[Time, Psd][..]),
            (Forward, false, &[Psd][..]),
            (Inverse, true, &[Time, Psd, Archived][..]),
            (Inverse, false, &[Psd][..]),
            (InverseIndependent, true, &[Time, Psd][..]),
            (InverseIndependent, false, &[Time, Psd][..]),
        ] {
            let allowed: Vec<_> = TargetSource::ALL
                .into_iter()
                .filter(|source| source.supports(direction, phased))
                .collect();
            assert_eq!(allowed, expected);
        }
    }

    #[test]
    fn mimo_targets_require_all_axes_and_preserve_order() {
        assert_eq!(
            ordered_selection(&[Some(2), Some(0), Some(1)]),
            Some(vec![2, 0, 1])
        );
        assert_eq!(ordered_selection(&[Some(2), None, Some(1)]), None);
        assert_eq!(ordered_selection(&[Some(2), Some(0), Some(2)]), None);
    }

    #[test]
    fn mimo_vc_is_available_for_motion_and_can_be_reused_across_axes() {
        let snapshot = Snapshot::default();
        let reference = MimoPsdSource::Vc(vc::Level::C);
        assert!(psd_choices(&snapshot, "mm/s", false, &Default::default()).iter().any(|(source, _)| *source == reference));
        assert!(psd_choices(&snapshot, "N", false, &Default::default()).is_empty());
        assert_eq!(ordered_psd(&[Some(reference); 3]).unwrap().len(), 3);
        let curve = MimoPsdSource::Workspace(12);
        assert!(ordered_psd(&[Some(curve), Some(reference), Some(curve)]).is_none());
        let channel = MimoPsdSource::Dataset { id: 12, channel: 0 };
        assert!(ordered_psd(&[Some(channel), Some(reference), Some(channel)]).is_none());
        assert_eq!(ordered_psd(&[Some(channel), Some(curve)]).unwrap().len(), 2);
    }

    #[test]
    fn mimo_result_controls_and_adjustment_warning_are_visible() {
        use num_complex::Complex64;
        use vna_core::{coupling::InverseVerification, ground::Quantity, mimo::MatrixSpectrum};
        use vna_ui::mimo_display::{PlotData, PlotOptions, ResultMode, ResultScope};
        let spectrum = |axis_values: [f64; 2]| MatrixSpectrum {
            frequencies: vec![8., 16.],
            values: vec![vec![
                vec![Complex64::from(axis_values[0]), Complex64::default()],
                vec![Complex64::default(), Complex64::from(axis_values[1])],
            ]; 2],
        };
        let result = Evaluation {
            spectrum: spectrum([1., 2.]),
            direction: Some(Direction::Inverse),
            verification: Some(InverseVerification {
                target: spectrum([3., 4.]),
                reconstructed: spectrum([5., 6.]),
                regularization_floor: 0.,
                target_psd_adjusted_bins: Some(1),
            }),
            archived_channels: None,
            psd_sources: Vec::new(),
        };
        let model = Model {
            format: "pythonvna-native-coupling".into(), version: 2, title: "Plot test".into(),
            input_names: vec!["X".into(), "Y".into()], output_names: vec!["X".into(), "Y".into()],
            input_units: vec!["V".into(); 2], output_units: vec!["V".into(); 2],
            source_analysis: None, options: EstimateOptions::default(), estimate: None,
            imported_transfer: Some(spectrum([1., 1.])), transfer_sources: vec!["test".into(); 4],
            magnitude_only: Vec::new(),
        };
        let result = Arc::new(result);
        let context = egui::Context::default();
        let palette = Palette::of(false);
        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let mut snapshot = Snapshot::default();
        snapshot.busy = true;
        snapshot.mimo_model = Some(Arc::new(model.clone()));
        snapshot.mimo_result = Some(Arc::clone(&result));
        let mut state = MimoViewState::default();
        state.observe_results(&snapshot);
        let output = context.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600., 650.))),
            ..Default::default()
        }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_result_options(ui, &mut state, &model, &result, &runtime, palette);
                assert!(state.show_workspace_result(ui, &snapshot, &runtime, palette,
                    MimoDisplay { quantity: Quantity::Original, highpass: None }, 160., true));
            });
        });
        let painted = |label| output.shapes.iter().any(|shape| match &shape.shape {
            egui::epaint::Shape::Text(text) => text.galley.job.text == label,
            _ => false,
        });
        assert!(painted("目标 PSD 半正定修正 1/2 个频点"));
        assert!(painted("换算图窗") && painted("PSD") && painted("全部结果"));
        for label in ["图窗", "插值", "导出数据"] {
            assert!(painted(label), "{label}");
        }
        assert!(!painted("重新生成曲线"));

        snapshot.busy = false;
        snapshot.mimo_plot = Some(Arc::new(PlotData::calculate(
            &model, &result,
            PlotOptions {
                mode: ResultMode::Psd, scope: ResultScope::All,
                display: MimoDisplay { quantity: Quantity::Original, highpass: None },
            },
            &Default::default(),
        ).unwrap()));
        context.set_embed_viewports(false);
        let mut paint = |show_mimo, events| context.run(egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600., 650.))),
            ..Default::default()
        }, |ctx| {
            if show_mimo {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(state.show_workspace_result(ui, &snapshot, &runtime, palette,
                        MimoDisplay { quantity: Quantity::Original, highpass: None }, 180., true));
                });
            }
            state.render_detached(ctx, palette, &mut None);
        });
        let position = |output: &egui::FullOutput, label| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
                _ => None,
            }).unwrap_or_else(|| panic!("missing {label}"))
        };
        let mouse = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let initial = paint(true, vec![]);
        let open = position(&initial, "图窗");
        paint(true, vec![egui::Event::PointerMoved(open), mouse(open, true)]);
        let opened = paint(true, vec![mouse(open, false)]);
        let detached = opened.viewport_output.keys().copied()
            .find(|&id| id != egui::ViewportId::ROOT).expect("MIMO detached viewport");
        assert!(paint(false, vec![]).viewport_output.contains_key(&detached));
        let interpolate = position(&paint(true, vec![]), "插值");
        paint(true, vec![egui::Event::PointerMoved(interpolate), mouse(interpolate, true)]);
        paint(true, vec![mouse(interpolate, false)]);
        let dialog = paint(true, vec![]);
        position(&dialog, "曲线插值");
        position(&dialog, "频率分辨率");
        drop(paint);

        for scale in [1., 2.] {
            let mut compact_state = MimoViewState::default();
            compact_state.observe_results(&snapshot);
            let context = egui::Context::default();
            crate::theme::install_cjk_fonts(&context);
            crate::theme::apply_theme(&context, false);
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let mut paint = |events| {
                let mut input = input.clone();
                input.events = events;
                context.run(input, |ctx| {
                    let record = crate::app::tests::plot_bounds_id();
                    ctx.data_mut(|data| data.insert_temp(record, Vec::<(egui::Rect, egui::Rect)>::new()));
                    egui::CentralPanel::default().show(ctx, |ui| {
                        let pane_right = ui.next_widget_position().x + 100.;
                        ui.allocate_ui_with_layout(egui::vec2(100., 160.), egui::Layout::top_down(egui::Align::Min), |ui| {
                            assert!(compact_state.show_workspace_result(ui, &snapshot, &runtime, palette,
                                MimoDisplay { quantity: Quantity::Original, highpass: None }, 168., true));
                        });
                        let plots = ctx.data(|data| data.get_temp::<Vec<(egui::Rect, egui::Rect)>>(record).unwrap());
                        assert_eq!(plots.len(), 1);
                        assert!(plots[0].0.right() <= pane_right + 0.5, "{:?}", plots[0].0);
                    });
                })
            };
            paint(vec![]);
            let initial = paint(vec![]);
            position(&initial, "PSD");
            let menu = position(&initial, "...");
            paint(vec![egui::Event::PointerMoved(menu)]);
            paint(vec![egui::Event::PointerMoved(menu), mouse(menu, true)]);
            let release = paint(vec![egui::Event::PointerMoved(menu), mouse(menu, false)]);
            let opened = paint(vec![]);
            for action in ["图窗", "插值", "导出数据"] {
                assert!(release.shapes.iter().chain(&opened.shapes).any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == action
                )), "@{scale} missing {action}, menu at {menu:?}, PSD at {:?}", position(&initial, "PSD"));
            }
        }

        state.open_configuration(TransferPath::BaseToTop, 0.);
        state.pending_calculation = Some(snapshot.revision);
        snapshot.revision += 1;
        state.observe_results(&snapshot);
        assert!(state.configuration_open, "a failed calculation keeps the configuration available");
        assert!(state.show_result);
        state.pending_calculation = Some(snapshot.revision);
        snapshot.revision += 1;
        snapshot.mimo_result = Some(Arc::new(Evaluation::measured_output(spectrum([7., 8.]))));
        state.observe_results(&snapshot);
        assert!(!state.configuration_open);
        assert!(state.show_result);
        snapshot.last_derivation_ids = vec![10];
        state.observe_results(&snapshot);
        assert!(!state.show_result, "a later scalar derivation takes over the same plot");
    }

    #[test]
    fn mimo_three_axis_full_path_calculates_detaches_synthesizes_and_reopens() {
        use std::time::{Duration, Instant};
        use vna_core::{ground::Quantity, Dataset};

        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("vna-mimo-3axis-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let source = dir.join("six_axis.json");
        let n = 512usize;
        let rate = 256.0;
        let mut values = Vec::with_capacity(6);
        for axis in 0..3 {
            let base: Vec<f64> = (0..n).map(|i| {
                let t = i as f64 / rate;
                (2.0 * std::f64::consts::PI * (8.0 + 5.0 * axis as f64) * t).sin() + 0.1 * ((i * (axis + 1)) % 7) as f64
            }).collect();
            values.push(base);
        }
        for out in 0..3 {
            let resp: Vec<f64> = (0..n).map(|i| {
                1.5 * values[out][i] + 0.25 * values[(out + 1) % 3][i]
            }).collect();
            values.push(resp);
        }
        let dataset = Dataset {
            title: "Three Axis".into(),
            sample_rate: rate,
            channel_names: (0..6).map(|i| format!("ch{i}")).collect(),
            values,
            units: vec!["m/s^2".into(); 6],
            metadata: Default::default(),
        };
        std::fs::write(&source, serde_json::to_vec(&dataset).unwrap()).unwrap();

        let runtime = Runtime::start(vna_ui::Product::Analysis);
        fn wait(step: &str, runtime: &Runtime, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
            let start = Instant::now();
            loop {
                let snapshot = runtime.snapshot();
                if !snapshot.busy && ready(&snapshot) {
                    return snapshot;
                }
                assert!(start.elapsed() < Duration::from_secs(10), "{step}: {}: {:?}", snapshot.status, snapshot.error);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        runtime.request(Request::Load { path: source.clone() });
        let _loaded = wait("load", &runtime, |s| !s.datasets.is_empty());

        let estimate_opts = EstimateOptions { block_size: 128, ..Default::default() };
        runtime.request(Request::Mimo(MimoRequest::Estimate {
            inputs: vec![0, 1, 2],
            outputs: vec![3, 4, 5],
            options: estimate_opts,
        }));
        let modeled = wait("estimate", &runtime, |s| s.mimo_model.is_some());
        assert_eq!(modeled.mimo_model.as_ref().unwrap().input_names.len(), 3);
        assert_eq!(modeled.mimo_model.as_ref().unwrap().output_names.len(), 3);

        runtime.request(Request::Mimo(MimoRequest::Evaluate {
            target: MimoTarget::ImportedPsd {
                sources: vec![MimoPsdSource::Vc(vc::Level::C); 3],
                settings: MimoDatasetPsd {
                    scale: 1.0,
                    from_time: false,
                    block_size: 128,
                    filter: Default::default(),
                    time_window_seconds: None,
                },
            },
            direction: Direction::Inverse,
            floor: 1e-6,
        }));
        let evaluated = wait("evaluate", &runtime, |s| {
            s.revision > modeled.revision
                && s.mimo_result.as_ref().is_some_and(|r| r.verification.is_some())
        });
        let mut state = MimoViewState::default();
        state.observe_results(&evaluated);
        assert!(state.has_workspace_result(&evaluated));

        // Render result view, trigger preview, cursor, and detached plot window.
        let context = egui::Context::default();
        context.set_embed_viewports(false);
        let palette = Palette::of(false);
        let display = MimoDisplay { quantity: Quantity::Original, highpass: None };
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut render_result = |snap: &Snapshot, events| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(state.show_workspace_result(ui, snap, &runtime, palette, display, 460., true));
                });
                state.render_detached(ctx, palette, &mut None);
            })
        };
        render_result(&evaluated, vec![]);
        let previewed = wait("preview", &runtime, |s| s.mimo_plot.is_some());
        assert_eq!(previewed.mimo_plot.as_ref().unwrap().curves.len(), 6);
        let out = render_result(&previewed, vec![]);
        let open_pos = out.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "图窗" => Some(text.pos + text.galley.size() * 0.5),
            _ => None,
        }).expect("detached plot button");
        render_result(&previewed, vec![
            egui::Event::PointerMoved(open_pos),
            egui::Event::PointerButton { pos: open_pos, pressed: true, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
        ]);
        let detached_out = render_result(&previewed, vec![
            egui::Event::PointerButton { pos: open_pos, pressed: false, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
        ]);
        assert!(detached_out.viewport_output.keys().any(|&id| id != egui::ViewportId::ROOT));

        // Synthesize 3-axis time histories.
        let before_curves = previewed.workspace.curves.len();
        runtime.request(Request::Mimo(MimoRequest::Synthesize {
            group: MatrixGroup::Primary,
            sample_rate: 256.,
            count: 256,
            seed: 7,
        }));
        let synthesized = wait("synthesize", &runtime, |s| s.workspace.curves.len() == before_curves + 3);
        assert!(synthesized.workspace.curves[before_curves..].iter().all(|c| c.trace == TraceKind::Time));

        // Save project, delete original file, and reopen.
        let project = dir.join("three_axis_mimo.vnaproject");
        runtime.request(Request::SaveProject {
            path: project.clone(),
            display: Default::default(),
            modal_draft: None,
        });
        let _saved = wait("save", &runtime, |s| s.status == "分析工程已保存");
        std::fs::remove_file(&source).unwrap();

        let reopened_rt = Runtime::start(vna_ui::Product::Analysis);
        reopened_rt.request(Request::Load { path: project.clone() });
        let reopened = wait("reopen", &reopened_rt, |s| s.mimo_model.is_some() && s.mimo_result.is_some());
        assert_eq!(reopened.mimo_model.as_ref().unwrap().input_names.len(), 3);
        assert_eq!(reopened.mimo_result.as_ref().unwrap().spectrum.values[0].len(), 3);
        let context = egui::Context::default();
        let mut workspace = crate::workspace_view::WorkspaceViewState::default();
        let mut mimo = MimoViewState::default();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshot = reopened_rt.snapshot();
            assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
            mimo.observe_results(&snapshot);
            let _ = context.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    crate::workspace_view::render_workspace_page(
                        ui, &mut workspace, &snapshot, &reopened_rt, palette, &mut None,
                        &mut mimo, display, |_, _| {},
                    );
                });
            });
            if !snapshot.busy && snapshot.mimo_plot.as_ref().is_some_and(|plot| plot.curves.len() == 6) {
                break;
            }
            assert!(Instant::now() < deadline, "reopened MIMO PSD: {}", snapshot.status);
            std::thread::sleep(Duration::from_millis(10));
        }

        let _ = std::fs::remove_file(project);
        let _ = std::fs::remove_dir_all(dir);
    }
}
