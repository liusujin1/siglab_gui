use crate::{format_error,session};
use serde::{Deserialize,Serialize};
use std::{fs::{self, File},io::{BufRead,BufReader,Write},path::{Path, PathBuf}};
use vna_core::{curves::{DerivationOptions, DerivationScalar, Direction, OutputQuantity, ResultPsdProfile}, ground::{Quantity, RealCurve},
    resample::InterpolationDefaults,
    workspace::{Command,CurveData,Document,Provenance,PsdResult,Workspace,WorkspaceCurve},
    traces::TraceKind,Error,Result};

const MAX_WORKSPACE_FILE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

pub fn save(path:&Path,document:&Document)->Result<()>{
    document.validate()?;
    session::atomic_write(path,|file|{serde_json::to_writer(file,document)?;Ok(())})
}
pub fn load(path:&Path)->Result<Document>{
    let file=File::open(path)?;
    if file.metadata()?.len()>MAX_WORKSPACE_FILE_BYTES{return Err(Error::Invalid("Workspace file exceeds 2 GiB".into()));}
    let document:Document=serde_json::from_reader(BufReader::new(file))?;
    document.validate()?;Ok(document)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurveReference {
    pub name: String,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vc_level: Option<vna_core::vc::Level>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    embedded_curve: Option<Box<WorkspaceCurve>>,
}

impl CurveReference {
    pub fn from_curve(curve: &WorkspaceCurve) -> Self {
        let vc_level = curve.vc_reference_level().filter(|_| curve.db_control_points().is_none());
        Self { name: curve.name.clone(), unit: curve.unit.clone(), vc_level, embedded_curve: None }
    }

    pub fn from_embedded_curve(mut curve: WorkspaceCurve) -> Self {
        let mut reference = Self::from_curve(&curve);
        curve.id = 0;
        curve.provenance.parent_ids.clear();
        for key in ["analysis_dataset", "workspace_dataset_input", "workspace_dataset_input_index", "workspace_dataset_transfer"] {
            curve.provenance.metadata.remove(key);
        }
        curve.provenance.metadata.insert("recipe_embedded".into(), true.into());
        reference.embedded_curve = Some(Box::new(curve));
        reference
    }

    pub fn resolve(&self, workspace: &Document, trace: TraceKind) -> Result<u64> {
        self.resolve_with(workspace, |kind| kind == trace)
    }

    fn resolve_with(&self, workspace: &Document, accepts: impl Fn(TraceKind) -> bool) -> Result<u64> {
        let mut matches = workspace.curves.iter().filter(|curve| accepts(curve.trace) && self.matches(curve));
        let first = matches.next();
        first.filter(|curve| curve.name == self.name)
            .or_else(|| matches.find(|curve| curve.name == self.name)).or(first)
            .map(|curve| curve.id).ok_or_else(|| Error::Invalid(format!("工作区缺少配方所需的曲线 {}", self.name)))
    }

    fn matches(&self, curve: &WorkspaceCurve) -> bool {
        if let Some(embedded) = &self.embedded_curve {
            return curve.trace == embedded.trace && curve.unit == embedded.unit
                && curve.data == embedded.data && curve.nonpositive_clipped == embedded.nonpositive_clipped
                && curve.provenance.description == embedded.provenance.description
                && curve.provenance.source_files == embedded.provenance.source_files
                && curve.provenance.analysis_options == embedded.provenance.analysis_options
                && curve.provenance.metadata == embedded.provenance.metadata;
        }
        match self.vc_level {
            Some(level) => curve.trace == TraceKind::Psd && curve.vc_reference_level() == Some(level),
            None => curve.name == self.name && curve.unit == self.unit,
        }
    }

    fn validate_embedded(&self, accepts: impl Fn(TraceKind) -> bool) -> Result<()> {
        if let Some(curve) = &self.embedded_curve {
            if curve.name != self.name || curve.unit != self.unit || !accepts(curve.trace) {
                return Err(Error::Invalid(format!("配方内嵌曲线 {} 与引用不匹配", self.name)));
            }
            curve.data.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerivationRecipe {
    pub format: String,
    pub version: u32,
    pub trace: TraceKind,
    #[serde(default)]
    pub result: PsdResult,
    pub options: DerivationOptions,
    pub transfer: CurveReference,
    pub targets: Vec<CurveReference>,
    pub coherence: Option<CurveReference>,
    pub name_template: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_name_template: Option<String>,
    #[serde(default, skip_serializing_if = "InterpolationDefaults::is_empty")]
    pub interpolation: InterpolationDefaults,
    pub output_unit: String,
    pub batch: bool,
}

pub struct PreparedRecipe {
    pub recipe: DerivationRecipe,
    pub curves: Vec<WorkspaceCurve>,
}

impl DerivationRecipe {
    pub fn accepts_target(&self, trace: TraceKind) -> bool {
        trace == self.trace || self.trace == TraceKind::Psd && self.result == PsdResult::ApproximateTime && trace == TraceKind::Time
    }

    pub fn resolve_targets(&self, workspace: &Document) -> Result<Vec<u64>> {
        self.targets.iter().map(|target| target.resolve_with(workspace, |trace| self.accepts_target(trace))).collect()
    }

    fn validate(&self) -> Result<()> {
        self.options.validate()?;
        self.interpolation.validate()?;
        if self.format != "pythonvna-native-derivation" || self.version != 1
            || !matches!(self.trace, TraceKind::Psd | TraceKind::Time)
            || (self.trace != TraceKind::Psd && self.result != PsdResult::Psd)
            || self.options.coherence.is_some() || (self.trace == TraceKind::Time && self.coherence.is_some())
            || self.transfer.vc_level.is_some()
            || self.coherence.as_ref().is_some_and(|curve| curve.vc_level.is_some())
            || (self.trace != TraceKind::Psd && self.targets.iter().any(|target| target.vc_level.is_some()))
            || self.targets.is_empty() || self.targets.len() > 128 || (!self.batch && self.targets.len() != 1)
            || self.name_template.len() > 1024 || self.output_unit.trim().is_empty() || self.output_unit.len() > 1024
            || self.export_name_template.as_ref().is_some_and(|value| value.len() > 1024)
            || self.targets.iter().chain(self.coherence.iter()).chain(std::iter::once(&self.transfer))
                .any(|curve| curve.name.trim().is_empty() || curve.name.len() > 1024 || curve.unit.len() > 1024) {
            return Err(Error::Invalid("派生配方格式或字段无效".into()));
        }
        self.transfer.validate_embedded(|trace| trace == TraceKind::Frf)?;
        for target in &self.targets {
            target.validate_embedded(|trace| self.accepts_target(trace))?;
        }
        if let Some(coherence) = &self.coherence {
            coherence.validate_embedded(|trace| trace == TraceKind::Coherence)?;
        }
        Ok(())
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        session::atomic_write(path, |file| {
            let mut writer = std::io::BufWriter::new(file);
            serde_json::to_writer(&mut writer, self)?;
            writer.flush()?;
            if writer.get_ref().metadata()?.len() > MAX_WORKSPACE_FILE_BYTES {
                return Err(Error::Invalid("派生配方超过 2 GiB".into()));
            }
            Ok(())
        })
    }

    fn read_json(path: &Path) -> Result<serde_json::Value> {
        use std::io::Read;
        let mut bytes = Vec::new();
        File::open(path)?.take(1_048_577).read_to_end(&mut bytes)?;
        if bytes.len() > 1_048_576 { return Err(Error::Invalid("派生配方超过 1 MiB".into())); }
        Ok(serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?)
    }

    pub fn open(path: &Path, workspace: &Document) -> Result<Self> {
        let prepared = Self::prepare(path, workspace, |_, _| Ok(None))?;
        if !prepared.curves.is_empty() {
            return Err(Error::Invalid("此配方需要在曲线工作区导入，以恢复传递率和源曲线".into()));
        }
        Ok(prepared.recipe)
    }

    pub fn prepare(path: &Path, workspace: &Document,
        mut series: impl FnMut(&str, TraceKind) -> Result<Option<WorkspaceCurve>>) -> Result<PreparedRecipe> {
        let file = File::open(path)?;
        let bytes = file.metadata()?.len();
        if bytes > MAX_WORKSPACE_FILE_BYTES {
            return Err(Error::Invalid("派生配方超过 2 GiB".into()));
        }
        let mut reader = BufReader::new(file);
        if reader.fill_buf()?.starts_with(b"\xef\xbb\xbf") {
            reader.consume(3);
        }
        let recipe: Self = match serde_json::from_reader(reader) {
            Ok(recipe) => recipe,
            Err(error) if bytes <= 1_048_576 => {
                let document = Self::read_json(path)?;
                if document.get("format").is_some() { return Err(error.into()); }
                let prepared = LegacyRecipe::prepare(serde_json::from_value(document)?, workspace, &mut series)?;
                prepared.recipe.validate()?;
                return Ok(prepared);
            }
            Err(error) => return Err(error.into()),
        };
        recipe.validate()?;
        let mut curves = Vec::new();
        for reference in std::iter::once(&recipe.transfer).chain(&recipe.targets).chain(&recipe.coherence) {
            if let Some(embedded) = &reference.embedded_curve {
                if !workspace.curves.iter().chain(&curves).any(|curve| reference.matches(curve)) {
                    curves.push(embedded.as_ref().clone());
                }
            } else if let Some(level) = reference.vc_level {
                if !workspace.curves.iter().chain(&curves).any(|curve| reference.matches(curve)) {
                    curves.push(WorkspaceCurve::vc_reference(level, level.acceleration_psd()));
                }
            }
        }
        Ok(PreparedRecipe { recipe, curves })
    }
}

#[derive(Deserialize)]
struct LegacyCurve {
    name: String,
    #[serde(default)]
    unit: String,
    #[serde(default)]
    curve_type: String,
}

#[derive(Deserialize)]
struct LegacyRecipe {
    transfer: LegacyCurve,
    targets: Vec<LegacyCurve>,
    direction: Direction,
    transfer_factor: f64,
    input_factor: f64,
    frequency_min_hz: Option<f64>,
    frequency_max_hz: Option<f64>,
    regularization_floor: f64,
    quantity: String,
    result_mode: String,
    #[serde(default = "legacy_coherence_enabled")]
    coherence_correction: bool,
    allow_dimensionless: bool,
    output_name_template: String,
    #[serde(default)]
    interpolation: InterpolationDefaults,
    #[serde(default)]
    curve_edits: LegacyEdits,
}

fn legacy_coherence_enabled() -> bool { true }

#[derive(Default, Deserialize)]
struct LegacyEdits {
    #[serde(default)]
    mode: String,
    #[serde(default)]
    frequency_hz: Vec<f64>,
    #[serde(default)]
    values_db: Vec<f64>,
    #[serde(default)]
    identity: serde_json::Value,
}

fn resolve_legacy_curve<'a>(workspace: &'a Document, key: &LegacyCurve, trace: TraceKind) -> Result<&'a WorkspaceCurve> {
    if key.curve_type == "vc_reference" {
        let level = vna_core::vc::Level::from_name(&key.name);
        return workspace.curves.iter().find(|curve| {
            curve.trace == trace && level.is_some() && curve.vc_reference_level() == level
        }).ok_or_else(|| Error::Invalid(format!("工作区缺少 VC 参考线 {}", key.name)));
    }
    let canonical = |unit: &str| unit.replace('²', "^2").replace(' ', "");
    let specified_unit = &key.unit;
    let matching_unit = |curve: &&WorkspaceCurve| curve.trace == trace &&
        (specified_unit.is_empty() || canonical(specified_unit) == canonical(&curve.unit)
            || (trace == TraceKind::Psd && canonical(&vna_core::units::density(specified_unit)) == canonical(&curve.unit)));
    if let Some(exact) = workspace.curves.iter().filter(matching_unit).find(|curve| curve.name == key.name) {
        return Ok(exact);
    }
    let mut matches = workspace.curves.iter().filter(matching_unit).filter(|curve|
        curve.provenance.metadata.get("python_series_label").and_then(serde_json::Value::as_str) == Some(key.name.as_str()));
    let matched = matches.next().ok_or_else(|| Error::Invalid(format!("请先在工作区载入或重命名配方曲线 {}", key.name)))?;
    if matches.next().is_some() {
        return Err(Error::Invalid(format!("有多条曲线匹配配方中的 {}，请明确来源", key.name)));
    }
    Ok(matched)
}

fn ensure_series(workspace: &mut Workspace, key: &LegacyCurve, trace: TraceKind, vc_grid: &[f64],
    series: &mut impl FnMut(&str, TraceKind) -> Result<Option<WorkspaceCurve>>) -> Result<()> {
    if resolve_legacy_curve(&workspace.document, key, trace).is_ok() {
        return Ok(());
    }
    let loaded = if key.curve_type == "vc_reference" && trace == TraceKind::Psd {
        vna_core::vc::Level::from_name(&key.name)
            .map(|level| level.acceleration_on_grid(vc_grid).map(|psd| WorkspaceCurve::vc_reference(level, psd)))
            .transpose()?
    } else if key.curve_type == "vc_reference" { None } else { series(&key.name, trace)? };
    if let Some(mut curve) = loaded {
        if trace != TraceKind::Frf {
            curve.provenance.metadata.insert("python_series_label".into(), key.name.clone().into());
        }
        workspace.execute(Command::Add { curve })?;
    }
    Ok(())
}

impl LegacyRecipe {
    fn prepare(mut self, workspace: &Document,
        series: &mut impl FnMut(&str, TraceKind) -> Result<Option<WorkspaceCurve>>) -> Result<PreparedRecipe> {
        if self.targets.is_empty() || self.targets.len() > 128 {
            return Err(Error::Invalid("旧配方目标数量无效".into()));
        }
        let mut candidate = Workspace::from_document(workspace.clone())?;
        let transfer_name = self.transfer.name.clone();
        let is_manual = transfer_name.starts_with("手工传递率")
            || self.curve_edits.identity.get(0).and_then(serde_json::Value::as_str) == Some("manual_transfer");
        let is_psd_ratio = transfer_name.starts_with("PSD比值 | ");
        if is_manual || is_psd_ratio {
            let legacy_points = self.curve_edits.mode == "transfer"
                && !(self.curve_edits.frequency_hz.is_empty() && self.curve_edits.values_db.is_empty());
            let command = if is_manual {
                let control = if legacy_points {
                    RealCurve { x: std::mem::take(&mut self.curve_edits.frequency_hz),
                        y: std::mem::take(&mut self.curve_edits.values_db) }
                } else {
                    RealCurve { x: vec![10., 100.], y: vec![0., 0.] }
                };
                Command::ManualTransfer { name: transfer_name, control }
            } else {
                let pair = transfer_name.strip_prefix("PSD比值 | ").unwrap();
                let (base, response) = pair.split_once("->")
                    .ok_or_else(|| Error::Invalid("旧配方的 PSD 比值缺少参考或响应标签".into()))?;
                let base = LegacyCurve { name: base.into(), unit: String::new(), curve_type: "series".into() };
                let response = LegacyCurve { name: response.into(), unit: String::new(), curve_type: "series".into() };
                ensure_series(&mut candidate, &base, TraceKind::Psd, &[], series)?;
                ensure_series(&mut candidate, &response, TraceKind::Psd, &[], series)?;
                let base = resolve_legacy_curve(&candidate.document, &base, TraceKind::Psd)?.id;
                let response = resolve_legacy_curve(&candidate.document, &response, TraceKind::Psd)?.id;
                Command::PsdTransfer { base, response, name: transfer_name }
            };
            let id = candidate.execute(command)?
                .ok_or_else(|| Error::Invalid("无法恢复旧配方的传递率".into()))?;
            let created = candidate.curve(id)?;
            self.transfer = LegacyCurve { name: created.name.clone(), unit: created.unit.clone(), curve_type: "transfer".into() };
        } else {
            ensure_series(&mut candidate, &self.transfer, TraceKind::Frf, &[], series)?;
        }
        let transfer = resolve_legacy_curve(&candidate.document, &self.transfer, TraceKind::Frf)?;
        let try_time = self.result_mode == "近似时域" && transfer.has_transfer_phase();
        let vc_grid = if self.targets.iter().any(|target| target.curve_type == "vc_reference") {
            transfer.data.axis().to_vec()
        } else { vec![] };
        for target in &self.targets {
            if try_time {
                ensure_series(&mut candidate, target, TraceKind::Time, &[], series)?;
                if resolve_legacy_curve(&candidate.document, target, TraceKind::Time).is_ok() { continue; }
            }
            ensure_series(&mut candidate, target, TraceKind::Psd, &vc_grid, series)?;
        }
        let recipe = self.translate(&candidate.document)?;
        let curves = std::sync::Arc::unwrap_or_clone(candidate.document)
            .curves.into_iter().skip(workspace.curves.len()).collect();
        Ok(PreparedRecipe { recipe, curves })
    }

    fn translate(self, workspace: &Document) -> Result<DerivationRecipe> {
        let transfer = resolve_legacy_curve(workspace, &self.transfer, TraceKind::Frf)?;
        let (trace, result) = match self.result_mode.as_str() {
            "PSD" => (TraceKind::Psd, PsdResult::Psd),
            "CumPSD" => (TraceKind::Psd, PsdResult::Cumulative),
            "地基振动" => (TraceKind::Psd, PsdResult::Foundation),
            "近似时域" if transfer.has_transfer_phase() &&
                self.targets.iter().all(|key| resolve_legacy_curve(workspace, key, TraceKind::Time).is_ok()) =>
                (TraceKind::Time, PsdResult::Psd),
            "近似时域" => (TraceKind::Psd, PsdResult::ApproximateTime),
            _ => return Err(Error::Invalid(format!("旧配方的结果类型 {} 需要原 Python 版", self.result_mode))),
        };
        if self.targets.is_empty() || self.targets.len() > 128 {
            return Err(Error::Invalid("旧配方目标数量无效".into()));
        }
        let (transfer_profile, result_psd_profile) = match self.curve_edits {
            LegacyEdits { frequency_hz, values_db, .. } if frequency_hz.is_empty() || values_db.is_empty() => (None, None),
            LegacyEdits { mode, frequency_hz, values_db, .. } if mode == "transfer" =>
                (Some(RealCurve { x: frequency_hz, y: values_db }), None),
            LegacyEdits { mode, identity, frequency_hz, values_db } if mode == "psd" => {
                let label = identity.as_str().filter(|value| !value.is_empty())
                    .ok_or_else(|| Error::Invalid("PSD 编辑缺少曲线标识".into()))?;
                (None, Some(ResultPsdProfile::from_legacy(label.into(), frequency_hz, values_db)?))
            }
            _ => return Err(Error::Invalid("旧配方包含未知的曲线编辑模式".into())),
        };
        if !matches!(transfer.data, CurveData::Complex { .. }) {
            return Err(Error::Invalid("旧配方需要工作区传递率曲线".into()));
        }
        let targets = self.targets.iter().map(|key| {
            if result == PsdResult::ApproximateTime && transfer.has_transfer_phase() {
                if let Ok(target) = resolve_legacy_curve(workspace, key, TraceKind::Time) {
                    return Ok(target);
                }
            }
            resolve_legacy_curve(workspace, key, trace)
        }).collect::<Result<Vec<_>>>()?;
        let input_unit = |target: &WorkspaceCurve| if target.trace == TraceKind::Psd {
            vna_core::units::density_base(&target.unit)
                .ok_or_else(|| Error::Invalid("旧配方需要明确的 PSD 密度单位".into()))
        } else {
            Ok(target.unit.replace('²', "^2").replace(' ', ""))
        };
        let units = targets.iter().map(|target| input_unit(target)).collect::<Result<Vec<_>>>()?;
        if units.iter().any(|unit| unit != &units[0]) {
            return Err(Error::Invalid("旧配方各目标需要相同的输入单位".into()));
        }
        let input = units[0].as_str();
        let ratio = transfer.unit.replace(' ', "");
        let output = if let Some((reference, response)) = transfer.psd_ratio_units() {
            let (expected, output) = match self.direction {
                Direction::BaseToTop => (reference, response),
                Direction::TopToBase => (response, reference),
            };
            if input != expected {
                return Err(Error::Invalid(format!("旧配方方向需要输入单位 {expected}")));
            }
            output
        } else if vna_core::units::is_dimensionless(&ratio) {
            input
        } else {
            match self.direction {
                Direction::BaseToTop => ratio.strip_suffix(&format!("/{input}")),
                Direction::TopToBase => ratio.strip_prefix(&format!("{input}/")),
            }.ok_or_else(|| Error::Invalid("旧配方的 FRF 单位与工作区输入不一致".into()))?
        };
        let quantity = match self.quantity.to_ascii_lowercase().as_str() {
            "acceleration" => Quantity::Acceleration,
            "velocity" => Quantity::Velocity,
            "displacement" => Quantity::Displacement,
            "force" => Quantity::Force,
            _ => return Err(Error::Invalid("旧配方包含不支持的物理量".into())),
        };
        let source_unit = if self.allow_dimensionless && vna_core::units::is_dimensionless(output) {
            if quantity == Quantity::Force { "N" } else { "m/s^2" }
        } else {
            output
        };
        // Python applies its acceleration-based display conversion to the stored numeric values.
        let source_unit = if quantity != Quantity::Force && vna_core::units::motion(source_unit).is_some() {
            "m/s^2"
        } else {
            source_unit
        };
        let output_quantity = OutputQuantity { source_unit: source_unit.into(), quantity };
        let output = output_quantity.conversion()?.unit;
        let output_unit = if trace == TraceKind::Psd { vna_core::units::density(&output) } else { output };
        // The Python recipe loader writes the bounds through a six-significant-digit text field.
        let legacy_frequency = |value: f64| format!("{value:.5e}").parse().unwrap_or(value);
        Ok(DerivationRecipe {
            format: "pythonvna-native-derivation".into(), version: 1, trace, result,
            options: DerivationOptions {
                direction: self.direction,
                transfer_factor: DerivationScalar::Factor.committed(self.transfer_factor),
                input_factor: DerivationScalar::Factor.committed(self.input_factor),
                frequency_min_hz: self.frequency_min_hz.map(legacy_frequency),
                frequency_max_hz: self.frequency_max_hz.map(legacy_frequency),
                output_quantity: Some(output_quantity), transfer_profile, result_psd_profile,
                allow_dimensionless: self.allow_dimensionless,
                automatic_coherence: self.coherence_correction,
                regularization_floor: DerivationScalar::ReverseFloor.committed(self.regularization_floor),
                ..Default::default()
            },
            transfer: CurveReference::from_curve(transfer),
            batch: true,
            targets: targets.into_iter().map(CurveReference::from_curve).collect(),
            coherence: None, name_template: self.output_name_template.clone(),
            export_name_template: Some(self.output_name_template), interpolation: self.interpolation, output_unit,
        })
    }
}
#[derive(Serialize,Deserialize)]
pub(crate) struct Header{
    pub(crate) version:u32,
    pub(crate) name:String,
    pub(crate) trace:TraceKind,
    pub(crate) unit:String,
    pub(crate) complex:bool,
    pub(crate) provenance:Provenance,
    pub(crate) nonpositive_clipped:bool,
}
impl Header{
    pub(crate) fn from_curve(curve:&WorkspaceCurve)->Self{
        Self{version:1,name:curve.name.clone(),trace:curve.trace,unit:curve.unit.clone(),
            complex:matches!(&curve.data,CurveData::Complex{..}),provenance:curve.provenance.clone(),nonpositive_clipped:curve.nonpositive_clipped}
    }
}
const PREFIX:&str="# pythonvna-native-curve ";
pub fn export_curve(path:&Path,curve:&WorkspaceCurve)->Result<()>{
    curve.data.validate()?;
    if path.extension().and_then(|v|v.to_str()).map_or(false,|v|v.eq_ignore_ascii_case("xlsx")){
        let table=crate::external_import::curve_table(curve,"Curve")?;
        return crate::tables::write_workbook(path,&[table]);
    }
    session::atomic_write(path,|file| write_curve_csv(file, curve, || false))
}

fn write_curve_csv(file: &mut File, curve: &WorkspaceCurve, cancelled: impl Fn() -> bool) -> Result<()> {
    let header = Header::from_curve(curve);
    file.write_all(PREFIX.as_bytes())?;
    serde_json::to_writer(&mut *file, &header)?;
    file.write_all(b"\n")?;
    let mut writer = csv::Writer::from_writer(file);
    let axis = match curve.trace {
        TraceKind::Time | TraceKind::ImpulseResponse => "time_s",
        TraceKind::AutoCorrelation | TraceKind::CrossCorrelation => "lag_s",
        TraceKind::Xy => "x",
        _ => "frequency_hz",
    };
    match &curve.data {
        CurveData::Real { x, y } => {
            writer.write_record([axis,"value"]).map_err(format_error)?;
            for (index, (x, y)) in x.iter().zip(y).enumerate() {
                if index % 4096 == 0 && cancelled() { return Err(Error::Invalid("已取消批量导出".into())); }
                writer.write_record([x.to_string(), y.map(|value| value.to_string()).unwrap_or_default()]).map_err(format_error)?;
            }
        }
        CurveData::Complex { x, y } => {
            writer.write_record([axis,"real","imag"]).map_err(format_error)?;
            for (index, (x, y)) in x.iter().zip(y).enumerate() {
                if index % 4096 == 0 && cancelled() { return Err(Error::Invalid("已取消批量导出".into())); }
                writer.write_record([x.to_string(), y.map(|value| value.re.to_string()).unwrap_or_default(),
                    y.map(|value| value.im.to_string()).unwrap_or_default()]).map_err(format_error)?;
            }
        }
    }
    writer.flush()?;
    Ok(())
}

pub fn export_curves(
    parent: &Path, curves: &[WorkspaceCurve], cancelled: impl Fn() -> bool, mut progress: impl FnMut(usize),
) -> Result<PathBuf> {
    if !(1..=128).contains(&curves.len()) {
        return Err(Error::Invalid("请选择 1 到 128 条曲线进行导出".into()));
    }
    for curve in curves { curve.data.validate()?; }
    let directory = (1..=10_000).find_map(|index| {
        let name = if index == 1 { "VIanalysis-results".into() } else { format!("VIanalysis-results-{index}") };
        let path = parent.join(name);
        match fs::create_dir(&path) {
            Ok(()) => Some(Ok(path)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => None,
            Err(error) => Some(Err(error)),
        }
    }).transpose()?.ok_or_else(|| Error::Invalid("无法分配批量导出目录".into()))?;
    let mut files = Vec::with_capacity(curves.len() * 2);
    let result = (|| {
        for (index, curve) in curves.iter().enumerate() {
            if cancelled() { return Err(Error::Invalid("已取消批量导出".into())); }
            let safe: String = curve.name.chars().take(60).map(|c| {
                if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }
            }).collect();
            let stem = format!("{:03}-{}", index + 1, safe.trim_matches([' ', '.']));
            let csv_path = directory.join(format!("{stem}.csv"));
            let mut csv = File::options().create_new(true).write(true).open(&csv_path)?;
            files.push(csv_path);
            write_curve_csv(&mut csv, curve, &cancelled)?;
            csv.sync_all()?;
            let json_path = directory.join(format!("{stem}.json"));
            let mut json = File::options().create_new(true).write(true).open(&json_path)?;
            files.push(json_path);
            serde_json::to_writer_pretty(&mut json, &Header::from_curve(curve))?;
            json.sync_all()?;
            progress(index + 1);
        }
        if cancelled() { return Err(Error::Invalid("已取消批量导出".into())); }
        Ok(())
    })();
    if let Err(error) = result {
        for path in files { let _ = fs::remove_file(path); }
        let _ = fs::remove_dir(&directory);
        return Err(error);
    }
    Ok(directory)
}

#[cfg(test)]
#[test]
fn batch_export_preserves_phase_and_metadata_and_cancels_without_overwrite() {
    let root = tempfile::tempdir().unwrap();
    let existing = root.path().join("VIanalysis-results");
    fs::create_dir(&existing).unwrap();
    fs::write(existing.join("existing.csv"), "keep").unwrap();
    let curve = WorkspaceCurve {
        id: 0, name: "响应/力".into(), trace: TraceKind::Frf, unit: "m/N".into(),
        data: CurveData::Complex { x: vec![1., 2.], y: vec![None, Some(num_complex::Complex64::new(-2., 1.))] },
        provenance: Provenance { metadata: [("synthetic".into(), false.into())].into(), ..Default::default() },
        nonpositive_clipped: false,
    };
    let cancelled = std::cell::Cell::new(false);
    let curves = [curve.clone(), curve];
    assert!(export_curves(root.path(), &curves, || cancelled.get(), |_| cancelled.set(true)).is_err());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
    let path = export_curves(root.path(), &curves, || false, |_| {}).unwrap();
    assert_eq!(path.file_name().unwrap(), "VIanalysis-results-2");
    assert_eq!(fs::read_dir(&path).unwrap().count(), 4);
    let csv = import_curve(&path.join("001-响应_力.csv")).unwrap();
    assert_eq!(serde_json::to_value(csv.data).unwrap(), serde_json::to_value(&curves[0].data).unwrap());
    let json: Header = serde_json::from_reader(File::open(path.join("002-响应_力.json")).unwrap()).unwrap();
    assert_eq!(json.name, "响应/力");
    assert_eq!(json.provenance.metadata["synthetic"], false);
    assert_eq!(fs::read_to_string(existing.join("existing.csv")).unwrap(), "keep");
}

pub fn import_curve(path:&Path)->Result<WorkspaceCurve>{
    let file=File::open(path)?;
    if file.metadata()?.len()>2*1024*1024*1024{return Err(Error::Invalid("Curve file exceeds 2 GiB".into()));}
    let mut input=BufReader::new(file);
    let mut first=String::new();input.read_line(&mut first)?;
    let header:Header=serde_json::from_str(first.strip_prefix(PREFIX)
        .ok_or_else(||Error::Invalid("Not a native curve CSV; use the data/frequency importer for external files".into()))?)?;
    if header.version!=1{return Err(Error::Invalid("Unsupported native curve CSV version".into()));}
    let mut reader=csv::ReaderBuilder::new().from_reader(input);
    let columns=if header.complex{3}else{2};
    if reader.headers().map_err(format_error)?.len()!=columns{
        return Err(Error::Invalid("Curve CSV header dimensions do not match metadata".into()));
    }
    let parse=|text:&str|->Result<f64>{
        let value:f64=text.parse().map_err(format_error)?;
        if !value.is_finite(){return Err(Error::Invalid("Curve CSV has a nonfinite numeric cell".into()));}
        Ok(value)
    };
    let mut x=vec![];let mut real=vec![];let mut complex=vec![];
    for record in reader.records(){
        let record=record.map_err(format_error)?;
        if record.len()!=columns||x.len()>=2_097_152{return Err(Error::Invalid("Invalid or oversized curve CSV row".into()));}
        x.push(parse(&record[0])?);
        if header.complex{
            let value=if record[1].is_empty()&&record[2].is_empty(){None}
                else if record[1].is_empty()||record[2].is_empty(){return Err(Error::Invalid("Complex curve CSV has only one component of a sample".into()));}
                else{Some(num_complex::Complex64::new(parse(&record[1])?,parse(&record[2])?))};
            complex.push(value);
        }else{real.push(if record[1].is_empty(){None}else{Some(parse(&record[1])?)});}
    }
    let data=if header.complex{CurveData::Complex{x,y:complex}}else{CurveData::Real{x,y:real}};
    data.validate()?;
    Ok(WorkspaceCurve{id:0,name:header.name,trace:header.trace,unit:header.unit,data,provenance:header.provenance,
        nonpositive_clipped:header.nonpositive_clipped})
}

#[cfg(test)]
mod tests{
    use super::*;
    use vna_core::{curves::ComplexCurve,workspace::{Workspace,Command}};
    #[test]
    fn python_recipe_restores_units_profile_and_numerical_psd() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("previous-python-recipe.json");
        let f = vec![5., 10., 20.];
        let transfer = WorkspaceCurve {
            id: 0, name: "Rig FRF".into(), trace: TraceKind::Frf, unit: "m/s^2/N".into(),
            data: CurveData::complex(ComplexCurve { x: f.clone(), y: vec![num_complex::Complex64::new(0., 1.); 3] }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let target = WorkspaceCurve {
            id: 0, name: "Force input".into(), trace: TraceKind::Psd, unit: "N^2/Hz".into(),
            data: CurveData::real(RealCurve { x: f.clone(), y: vec![0.5; 3] }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let mut workspace = Workspace::default();
        workspace.add_curves(vec![transfer, target]).unwrap();
        let recipe = serde_json::json!({
            "transfer": {"name": "Rig FRF", "curve_type": "transfer"},
            "targets": [{"name": "Force input", "unit": "N", "curve_type": "series"}],
            "direction": "base_to_top", "transfer_factor": 3., "input_factor": 2.,
            "frequency_min_hz": 5., "frequency_max_hz": 20., "regularization_floor": 0.,
            "quantity": "Velocity", "result_mode": "PSD", "coherence_correction": false,
            "allow_dimensionless": false, "output_name_template": "{name}_{mode}",
            "curve_edits": {"mode": "transfer", "frequency_hz": [5., 20.], "values_db": [0., 0.]}
        });
        std::fs::write(&path, serde_json::to_vec(&recipe).unwrap()).unwrap();
        let imported = DerivationRecipe::open(&path, &workspace.document).unwrap();
        assert_eq!(imported.output_unit, "(um/s)^2/Hz");
        assert!(imported.batch);
        assert!(!imported.options.allow_dimensionless);
        assert!(imported.options.transfer_profile.is_some());
        for (label, expected) in [("CumPSD", PsdResult::Cumulative), ("地基振动", PsdResult::Foundation),
            ("近似时域", PsdResult::ApproximateTime)] {
            let mut legacy = recipe.clone();
            legacy["result_mode"] = label.into();
            std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
            let restored = DerivationRecipe::open(&path, &workspace.document).unwrap();
            assert_eq!(restored.trace, TraceKind::Psd);
            assert_eq!(restored.result, expected);
        }
        let id = workspace.execute(Command::DerivePower { psd: 2, transfer: 1, name: "Converted".into(),
            output_unit: imported.output_unit, options: imported.options, coherence_id: None }).unwrap().unwrap();
        let computed = workspace.curve(id).unwrap().data.as_real().unwrap();
        assert_eq!(computed.x, f);
        let expected = 2e12 / (std::f64::consts::TAU * 10.).powi(2);
        assert!((computed.y[1] / expected - 1.).abs() < 1e-12);
    }
    #[test]
    fn portable_derivation_recipe_rebinds_by_curve_type_name_and_unit() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("派生.vnarecipe");
        let transfer = WorkspaceCurve {
            id: 0, name: "顶部/基底".into(), trace: TraceKind::Frf, unit: "V/V".into(),
            data: CurveData::complex(ComplexCurve {
                x: vec![1., 2.], y: vec![num_complex::Complex64::from(2.); 2],
            }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let target = WorkspaceCurve {
            id: 0, name: "工况 A".into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
            data: CurveData::real(RealCurve { x: vec![1., 2.], y: vec![3., 4.] }),
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let mut recipe = DerivationRecipe {
            format: "pythonvna-native-derivation".into(), version: 1, trace: TraceKind::Psd, result: PsdResult::Cumulative,
            options: DerivationOptions {
                input_factor: 3.125, frequency_min_hz: Some(1.23456789), allow_dimensionless: false,
                ..Default::default()
            },
            transfer: CurveReference::from_curve(&transfer), targets: vec![CurveReference::from_curve(&target)],
            coherence: None, name_template: "{name} · {mode}".into(), export_name_template: Some("试验_{mode}".into()),
            interpolation: InterpolationDefaults {
                frequency_resolution_hz: Some(2.5), time_resolution_s: Some(0.025),
            },
            output_unit: "V^2/Hz".into(), batch: false,
        };
        recipe.save(&path).unwrap();
        let original = std::fs::read(&path).unwrap();
        recipe.options.frequency_max_hz = Some(0.5);
        assert!(recipe.save(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        let restored = DerivationRecipe::open(&path, &Document::default()).unwrap();
        assert_eq!(restored.result, PsdResult::Cumulative);
        assert_eq!(restored.options.input_factor, 3.125);
        assert_eq!(restored.options.frequency_min_hz, Some(1.23456789));
        assert!(!restored.options.allow_dimensionless);
        assert_eq!(restored.name_template, "{name} · {mode}");
        assert_eq!(restored.export_name_template.as_deref(), Some("试验_{mode}"));
        assert_eq!(restored.interpolation, recipe.interpolation);
        let mut workspace = Workspace::default();
        workspace.add_curves(vec![target, transfer]).unwrap();
        assert_eq!(restored.transfer.resolve(&workspace.document, TraceKind::Frf).unwrap(), 2);
        assert_eq!(restored.targets[0].resolve(&workspace.document, TraceKind::Psd).unwrap(), 1);
        assert!(restored.targets[0].resolve(&workspace.document, TraceKind::Time).is_err());
        std::sync::Arc::make_mut(&mut workspace.document).curves[0].unit = "N^2/Hz".into();
        assert!(restored.targets[0].resolve(&workspace.document, TraceKind::Psd).is_err());

        let mut old = serde_json::to_value(&restored).unwrap();
        old["options"].as_object_mut().unwrap().remove("allow_dimensionless");
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        assert!(DerivationRecipe::open(&path, &Document::default()).unwrap().options.allow_dimensionless);
    }

    #[test]
    fn mixed_python_recipe_uses_direct_time_with_phase_and_synthesizes_only_the_psd_target() {
        use vna_core::workspace::BatchDerivation;
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("mixed.json");
        let mut workspace = Workspace::default();
        let frequencies = (1..=64).map(f64::from).collect::<Vec<_>>();
        let time = (0..128).map(|i| 2. + f64::from(i) / 128.).collect::<Vec<_>>();
        let wave = time.iter().map(|value| (std::f64::consts::TAU * 4. * value).sin()).collect::<Vec<_>>();
        let entry = |name: &str, unit: &str, trace, data| WorkspaceCurve {
            id: 0, name: name.into(), trace, unit: unit.into(), data,
            provenance: Default::default(), nonpositive_clipped: false,
        };
        let ids = workspace.add_curves(vec![
            entry("FRF", "N/N", TraceKind::Frf, CurveData::complex(ComplexCurve {
                x: vec![1., 64.], y: vec![num_complex::Complex64::from(2.); 2],
            })),
            entry("现场记录", "N", TraceKind::Time, CurveData::real(RealCurve { x: time.clone(), y: wave.clone() })),
            entry("规范谱", "N^2/Hz", TraceKind::Psd, CurveData::real(RealCurve { x: frequencies, y: vec![0.1; 64] })),
        ]).unwrap();
        let recipe = serde_json::json!({
            "transfer": {"name": "FRF"}, "targets": [{"name": "现场记录", "unit": "N"}, {"name": "规范谱", "unit": "N"}],
            "direction": "base_to_top", "transfer_factor": 1., "input_factor": 1., "regularization_floor": 0.,
            "quantity": "force", "result_mode": "近似时域", "coherence_correction": false,
            "allow_dimensionless": false, "output_name_template": "{name}_{mode}"
        });
        std::fs::write(&path, serde_json::to_vec(&recipe).unwrap()).unwrap();
        let restored = DerivationRecipe::open(&path, &workspace.document).unwrap();
        assert_eq!(restored.result, PsdResult::ApproximateTime);
        let portable = folder.path().join("mixed.vnarecipe");
        restored.save(&portable).unwrap();
        let restored = DerivationRecipe::open(&portable, &workspace.document).unwrap();
        let targets = restored.resolve_targets(&workspace.document).unwrap();
        assert_eq!(targets, ids[1..]);
        let result = workspace.derive_batch(BatchDerivation {
            targets, transfer: ids[0], name_template: restored.name_template, output_unit: restored.output_unit,
            trace: restored.trace, result: restored.result, options: restored.options, coherence_id: None,
        }, || false).unwrap();
        let direct = workspace.curve(result[0]).unwrap();
        assert_eq!(direct.unit, "N");
        let actual = direct.data.as_real().unwrap();
        assert_eq!(actual.x, time);
        assert!(actual.y.iter().zip(wave).all(|(actual, expected)| (actual - 2. * expected).abs() < 1e-10));
        assert!(!direct.provenance.metadata.contains_key("synthetic"));
        let synthetic = workspace.curve(result[1]).unwrap();
        assert_eq!(synthetic.unit, "N");
        assert_eq!(synthetic.trace, TraceKind::Time);
        assert_eq!(synthetic.provenance.metadata["synthetic"], true);
        workspace.execute(Command::Undo).unwrap();
        assert_eq!(workspace.document.curves.len(), ids.len());
    }

    #[test]
    fn native_vc_recipe_restores_preset_even_when_a_user_curve_has_the_same_name() {
        use vna_core::vc::Level;

        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("vc-recipe.json");
        let preset = WorkspaceCurve::vc_reference(Level::C, Level::C.acceleration_psd());
        let mut same_name = preset.clone();
        same_name.provenance = Default::default();
        let mut workspace = Workspace::default();
        let ordinary_id = workspace.add_curves(vec![same_name]).unwrap()[0];
        let transfer = serde_json::from_value(serde_json::json!({"name": "FRF", "unit": "1"})).unwrap();
        let recipe = DerivationRecipe {
            format: "pythonvna-native-derivation".into(),
            version: 1,
            trace: TraceKind::Psd,
            result: PsdResult::ApproximateTime,
            options: DerivationOptions::default(),
            transfer,
            targets: vec![CurveReference::from_curve(&preset)],
            coherence: None,
            name_template: "{name}_{mode}".into(),
            export_name_template: None,
            interpolation: InterpolationDefaults::default(),
            output_unit: "(m/s^2)^2/Hz".into(),
            batch: false,
        };
        recipe.save(&path).unwrap();
        assert!(DerivationRecipe::open(&path, &workspace.document).is_err());
        let prepared = DerivationRecipe::prepare(&path, &workspace.document, |_, _| Ok(None)).unwrap();
        assert_eq!(prepared.curves.len(), 1);
        let preset_id = workspace.add_curves(prepared.curves).unwrap()[0];
        assert_ne!(workspace.curve(preset_id).unwrap().name, preset.name);
        assert_eq!(prepared.recipe.resolve_targets(&workspace.document).unwrap(), [preset_id]);
        let restored = DerivationRecipe::open(&path, &workspace.document).unwrap();
        assert_eq!(restored.resolve_targets(&workspace.document).unwrap(), [preset_id]);

        let mut old = serde_json::to_value(&recipe).unwrap();
        old["targets"][0].as_object_mut().unwrap().remove("vc_level");
        fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();
        let restored = DerivationRecipe::open(&path, &workspace.document).unwrap();
        assert_eq!(restored.resolve_targets(&workspace.document).unwrap(), [ordinary_id]);
    }

    #[test]
    fn workspace_document_and_complex_csv_preserve_unicode_phase_and_missing_values(){
        let folder=tempfile::tempdir().unwrap();
        let csv=folder.path().join("测点,一.csv");
        let curve=WorkspaceCurve{id:0,name:"测点,一".into(),trace:TraceKind::Frf,unit:"(m/s^2)/N".into(),
            data:CurveData::complex(ComplexCurve{x:vec![1.0,2.0,3.0],
                y:vec![num_complex::Complex64::new(1.0,2.0),num_complex::Complex64::new(f64::NAN,f64::NAN),
                    num_complex::Complex64::new(-2.0,1.0)]}),provenance:Default::default(),nonpositive_clipped:false};
        export_curve(&csv,&curve).unwrap();
        let restored=import_curve(&csv).unwrap();
        assert_eq!(restored.name,curve.name);
        assert_eq!(serde_json::to_value(&restored.data).unwrap(),serde_json::to_value(&curve.data).unwrap());
        let mut workspace=Workspace::default();
        workspace.execute(Command::Add{curve:restored}).unwrap();
        let path=folder.path().join("工作区.vnawork");
        save(&path,&workspace.document).unwrap();
        assert_eq!(serde_json::to_value(load(&path).unwrap()).unwrap(),serde_json::to_value(&workspace.document).unwrap());
    }
    #[test]
    fn failed_save_preserves_old_document_and_csv_missing_component_is_error(){
        let folder=tempfile::tempdir().unwrap();
        let path=folder.path().join("workspace.vnawork");
        std::fs::write(&path,b"old data").unwrap();
        let mut invalid=Document::default();invalid.version=99;
        assert!(save(&path,&invalid).is_err());
        assert_eq!(std::fs::read(&path).unwrap(),b"old data");
        let curve=WorkspaceCurve{id:0,name:"sample".into(),trace:TraceKind::Psd,unit:"m^2/Hz".into(),
            data:CurveData::real(RealCurve{x:vec![1.0,2.0],y:vec![3.0,4.0]}),
            provenance:Default::default(),nonpositive_clipped:false};
        let csv=folder.path().join("curve.csv");
        export_curve(&csv,&curve).unwrap();
        let mut text=std::fs::read_to_string(&csv).unwrap().replace("\"complex\":false","\"complex\":true");
        text=text.replace("frequency_hz,value","frequency_hz,real,imag").replace("1,3","1,3,").replace("2,4","2,4,");
        std::fs::write(&csv,text).unwrap();
        assert!(import_curve(&csv).is_err());
    }
}
