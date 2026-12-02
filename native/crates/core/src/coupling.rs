use crate::{analysis::{AnalysisOptions,AnalysisResult}, curves::ComplexCurve, ground::{self, RealCurve}, units,
    mimo::{self,EstimateOptions,JointEstimate,MatrixSpectrum}, traces::TraceKind,
    workspace::{Command,CurveData,Provenance,Workspace,WorkspaceCurve}, Error,Result};
use serde::{Deserialize,Serialize};
use std::{collections::HashSet,sync::atomic::{AtomicBool,Ordering}};
#[path = "coupling_archive.rs"]
mod archive;
pub use archive::{evaluate_archived, Channel as ArchivedChannel};
#[path = "coupling_target.rs"]
mod target;
pub use target::{evaluate_target_pairs, pair_matrix, time_target_pairs, TargetPair};
pub(crate) use target::target_pairs_from_windows;

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Model {
    pub format:String,
    pub version:u32,
    pub title:String,
    pub input_names:Vec<String>,
    pub output_names:Vec<String>,
    pub input_units:Vec<String>,
    pub output_units:Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_analysis:Option<AnalysisOptions>,
    pub options:EstimateOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimate:Option<JointEstimate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imported_transfer:Option<MatrixSpectrum>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub transfer_sources:Vec<String>,
    /// Row-major flags for FRFs with magnitude only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub magnitude_only: Vec<bool>,
}
impl Model {
    pub fn transfer(&self) -> Result<&MatrixSpectrum> {
        match (self.version, &self.estimate, &self.imported_transfer) {
            (1, Some(estimate), None) => Ok(&estimate.transfer),
            (2 | 3, None, Some(transfer)) => Ok(transfer),
            _ => Err(Error::Invalid("耦合模型来源或版本无效".into())),
        }
    }

    pub fn has_complete_phase(&self) -> bool { self.magnitude_only.is_empty() }

    pub fn validate(&self)->Result<()> {
        let transfer = self.transfer()?;
        let (rows,columns)=transfer.dimensions()?;
        if self.format!="pythonvna-native-coupling"||rows>3||columns>3
            ||rows!=self.output_names.len()||columns!=self.input_names.len()
            ||rows!=self.output_units.len()||columns!=self.input_units.len()
            ||self.options.block_size<2||!self.options.overlap_percent.is_finite()
            ||!(0.0..100.0).contains(&self.options.overlap_percent)
            ||!self.options.regularization_floor.is_finite()||self.options.regularization_floor<0.0 {
            return Err(Error::Invalid("无效的耦合模型、通道或频率网格".into()));
        }
        if self.version == 3 {
            if self.magnitude_only.len() != rows * columns || !self.magnitude_only.iter().any(|value| *value)
                || transfer.values.iter().any(|matrix| matrix.iter().flatten().zip(&self.magnitude_only)
                    .any(|(value, &magnitude_only)| magnitude_only && (value.im != 0. || value.re < 0.))) {
                return Err(Error::Invalid("仅幅值传递矩阵的相位标记或幅值无效".into()));
            }
        } else if !self.has_complete_phase() {
            return Err(Error::Invalid("传递矩阵版本与相位标记不一致".into()));
        }
        if let Some(estimate) = &self.estimate {
            if estimate.input_psd.dimensions()? != (columns, columns)
                || estimate.output_psd.dimensions()? != (rows, rows)
                || estimate.input_psd.frequencies != transfer.frequencies
                || estimate.output_psd.frequencies != transfer.frequencies
                || estimate.block_size < 2 || estimate.segments == 0 {
                return Err(Error::Invalid("耦合模型的估计数据与传递矩阵不一致".into()));
            }
        } else if self.transfer_sources.len() != rows * columns || transfer.frequencies.len() < 2 {
            return Err(Error::Invalid("FRF 耦合模型缺少源曲线或有效频段".into()));
        }
        Ok(())
    }
}

fn selection<'a>(analysis: &'a AnalysisResult, channels: &[usize]) -> Result<Vec<&'a crate::analysis::AnalysisChannel>> {
    let mut unique=HashSet::new();
    if channels.is_empty()||channels.len()>3||channels.iter().any(|i|!unique.insert(*i)) {
        return Err(Error::Invalid("每组请选择 1 到 3 个不同通道".into()));
    }
    channels.iter().map(|&index| analysis.channels.get(index)
        .ok_or_else(|| Error::Invalid("通道超出当前数据范围".into()))).collect()
}

pub fn estimate(analysis:&AnalysisResult,inputs:&[usize],outputs:&[usize],options:&EstimateOptions,
    cancel:&AtomicBool,progress:&mut impl FnMut(usize,usize))->Result<Model> {
    estimate_with(analysis, inputs, outputs, options, |x, y| {
        let x: Vec<_> = x.iter().map(|channel| channel.time.clone()).collect();
        let y: Vec<_> = y.iter().map(|channel| channel.time.clone()).collect();
        mimo::estimate_joint(&x, &y, analysis.sample_rate, options, cancel, progress)
    })
}

pub fn estimate_recording(
    analysis: &AnalysisResult, dataset: &crate::Dataset, range: std::ops::Range<u64>,
    inputs: &[usize], outputs: &[usize], options: &EstimateOptions,
    read: impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>,
    cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
) -> Result<Model> {
    estimate_with(analysis, inputs, outputs, options, |_, _| {
        crate::analysis::recording_joint(dataset, &analysis.options, range, inputs, outputs,
            options, read, cancel, progress)
    })
}

fn estimate_with(
    analysis: &AnalysisResult, inputs: &[usize], outputs: &[usize], options: &EstimateOptions,
    compute: impl FnOnce(&[&crate::analysis::AnalysisChannel], &[&crate::analysis::AnalysisChannel]) -> Result<JointEstimate>,
) -> Result<Model> {
    if inputs.iter().any(|i|outputs.contains(i)) {return Err(Error::Invalid("输入和输出不能重复选择同一通道".into()));}
    let x = selection(analysis, inputs)?;
    let y = selection(analysis, outputs)?;
    let estimate = compute(&x, &y)?;
    let model=Model{format:"pythonvna-native-coupling".into(),version:1,title:analysis.title.clone(),
        input_names:x.iter().map(|channel| channel.name.clone()).collect(),
        output_names:y.iter().map(|channel| channel.name.clone()).collect(),
        input_units:x.iter().map(|channel| channel.unit.clone()).collect(),
        output_units:y.iter().map(|channel| channel.unit.clone()).collect(),
        source_analysis:Some(analysis.options.clone()),
        options:options.clone(),estimate:Some(estimate),imported_transfer:None,transfer_sources:vec![],magnitude_only:vec![]};
    model.validate()?;Ok(model)
}

pub fn from_transfer_curves(
    title: String, input_units: Vec<String>, output_units: Vec<String>, curves: &[&WorkspaceCurve],
    path: crate::curves::Direction, options: EstimateOptions, cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
) -> Result<Model> {
    let inputs = input_units.len();
    let outputs = output_units.len();
    if !(1..=3).contains(&inputs) || !(1..=3).contains(&outputs) || curves.len() != inputs * outputs
        || input_units.iter().chain(&output_units).any(|unit| unit.trim().is_empty()) {
        return Err(Error::Invalid("请选择完整 FRF 矩阵，并填写各轴物理单位".into()));
    }
    let mut sources = Vec::new();
    let mut magnitude_only = Vec::new();
    let mut grid = Vec::new();
    let mut data = Vec::new();
    for (index, curve) in curves.iter().enumerate() {
        let expected = format!("{}/{}", output_units[index / inputs], input_units[index % inputs]);
        if curve.trace != TraceKind::Frf || !same_unit(&curve.unit, &expected) {
            return Err(Error::Invalid(format!("{} 必须是 FRF，单位需要为 {}", curve.name, expected)));
        }
        curve.data.validate()?;
        let magnitude = !curve.has_transfer_phase();
        let transfer = match &curve.data {
            CurveData::Real { x, y } => {
                let first = x.partition_point(|&frequency| frequency <= 0.);
                let values = y[first..].iter().map(|&value| {
                    value.map(num_complex::Complex64::from)
                        .ok_or_else(|| Error::Invalid("传递率频段内有缺失的幅值".into()))
                }).collect::<Result<Vec<_>>>()?;
                ComplexCurve { x: x[first..].to_vec(), y: values }
            }
            CurveData::Complex { .. } => curve.data.as_transfer()?,
        };
        transfer.validate()?;
        if magnitude && transfer.y.iter().any(|value| value.im != 0. || value.re < 0.) {
            return Err(Error::Invalid(format!("{} 的仅幅值 FRF 必须是非负线性幅值", curve.name)));
        }
        grid = if grid.is_empty() { transfer.x.clone() } else { common_grid(&grid, &transfer.x)? };
        sources.push(curve.name.clone());
        magnitude_only.push(magnitude);
        data.push(transfer);
    }
    check_grid_size(&grid)?;
    let mut values = Vec::with_capacity(grid.len());
    for (index, &frequency) in grid.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消耦合计算".into()));
        }
        values.push(data.chunks_exact(inputs).map(|row| row.iter().map(|curve| {
            let (left, right, fraction) = bracket(&curve.x, frequency);
            curve.y[left] * (1. - fraction) + curve.y[right] * fraction
        }).collect()).collect());
        if index % 16 == 0 || index + 1 == grid.len() { progress(index + 1, grid.len()); }
    }
    let axes = ["X", "Y", "Z"];
    let (input_label, output_label) = match path {
        crate::curves::Direction::BaseToTop => ("基底", "顶部"),
        crate::curves::Direction::TopToBase => ("顶部", "基底"),
    };
    if !magnitude_only.iter().any(|value| *value) { magnitude_only.clear(); }
    let model = Model {
        format: "pythonvna-native-coupling".into(), version: if magnitude_only.is_empty() { 2 } else { 3 }, title,
        input_names: axes[..inputs].iter().map(|axis| format!("{input_label} {axis}")).collect(),
        output_names: axes[..outputs].iter().map(|axis| format!("{output_label} {axis}")).collect(),
        input_units, output_units, source_analysis: None, options, estimate: None,
        imported_transfer: Some(MatrixSpectrum { frequencies: grid, values }), transfer_sources: sources, magnitude_only,
    };
    model.validate()?;
    Ok(model)
}

fn same_unit(a: &str, b: &str) -> bool {
    let normalize = |unit: &str| unit.replace('²', "^2").replace(' ', "");
    normalize(a) == normalize(b)
}

pub fn matches_psd_unit(density: &str, axis_unit: &str) -> bool {
    same_unit(density, &units::density(axis_unit))
}

fn check_grid_size(grid: &[f64]) -> Result<()> {
    if grid.len() > 262_144 {
        return Err(Error::Invalid("共同频点超过 262144 个，请先裁剪曲线频段".into()));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction { Forward,Inverse,InverseIndependent }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatrixGroup { Primary, Reconstructed }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InverseVerification {
    pub target: MatrixSpectrum,
    pub reconstructed: MatrixSpectrum,
    pub regularization_floor: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_psd_adjusted_bins: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evaluation {
    #[serde(flatten)]
    pub spectrum: MatrixSpectrum,
    /// A measured output from model estimation has no solve direction.
    pub direction: Option<Direction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<InverseVerification>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_channels: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub psd_sources: Vec<String>,
}

impl Evaluation {
    pub fn measured_output(spectrum: MatrixSpectrum) -> Self {
        Self { spectrum, direction: None, verification: None, archived_channels: None, psd_sources: Vec::new() }
    }

    pub fn matrix(&self, group: MatrixGroup) -> Option<&MatrixSpectrum> {
        match group {
            MatrixGroup::Primary => Some(&self.spectrum),
            MatrixGroup::Reconstructed => self.verification.as_ref().map(|value| &value.reconstructed),
        }
    }

    pub fn can_synthesize(&self, model: &Model, group: MatrixGroup) -> bool {
        self.matrix(group).is_some() && (model.has_complete_phase()
            || (group == MatrixGroup::Primary && self.direction == Some(Direction::InverseIndependent)))
    }

    pub fn axes<'a>(&self, model: &'a Model, group: MatrixGroup) -> (&'a [String], &'a [String]) {
        if group == MatrixGroup::Primary && self.verification.is_some() {
            (&model.input_names, &model.input_units)
        } else {
            (&model.output_names, &model.output_units)
        }
    }

    pub fn validate(&self, model: &Model) -> Result<()> {
        let inverse = matches!(self.direction, Some(Direction::Inverse | Direction::InverseIndependent));
        let transfer = model.transfer()?;
        let axis = &self.spectrum.frequencies;
        let (_, units) = self.axes(model, MatrixGroup::Primary);
        if inverse != self.verification.is_some() || self.spectrum.dimensions()? != (units.len(), units.len())
            || axis.first() < transfer.frequencies.first() || axis.last() > transfer.frequencies.last()
            || (self.direction.is_none() && model.estimate.is_none()) {
            return Err(Error::Invalid("耦合结果与模型的频段或通道不一致".into()));
        }
        check_grid_size(axis)?;
        if let Some(channels) = &self.archived_channels {
            if self.direction.is_none() || channels.len() != if self.direction == Some(Direction::Forward) {
                model.input_names.len()
            } else { model.output_names.len() } || channels.iter().any(String::is_empty) {
                return Err(Error::Invalid("存档互谱的通道标记无效".into()));
            }
        }
        if !self.psd_sources.is_empty() {
            let count = if self.direction == Some(Direction::Forward) { model.input_names.len() } else { model.output_names.len() };
            if self.direction.is_none()
                || self.psd_sources.len() != count || self.archived_channels.is_some()
                || self.psd_sources.iter().any(|name| name.trim().is_empty() || name.len() > 4096) {
                return Err(Error::Invalid("工作区 PSD 或 VC 参考线的轴标记无效".into()));
            }
        }
        if !model.has_complete_phase() && (matches!(self.direction, None | Some(Direction::Inverse))
            || !self.spectrum.is_diagonal()) {
            return Err(Error::Invalid("仅幅值模型只支持独立 PSD 结果".into()));
        }
        if let Some(verification) = &self.verification {
            let size = model.output_names.len();
            for matrix in [&verification.target, &verification.reconstructed] {
                if matrix.dimensions()? != (size, size) || &matrix.frequencies != axis {
                    return Err(Error::Invalid("MIMO 校核矩阵与反推结果不一致".into()));
                }
            }
            if !verification.regularization_floor.is_finite() || verification.regularization_floor < 0. {
                return Err(Error::Invalid("MIMO 校核正则化无效".into()));
            }
            if verification.target_psd_adjusted_bins.is_some_and(|count| {
                self.direction != Some(Direction::Inverse) || count > axis.len()
            }) {
                return Err(Error::Invalid("MIMO 目标 PSD 修正频点数无效".into()));
            }
            if !model.has_complete_phase() && (!verification.target.is_diagonal() || !verification.reconstructed.is_diagonal()) {
                return Err(Error::Invalid("仅幅值模型的校核结果必须是独立 PSD".into()));
            }
        }
        Ok(())
    }
}

fn common_grid(first: &[f64], second: &[f64]) -> Result<Vec<f64>> {
    if first.len() < 2 || second.len() < 2 {
        return Err(Error::Invalid("模型与目标至少各需两个频点".into()));
    }
    let low = first[0].max(second[0]);
    let high = first[first.len() - 1].min(second[second.len() - 1]);
    if low >= high {
        return Err(Error::Invalid("模型与目标没有共同覆盖的频段".into()));
    }
    let mut grid: Vec<_> = first.iter().chain(second).copied()
        .filter(|frequency| (low..=high).contains(frequency)).collect();
    grid.sort_unstable_by(f64::total_cmp);
    grid.dedup();
    Ok(grid)
}

fn matrix_at(spectrum: &MatrixSpectrum, frequency: f64) -> Vec<Vec<num_complex::Complex64>> {
    let (lower, upper, fraction) = bracket(&spectrum.frequencies, frequency);
    if lower == upper {
        return spectrum.values[lower].clone();
    }
    // Cartesian interpolation keeps cross-PSD matrices as convex combinations.
    spectrum.values[lower].iter().zip(&spectrum.values[upper]).map(|(a, b)| {
        a.iter().zip(b).map(|(&a, &b)| a * (1. - fraction) + b * fraction).collect()
    }).collect()
}

fn bracket(axis: &[f64], frequency: f64) -> (usize, usize, f64) {
    let upper = axis.partition_point(|value| *value < frequency);
    if axis[upper] == frequency {
        return (upper, upper, 0.);
    }
    let lower = upper - 1;
    (lower, upper, (frequency - axis[lower]) / (axis[upper] - axis[lower]))
}

pub fn evaluate(model:&Model,analysis:&AnalysisResult,channels:&[usize],direction:Direction,floor:f64,
    cancel:&AtomicBool,progress:&mut impl FnMut(usize,usize))->Result<Evaluation> {
    evaluate_with(model, analysis, channels, direction, floor, cancel, progress, |selected, options, progress| {
        let signals: Vec<_> = selected.iter().map(|channel| channel.time.clone()).collect();
        Ok(mimo::estimate_joint(&signals, &signals, analysis.sample_rate, options, cancel, progress)?.input_psd)
    })
}

pub fn evaluate_recording(
    model: &Model, analysis: &AnalysisResult, dataset: &crate::Dataset, range: std::ops::Range<u64>,
    channels: &[usize], direction: Direction, floor: f64,
    read: impl FnMut(u64, usize) -> Result<Vec<Vec<f64>>>,
    cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
) -> Result<Evaluation> {
    evaluate_with(model, analysis, channels, direction, floor, cancel, progress, |_, options, progress| {
        Ok(crate::analysis::recording_joint(dataset, &analysis.options, range, channels, channels,
            options, read, cancel, progress)?.input_psd)
    })
}

fn evaluate_with<P: FnMut(usize, usize)>(
    model: &Model, analysis: &AnalysisResult, channels: &[usize], direction: Direction, floor: f64,
    cancel: &AtomicBool, progress: &mut P,
    compute: impl FnOnce(&[&crate::analysis::AnalysisChannel], &EstimateOptions, &mut P) -> Result<MatrixSpectrum>,
) -> Result<Evaluation> {
    model.validate()?;
    if !model.has_complete_phase() && direction != Direction::InverseIndependent {
        return Err(Error::Invalid("仅幅值模型缺少相位，仅支持独立 PSD 反推或工作区 PSD 正向预测".into()));
    }
    if !floor.is_finite()||floor<0.0 {return Err(Error::Invalid("正则化必须为非负有限数值".into()));}
    let selected = selection(analysis, channels)?;
    let expected=if direction==Direction::Forward{&model.input_units}else{&model.output_units};
    if !selected.iter().map(|channel| &channel.unit).eq(expected) {
        return Err(Error::Invalid("目标通道数量或物理单位与模型不符，请检查通道顺序及处理参数".into()));
    }
    let options=EstimateOptions{block_size:model.estimate.as_ref().map_or(
        model.options.block_size, |estimate| estimate.block_size),..model.options.clone()};
    let spectra = compute(&selected, &options, progress)?;
    let transfer=model.transfer()?;
    let grid = common_grid(&transfer.frequencies, &spectra.frequencies)?;
    solve(transfer, grid, |f| Ok(matrix_at(&spectra, f)), direction, floor, model.has_complete_phase(), cancel, progress)
}

#[derive(Clone, Copy)]
pub enum PsdInput<'a> {
    Curve(&'a WorkspaceCurve),
    DatasetCurve(&'a WorkspaceCurve),
    Vc(crate::vc::Level),
}

pub fn evaluate_psd(
    model: &Model, sources: &[PsdInput<'_>], direction: Direction, floor: f64,
    cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
) -> Result<Evaluation> {
    use std::borrow::Cow;
    use num_complex::Complex64;
    model.validate()?;
    if direction == Direction::Inverse {
        return Err(Error::Invalid("完整矩阵反推需要时域通道的互谱".into()));
    }
    if !floor.is_finite() || floor < 0. {
        return Err(Error::Invalid("正则化必须为非负有限数值".into()));
    }
    let units = if direction == Direction::Forward { &model.input_units } else { &model.output_units };
    let mut selected = HashSet::new();
    if sources.len() != units.len() || sources.iter().any(|source| match source {
        PsdInput::Curve(curve) => !selected.insert(curve.id),
        PsdInput::DatasetCurve(_) | PsdInput::Vc(_) => false,
    }) {
        return Err(Error::Invalid("请选择与模型轴顺序对应且互不重复的 PSD 曲线".into()));
    }
    let transfer = model.transfer()?;
    let mut grid = transfer.frequencies.clone();
    let mut inputs = Vec::with_capacity(sources.len());
    for (source, unit) in sources.iter().zip(units) {
        let (axis, values, name) = match source {
            PsdInput::Curve(curve) | PsdInput::DatasetCurve(curve) => {
                let expected_unit = crate::units::density(unit);
                let CurveData::Real { x, y } = &curve.data else {
                    return Err(Error::Invalid("工作区目标必须为实数 PSD".into()));
                };
                if curve.trace != TraceKind::Psd || !matches_psd_unit(&curve.unit, unit) {
                    return Err(Error::Invalid(format!("{} 的谱类型或单位不符，需要 {}", curve.name, expected_unit)));
                }
                curve.data.validate()?;
                let first = x.partition_point(|&value| value <= 0.);
                (Cow::Borrowed(&x[first..]), Cow::Borrowed(&y[first..]), curve.name.as_str())
            }
            PsdInput::Vc(level) => {
                let Some((order, scale)) = crate::units::motion(unit) else {
                    return Err(Error::Invalid(format!("{} 需要振动单位，当前模型轴单位为 {unit}", level.name())));
                };
                let curve = level.acceleration_on_grid(&transfer.frequencies)?;
                let values: Vec<_> = curve.x.iter().zip(curve.y).map(|(&frequency, acceleration)| {
                    let gain = (2. * std::f64::consts::PI * frequency).powi(order - 2) / scale;
                    Some(acceleration * gain * gain)
                }).collect();
                (Cow::Owned(curve.x), Cow::Owned(values), level.name())
            }
        };
        grid = common_grid(&grid, &axis)?;
        inputs.push((axis, values, name));
    }
    check_grid_size(&grid)?;
    let size = inputs.len();
    let mut result = solve(transfer, grid, |f| {
        let mut matrix = vec![vec![Complex64::default(); size]; size];
        for (index, (axis, values, name)) in inputs.iter().enumerate() {
            let (lower, upper, fraction) = bracket(axis, f);
            match (values[lower], values[upper]) {
                (Some(left), Some(right)) if left >= 0. && right >= 0. => {
                    matrix[index][index].re = left * (1. - fraction) + right * fraction;
                }
                _ => return Err(Error::Invalid(format!("{name} 在 {f:.4} Hz 附近有缺口或负 PSD"))),
            }
        }
        Ok(matrix)
    }, direction, floor, model.has_complete_phase(), cancel, progress)?;
    result.psd_sources = inputs.iter().map(|(_, _, name)| (*name).to_owned()).collect();
    Ok(result)
}

fn solve(
    transfer: &MatrixSpectrum, grid: Vec<f64>,
    mut spectral_matrix: impl FnMut(f64) -> Result<Vec<Vec<num_complex::Complex64>>>,
    direction: Direction, floor: f64, has_phase: bool, cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
) -> Result<Evaluation> {
    check_grid_size(&grid)?;
    let mut primary = Vec::with_capacity(grid.len());
    let mut target = Vec::new();
    let mut reconstructed = Vec::new();
    let mut target_psd_adjusted_bins = 0;
    for (index, &frequency) in grid.iter().enumerate() {
        if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消耦合计算".into()));}
        let h = MatrixSpectrum { frequencies: vec![frequency], values: vec![matrix_at(transfer, frequency)] };
        let mut target_bin = spectral_matrix(frequency)?;
        if !has_phase {
            for (row, values) in target_bin.iter_mut().enumerate() {
                for (column, value) in values.iter_mut().enumerate() {
                    if row != column { *value = Default::default(); }
                }
            }
        }
        let diagonal = |matrix: &[Vec<num_complex::Complex64>]| matrix.iter().enumerate()
            .map(|(index, row)| row[index].re).collect::<Vec<_>>();
        let s = MatrixSpectrum { frequencies: vec![frequency], values: vec![target_bin] };
        let output = match direction {
            Direction::Forward => if has_phase { mimo::predict(&h, &s)? } else {
                mimo::predict_independent_power(&h, &[diagonal(&s.values[0])])?
            },
            Direction::Inverse => {
                let (inferred, adjusted) = mimo::invert_with_target_projection(&h, &s, floor)?;
                target_psd_adjusted_bins += adjusted;
                reconstructed.extend(mimo::predict(&h, &inferred)?.values);
                inferred
            }
            Direction::InverseIndependent=>{
                let inferred = mimo::infer_independent_power(&h, &[diagonal(&s.values[0])], floor)?;
                let input = mimo::diagonal(&h.frequencies, &inferred)?;
                let response = if has_phase { mimo::predict(&h, &input)? } else {
                    mimo::predict_independent_power(&h, &inferred)?
                };
                reconstructed.extend(response.values);
                input
            }
        };
        primary.extend(output.values);
        if direction != Direction::Forward { target.extend(s.values); }
        if index % 16 == 0 || index + 1 == grid.len() {
            progress(index + 1, grid.len());
        }
    }
    let verification = if direction == Direction::Forward { None } else {
        Some(InverseVerification {
            target: MatrixSpectrum { frequencies: grid.clone(), values: target },
            reconstructed: MatrixSpectrum { frequencies: grid.clone(), values: reconstructed },
            regularization_floor: floor,
            target_psd_adjusted_bins: (direction == Direction::Inverse).then_some(target_psd_adjusted_bins),
        })
    };
    Ok(Evaluation { spectrum: MatrixSpectrum { frequencies: grid, values: primary },
        direction: Some(direction), verification, archived_channels: None, psd_sources: Vec::new() })
}

pub fn transfer_curves(model:&Model,workspace:&mut Workspace)->Result<Vec<u64>> {
    model.validate()?;
    let transfer = model.transfer()?;
    let mut candidate=workspace.clone();let mut ids=vec![];
    for (row,output) in model.output_names.iter().enumerate() {
        for (column,input) in model.input_names.iter().enumerate() {
            let mut curve=WorkspaceCurve{id:0,name:format!("{} · {} ← {}",model.title,output,input),trace:TraceKind::Frf,
                unit:format!("{}/{}",model.output_units[row],model.input_units[column]),
                data:CurveData::complex(ComplexCurve{x:transfer.frequencies.clone(),
                    y:transfer.values.iter().map(|matrix|matrix[row][column]).collect()}),
                provenance:Provenance{description:"MIMO 传递矩阵".into(),source_files:vec![model.title.clone()],
                    parent_ids:vec![],analysis_options:model.source_analysis.clone(),metadata:Default::default()},nonpositive_clipped:false};
            if model.magnitude_only.get(row * model.input_names.len() + column) == Some(&true) {
                curve.provenance.metadata.insert("frf_encoding".into(), "magnitude_only_db".into());
            }
            ids.push(candidate.execute(Command::Add{curve})?.unwrap());
        }
    }
    *workspace=candidate;Ok(ids)
}

pub fn evaluation_curves(model: &Model, result: &Evaluation, parent_ids: &[u64], cancel: &AtomicBool) -> Result<Vec<WorkspaceCurve>> {
    result.validate(model)?;
    let (names, units) = result.axes(model, MatrixGroup::Primary);
    let mut curves = Vec::new();
    if let Some(verification) = &result.verification {
        let (output_names, output_units) = result.axes(model, MatrixGroup::Reconstructed);
        for (title, group, spectrum, names, units) in [
            ("MIMO 反推输入", "inferred_input", &result.spectrum, names, units),
            ("MIMO 目标响应", "target_response", &verification.target, output_names, output_units),
            ("MIMO 重建响应", "reconstructed_response", &verification.reconstructed, output_names, output_units),
        ] {
            append_curves(&mut curves, spectrum, (names, units), (title, group), parent_ids, true, cancel)?;
        }
    } else {
        append_curves(&mut curves, &result.spectrum, (names, units),
            ("MIMO 正向", "predicted_response"), parent_ids, false, cancel)?;
    }
    if !result.psd_sources.is_empty() {
        let sources = serde_json::json!(result.psd_sources);
        for curve in &mut curves {
            curve.provenance.metadata.insert("mimo_psd_sources".into(), sources.clone());
        }
    }
    Ok(curves)
}

fn append_curves(
    curves: &mut Vec<WorkspaceCurve>, spectrum: &MatrixSpectrum, (names, units): (&[String], &[String]),
    (title, group): (&str, &str), parent_ids: &[u64], diagnostics: bool, cancel: &AtomicBool,
) -> Result<()> {
    let frequencies = &spectrum.frequencies;
    for (axis, (name, unit)) in names.iter().zip(units).enumerate() {
        if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("已取消耦合计算".into())); }
        let power: Vec<_> = spectrum.values.iter().map(|matrix| matrix[axis][axis].re.max(0.)).collect();
        let mut append = |label, trace, unit, data| curves.push(WorkspaceCurve {
            id: 0, name: format!("{title} {label} · {name}"), trace, unit,
            data: CurveData::real(data), nonpositive_clipped: false,
            provenance: Provenance { description: title.into(), parent_ids: parent_ids.to_vec(),
                metadata: [("mimo_group".into(), group.into()), ("mimo_axis_index".into(), axis.into())].into(),
                ..Default::default() },
        });
        if diagnostics {
            let cumulative = ground::cumulative(frequencies, &power);
            if !cumulative.x.is_empty() { append("累积谱", TraceKind::Cumulative, unit.clone(), cumulative); }
            let physical = units::physical(unit);
            if matches!(physical.kind, units::Kind::Motion(_)) && frequencies.len() > 1 {
                let si: Vec<_> = power.iter().map(|value| value * physical.scale.powi(2)).collect();
                let acceleration = units::acceleration_psd(&physical, frequencies, &si);
                let octave = ground::third_octave_velocity(frequencies, &acceleration, crate::workspace::median_spacing(frequencies));
                if !octave.x.is_empty() { append("1/3 倍频程", TraceKind::ThirdOctave, "um/s".into(), octave); }
            }
        }
        append("PSD", TraceKind::Psd, units::density(unit), RealCurve { x: frequencies.clone(), y: power });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{analysis,Dataset};
    fn dataset()->Dataset {
        let mut seed=23u32;
        let mut noise=||{seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);seed as f64/u32::MAX as f64-0.5};
        let x:Vec<_>=(0..8192).map(|_|noise()).collect();
        let z:Vec<_>=(0..8192).map(|_|noise()).collect();
        let y=x.iter().zip(&z).map(|(x,z)|2.*x-3.*z).collect();
        Dataset{title:"coupled".into(),sample_rate:1024.,channel_names:vec!["X".into(),"Z".into(),"Y".into()],
            values:vec![x,z,y],units:vec!["V".into();3],metadata:Default::default()}
    }
    #[test]
    fn calibrated_joint_forward_model_roundtrips_and_publishes_complex_curves() {
        let analysis=analysis::analyze(&dataset(),&AnalysisOptions{block_size:256,..Default::default()}).unwrap();
        let cancel=AtomicBool::new(false);
        let model=estimate(&analysis,&[0,1],&[2],&EstimateOptions{block_size:256,overlap_percent:50.,
            regularization_floor:0.},&cancel,&mut|_,_|{}).unwrap();
        let predicted=evaluate(&model,&analysis,&[0,1],Direction::Forward,0.,&cancel,&mut|_,_|{}).unwrap();
        for (predicted,measured) in predicted.spectrum.values.iter().zip(&model.estimate.as_ref().unwrap().output_psd.values) {
            assert!((predicted[0][0]-measured[0][0]).norm()<1e-10);
        }
        let restored:Model=serde_json::from_str(&serde_json::to_string(&model).unwrap()).unwrap();
        restored.validate().unwrap();
        let mut workspace=Workspace::default();
        let ids=transfer_curves(&restored,&mut workspace).unwrap();
        assert_eq!(ids.len(),2);
        assert!((workspace.curve(ids[1]).unwrap().data.as_complex().unwrap().y[5].re+3.).abs()<1e-10);
        workspace.add_curves(evaluation_curves(&model, &predicted, &[], &cancel).unwrap()).unwrap();
        assert_eq!(workspace.document.curves.len(),3);
    }
    #[test]
    fn different_sample_rates_share_only_the_overlapping_band() {
        let options = EstimateOptions { block_size: 256, overlap_percent: 50., regularization_floor: 0. };
        let source = dataset();
        let analysis = analysis::analyze(&source, &Default::default()).unwrap();
        let cancel = AtomicBool::new(false);
        let model = estimate(&analysis, &[0, 1], &[2], &options, &cancel, &mut |_, _| {}).unwrap();
        let target = analysis::analyze(&Dataset { sample_rate: 768., ..source }, &Default::default()).unwrap();
        let predicted = evaluate(&model, &target, &[0, 1], Direction::Forward, 0., &cancel, &mut |_, _| {}).unwrap();
        let measured = estimate(&target, &[0, 1], &[2], &options, &cancel, &mut |_, _| {}).unwrap();
        assert_eq!(&predicted.spectrum.frequencies[..4], &[4., 6., 8., 9.]);
        assert_eq!(predicted.spectrum.frequencies.last(), Some(&384.));
        for (&frequency, matrix) in predicted.spectrum.frequencies.iter().zip(&predicted.spectrum.values) {
            let expected = matrix_at(&measured.estimate.as_ref().unwrap().output_psd, frequency);
            assert!((matrix[0][0] - expected[0][0]).norm() < 1e-10);
        }
    }
    #[test]
    fn common_grid_rejects_touching_bands_and_interpolates_complex_entries() {
        use num_complex::Complex64;
        assert!(common_grid(&[1., 2.], &[2., 4.]).is_err());
        assert_eq!(common_grid(&[1., 3., 5.], &[2., 3., 4.]).unwrap(), [2., 3., 4.]);
        let spectrum = MatrixSpectrum {
            frequencies: vec![1., 3.],
            values: vec![vec![vec![Complex64::new(1., 3.)]], vec![vec![Complex64::new(-1., -1.)]]],
        };
        assert_eq!(matrix_at(&spectrum, 2.)[0][0], Complex64::new(0., 1.));
        assert_eq!(matrix_at(&spectrum, 3.), spectrum.values[1]);
    }
    #[test]
    fn assembled_frf_preserves_complex_phase_and_supports_psd_only_inversion() {
        use num_complex::Complex64;
        let frf = WorkspaceCurve {
            id: 1, name: "measured".into(), unit: "m/s^2/N".into(), trace: TraceKind::Frf,
            data: CurveData::Complex { x: vec![1., 3.],
                y: vec![Some(Complex64::new(2., 0.)), Some(Complex64::new(0., 2.))] },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let mut psd = WorkspaceCurve {
            id: 2, name: "target".into(), unit: "(m/s²)²/Hz".into(), trace: TraceKind::Psd,
            data: CurveData::Real { x: vec![2., 3., 4.], y: vec![Some(8.); 3] },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let cancel = AtomicBool::new(false);
        let build = |curve: &WorkspaceCurve| from_transfer_curves("model".into(), vec!["N".into()], vec!["m/s^2".into()],
            &[curve], crate::curves::Direction::BaseToTop, Default::default(), &cancel, &mut |_, _| {});
        let model = build(&frf).unwrap();
        assert!(model.estimate.is_none());
        let inverse = evaluate_psd(&model, &[PsdInput::Curve(&psd)], Direction::InverseIndependent, 0., &cancel, &mut |_, _| {}).unwrap();
        assert_eq!(inverse.spectrum.frequencies, [2., 3.]);
        assert!((inverse.spectrum.values[0][0][0].re - 4.).abs() < 1e-10);
        assert!((inverse.spectrum.values[1][0][0].re - 2.).abs() < 1e-10);
        let verification = inverse.verification.unwrap();
        assert!(verification.reconstructed.values.iter().all(|bin| (bin[0][0].re - 8.).abs() < 1e-10));
        if let CurveData::Real { y, .. } = &mut psd.data { y[1] = None; }
        assert!(evaluate_psd(&model, &[PsdInput::Curve(&psd)], Direction::InverseIndependent, 0., &cancel, &mut |_, _| {}).is_err());
        let wrong_unit = WorkspaceCurve { unit: "V/N".into(), ..frf };
        assert!(build(&wrong_unit).is_err());
    }

    #[test]
    fn regularized_inverse_shows_reconstruction_error_and_unit_aware_diagnostics() {
        use num_complex::Complex64;
        let frequencies: Vec<_> = (8..=128).map(f64::from).collect();
        let frf = WorkspaceCurve {
            id: 1, name: "measured".into(), unit: "g/N".into(), trace: TraceKind::Frf,
            data: CurveData::Complex { x: vec![8., 128.], y: vec![Some(Complex64::new(0., 2.)); 2] },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let target = WorkspaceCurve {
            id: 2, name: "target".into(), unit: "g²/Hz".into(), trace: TraceKind::Psd,
            data: CurveData::Real { y: vec![Some(10.); frequencies.len()], x: frequencies.clone() },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let cancel = AtomicBool::new(false);
        let model = from_transfer_curves("model".into(), vec!["N".into()], vec!["g".into()],
            &[&frf], crate::curves::Direction::BaseToTop, Default::default(), &cancel, &mut |_, _| {}).unwrap();
        let computed = evaluate_psd(&model, &[PsdInput::Curve(&target)], Direction::InverseIndependent, 2., &cancel, &mut |_, _| {}).unwrap();
        let verify = computed.verification.as_ref().unwrap();
        assert!((computed.spectrum.values[0][0][0].re - 2.).abs() < 1e-10);
        assert!((verify.reconstructed.values[0][0][0].re - 8.).abs() < 1e-10);
        assert_eq!(verify.target.values[0][0][0].re, 10.);
        let curves = evaluation_curves(&model, &computed, &[2], &cancel).unwrap();
        let response = |trace| curves.iter().find(|curve| curve.trace == trace &&
            curve.provenance.metadata["mimo_group"] == "reconstructed_response").unwrap();
        let cumulative = response(TraceKind::Cumulative);
        assert_eq!(cumulative.unit, "g");
        assert!((cumulative.data.as_real().unwrap().y.last().unwrap() - 3. * (8_f64 * 120.).sqrt()).abs() < 1e-10);
        let octave = response(TraceKind::ThirdOctave);
        assert_eq!(octave.unit, "um/s");
        let bands = ground::third_octave_bands(8., 128.);
        let center_index = bands.centers.iter().position(|&center| center == 16.).unwrap();
        let expected_band = frequencies.iter().copied().filter(|frequency|
            (bands.lower[center_index]..=bands.upper[center_index]).contains(frequency))
            .map(|frequency| 8. * (units::STANDARD_GRAVITY_M_S2 / (2. * std::f64::consts::PI * frequency)).powi(2))
            .sum::<f64>().sqrt() * 1e6;
        let octave_data = octave.data.as_real().unwrap();
        let index = octave_data.x.iter().position(|&center| center == 16.).unwrap();
        assert!((octave_data.y[index] - expected_band).abs() < 1e-8);
        assert_eq!(curves.iter().filter(|curve| curve.trace == TraceKind::ThirdOctave).count(), 2);
    }

    #[test]
    fn wrong_channels_units_and_cancel_cannot_produce_success() {
        let analysis=analysis::analyze(&dataset(),&Default::default()).unwrap();
        let cancel=AtomicBool::new(false);
        assert!(estimate(&analysis,&[0,0],&[2],&Default::default(),&cancel,&mut|_,_|{}).is_err());
        assert!(estimate(&analysis,&[0],&[0],&Default::default(),&cancel,&mut|_,_|{}).is_err());
        let model=estimate(&analysis,&[0],&[2],&Default::default(),&cancel,&mut|_,_|{}).unwrap();
        let mut incompatible=analysis.clone();incompatible.channels[0].unit="N".into();
        assert!(evaluate(&model,&incompatible,&[0],Direction::Forward,0.,&cancel,&mut|_,_|{}).is_err());
        cancel.store(true,Ordering::Relaxed);
        assert!(evaluate(&model,&analysis,&[0],Direction::Forward,0.,&cancel,&mut|_,_|{}).is_err());
    }
}
