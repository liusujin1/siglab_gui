use crate::{
    dialogs,
    plot,
    theme::{self, Palette},
};
use egui_plot::{Legend, Line, LineStyle, Plot, PlotPoints};
use std::sync::{Arc, Weak};
use vna_core::{
    coupling::{matches_psd_unit, Direction, Evaluation, MatrixGroup, Model},
    curves::Direction as TransferPath,
    mimo::EstimateOptions,
    traces::TraceKind,
    units, vc, Dataset,
};
use vna_ui::runtime::{MimoPsdSource, MimoRequest, MimoTarget, Request, Runtime, Snapshot};

const AXES: [&str; 3] = ["X", "Y", "Z"];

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
            Self::Psd => "工作区 PSD / VC 参考线",
            Self::Archived => "当前 VNA / HDF5 存档互谱",
        }
    }

    fn supports(self, direction: Direction, complete_phase: bool) -> bool {
        match self {
            Self::Time => complete_phase || direction == Direction::InverseIndependent,
            Self::Psd => direction != Direction::Inverse,
            Self::Archived => complete_phase && direction == Direction::Inverse,
        }
    }
}

struct ResultView {
    result: Option<Weak<Evaluation>>,
    group: MatrixGroup,
    axis: usize,
    log_power: bool,
    plotted: Option<(MatrixGroup, usize, bool)>,
    series: Vec<PsdSeries>,
}

struct PsdSeries {
    label: &'static str,
    segments: Vec<Vec<[f64; 2]>>,
    reference: bool,
}

impl Default for ResultView {
    fn default() -> Self {
        Self { result: None, group: MatrixGroup::Primary, axis: 0, log_power: true, plotted: None, series: Vec::new() }
    }
}

pub struct MimoViewState {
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
            dataset: None,
            model: None,
            model_source: ModelSource::Time,
            transfer_path: TransferPath::BaseToTop,
            input_count: 1,
            output_count: 1,
            inputs: [None; 3],
            outputs: [None; 3],
            title: "FRF 耦合模型".into(),
            input_units: Default::default(),
            output_units: Default::default(),
            frfs: [[None; 3]; 3],
            options: EstimateOptions::default(),
            direction: Direction::Forward,
            source: TargetSource::Time,
            time: [[None; 3]; 2],
            psd: [[None; 3]; 2],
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
    let current = choices.iter().find(|(key, _)| Some(*key) == *value);
    if current.is_none() {
        *value = None;
    }
    let width = (ui.available_width() - 10.).clamp(64., 260.);
    egui::ComboBox::from_id_source(id)
        .width(width)
        .selected_text(current.map_or("请选择", |(_, label)| label))
        .show_ui(ui, |ui| {
            ui.selectable_value(value, None, "请选择");
            for (key, label) in choices {
                ui.selectable_value(value, Some(*key), label);
            }
        });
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
    let (input_label, output_label) = match (state.model_source, state.transfer_path) {
        (ModelSource::Frf, TransferPath::TopToBase) => ("顶部", "基底"),
        _ => ("基底", "顶部"),
    };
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
            for (row, output) in AXES[..state.output_count].iter().enumerate() {
                for (column, input) in AXES[..state.input_count].iter().enumerate() {
                    ui.label(format!("{output_label} {output} ← {input_label} {input}"));
                    choose(
                        ui,
                        ("transfer", row, column),
                        &mut state.frfs[row][column],
                        &curves,
                    );
                }
            }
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

fn psd_choices(snapshot: &Snapshot, unit: &str) -> Vec<(MimoPsdSource, String)> {
    let mut choices: Vec<_> = snapshot.workspace.curves.iter()
        .filter(|curve| curve.trace == TraceKind::Psd && matches_psd_unit(&curve.unit, unit))
        .map(|curve| (MimoPsdSource::Workspace(curve.id), format!("{} [{}]", curve.name, curve.unit)))
        .collect();
    if units::motion(unit).is_some() {
        choices.extend(vc::LEVELS.map(|level| (MimoPsdSource::Vc(level), level.name().into())));
    }
    choices
}

fn ordered_psd(selection: &[Option<MimoPsdSource>]) -> Option<Vec<MimoPsdSource>> {
    let sources: Vec<_> = selection.iter().copied().collect::<Option<_>>()?;
    for (index, source) in sources.iter().enumerate() {
        if matches!(source, MimoPsdSource::Workspace(_)) && sources[..index].contains(source) {
            return None;
        }
    }
    Some(sources)
}

fn evaluation_form(
    ui: &mut egui::Ui,
    state: &mut MimoViewState,
    model: &Model,
    snapshot: &Snapshot,
    channels: &[(usize, String)],
) -> Option<MimoRequest> {
    let complete_phase = model.has_complete_phase();
    ui.strong(&model.title);
    ui.label(format!(
        "{} → {}",
        model.input_names.join(" / "),
        model.output_names.join(" / ")
    ));
    if !complete_phase {
        ui.label("模型含仅幅值 FRF，可做独立输入反推或使用 PSD / VC 正向预测");
        if state.direction == Direction::Inverse {
            state.direction = Direction::InverseIndependent;
        }
    }
    ui.horizontal_wrapped(|ui| {
        ui.radio_value(&mut state.direction, Direction::Forward, "正向预测");
        ui.add_enabled_ui(complete_phase, |ui| {
            ui.radio_value(&mut state.direction, Direction::Inverse, "完整相关矩阵反推");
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
        (&model.input_names, &model.input_units)
    } else {
        (&model.output_names, &model.output_units)
    };
    let archives = archived_choices(snapshot);
    let psd: Vec<_> = units.iter().map(|unit| psd_choices(snapshot, unit)).collect();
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
                ui.label("各轴需选择不同的工作区曲线");
            }
            MimoTarget::Psd(sources?)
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

fn render_result(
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
    render_result_plot(ui, &mut state.result_view, model, result, p);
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

fn result_series(result: &Evaluation, group: MatrixGroup, axis: usize, log_power: bool) -> Vec<PsdSeries> {
    use vna_core::mimo::MatrixSpectrum;
    let draw = |label, spectrum: &MatrixSpectrum, reference| {
        let power: Vec<_> = spectrum.values.iter().map(|bin| bin[axis][axis].re.max(0.)).collect();
        PsdSeries {
            label, reference, segments: plot::draw_segments(&spectrum.frequencies, &power, [true, log_power], 3000),
        }
    };
    match group {
        MatrixGroup::Primary => {
            let label = if result.verification.is_some() { "反推输入" } else { result_name(result) };
            vec![draw(label, &result.spectrum, false)]
        }
        MatrixGroup::Reconstructed => result.verification.as_ref().map_or_else(Vec::new, |verification| vec![
            draw("目标响应", &verification.target, true),
            draw("重建响应", &verification.reconstructed, false),
        ]),
    }
}

fn render_result_plot(ui: &mut egui::Ui, view: &mut ResultView, model: &Model, result: &Arc<Evaluation>, p: Palette) {
    if source_changed(&mut view.result, Some(result)) {
        view.plotted = None;
        if result.verification.is_none() { view.group = MatrixGroup::Primary; }
    }
    ui.horizontal_wrapped(|ui| {
        if result.verification.is_some() {
            ui.selectable_value(&mut view.group, MatrixGroup::Primary, "反推输入");
            ui.selectable_value(&mut view.group, MatrixGroup::Reconstructed, "响应校核");
        }
        let (names, _) = result.axes(model, view.group);
        view.axis = view.axis.min(names.len().saturating_sub(1));
        for (axis, name) in names.iter().enumerate() {
            ui.selectable_value(&mut view.axis, axis, name);
        }
        ui.checkbox(&mut view.log_power, "对数 PSD");
    });
    let (_, units) = result.axes(model, view.group);
    let key = (view.group, view.axis, view.log_power);
    let reset = view.plotted != Some(key);
    if reset {
        view.series = result_series(result, view.group, view.axis, view.log_power);
        view.plotted = Some(key);
    }
    let log_power = view.log_power;
    let mut graph = Plot::new("mimo-result-psd")
        .height(220.)
        .legend(Legend::default())
        .x_axis_label("频率 (Hz)")
        .y_axis_label(units::density(&units[view.axis]))
        .x_axis_formatter(|mark, _, _| plot::format_eng(10f64.powf(mark.value)))
        .y_axis_formatter(move |mark, _, _| plot::format_eng(if log_power { 10f64.powf(mark.value) } else { mark.value }))
        .label_formatter(move |name, value| {
            let power = if log_power { 10f64.powf(value.y) } else { value.y };
            format!("{name}\n{} Hz\n{}", plot::format_eng(10f64.powf(value.x)), plot::format_eng(power))
        });
    if reset { graph = graph.reset(); }
    graph.show(ui, |plot_ui| {
        for series in &view.series {
            for points in &series.segments {
                let line = Line::new(PlotPoints::new(points.clone())).name(series.label)
                    .color(if series.reference { p.warning } else { p.accent })
                    .width(1.8);
                plot_ui.line(if series.reference { line.style(LineStyle::Dashed { length: 7. }) } else { line });
            }
        }
    });
}

pub fn render(
    ui: &mut egui::Ui,
    state: &mut MimoViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
) {
    if source_changed(&mut state.dataset, snapshot.dataset.as_ref()) {
        state.inputs.fill(None);
        state.outputs.fill(None);
        state.time = [[None; 3]; 2];
        state.archived.fill(None);
    }
    if source_changed(&mut state.model, snapshot.mimo_model.as_ref()) {
        state.time = [[None; 3]; 2];
        state.psd = [[None; 3]; 2];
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
        egui::CollapsingHeader::new("建立模型")
            .default_open(snapshot.mimo_model.is_none())
            .show(ui, |ui| {
                let request = model_form(ui, state, &channels, snapshot);
                if ui
                    .add_enabled(request.is_some(), egui::Button::new("建立"))
                    .clicked()
                {
                    if let Some(request) = request {
                        runtime.request(Request::Mimo(request));
                    }
                }
            });
        if let Some(model) = &snapshot.mimo_model {
            ui.separator();
            theme::section_title(ui, "预测与反推", None, p);
            let request = evaluation_form(ui, state, model, snapshot, &channels);
            if ui
                .add_enabled(request.is_some(), egui::Button::new("执行耦合计算"))
                .clicked()
            {
                if let Some(request) = request {
                    runtime.request(Request::Mimo(request));
                }
            }
            if let Some(result) = &snapshot.mimo_result {
                render_result(ui, state, model, result, runtime, p);
            }
        }
    });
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
            (Inverse, true, &[Time, Archived][..]),
            (Inverse, false, &[][..]),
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
        assert!(psd_choices(&snapshot, "mm/s").iter().any(|(source, _)| *source == reference));
        assert!(psd_choices(&snapshot, "N").is_empty());
        assert_eq!(ordered_psd(&[Some(reference); 3]).unwrap().len(), 3);
        let curve = MimoPsdSource::Workspace(12);
        assert!(ordered_psd(&[Some(curve), Some(reference), Some(curve)]).is_none());
    }

    #[test]
    fn mimo_result_plot_uses_selected_axis_and_keeps_both_response_series() {
        use num_complex::Complex64;
        use vna_core::{coupling::InverseVerification, mimo::MatrixSpectrum};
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
        let response = result_series(&result, MatrixGroup::Reconstructed, 1, false);
        assert_eq!(response.len(), 2);
        assert!(response[0].reference && !response[1].reference);
        assert_eq!(response[0].segments[0][0][1], 4.);
        assert_eq!(response[1].segments[0][0][1], 6.);
        let inferred = result_series(&result, MatrixGroup::Primary, 1, false);
        assert_eq!(inferred[0].segments[0][0][1], 2.);

        let model = Model {
            format: "pythonvna-native-coupling".into(), version: 2, title: "Plot test".into(),
            input_names: vec!["X".into(), "Y".into()], output_names: vec!["X".into(), "Y".into()],
            input_units: vec!["V".into(); 2], output_units: vec!["V".into(); 2],
            source_analysis: None, options: EstimateOptions::default(), estimate: None,
            imported_transfer: Some(spectrum([1., 1.])), transfer_sources: vec!["test".into(); 4],
            magnitude_only: Vec::new(),
        };
        let result = Arc::new(result);
        let mut view = ResultView { group: MatrixGroup::Reconstructed, axis: 1, ..Default::default() };
        let context = egui::Context::default();
        let palette = Palette::of(false);
        let mut painted = Vec::new();
        for _ in 0..2 {
            painted = context.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(460., 360.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| render_result_plot(ui, &mut view, &model, &result, palette));
            }).shapes;
        }
        assert_eq!(view.plotted, Some((MatrixGroup::Reconstructed, 1, true)));
        let line_color = |color| painted.iter().any(|shape| match &shape.shape {
            egui::epaint::Shape::LineSegment { stroke, .. } => stroke.color == color,
            egui::epaint::Shape::Path(path) => path.stroke.color == color,
            _ => false,
        });
        assert!(line_color(palette.warning) && line_color(palette.accent));

        let runtime = Runtime::start(vna_ui::Product::Analysis);
        let mut state = MimoViewState { result_view: view, ..Default::default() };
        let output = context.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600., 650.))),
            ..Default::default()
        }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| render_result(ui, &mut state, &model, &result, &runtime, palette));
        });
        assert!(output.shapes.iter().any(|shape| match &shape.shape {
            egui::epaint::Shape::Text(text) => text.galley.job.text == "目标 PSD 半正定修正 1/2 个频点",
            _ => false,
        }));
    }
}
