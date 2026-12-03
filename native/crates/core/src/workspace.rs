use crate::{
    analysis::AnalysisResult,
    curves::{self, ComplexCurve, DerivationOptions},
    transfer_coherence::{self, PROFILE_KEY},
    ground::RealCurve, traces::{PowerDisplay, TraceKind, ValueMode}, Error, Result,
};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

#[path = "workspace_verification.rs"]
pub mod verification;
#[path = "workspace_batch.rs"]
pub mod batch;
pub mod power_operation;

const RESULT_PSD_CONTROL: &str = "result_psd_control_points";
const RESULT_PSD_LABEL: &str = "result_psd_profile_label";
// Allow 128 imported sources with up to 256 curves each within the point budget.
pub const MAX_WORKSPACE_CURVES: usize = 32_768;
pub const MAX_WORKSPACE_POINTS: usize = 32_000_000;
pub const MAX_WORKSPACE_CURVE_POINTS: usize = 2_097_152;

#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(tag="kind",rename_all="snake_case")]
pub enum CurveData{
    Real{x:Vec<f64>,y:Vec<Option<f64>>},
    Complex{x:Vec<f64>,y:Vec<Option<Complex64>>},
}
impl CurveData{
    pub fn real(curve:RealCurve)->Self{
        Self::Real{x:curve.x,y:curve.y.into_iter().map(|v|v.is_finite().then_some(v)).collect()}
    }
    pub fn complex(curve:ComplexCurve)->Self{
        Self::Complex{x:curve.x,y:curve.y.into_iter().map(|v|(v.re.is_finite()&&v.im.is_finite()).then_some(v)).collect()}
    }
    pub fn axis(&self)->&[f64]{match self{Self::Real{x,..}|Self::Complex{x,..}=>x}}
    pub fn validate(&self)->Result<()>{
        let x=self.axis();
        let valid_values=match self{
            Self::Real{y,..}=>y.len()==x.len()&&y.iter().flatten().all(|v|v.is_finite()),
            Self::Complex{y,..}=>y.len()==x.len()&&y.iter().flatten().count()>=1&&y.iter().flatten().all(|v|v.re.is_finite()&&v.im.is_finite()),
        };
        if x.is_empty()||x.len()>MAX_WORKSPACE_CURVE_POINTS||x.iter().any(|v|!v.is_finite())||
            x.windows(2).any(|v|v[1]<=v[0])||!valid_values{
            return Err(Error::Invalid("Invalid workspace curve values or axis".into()));
        }
        Ok(())
    }
    pub fn as_real(&self)->Result<RealCurve>{
        match self{
            Self::Real{x,y}=>{
                let values=y.iter().map(|v|v.ok_or_else(||Error::Invalid("The curve contains missing values; choose a complete range".into())))
                    .collect::<Result<Vec<_>>>()?;
                Ok(RealCurve{x:x.clone(),y:values})
            }
            Self::Complex{..}=>Err(Error::Invalid("A real PSD curve is required".into())),
        }
    }
    pub fn as_complex(&self)->Result<ComplexCurve>{
        match self{
            Self::Complex{x,y}=>{
                let values=y.iter().map(|v|v.ok_or_else(||Error::Invalid("The complex curve contains missing values".into())))
                    .collect::<Result<Vec<_>>>()?;
                Ok(ComplexCurve{x:x.clone(),y:values})
            }
            Self::Real{..}=>Err(Error::Invalid("Complex phase-bearing transfer data is required".into())),
        }
    }
    pub fn as_transfer(&self)->Result<ComplexCurve>{
        match self{
            Self::Complex{x,y}=>{
                let mut result=ComplexCurve{x:vec![],y:vec![]};
                for (&f,value) in x.iter().zip(y){
                    if f<=0.0{continue;}
                    result.x.push(f);
                    result.y.push(value.ok_or_else(||Error::Invalid("Transfer has missing internal frequency samples".into()))?);
                }
                result.validate()?;Ok(result)
            }
            _=>Err(Error::Invalid("Complex phase-bearing transfer data is required".into())),
        }
    }
}
#[derive(Debug,Clone,Serialize,Deserialize,Default)]
pub struct Provenance{
    pub description:String,
    pub source_files:Vec<String>,
    pub parent_ids:Vec<u64>,
    pub analysis_options:Option<crate::analysis::AnalysisOptions>,
    #[serde(default)]pub metadata:std::collections::BTreeMap<String,serde_json::Value>,
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct WorkspaceCurve{
    pub id:u64,
    pub name:String,
    pub trace:TraceKind,
    pub unit:String,
    pub data:CurveData,
    pub provenance:Provenance,
    pub nonpositive_clipped:bool,
}

const DB_PROFILE_SOURCE: &str = "db_profile_source";
const DERIVED_PSD_UNIT: &str = "derived_psd_unit";
const NO_DERIVED_PSD: &str = "no_derived_psd";

pub type MeasuredInput<'a> = dyn Fn(&Document, &WorkspaceCurve) -> Result<Option<(RealCurve, f64)>> + 'a;

#[derive(Default)]
struct DerivationProjection<'a> {
    mode: PsdResult,
    retain_psd: bool,
    measured_input: Option<&'a MeasuredInput<'a>>,
}

#[derive(Serialize, Deserialize)]
struct DbProfileSource {
    data: CurveData,
    manual_points: Option<RealCurve>,
}

impl WorkspaceCurve {
    pub fn vc_reference(level: crate::vc::Level, spectrum: RealCurve) -> Self {
        Self {
            id: 0,
            name: level.name().into(),
            trace: TraceKind::Psd,
            unit: "(m/s^2)^2/Hz".into(),
            data: CurveData::real(spectrum),
            provenance: Provenance {
                description: "VC 加速度 PSD".into(),
                metadata: [("vc_reference".into(), level.name().into())].into(),
                ..Default::default()
            },
            nonpositive_clipped: false,
        }
    }

    pub fn vc_reference_level(&self) -> Option<crate::vc::Level> {
        crate::vc::Level::from_name(self.provenance.metadata.get("vc_reference")?.as_str()?)
    }

    pub fn vc_level(&self) -> Option<crate::vc::Level> {
        let metadata = &self.provenance.metadata;
        self.vc_reference_level().or_else(|| crate::vc::Level::from_name(metadata.get("vc_derived_from")?.as_str()?))
    }

    pub fn derivation_view_mode(&self) -> Option<PsdResult> {
        self.provenance.metadata.get("derived_psd_result")
            .and_then(|value| serde_json::from_value(value.clone()).ok())
    }

    pub fn has_transfer_phase(&self) -> bool {
        self.trace == TraceKind::Frf && matches!(self.data, CurveData::Complex { .. })
            && self.provenance.metadata.get("frf_encoding").and_then(serde_json::Value::as_str) != Some("magnitude_only_db")
    }

    pub fn transfer_control_points(&self) -> Option<RealCurve> {
        self.provenance.metadata.get("manual_transfer_points")
            .and_then(|points| serde_json::from_value(points.clone()).ok())
    }

    pub fn db_control_points(&self) -> Option<RealCurve> {
        self.transfer_control_points().or_else(|| self.provenance.metadata.get("db_control_points")
            .and_then(|points| serde_json::from_value(points.clone()).ok()))
            .or_else(|| self.result_psd_control_points())
    }

    pub fn result_psd_control_points(&self) -> Option<RealCurve> {
        self.provenance.metadata.get(RESULT_PSD_CONTROL)
            .and_then(|points| serde_json::from_value(points.clone()).ok())
    }

    pub fn result_psd_profile_label(&self) -> Option<&str> {
        self.provenance.metadata.get(RESULT_PSD_LABEL)?.as_str()
    }

    pub fn db_profile_source(&self) -> Result<Option<CurveData>> {
        Ok(self.saved_db_profile()?.map(|source| source.data))
    }

    fn saved_db_profile(&self) -> Result<Option<DbProfileSource>> {
        self.provenance.metadata.get(DB_PROFILE_SOURCE).cloned()
            .map(serde_json::from_value).transpose().map_err(Into::into)
    }

    pub fn can_reset_db_profile(&self) -> bool {
        self.provenance.metadata.contains_key(DB_PROFILE_SOURCE)
            || self.result_psd_control_points().is_some()
    }

    pub fn apply_edited_transfer_options(&self, options: &mut DerivationOptions) {
        if self.can_reset_db_profile() && self.transfer_control_points().is_none() {
            // An edited archive already contains absolute FRF magnitudes.
            options.transfer_factor = 1.;
            options.transfer_profile = None;
        }
    }

    pub fn regularizes_transfer(&self, options: &DerivationOptions) -> Result<bool> {
        if options.direction != curves::Direction::TopToBase || options.regularization_floor <= 0. {
            return Ok(false);
        }
        let mut options = options.clone();
        self.apply_edited_transfer_options(&mut options);
        let threshold = options.regularization_floor.max(f64::EPSILON);
        if options.transfer_profile.is_some() {
            let transfer = self.data.as_transfer()?;
            if let Some(edited) = options.edited_transfer(&transfer)? {
                return Ok(edited.y.iter().any(|value| value.norm() <= threshold));
            }
        }
        let CurveData::Complex { x, y } = &self.data else { return Ok(false); };
        Ok(x.iter().zip(y).any(|(&frequency, value)| frequency > 0.
            && value.is_some_and(|value| (value * options.transfer_factor).norm() <= threshold)))
    }

    fn retained_points(&self) -> usize {
        let original = self.provenance.metadata.get(DB_PROFILE_SOURCE)
            .and_then(|source| source["data"]["x"].as_array()).map_or(0, Vec::len);
        let coherence = self.provenance.metadata.get(PROFILE_KEY)
            .and_then(|profile| profile["curve"]["x"].as_array()).map_or(0, Vec::len);
        let recipe_time = self.provenance.metadata.get("recipe_measured_input")
            .and_then(|input| input["time"]["x"].as_array()).map_or(0, Vec::len);
        self.data.axis().len().saturating_add(original).saturating_add(coherence).saturating_add(recipe_time)
    }

    pub fn sample_buffer_bytes(&self) -> usize {
        use std::mem::size_of_val;
        let values = match &self.data {
            CurveData::Real { y, .. } => size_of_val(y.as_slice()),
            CurveData::Complex { y, .. } => size_of_val(y.as_slice()),
        };
        size_of_val(self.data.axis()) + values
    }

    pub fn psd_ratio_units(&self) -> Option<(&str, &str)> {
        let metadata = &self.provenance.metadata;
        if metadata.get("transfer_source").and_then(serde_json::Value::as_str) != Some("psd_ratio") {
            return None;
        }
        metadata.get("source_reference_unit").and_then(serde_json::Value::as_str)
            .zip(metadata.get("source_response_unit").and_then(serde_json::Value::as_str))
    }
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Document{
    pub format:String,
    pub version:u32,
    pub title:String,
    pub next_id:u64,
    pub curves:Vec<WorkspaceCurve>,
    #[serde(default)]
    pub log_sources:std::collections::BTreeMap<String,crate::logs::Source>,
}
impl Default for Document{
    fn default()->Self{Self{format:"pythonvna-native-workspace".into(),version:1,title:"工作区".into(),next_id:1,curves:vec![],log_sources:Default::default()}}
}
impl Document{
    pub fn sample_buffer_bytes(&self) -> usize {
        self.curves.iter().map(WorkspaceCurve::sample_buffer_bytes).sum()
    }

    pub fn validate(&self)->Result<()>{
        if self.format!="pythonvna-native-workspace"||self.version!=1||self.curves.len()>MAX_WORKSPACE_CURVES||self.next_id==0{
            return Err(Error::Invalid("Unsupported or oversized workspace document".into()));
        }
        if self.log_sources.len()>1024{return Err(Error::Invalid("工作区日志数据源过多".into()));}
        for (key,source) in &self.log_sources{
            if key.is_empty()||key.len()>128{return Err(Error::Invalid("日志数据源标识无效".into()));}
            source.validate()?;
        }
        let mut identities=HashSet::new();let mut names=HashSet::new();let mut total=0usize;
        for curve in &self.curves{
            if curve.id==0||curve.id>=self.next_id||!identities.insert(curve.id)
                ||curve.name.trim().is_empty()||curve.name.len()>1024||!names.insert(&curve.name){
                return Err(Error::Invalid("Invalid or duplicate workspace curve identity/name".into()));
            }
            curve.data.validate()?;
            total=total.checked_add(curve.retained_points()).ok_or_else(||Error::Invalid("Workspace size overflow".into()))?;
            if total>MAX_WORKSPACE_POINTS{return Err(Error::Invalid("Workspace exceeds the in-memory value limit".into()));}
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    pub undo: Vec<Document>,
    pub redo: Vec<Document>,
}

impl History {
    pub fn validate(&self) -> Result<()> {
        let count = self.undo.len().saturating_add(self.redo.len());
        let points = self.undo.iter().chain(&self.redo)
            .flat_map(|document| &document.curves)
            .fold(0usize, |total, curve| total.saturating_add(curve.retained_points()));
        if count > 32 || points > 2_000_000 {
            return Err(Error::Invalid("工程曲线历史超出容量上限".into()));
        }
        for document in self.undo.iter().chain(&self.redo) {
            document.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Workspace{
    pub document:Arc<Document>,
    undo:Vec<Document>,
    redo:Vec<Document>,
}
impl Default for Workspace{fn default()->Self{Self{document:Arc::default(),undo:vec![],redo:vec![]}}}
impl Workspace{
    pub fn from_document(document:Document)->Result<Self>{
        document.validate()?;Ok(Self{document:Arc::new(document),undo:vec![],redo:vec![]})
    }
    pub fn from_history(mut document: Arc<Document>, history: History) -> Result<Self> {
        document.validate()?;
        history.validate()?;
        let next_id = history.undo.iter().chain(&history.redo)
            .map(|snapshot| snapshot.next_id).fold(document.next_id, u64::max);
        if next_id != document.next_id {
            Arc::make_mut(&mut document).next_id = next_id;
        }
        Ok(Self { document, undo: history.undo, redo: history.redo })
    }
    pub fn history(&self) -> History {
        History { undo: self.undo.clone(), redo: self.redo.clone() }
    }
    pub fn can_undo(&self)->bool{!self.undo.is_empty()}
    pub fn can_redo(&self)->bool{!self.redo.is_empty()}
    fn values(document:&Document)->usize{document.curves.iter().map(WorkspaceCurve::retained_points).sum()}
    fn checkpoint(&mut self){
        if Self::values(&self.document)>2_000_000{self.undo.clear();}
        else{
            self.undo.push(self.document.as_ref().clone());
            while self.undo.len()>32||self.undo.iter().map(Self::values).sum::<usize>()>2_000_000{self.undo.remove(0);}
        }
        self.redo.clear();
    }
    fn limit_history(&mut self) {
        while self.undo.len() + self.redo.len() > 32
            || self.undo.iter().chain(&self.redo).map(Self::values).sum::<usize>() > 2_000_000
        {
            if !self.undo.is_empty() { self.undo.remove(0); }
            else if !self.redo.is_empty() { self.redo.remove(0); }
        }
    }
    fn unique_name(&self,requested:&str,except:Option<u64>)->String{
        let root=if requested.trim().is_empty(){"曲线"}else{requested.trim()};
        let exists=|name:&str|self.document.curves.iter().any(|v|Some(v.id)!=except&&v.name==name);
        if !exists(root){return root.into();}
        let mut index=2;
        loop{let name=format!("{root} ({index})");if !exists(&name){return name;}index+=1;}
    }
    pub fn curve(&self,id:u64)->Result<&WorkspaceCurve>{
        self.document.curves.iter().find(|v|v.id==id).ok_or_else(||Error::Invalid(format!("Workspace curve {id} does not exist")))
    }
    fn register_log_source(document:&mut Document,curve:&mut WorkspaceCurve)->Result<()>{
        if let Some(source)=curve.provenance.metadata.remove("log_source_document"){
            let source:crate::logs::Source=serde_json::from_value(source)?;source.validate()?;
            let key=curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str)
                .ok_or_else(||Error::Invalid("日志曲线缺少数据源标识".into()))?.to_string();
            if document.log_sources.get(&key).map_or(false,|v|v!=&source){
                return Err(Error::Invalid("日志数据源标识对应不同内容".into()));
            }
            document.log_sources.insert(key,source);
        }
        Ok(())
    }
    pub fn portable_curve(&self,id:u64)->Result<WorkspaceCurve>{
        let mut curve=self.curve(id)?.clone();
        if let Some(source)=curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str)
            .and_then(|key|self.document.log_sources.get(key)){
            curve.provenance.metadata.insert("log_source_document".into(),serde_json::to_value(source)?);
        }
        Ok(curve)
    }
    fn add(&mut self,mut curve:WorkspaceCurve)->Result<u64>{
        curve.data.validate()?;
        let id=self.document.next_id;
        let next=id.checked_add(1).ok_or_else(||Error::Invalid("Workspace identity space exhausted".into()))?;
        curve.id=id;curve.name=self.unique_name(&curve.name,None);
        let mut candidate=self.document.as_ref().clone();
        Self::register_log_source(&mut candidate,&mut curve)?;
        candidate.next_id=next;candidate.curves.push(curve);
        candidate.validate()?;
        self.checkpoint();self.document=Arc::new(candidate);Ok(id)
    }
    pub fn add_analysis(&mut self,result:&AnalysisResult,channel:usize,trace:TraceKind)->Result<u64>{
        self.add(Self::analysis_curve(result, channel, trace)?)
    }
    pub fn analysis_curve(result:&AnalysisResult,channel:usize,trace:TraceKind)->Result<WorkspaceCurve>{
        let source=result.channels.get(channel).ok_or_else(||Error::Invalid("Invalid analysis channel".into()))?;
        let reference=&result.channels[result.options.reference_channel];
        let (data,unit)=match trace{
            TraceKind::Fft=>(CurveData::complex(ComplexCurve{x:result.fft_frequencies.clone(),y:source.fft.clone()}),source.unit.clone()),
            TraceKind::Frf=>(CurveData::complex(ComplexCurve{x:result.frequencies.clone(),y:source.frf.clone()}),
                format!("{}/{}",source.source_unit,reference.source_unit)),
            TraceKind::CrossSpectrum=>(CurveData::complex(ComplexCurve{x:result.frequencies.clone(),y:source.cross_psd.clone()}),
                format!("{}*{}/Hz",source.source_unit,reference.source_unit)),
            _=>{
                let curve=result.curve(channel,trace,&PowerDisplay{mode:ValueMode::Power,..Default::default()})?;
                let unit=match trace{TraceKind::Psd=>crate::units::density(&source.unit),TraceKind::Autospectrum=>crate::units::squared(&source.unit),
                    TraceKind::Coherence=>String::new(),TraceKind::ThirdOctave=>"um/s".into(),
                    TraceKind::DynamicStiffness=>"N/m".into(),
                    TraceKind::AutoCorrelation=>crate::units::squared(&source.source_unit),
                    TraceKind::CrossCorrelation=>format!("{}*{}",source.source_unit,reference.source_unit),
                    TraceKind::ImpulseResponse=>format!("{}/{}",source.source_unit,reference.source_unit),
                    _=>source.unit.clone()};
                (CurveData::real(curve),unit)
            }
        };
        Ok(WorkspaceCurve{id:0,name:format!("{} · {} · {:?}",result.title,source.name,trace),trace,unit,data,
            provenance:Provenance{description:"离线分析结果".into(),source_files:vec![result.title.clone()],parent_ids:vec![],
                analysis_options:Some(result.options.clone()),
                metadata:[("sample_rate_hz".into(), result.sample_rate.into())].into()},nonpositive_clipped:false})
    }
    pub fn add_curves(&mut self,curves:Vec<WorkspaceCurve>)->Result<Vec<u64>>{
        self.add_curves_checked(curves, || false)
    }

    pub fn add_source_curves(
        &mut self, curves: Vec<WorkspaceCurve>, cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Vec<u64>> {
        self.add_curves_checked(curves, || cancel.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn add_curves_checked(&mut self, curves: Vec<WorkspaceCurve>, cancelled: impl FnOnce() -> bool) -> Result<Vec<u64>> {
        let (document, ids) = self.prepare_curves(curves)?;
        if cancelled() { return Err(Error::Invalid("已取消导入曲线".into())); }
        self.checkpoint();
        self.document = Arc::new(document);
        Ok(ids)
    }

    pub fn close_source_curves(&mut self, ids: &HashSet<u64>, log_keys: &HashSet<String>) {
        let keep = |curve: &WorkspaceCurve| !ids.contains(&curve.id);
        let prune_logs = |document: &mut Document| {
            let remaining: HashSet<_> = document.curves.iter().filter_map(|curve|
                curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str)).collect();
            document.log_sources.retain(|key, _| !log_keys.contains(key) || remaining.contains(key.as_str()));
        };
        if let Some(document) = Arc::get_mut(&mut self.document) {
            document.curves.retain(keep);
            prune_logs(document);
        } else {
            let previous = self.document.as_ref();
            let curves: Vec<_> = previous.curves.iter().filter(|curve| keep(curve)).cloned().collect();
            let remaining: HashSet<_> = curves.iter().filter_map(|curve|
                curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str)).collect();
            let log_sources = previous.log_sources.iter().filter(|(key, _)|
                !log_keys.contains(*key) || remaining.contains(key.as_str()))
                .map(|(key, source)| (key.clone(), source.clone())).collect();
            self.document = Arc::new(Document {
                format: previous.format.clone(), version: previous.version, title: previous.title.clone(),
                next_id: previous.next_id, curves, log_sources,
            });
        }
        for document in self.undo.iter_mut().chain(&mut self.redo) {
            document.curves.retain(keep);
            prune_logs(document);
        }
    }

    fn prepare_curves(&self, curves: Vec<WorkspaceCurve>) -> Result<(Document, Vec<u64>)> {
        if curves.is_empty(){return Err(Error::Invalid("没有待导入曲线".into()));}
        if self.document.curves.len().saturating_add(curves.len()) > MAX_WORKSPACE_CURVES {
            return Err(Error::Invalid(format!(
                "工作区最多保存 {MAX_WORKSPACE_CURVES} 条曲线，请关闭不使用的数据源"
            )));
        }
        if Self::values(&self.document).saturating_add(curves.iter().map(WorkspaceCurve::retained_points).sum::<usize>())
            > MAX_WORKSPACE_POINTS
        {
            return Err(Error::Invalid("本次导入会使工作区超过 3200 万数据点，请关闭不使用的数据源后再加载".into()));
        }
        let mut document=self.document.as_ref().clone();let mut ids=vec![];
        let mut names=document.curves.iter().map(|c|c.name.clone()).collect::<HashSet<_>>();
        for mut curve in curves{
            Self::register_log_source(&mut document,&mut curve)?;
            curve.data.validate()?;
            curve.id=document.next_id;
            document.next_id=document.next_id.checked_add(1).ok_or_else(||Error::Invalid("Workspace identity space exhausted".into()))?;
            let root=if curve.name.trim().is_empty(){"曲线".to_string()}else{curve.name.trim().to_string()};
            let mut name=root.clone();let mut index=2;
            while names.contains(&name){name=format!("{root} ({index})");index+=1;}
            names.insert(name.clone());curve.name=name;ids.push(curve.id);document.curves.push(curve);
        }
        document.validate()?;
        Ok((document, ids))
    }
    pub fn adjust_source_frequency_axes(&mut self, replacements: &[(u64, WorkspaceCurve)]) -> Result<()> {
        let by_id: std::collections::HashMap<_, _> = replacements.iter().map(|(id, curve)| (*id, curve)).collect();
        for document in std::iter::once(Arc::make_mut(&mut self.document)).chain(self.undo.iter_mut()).chain(self.redo.iter_mut()) {
            for curve in &mut document.curves {
                let Some(replacement) = by_id.get(&curve.id) else { continue; };
                let axis = replacement.data.axis();
                let current_axis = match &mut curve.data {
                    CurveData::Real { x, .. } | CurveData::Complex { x, .. } => x,
                };
                if current_axis.len() != axis.len() || curve.trace != replacement.trace {
                    return Err(Error::Invalid("原始频谱的点数或类型已经变化".into()));
                }
                current_axis.copy_from_slice(axis);
                for key in ["sample_frequency_hz", "update_rate", "effective_sample_rate_hz"] {
                    if let Some(value) = replacement.provenance.metadata.get(key) {
                        curve.provenance.metadata.insert(key.into(), value.clone());
                    }
                }
            }
            document.validate()?;
        }
        Ok(())
    }
    pub fn refresh_source_curves(&mut self, ids: &[u64], curves: &[WorkspaceCurve]) -> Result<()> {
        if ids.len() != curves.len() {
            return Err(Error::Invalid("原始曲线数量已变化，请重新导入该数据源".into()));
        }
        if ids.iter().collect::<HashSet<_>>().len() != ids.len() {
            return Err(Error::Invalid("原始曲线标识重复，请重新导入该数据源".into()));
        }
        for document in std::iter::once(Arc::make_mut(&mut self.document)).chain(self.undo.iter_mut()).chain(self.redo.iter_mut()) {
            // The first imported log curve carries the source metadata even if that curve was removed.
            for curve in curves {
                if curve.provenance.metadata.contains_key("log_source_document") {
                    Self::register_log_source(document, &mut curve.clone())?;
                }
            }
            for (&id, fresh) in ids.iter().zip(curves) {
                let Some(current) = document.curves.iter_mut().find(|curve| curve.id == id) else { continue; };
                if current.trace != fresh.trace || current.unit != fresh.unit
                    || current.provenance.source_files != fresh.provenance.source_files
                    || ["vna_channel_number", "vna_reference_number", "source_response_number",
                        "source_reference_number", "log_channel"].iter().any(|&key| {
                        current.provenance.metadata.get(key) != fresh.provenance.metadata.get(key)
                    })
                {
                    return Err(Error::Invalid("原始曲线的通道或类型已变化，请重新导入该数据源".into()));
                }
                let mut fresh = fresh.clone();
                fresh.provenance.metadata.remove("log_source_document");
                fresh.id = id;
                fresh.name.clone_from(&current.name);
                if let Some(control) = current.db_control_points() {
                    let mut edited = Workspace::default();
                    let document = Arc::make_mut(&mut edited.document);
                    document.curves.push(fresh);
                    document.next_id = id + 1;
                    edited.execute(Command::ApplyDbProfile { id, control })?;
                    fresh = Arc::make_mut(&mut edited.document).curves.pop().unwrap();
                }
                *current = fresh;
            }
            document.log_sources.retain(|key, _| document.curves.iter().any(|curve| {
                curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str) == Some(key.as_str())
            }));
            document.validate()?;
        }
        self.limit_history();
        Ok(())
    }
    fn parent(&self,left:u64,right:u64,description:&str)->Result<Provenance>{
        let a=self.curve(left)?;let b=self.curve(right)?;
        let mut files=a.provenance.source_files.clone();
        files.extend(b.provenance.source_files.clone());files.sort();files.dedup();
        let mut metadata=std::collections::BTreeMap::new();
        let contextual_metadata = |curve: &WorkspaceCurve| curve.provenance.metadata.iter()
            .filter(|(key, _)| !matches!(key.as_str(), DB_PROFILE_SOURCE | PROFILE_KEY))
            .map(|(key, value)| (key.clone(), value.clone())).collect::<serde_json::Map<_, _>>();
        metadata.insert("parent_metadata".into(),serde_json::json!([contextual_metadata(a),contextual_metadata(b)]));
        Ok(Provenance{description:description.into(),source_files:files,parent_ids:vec![left,right],analysis_options:None,metadata})
    }
    fn power_pair(&self,left:u64,right:u64)->Result<(RealCurve,RealCurve,String)>{
        let a=self.curve(left)?;let b=self.curve(right)?;
        if a.trace!=TraceKind::Psd||b.trace!=TraceKind::Psd||a.unit!=b.unit{
            return Err(Error::Invalid("PSD operations require matching physical units and PSD types".into()));
        }
        Ok((a.data.as_real()?,b.data.as_real()?,a.unit.clone()))
    }

    fn psd_transfer(&self, base: u64, response: u64, name: String) -> Result<WorkspaceCurve> {
        if base == response {
            return Err(Error::Invalid("请选择两条不同的 PSD 曲线".into()));
        }
        let base_curve = self.curve(base)?;
        let response_curve = self.curve(response)?;
        let amplitude_unit = |curve: &WorkspaceCurve| crate::units::density_base(&curve.unit)
            .ok_or_else(|| Error::Invalid(format!("{} 缺少 PSD 密度单位", curve.name)));
        let power = |curve: &WorkspaceCurve| match &curve.data {
            CurveData::Real { x, y } if curve.trace == TraceKind::Psd => Ok(RealCurve {
                x: x.clone(), y: y.iter().map(|value| value.unwrap_or(f64::NAN)).collect(),
            }),
            _ => Err(Error::Invalid("PSD 比值传递率需要两条实数 PSD 曲线".into())),
        };
        let reference_unit = amplitude_unit(base_curve)?;
        let response_unit = amplitude_unit(response_curve)?;
        let data = curves::psd_transfer(&power(base_curve)?, &power(response_curve)?)?;
        let mut provenance = self.parent(base, response, "PSD 比值传递率（仅幅值）")?;
        provenance.metadata.extend([
            ("frf_encoding".into(), "magnitude_only_db".into()),
            ("source_reference_unit".into(), reference_unit.clone().into()),
            ("source_response_unit".into(), response_unit.clone().into()),
            ("transfer_source".into(), "psd_ratio".into()),
        ]);
        let unit = if reference_unit == response_unit { "1".into() }
            else { format!("{response_unit}/{reference_unit}") };
        let name = if name.trim().is_empty() {
            format!("{} → {} · PSD 比值", base_curve.name, response_curve.name)
        } else { name };
        Ok(WorkspaceCurve { id: 0, name, trace: TraceKind::Frf, unit, data: CurveData::complex(data),
            provenance, nonpositive_clipped: false })
    }

    fn derived_curve(
        &self, id: u64, transfer_id: u64, name: String, output_unit: String,
        trace: TraceKind, options: &DerivationOptions, coherence_id: Option<u64>,
    ) -> Result<WorkspaceCurve> {
        self.project_derivation(id, transfer_id, name, output_unit, trace, options, coherence_id,
            DerivationProjection::default()).map(|(curve, _)| curve)
    }

    fn project_derivation(
        &self, id: u64, transfer_id: u64, name: String, output_unit: String,
        trace: TraceKind, options: &DerivationOptions, coherence_id: Option<u64>,
        projection: DerivationProjection<'_>,
    ) -> Result<(WorkspaceCurve, Option<DerivationPsdBasis>)> {
        let source = self.curve(id)?;
        let transfer = self.curve(transfer_id)?;
        if source.trace != trace || transfer.trace != TraceKind::Frf || output_unit.trim().is_empty() {
            return Err(Error::Invalid("派生需要匹配的输入曲线、复数 FRF 和结果单位".into()));
        }
        options.input_unit_warning(&derivation_input_unit(source))?;
        if trace == TraceKind::Time && !transfer.has_transfer_phase() {
            return Err(Error::Invalid("时域派生需要带相位的 FRF；此传递率可用于 PSD 派生或近似时域合成".into()));
        }
        if let Some((reference_unit, response_unit)) = transfer.psd_ratio_units() {
            let (input_unit, result_unit) = match options.direction {
                crate::curves::Direction::BaseToTop => (reference_unit, response_unit),
                crate::curves::Direction::TopToBase => (response_unit, reference_unit),
            };
            if crate::units::density_base(&source.unit).as_deref() != Some(input_unit) {
                return Err(Error::Invalid(format!("此方向需要 {} 的输入 PSD", crate::units::density(input_unit))));
            }
            if options.output_quantity.is_none()
                && crate::units::density_base(&output_unit).as_deref() != Some(result_unit) {
                return Err(Error::Invalid(format!("此方向的结果单位应为 {}", crate::units::density(result_unit))));
            }
        }
        let vc_input = source.vc_reference_level().filter(|_| {
            trace == TraceKind::Psd && source.db_control_points().is_none()
        });
        let input = if let Some(level) = vc_input {
            level.acceleration_on_grid(transfer.data.axis())?
        } else {
            source.data.as_real()?
        };
        let description = if transfer.has_transfer_phase() { "复数 FRF 派生" } else { "幅值传递率派生" };
        let transfer_data = transfer.data.as_transfer()?;
        let mut provenance = self.parent(id, transfer_id, description)?;
        if let Some(level) = source.vc_level() {
            provenance.metadata.insert("vc_derived_from".into(), level.name().into());
        }
        let mut options = options.clone();
        if let Some(quantity) = &options.output_quantity {
            let unit = quantity.conversion()?.unit;
            let expected = if trace == TraceKind::Psd { crate::units::density(&unit) } else { unit };
            if output_unit != expected {
                return Err(Error::Invalid(format!("配方物理量换算的结果单位应为 {expected}")));
            }
        }
        let automatic_source = if let Some(coherence_id) = coherence_id {
            let coherence = self.curve(coherence_id)?;
            if trace != TraceKind::Psd || coherence.trace != TraceKind::Coherence {
                return Err(Error::Invalid("PSD 相干性修正需要相干性曲线".into()));
            }
            options.coherence = Some(coherence.data.as_real()?);
            options.automatic_coherence = false;
            provenance.parent_ids.push(coherence_id);
            None
        } else if trace == TraceKind::Psd && options.automatic_coherence && options.coherence.is_none() {
            transfer.provenance.metadata.get(PROFILE_KEY).map(|profile| {
                let profile: transfer_coherence::Profile = serde_json::from_value(profile.clone())?;
                options.coherence = Some(profile.curve);
                Ok::<_, Error>(profile.source)
            }).transpose()?
        } else {
            None
        };
        record_derivation(&mut provenance, &options, automatic_source);
        transfer.apply_edited_transfer_options(&mut options);
        if trace == TraceKind::Time {
            if source.provenance.metadata.contains_key("log_source") {
                return Err(Error::Invalid("原始日志不适用于时域 FRF 派生".into()));
            }
            let sample_rate = crate::resample::uniform_rate(&input.x)?;
            provenance.metadata.insert("sample_rate_hz".into(), sample_rate.into());
            if source.provenance.metadata.get("synthetic").is_some_and(|value| value == true) {
                provenance.metadata.insert("synthetic".into(), true.into());
            }
            let result = curves::derive_time(&input, sample_rate, &transfer_data, &options)?;
            let mut curve = WorkspaceCurve { id: 0, name, trace, unit: output_unit,
                data: CurveData::real(result), provenance, nonpositive_clipped: false };
            verification::record(&mut curve, None)?;
            return Ok((curve, None));
        }
        if trace != TraceKind::Psd {
            return Err(Error::Invalid("仅支持 PSD 或时域曲线派生".into()));
        }

        let power = if vc_input.is_some() {
            curves::derive_power_on_grid(input, &transfer_data, &options, Some(source.data.axis()))?
        } else {
            curves::derive_power_if_available(&input, &transfer_data, &options)?
        };
        let measured = if (projection.mode == PsdResult::ApproximateTime || power.is_none())
            && transfer.has_transfer_phase()
        {
            match projection.measured_input {
                Some(measured_input) => measured_input(&self.document, source)?,
                None => None,
            }
        } else {
            None
        };
        if let Some(rate) = source.provenance.metadata.get("sample_rate_hz") {
            provenance.metadata.insert("sample_rate_hz".into(), rate.clone());
        }
        let power = power.map(|result| WorkspaceCurve {
            id: 0, name: name.clone(), trace, unit: output_unit.clone(),
            data: CurveData::real(result), provenance: provenance.clone(), nonpositive_clipped: false,
        });
        let basis = if projection.retain_psd && projection.mode != PsdResult::Psd {
            power.as_ref().map(|curve| DerivationPsdBasis::from_result(curve, source))
        } else {
            None
        };
        let curve = if let Some((samples, rate)) = measured {
            let unit = crate::units::density_base(&output_unit)
                .ok_or_else(|| Error::Invalid("近似时域批量派生需要明确的结果 PSD 密度单位".into()))?;
            let result = curves::derive_time(&samples, rate, &transfer_data, &options.for_measured_time())?;
            provenance.metadata.insert("sample_rate_hz".into(), rate.into());
            provenance.metadata.insert("derived_psd_result".into(), serde_json::to_value(projection.mode)?);
            provenance.metadata.insert(DERIVED_PSD_UNIT.into(), output_unit.into());
            if power.is_none() {
                provenance.metadata.insert(NO_DERIVED_PSD.into(), true.into());
            }
            let mut curve = WorkspaceCurve { id: 0, name, trace: TraceKind::Time, unit,
                data: CurveData::real(result), provenance, nonpositive_clipped: false };
            verification::record(&mut curve, power.as_ref())?;
            curve
        } else {
            let mut curve = power.ok_or_else(|| Error::Invalid("换算未得到有效 PSD 或实测时域结果".into()))?;
            verification::record(&mut curve, None)?;
            projection.mode.apply(&mut curve, source)?;
            curve
        };
        Ok((curve, basis))
    }

    pub fn derive_batch(&mut self, batch: BatchDerivation, cancelled: impl Fn() -> bool) -> Result<Vec<u64>> {
        self.derive_batch_inner(batch, cancelled, false, None, None).map(|(ids, _)| ids)
    }

    pub fn derive_batch_with_display(
        &mut self, batch: BatchDerivation, measured_input: &MeasuredInput<'_>, cancelled: impl Fn() -> bool,
    ) -> Result<(Vec<u64>, BTreeMap<u64, DerivationPsdBasis>)> {
        self.derive_batch_inner(batch, cancelled, true, Some(measured_input), None)
    }

    pub fn derive_batch_interactive(
        &mut self, batch: BatchDerivation, measured_input: &MeasuredInput<'_>,
        cancelled: impl Fn() -> bool, observe: &mut dyn FnMut(usize, batch::BatchStep),
    ) -> Result<(Vec<u64>, BTreeMap<u64, DerivationPsdBasis>)> {
        self.derive_batch_inner(batch, cancelled, true, Some(measured_input), Some(observe))
    }

    pub fn derive_selected_batch(
        &mut self, batch: BatchDerivation<DerivationTarget>, measured_input: &MeasuredInput<'_>,
        prepare_input: impl Fn(u64, usize, TraceKind) -> Result<WorkspaceCurve>,
        cancelled: impl Fn() -> bool, observe: &mut dyn FnMut(usize, batch::BatchStep),
    ) -> Result<(BatchDerivation, Vec<u64>, BTreeMap<u64, DerivationPsdBasis>)> {
        if !(1..=128).contains(&batch.targets.len()) {
            return Err(Error::Invalid("请选择 1 到 128 条曲线进行批量派生".into()));
        }
        let mut additions = Vec::new();
        let mut staged_points = Self::values(&self.document);
        let mut resolved = Vec::with_capacity(batch.targets.len());
        let mut failures = BTreeMap::new();
        for (index, &target) in batch.targets.iter().enumerate() {
            let existing = target.resolve_for_trace(&self.document.curves, batch.trace);
            let prepared = match target {
                DerivationTarget::Curve(_) => None,
                DerivationTarget::Vc(level) if existing.is_none() => {
                    Some(Ok(WorkspaceCurve::vc_reference(level, level.acceleration_psd())))
                }
                DerivationTarget::Dataset { dataset, channel } if !cancelled() => {
                    Some(prepare_input(dataset, channel, batch.trace))
                }
                _ => None,
            };
            match prepared {
                Some(Ok(curve)) => {
                    let reused = existing.filter(|id| self.curve(*id).is_ok_and(|current| {
                        current.unit == curve.unit && current.data == curve.data
                            && current.provenance.source_files == curve.provenance.source_files
                            && current.provenance.analysis_options == curve.provenance.analysis_options
                            && curve.provenance.metadata.get("python_series_label").map_or(true, |label| {
                                current.provenance.metadata.get("python_series_label") == Some(label)
                            })
                    }));
                    if let Some(id) = reused {
                        resolved.push(Ok(id));
                    } else if let Some(position) = additions.iter().position(|(source, _)| *source == target) {
                        resolved.push(Err(position));
                    } else {
                        let points = staged_points.saturating_add(curve.retained_points());
                        if points <= MAX_WORKSPACE_POINTS
                            && self.document.curves.len() + additions.len() < MAX_WORKSPACE_CURVES
                        {
                            resolved.push(Err(additions.len()));
                            additions.push((target, curve));
                            staged_points = points;
                        } else {
                            failures.insert(index, "工作区已达容量上限，无法准备此目标".into());
                            resolved.push(Ok(0));
                        }
                    }
                }
                Some(Err(error)) => {
                    failures.insert(index, error.to_string());
                    resolved.push(Ok(0));
                }
                None => resolved.push(Ok(existing.unwrap_or(0))),
            }
        }
        let (mut staged, added_ids) = if additions.is_empty() {
            (None, Vec::new())
        } else {
            let (document, ids) = self.prepare_curves(additions.into_iter().map(|(_, curve)| curve).collect())?;
            (Some(Self { document: Arc::new(document), undo: Vec::new(), redo: Vec::new() }), ids)
        };
        let batch = batch.with_targets(resolved.into_iter()
            .map(|id| id.unwrap_or_else(|position| added_ids[position])).collect());
        let (ids, bases) = staged.as_mut().unwrap_or(self)
            .derive_batch_interactive(batch.clone(), measured_input, cancelled, &mut |index, step| {
                let step = match (step, failures.get(&index)) {
                    (batch::BatchStep::Failed(_), Some(error)) => batch::BatchStep::Failed(error.clone()),
                    (step, _) => step,
                };
                observe(index, step);
            })?;
        if let Some(staged) = staged {
            if !ids.is_empty() {
                self.checkpoint();
                self.document = staged.document;
            }
        }
        Ok((batch, ids, bases))
    }

    fn derive_batch_inner(
        &mut self, batch: BatchDerivation, cancelled: impl Fn() -> bool, retain_psd: bool,
        measured_input: Option<&MeasuredInput<'_>>,
        observe: Option<&mut dyn FnMut(usize, batch::BatchStep)>,
    ) -> Result<(Vec<u64>, BTreeMap<u64, DerivationPsdBasis>)> {
        if batch.targets.is_empty() || batch.targets.len() > 128 {
            return Err(Error::Invalid("请选择 1 到 128 条曲线进行批量派生".into()));
        }
        if batch.result != PsdResult::Psd && batch.trace != TraceKind::Psd {
            return Err(Error::Invalid("所选结果类型需要 PSD 输入".into()));
        }
        let interactive = observe.is_some();
        let first = if interactive {
            let mut sources = batch.targets.iter().filter_map(|id| self.curve(*id).ok());
            sources.clone().find(|source| !crate::units::is_dimensionless(&derivation_input_unit(source)))
                .or_else(|| sources.next())
        } else {
            Some(self.curve(batch.targets[0])?)
        };
        let approximate = batch.trace == TraceKind::Psd && batch.result == PsdResult::ApproximateTime;
        let amplitude_unit = |curve: &WorkspaceCurve| match curve.trace {
            TraceKind::Psd => crate::units::density_base(&curve.unit),
            TraceKind::Time if approximate => Some(curve.unit.replace('²', "^2").replace(' ', "")),
            _ => None,
        };
        let input_unit = first.and_then(amplitude_unit);
        let transfer = self.curve(batch.transfer)?;
        let regularizes = interactive && transfer.regularizes_transfer(&batch.options).unwrap_or(false);
        let mut seen = HashSet::new();
        let mut total_points = 0usize;
        let mut basis_points = 0;
        let result = batch::collect(&batch.targets, cancelled, || Error::Invalid("已取消批量派生".into()), observe, |id| {
            let source = self.curve(id)?;
            let override_unit = interactive && batch.options.allow_dimensionless
                && crate::units::is_dimensionless(&derivation_input_unit(source));
            let valid_input = if approximate {
                let source_unit = amplitude_unit(source);
                source_unit.is_some() && (source_unit == input_unit || override_unit)
            } else {
                source.trace == batch.trace && (override_unit || first.is_some_and(|first| source.unit == first.unit))
            };
            if !seen.insert(id) || !valid_input {
                batch.options.input_unit_warning(&derivation_input_unit(source))?;
                if approximate {
                    return Err(Error::Invalid("近似时域批量派生需要不同的 PSD 或时程曲线，且物理单位必须相同".into()));
                }
                return Err(Error::Invalid("批量输入曲线必须互不重复，并具有相同的类型和单位".into()));
            }
            let mode = match (batch.trace, batch.result) {
                (TraceKind::Psd, PsdResult::Psd) => "PSD",
                (TraceKind::Psd, PsdResult::Cumulative) => "CumPSD",
                (TraceKind::Psd, PsdResult::Foundation) => "地基振动",
                (TraceKind::Psd, PsdResult::ApproximateTime) => "近似时域",
                _ => "时程",
            };
            let recipe_label = source.provenance.metadata.get("python_series_label").and_then(serde_json::Value::as_str);
            let template = if batch.name_template.trim().is_empty() { "{name} · {mode}" } else { &batch.name_template };
            let name = template.split("{name}").map(|part| part.replace("{mode}", mode))
                .collect::<Vec<_>>().join(recipe_label.unwrap_or(&source.name));
            let direct_time = approximate && source.trace == TraceKind::Time;
            let (trace, output_unit, coherence_id) = if direct_time {
                let unit = crate::units::density_base(&batch.output_unit)
                    .ok_or_else(|| Error::Invalid("近似时域批量派生需要明确的结果 PSD 密度单位".into()))?;
                (TraceKind::Time, unit, None)
            } else {
                (batch.trace, batch.output_unit.clone(), batch.coherence_id)
            };
            let (mut curve, basis) = self.project_derivation(id, batch.transfer, name, output_unit,
                trace, &batch.options, coherence_id,
                DerivationProjection { mode: batch.result, retain_psd, measured_input })?;
            let source_label = source.vc_reference_level().map(|level| level.name())
                .or(recipe_label)
                .unwrap_or(&source.name);
            if let Some(profile) = batch.options.result_psd_profile.as_ref().filter(|profile| {
                profile.matches_target(source_label, batch.options.direction, batch.options.input_factor)
            }) {
                curve.provenance.metadata.insert(RESULT_PSD_CONTROL.into(), serde_json::to_value(&profile.control)?);
                curve.provenance.metadata.insert(RESULT_PSD_LABEL.into(), profile.label.clone().into());
            }
            let next_basis = basis_points + basis.as_ref().map_or(0, |basis| basis.data.axis().len());
            if next_basis > 16_000_000 {
                return Err(Error::Invalid("批量派生的 PSD 基准超过容量限制".into()));
            }
            let next_total = total_points + curve.data.axis().len();
            if next_total > 16_000_000 {
                return Err(Error::Invalid("批量派生结果超过工作区容量".into()));
            }
            basis_points = next_basis;
            total_points = next_total;
            let warning = interactive.then(|| batch_warning(&batch, source, transfer, regularizes))
                .flatten().map(str::to_owned);
            Ok(((curve, basis), warning))
        })?;
        if result.is_empty() {
            return Ok((Vec::new(), BTreeMap::new()));
        }
        let (curves, bases): (Vec<_>, Vec<_>) = result.into_iter().unzip();
        let ids = self.add_curves(curves)?;
        let bases = ids.iter().copied().zip(bases).filter_map(|(id, basis)| Some((id, basis?))).collect();
        Ok((ids, bases))
    }

    /// Refresh the active results in the same workspace transaction as an FRF edit.
    pub fn refresh_transfer_results(
        &mut self,
        transfer: u64,
        ids: &[u64],
        bases: &mut BTreeMap<u64, DerivationPsdBasis>,
        measured_input: &MeasuredInput<'_>,
        cancelled: impl Fn() -> bool,
    ) -> Result<()> {
        if self.curve(transfer)?.trace != TraceKind::Frf {
            return Ok(());
        }
        for id in ids {
            if cancelled() {
                return Err(Error::Invalid("已取消结果重算".into()));
            }
            let Some(index) = self.document.curves.iter().position(|curve| {
                curve.id == *id && curve.provenance.parent_ids.get(1) == Some(&transfer)
            }) else { continue };
            if let Some((curve, basis)) = self.rederive_result(&self.document.curves[index],
                bases.get(id), Some(measured_input), false)? {
                Arc::make_mut(&mut self.document).curves[index] = curve;
                if let Some(basis) = basis {
                    bases.insert(*id, basis);
                } else {
                    bases.remove(id);
                }
            }
        }
        Self::validate_basis_size(bases)?;
        self.document.validate()
    }

    /// Undo and redo restore the plotted curve in the workspace history. Rebuild a changed
    /// result's associated PSD so switching plot modes observes the same historical data.
    pub fn restore_derivation_bases(
        &self, previous: &Document, ids: &[u64], bases: &mut BTreeMap<u64, DerivationPsdBasis>,
    ) -> Result<()> {
        for id in ids {
            let Ok(curve) = self.curve(*id) else { continue };
            let metadata = &curve.provenance.metadata;
            if metadata.get(NO_DERIVED_PSD).and_then(serde_json::Value::as_bool) == Some(true) {
                bases.remove(id);
                continue;
            }
            let basis = bases.get(id);
            if basis.is_none() && !metadata.contains_key(DERIVED_PSD_UNIT) {
                continue;
            }
            let unchanged = |curve: &WorkspaceCurve| {
                previous.curves.iter().find(|old| old.id == curve.id).is_some_and(|old| old.data == curve.data)
            };
            if basis.is_some() && unchanged(curve) && curve.provenance.parent_ids.iter()
                .all(|id| self.curve(*id).is_ok_and(unchanged)) {
                continue;
            }
            if let Some((_, Some(restored))) = self.rederive_result(curve, basis, None, true)? {
                bases.insert(*id, restored);
            }
        }
        Self::validate_basis_size(bases)
    }

    fn validate_basis_size(bases: &BTreeMap<u64, DerivationPsdBasis>) -> Result<()> {
        if bases.values().map(|basis| basis.data.axis().len()).sum::<usize>() > 16_000_000 {
            return Err(Error::Invalid("批量派生的 PSD 基准超过容量限制".into()));
        }
        Ok(())
    }

    fn rederive_result(
        &self, previous: &WorkspaceCurve, basis: Option<&DerivationPsdBasis>,
        measured_input: Option<&MeasuredInput<'_>>, basis_only: bool,
    ) -> Result<Option<(WorkspaceCurve, Option<DerivationPsdBasis>)>> {
        let metadata = &previous.provenance.metadata;
        let Some(arguments) = metadata.get("derivation") else { return Ok(None) };
        let [source, transfer, coherence @ ..] = previous.provenance.parent_ids.as_slice()
            else { return Ok(None) };
        if [source, transfer].into_iter().chain(coherence.first()).any(|id| self.curve(*id).is_err()) {
            return Ok(None);
        }
        let mode = metadata.get("derived_psd_result").cloned()
            .map(serde_json::from_value::<PsdResult>).transpose()?;
        let (trace, unit) = if mode.is_some() {
            let Some(unit) = basis.map(|basis| basis.unit.as_str())
                .or_else(|| metadata.get(DERIVED_PSD_UNIT).and_then(serde_json::Value::as_str))
                else { return Ok(None) };
            (TraceKind::Psd, unit.to_owned())
        } else {
            (previous.trace, previous.unit.clone())
        };
        let options: DerivationOptions = serde_json::from_value(arguments.clone())?;
        let missing_inline_coherence = arguments.get("coherence_correction").and_then(serde_json::Value::as_bool) == Some(true)
            && coherence.is_empty() && options.coherence.is_none()
            && !(options.automatic_coherence && self.curve(*transfer)?.provenance.metadata.contains_key(PROFILE_KEY));
        if missing_inline_coherence {
            return Ok(None);
        }
        let projection = if basis_only { DerivationProjection::default() } else {
            DerivationProjection { mode: mode.unwrap_or_default(), retain_psd: true, measured_input }
        };
        let (mut curve, mut basis) = self.project_derivation(*source, *transfer, previous.name.clone(),
            unit, trace, &options, coherence.first().copied(), projection)?;
        if basis_only && mode.is_some() {
            basis = Some(DerivationPsdBasis::from_result(&curve, self.curve(*source)?));
        }
        if trace == TraceKind::Psd && mode.is_none() {
            if let Some(control) = previous.db_control_points().filter(|_| !metadata.contains_key(RESULT_PSD_CONTROL)) {
                apply_power_edit(&mut curve, &control)?;
            }
        }
        if let Some(control) = metadata.get(RESULT_PSD_CONTROL) {
            curve.provenance.metadata.insert(RESULT_PSD_CONTROL.into(), control.clone());
            if let Some(label) = metadata.get(RESULT_PSD_LABEL) {
                curve.provenance.metadata.insert(RESULT_PSD_LABEL.into(), label.clone());
            }
        }
        curve.id = previous.id;
        Ok(Some((curve, basis)))
    }

    pub fn execute(&mut self,command:Command)->Result<Option<u64>>{
        let id=match command{
            Command::Add{curve}=>Some(self.add(curve)?),
            Command::Rename{id,name}=>{
                self.curve(id)?;let name=self.unique_name(&name,Some(id));
                if name.len()>1024{return Err(Error::Invalid("Curve name is too long".into()));}
                self.checkpoint();Arc::make_mut(&mut self.document).curves.iter_mut().find(|v|v.id==id).unwrap().name=name;Some(id)
            }
            Command::Delete{ids}=>{
                for id in &ids{self.curve(*id)?;}
                self.checkpoint();Arc::make_mut(&mut self.document).curves.retain(|v|!ids.contains(&v.id));None
            }
            Command::AddPower{left,right,name,subtract}=>{
                let (a,b,unit)=self.power_pair(left,right)?;
                let result=curves::add_power(&a,&b,subtract)?;
                let provenance=self.parent(left,right,if subtract{"PSD 相减"}else{"PSD 相加"})?;
                Some(self.add(WorkspaceCurve{id:0,name,trace:TraceKind::Psd,unit,data:CurveData::real(result.curve),
                    provenance,nonpositive_clipped:result.nonpositive_clipped})?)
            }
            Command::Stitch{left,right,name,split_hz,blend_width_hz}=>{
                let (a,b,unit)=self.power_pair(left,right)?;
                let result=curves::stitch(&a,&b,split_hz,blend_width_hz)?;
                let provenance=self.parent(left,right,"PSD 拼合")?;
                Some(self.add(WorkspaceCurve{id:0,name,trace:TraceKind::Psd,unit,data:CurveData::real(result),
                    provenance,nonpositive_clipped:false})?)
            }
            Command::PsdTransfer { base, response, name } => Some(self.add(self.psd_transfer(base, response, name)?)?),
            Command::ManualTransfer { name, control } => {
                let data = curves::manual_transfer(&control)?;
                let provenance = Provenance {
                    description: "手工传递率（仅幅值）".into(),
                    metadata: [
                        ("frf_encoding".into(), "magnitude_only_db".into()),
                        ("manual_transfer_points".into(), serde_json::to_value(&control)?),
                    ].into(),
                    ..Default::default()
                };
                let name = if name.trim().is_empty() { "手工传递率".into() } else { name };
                Some(self.add(WorkspaceCurve { id: 0, name, trace: TraceKind::Frf, unit: "1".into(),
                    data: CurveData::complex(data), provenance, nonpositive_clipped: false })?)
            }
            Command::DerivePower{psd,transfer,name,output_unit,options,coherence_id} =>
                Some(self.add(self.derived_curve(psd, transfer, name, output_unit, TraceKind::Psd, &options, coherence_id)?)?),
            Command::DeriveTime { time, transfer, name, output_unit, options } => {
                Some(self.add(self.derived_curve(time, transfer, name, output_unit, TraceKind::Time, &options, None)?)?)
            }
            Command::DeriveBatch(batch) => self.derive_batch(batch, || false)?.last().copied(),
            Command::ApplyDbProfile{id,control}=>{
                let source=self.curve(id)?;
                let manual_points = source.transfer_control_points();
                let manual = manual_points.is_some();
                control.validate()?;
                if !(2..=4096).contains(&control.x.len()) || control.x[0] <= 0. {
                    return Err(Error::Invalid("需要 2 到 4096 个频率为正的控制点".into()));
                }
                let control_metadata = serde_json::to_value(&control)?;
                if source.provenance.metadata.contains_key(RESULT_PSD_CONTROL) {
                    self.checkpoint();
                    let curve = Arc::make_mut(&mut self.document).curves.iter_mut().find(|curve| curve.id == id).unwrap();
                    curve.provenance.metadata.insert(RESULT_PSD_CONTROL.into(), control_metadata);
                    return Ok(Some(id));
                }
                let original = source.db_profile_source()?;
                let basis = original.as_ref().unwrap_or(&source.data);
                let data=match basis{
                    CurveData::Complex{..} if manual => CurveData::complex(curves::manual_transfer(&control)?),
                    CurveData::Complex{..}=>CurveData::complex(curves::apply_transfer_profile(&basis.as_transfer()?,&control)?),
                    CurveData::Real{..} if source.trace==TraceKind::Psd||source.trace==TraceKind::Autospectrum=>
                        CurveData::real(curves::apply_power_profile(&basis.as_real()?,&control)?),
                    _=>return Err(Error::Invalid("Control points require a power or complex transfer curve".into())),
                };
                data.validate()?;
                let original = if original.is_none() {
                    Some(serde_json::to_value(DbProfileSource { data: source.data.clone(), manual_points })?)
                } else { None };
                let old_points = source.retained_points();
                let original_points = if original.is_some() { source.data.axis().len() }
                    else { old_points - source.data.axis().len() };
                if Self::values(&self.document) - old_points + data.axis().len() + original_points > MAX_WORKSPACE_POINTS {
                    return Err(Error::Invalid("保存编辑前的数据会超过曲线工作区容量".into()));
                }
                self.checkpoint();
                let curve=Arc::make_mut(&mut self.document).curves.iter_mut().find(|v|v.id==id).unwrap();
                if let Some(original) = original {
                    curve.provenance.metadata.insert(DB_PROFILE_SOURCE.into(), original);
                    curve.provenance.description.push_str("；dB 控制点编辑");
                }
                curve.data=data;
                let key = if manual { "manual_transfer_points" } else { "db_control_points" };
                curve.provenance.metadata.insert(key.into(), control_metadata);
                verification::clear(curve);
                Some(id)
            }
            Command::ResetDbProfile { id } => {
                if self.curve(id)?.result_psd_control_points().is_some() {
                    self.checkpoint();
                    let curve = Arc::make_mut(&mut self.document).curves.iter_mut().find(|curve| curve.id == id).unwrap();
                    curve.provenance.metadata.insert(RESULT_PSD_CONTROL.into(), serde_json::Value::Null);
                    return Ok(Some(id));
                }
                let original = self.curve(id)?.saved_db_profile()?
                    .ok_or_else(|| Error::Invalid("当前曲线未保存编辑前的数据".into()))?;
                original.data.validate()?;
                let manual_points = original.manual_points.map(serde_json::to_value).transpose()?;
                self.checkpoint();
                let curve = Arc::make_mut(&mut self.document).curves.iter_mut().find(|curve| curve.id == id).unwrap();
                curve.data = original.data;
                curve.provenance.metadata.remove(DB_PROFILE_SOURCE);
                curve.provenance.metadata.remove("db_control_points");
                let description = &mut curve.provenance.description;
                if let Some(original) = description.strip_suffix("；dB 控制点编辑") {
                    description.truncate(original.len());
                }
                if let Some(points) = manual_points {
                    curve.provenance.metadata.insert("manual_transfer_points".into(), points);
                }
                Some(id)
            }
            Command::Interpolate { id, name, step } => {
                let source = self.curve(id)?;
                if source.provenance.metadata.contains_key("log_source") {
                    return Err(Error::Invalid("原始日志需要保留逐条时间戳，不支持等步长插值".into()));
                }
                let frequency = match source.trace {
                    TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation |
                    TraceKind::ImpulseResponse => false,
                    TraceKind::Xy => return Err(Error::Invalid("普通 XY 曲线未定义时间或频率轴".into())),
                    _ => true,
                };
                let power = matches!(source.trace, TraceKind::Psd | TraceKind::Autospectrum);
                let data = crate::resample::interpolate(&source.data, step, frequency, power)?;
                let mut provenance = source.provenance.clone();
                provenance.parent_ids = vec![id];
                provenance.description = if frequency { "频域插值" } else { "时域插值" }.into();
                provenance.metadata.insert("interpolation_step".into(), step.into());
                provenance.metadata.remove(DB_PROFILE_SOURCE);
                provenance.metadata.remove("db_control_points");
                let name = if name.trim().is_empty() { format!("{} · 插值", source.name) } else { name };
                let mut curve = WorkspaceCurve { id: 0, name, data, provenance,
                    trace: source.trace, unit: source.unit.clone(), nonpositive_clipped: source.nonpositive_clipped };
                verification::clear(&mut curve);
                Some(self.add(curve)?)
            }
            Command::Synthesize { id, name, sample_rate, count, seed } => {
                let source = self.curve(id)?;
                if source.trace != TraceKind::Psd {
                    return Err(Error::Invalid("合成时程需要一条 PSD 曲线".into()));
                }
                let density = source.unit.replace('²', "^2").replace(' ', "");
                let unit = density.strip_suffix("^2/Hz").filter(|unit| !unit.is_empty())
                    .ok_or_else(|| Error::Invalid("需要明确的 PSD 密度单位，例如 V²/Hz".into()))?;
                let unit = unit.strip_prefix('(').and_then(|unit| unit.strip_suffix(')')).unwrap_or(unit);
                let series = crate::resample::synthesize(&source.data.as_real()?, sample_rate, count, seed)?;
                let provenance = Provenance {
                    description: "PSD 合成时程".into(), source_files: source.provenance.source_files.clone(),
                    parent_ids: vec![id], analysis_options: None,
                    metadata: [("synthetic".into(), true.into()), ("sample_rate_hz".into(), sample_rate.into()),
                        ("seed".into(), seed.into())].into(),
                };
                let name = if name.trim().is_empty() { format!("{} · 合成时程", source.name) } else { name };
                let mut curve = WorkspaceCurve { id: 0, name, trace: TraceKind::Time, unit: unit.into(),
                    data: CurveData::real(series), provenance, nonpositive_clipped: false };
                verification::record(&mut curve, Some(source))?;
                Some(self.add(curve)?)
            }
            Command::Undo=>{
                let mut old=self.undo.pop().ok_or_else(||Error::Invalid("No workspace undo history".into()))?;
                old.next_id=self.document.next_id.max(old.next_id);
                self.redo.push(Arc::unwrap_or_clone(std::mem::replace(&mut self.document,Arc::new(old))));None
            }
            Command::Redo=>{
                let mut next=self.redo.pop().ok_or_else(||Error::Invalid("No workspace redo history".into()))?;
                next.next_id=self.document.next_id.max(next.next_id);
                self.undo.push(Arc::unwrap_or_clone(std::mem::replace(&mut self.document,Arc::new(next))));None
            }
        };
        self.limit_history();
        Ok(id)
    }
}

fn derivation_input_unit(source: &WorkspaceCurve) -> std::borrow::Cow<'_, str> {
    if source.trace == TraceKind::Psd {
        if let Some(unit) = crate::units::density_base(&source.unit) {
            return unit.into();
        }
    }
    source.unit.as_str().into()
}

fn batch_warning(
    batch: &BatchDerivation, source: &WorkspaceCurve, transfer: &WorkspaceCurve, regularizes: bool,
) -> Option<&'static str> {
    if regularizes {
        return Some("近零传递率将按反推下限进行正则化。");
    }
    if batch.result == PsdResult::ApproximateTime {
        return Some(if transfer.has_transfer_phase() {
            "传递率有效频段之外默认按零处理。"
        } else {
            "传递率没有相位，输出为统计近似时域，不代表原始相位。"
        });
    }
    batch.options.input_unit_warning(&derivation_input_unit(source)).ok().flatten()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivationTarget {
    Curve(u64),
    Vc(crate::vc::Level),
    Dataset { dataset: u64, channel: usize },
}

impl DerivationTarget {
    pub fn from_curve(curve: &WorkspaceCurve) -> Self {
        curve.vc_reference_level().map_or(Self::Curve(curve.id), Self::Vc)
    }

    pub fn resolve(self, curves: &[WorkspaceCurve]) -> Option<u64> {
        match self {
            Self::Curve(id) => curves.iter().find(|curve| curve.id == id).map(|curve| curve.id),
            Self::Vc(level) => curves.iter()
                .find(|curve| curve.trace == TraceKind::Psd && curve.vc_reference_level() == Some(level))
                .map(|curve| curve.id),
            Self::Dataset { .. } => None,
        }
    }

    pub fn resolve_for_trace(self, curves: &[WorkspaceCurve], trace: TraceKind) -> Option<u64> {
        let Self::Dataset { dataset, channel } = self else { return self.resolve(curves) };
        curves.iter().rev().find(|curve| {
            let metadata = &curve.provenance.metadata;
            curve.trace == trace
                && metadata.get("analysis_dataset").and_then(serde_json::Value::as_u64) == Some(dataset)
                && metadata.get("workspace_dataset_input_index").and_then(serde_json::Value::as_u64) == Some(channel as u64)
        }).map(|curve| curve.id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchDerivation<T = u64> {
    pub targets: Vec<T>,
    pub transfer: u64,
    pub name_template: String,
    pub output_unit: String,
    pub trace: TraceKind,
    #[serde(default)]
    pub result: PsdResult,
    pub options: DerivationOptions,
    pub coherence_id: Option<u64>,
}

impl<T> BatchDerivation<T> {
    pub fn with_targets<U>(self, targets: Vec<U>) -> BatchDerivation<U> {
        BatchDerivation {
            targets, transfer: self.transfer, name_template: self.name_template, output_unit: self.output_unit,
            trace: self.trace, result: self.result, options: self.options, coherence_id: self.coherence_id,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PsdResult { #[default] Psd, Cumulative, Foundation, ApproximateTime }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerivationPsdBasis {
    pub data: CurveData,
    pub unit: String,
    pub source_rate_hz: Option<f64>,
}

impl DerivationPsdBasis {
    fn from_result(result: &WorkspaceCurve, input: &WorkspaceCurve) -> Self {
        Self {
            data: result.data.clone(),
            unit: result.unit.clone(),
            source_rate_hz: input.provenance.metadata.get("sample_rate_hz")
                .and_then(serde_json::Value::as_f64).filter(|rate| *rate > 0.),
        }
    }

    pub fn validate(&self) -> Result<()> {
        self.data.validate()?;
        if !matches!(self.data, CurveData::Real { .. }) || crate::units::density_base(&self.unit).is_none()
            || self.source_rate_hz.is_some_and(|rate| !rate.is_finite() || rate <= 0.) {
            return Err(Error::Invalid("无效的换算 PSD 基准".into()));
        }
        Ok(())
    }
}

impl PsdResult {
    pub fn trace(self) -> TraceKind {
        match self {
            Self::Psd => TraceKind::Psd,
            Self::Cumulative => TraceKind::Cumulative,
            Self::Foundation => TraceKind::ThirdOctave,
            Self::ApproximateTime => TraceKind::Time,
        }
    }

    pub fn plot_variant(self, curve: &WorkspaceCurve, basis: Option<&DerivationPsdBasis>) -> Result<Option<WorkspaceCurve>> {
        if curve.trace == self.trace() {
            return Ok(Some(curve.clone()));
        }
        let (data, unit, rate) = if curve.trace == TraceKind::Psd {
            (&curve.data, &curve.unit, curve.provenance.metadata.get("sample_rate_hz").and_then(serde_json::Value::as_f64))
        } else if let Some(basis) = basis {
            (&basis.data, &basis.unit, basis.source_rate_hz)
        } else {
            return Ok(None);
        };
        let mut variant = WorkspaceCurve {
            id: curve.id, name: curve.name.clone(), trace: TraceKind::Psd, unit: unit.clone(),
            data: data.clone(), provenance: Default::default(), nonpositive_clipped: false,
        };
        if let Some(level) = curve.vc_level() {
            variant.provenance.metadata.insert("vc_derived_from".into(), level.name().into());
        }
        self.convert(&mut variant, rate.unwrap_or_default())?;
        if variant.provenance.metadata.get("synthetic").is_some_and(|value| value == true) {
            variant.name.push_str(" | PSD合成");
        }
        Ok(Some(variant))
    }

    fn apply(self, curve: &mut WorkspaceCurve, source: &WorkspaceCurve) -> Result<()> {
        let rate = source.provenance.metadata.get("sample_rate_hz").and_then(serde_json::Value::as_f64).unwrap_or_default();
        self.convert(curve, rate)?;
        if self != Self::Psd {
            verification::record(curve, None)?;
        }
        Ok(())
    }

    fn convert(self, curve: &mut WorkspaceCurve, source_rate: f64) -> Result<()> {
        if self == Self::Psd { return Ok(()); }
        let quantity = crate::units::density_base(&curve.unit)
            .ok_or_else(|| Error::Invalid("请输入派生 PSD 的密度单位，例如 (m/s^2)^2/Hz".into()))?;
        let psd = if self == Self::ApproximateTime {
            let CurveData::Real { x, y } = &curve.data else {
                return Err(Error::Invalid("近似时域需要实数 PSD".into()));
            };
            let (x, y) = x.iter().copied().zip(y)
                .filter_map(|(f, power)| power.filter(|&p| p > 0. && f > 0.).map(|p| (f, p)))
                .unzip();
            RealCurve { x, y }
        } else {
            curve.data.as_real()?
        };
        if psd.x.len() < 2 {
            return Err(Error::Invalid("频率范围不足，无法生成所选结果曲线".into()));
        }
        let (trace, unit, data) = match self {
            Self::Psd => return Ok(()),
            Self::Cumulative => (TraceKind::Cumulative, quantity.to_owned(), crate::ground::cumulative(&psd.x, &psd.y)),
            Self::Foundation => {
                let physical = crate::units::physical(&quantity);
                if !matches!(physical.kind, crate::units::Kind::Motion(_)) {
                    return Err(Error::Invalid("地基振动需要明确的加速度、速度或位移 PSD 单位".into()));
                }
                let si: Vec<_> = psd.y.iter().map(|power| power * physical.scale.powi(2)).collect();
                let acceleration = crate::units::acceleration_psd(&physical, &psd.x, &si);
                let data = if curve.vc_level().is_some() {
                    crate::vc::velocity_from_density(&psd.x, &acceleration)
                } else {
                    crate::ground::third_octave_velocity(&psd.x, &acceleration, median_spacing(&psd.x))
                };
                (TraceKind::ThirdOctave, "um/s".to_owned(), data)
            }
            Self::ApproximateTime => {
                let step = median_spacing(&psd.x);
                let highest = *psd.x.last().unwrap();
                let minimum_rate = 2.0 * (highest + step);
                let rate = minimum_rate.max(source_rate);
                let count = (rate / step).round_ties_even().clamp(32., 30_000.) as usize;
                let count = count + (count % 2);
                let seed = 0u64;
                let data = if let Some(level) = curve.vc_level() {
                    crate::resample::resynthesize_vc_time_plot(&psd, level, rate, count, seed)?
                } else {
                    crate::resample::resynthesize_time_plot(&psd, rate, count, seed)?
                };
                curve.provenance.metadata.extend([
                    ("synthetic".into(), true.into()),
                    ("sample_rate_hz".into(), rate.into()),
                    ("seed".into(), seed.into()),
                ]);
                (TraceKind::Time, quantity.to_owned(), data)
            }
        };
        if data.x.len() < 2 {
            return Err(Error::Invalid("频率范围不足，无法生成所选结果曲线".into()));
        }
        curve.provenance.metadata.insert(DERIVED_PSD_UNIT.into(), curve.unit.clone().into());
        curve.trace = trace;
        curve.unit = unit;
        curve.data = CurveData::real(data);
        curve.provenance.metadata.insert("derived_psd_result".into(), serde_json::to_value(self)?);
        Ok(())
    }
}

pub(crate) fn median_spacing(frequencies: &[f64]) -> f64 {
    let mut steps: Vec<f64> = frequencies.windows(2).map(|pair| pair[1] - pair[0]).collect();
    steps.sort_unstable_by(f64::total_cmp);
    (steps[(steps.len() - 1) / 2] + steps[steps.len() / 2]) / 2.0
}

fn record_derivation(
    provenance: &mut Provenance, options: &DerivationOptions, automatic_source: Option<transfer_coherence::Source>,
) {
    provenance.metadata.insert("derivation".into(), serde_json::json!({
        "direction": options.direction,
        "input_factor": options.input_factor,
        "transfer_factor": options.transfer_factor,
        "frequency_min_hz": options.frequency_min_hz,
        "frequency_max_hz": options.frequency_max_hz,
        "regularization_floor": options.regularization_floor,
        "coherence_correction": options.coherence.is_some(),
        "automatic_coherence": options.automatic_coherence,
        "coherence_floor": options.coherence_floor,
        "applied_coherence_floor": options.coherence.as_ref().map(|_| options.applied_coherence_floor()),
        "coherence_source": if provenance.parent_ids.len() > 2 { serde_json::json!("workspace_curve") }
            else { serde_json::json!(automatic_source) },
        "coherence": if provenance.parent_ids.len() > 2 || automatic_source.is_some() { None } else { options.coherence.as_ref() },
        "transfer_profile": options.transfer_profile,
        "output_quantity": options.output_quantity,
        "allow_dimensionless": options.allow_dimensionless,
    }));
}

fn apply_power_edit(curve: &mut WorkspaceCurve, control: &RealCurve) -> Result<()> {
    let data = CurveData::real(curves::apply_power_profile(&curve.data.as_real()?, control)?);
    data.validate()?;
    let source = serde_json::to_value(DbProfileSource {
        data: std::mem::replace(&mut curve.data, data), manual_points: None,
    })?;
    curve.provenance.metadata.insert(DB_PROFILE_SOURCE.into(), source);
    curve.provenance.metadata.insert("db_control_points".into(), serde_json::to_value(control)?);
    curve.provenance.description.push_str("；dB 控制点编辑");
    verification::clear(curve);
    Ok(())
}

#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(tag="command",rename_all="snake_case")]
pub enum Command{
    Add{curve:WorkspaceCurve},
    Rename{id:u64,name:String},
    Delete{ids:Vec<u64>},
    AddPower{left:u64,right:u64,name:String,subtract:bool},
    Stitch{left:u64,right:u64,name:String,split_hz:f64,blend_width_hz:Option<f64>},
    PsdTransfer { base: u64, response: u64, name: String },
    ManualTransfer { name: String, control: RealCurve },
    DerivePower{psd:u64,transfer:u64,name:String,output_unit:String,options:DerivationOptions,
        #[serde(default)] coherence_id:Option<u64>},
    DeriveTime { time: u64, transfer: u64, name: String, output_unit: String, options: DerivationOptions },
    DeriveBatch(BatchDerivation),
    ApplyDbProfile{id:u64,control:RealCurve},
    ResetDbProfile { id: u64 },
    Interpolate { id: u64, name: String, step: f64 },
    Synthesize { id: u64, name: String, sample_rate: f64, count: usize, seed: u64 },
    Undo,
    Redo,
}
#[derive(Debug,Clone,Serialize,Deserialize,Default)]
#[serde(default)]
pub struct Batch{
    pub document:Document,
    pub commands:Vec<Command>,
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct BatchResult{
    pub document:Document,
    pub results:Vec<Option<u64>>,
    pub can_undo:bool,
    pub can_redo:bool,
}
pub fn execute_batch(batch:Batch)->Result<BatchResult>{
    let mut workspace=Workspace::from_document(batch.document)?;
    let mut results=vec![];
    for command in batch.commands{results.push(workspace.execute(command)?);}
    Ok(BatchResult{can_undo:workspace.can_undo(),can_redo:workspace.can_redo(),document:Arc::unwrap_or_clone(workspace.document),results})
}

#[cfg(test)]
mod tests{
    use super::*;
    fn power(name:&str,unit:&str,value:f64)->WorkspaceCurve{
        WorkspaceCurve{id:0,name:name.into(),trace:TraceKind::Psd,unit:unit.into(),
            data:CurveData::real(RealCurve{x:vec![1.0,10.0,100.0],y:vec![value;3]}),
            provenance:Default::default(),nonpositive_clipped:false}
    }
    #[test]
    fn multi_curve_import_is_one_undoable_transaction_and_rejects_partial_success(){
        let mut workspace=Workspace::default();
        let ids=workspace.add_curves(vec![power("A","V^2/Hz",1.),power("A","V^2/Hz",2.)]).unwrap();
        assert_eq!(ids,vec![1,2]);assert_eq!(workspace.document.curves[1].name,"A (2)");
        workspace.execute(Command::Undo).unwrap();assert!(workspace.document.curves.is_empty());
        workspace.execute(Command::Redo).unwrap();assert_eq!(workspace.document.curves.len(),2);
        let before=serde_json::to_value(&workspace.document).unwrap();
        let mut invalid=power("bad","V",1.);invalid.data=CurveData::Real{x:vec![1.],y:vec![Some(1.),Some(2.)]};
        assert!(workspace.add_curves(vec![power("new","V^2/Hz",1.),invalid]).is_err());
        assert_eq!(serde_json::to_value(&workspace.document).unwrap(),before);
    }
    #[test]
    fn one_point_and_missing_only_log_channels_remain_explicit_data_instead_of_fake_samples(){
        CurveData::Real{x:vec![1.],y:vec![Some(2.)]}.validate().unwrap();
        let absent=CurveData::Real{x:vec![1.,2.],y:vec![None,None]};
        absent.validate().unwrap();assert!(absent.as_real().is_err());
    }
    #[test]
    fn derived_trace_units_describe_the_actual_computation_after_quantity_conversion(){
        let values=(0..512).map(|i|((i*7919+23)%65537)as f64/65537.-0.5).collect::<Vec<_>>();
        let data=crate::Dataset{title:"units".into(),sample_rate:256.,channel_names:vec!["F".into(),"R".into()],
            values:vec![values.clone(),values.iter().map(|v|2.*v).collect()],units:vec!["N".into(),"m/s^2".into()],metadata:Default::default()};
        let analysis=crate::analysis::analyze(&data,&crate::analysis::AnalysisOptions{correlations:true,quantity:crate::ground::Quantity::Velocity,..Default::default()}).unwrap();
        let mut workspace=Workspace::default();
        for (trace,unit) in [(TraceKind::Psd,"(um/s)^2/Hz"),(TraceKind::AutoCorrelation,"(m/s^2)^2"),
            (TraceKind::CrossCorrelation,"m/s^2*N"),(TraceKind::ImpulseResponse,"m/s^2/N"),(TraceKind::DynamicStiffness,"N/m")]{
            let id=workspace.add_analysis(&analysis,1,trace).unwrap();assert_eq!(workspace.curve(id).unwrap().unit,unit);
        }
    }
    #[test]
    fn psd_derivation_projects_cumulative_and_foundation_without_mutating_input() {
        let mut workspace = Workspace::default();
        let frequencies: Vec<f64> = (1..=128).map(f64::from).collect();
        let mut source = power("输入", "(m/s^2)^2/Hz", 1.);
        source.data = CurveData::real(RealCurve { x: frequencies.clone(), y: vec![1.; 128] });
        let source_id = workspace.add(source).unwrap();
        let transfer_id = workspace.add(WorkspaceCurve {
            id: 0, name: "传递率".into(), trace: TraceKind::Frf, unit: "1".into(),
            data: CurveData::complex(ComplexCurve { x: vec![1., 128.], y: vec![Complex64::from(2.); 2] }),
            provenance: Default::default(), nonpositive_clipped: false,
        }).unwrap();
        let batch = BatchDerivation {
            targets: vec![source_id], transfer: transfer_id, name_template: "{name} {mode}".into(),
            trace: TraceKind::Psd, output_unit: "(m/s^2)^2/Hz".into(), result: PsdResult::Cumulative,
            options: DerivationOptions::default(), coherence_id: None,
        };
        let cumulative_id = workspace.derive_batch(batch.clone(), || false).unwrap()[0];
        let cumulative = workspace.curve(cumulative_id).unwrap();
        assert_eq!(cumulative.name, "输入 CumPSD");
        assert_eq!(cumulative.trace, TraceKind::Cumulative);
        assert_eq!(cumulative.unit, "m/s^2");
        let accumulated = cumulative.data.as_real().unwrap();
        assert_eq!(accumulated.y[0], 0.);
        assert!((accumulated.y[127] - 6. * 127f64.sqrt()).abs() < 1e-12);
        let metrics = verification::metrics(cumulative);
        assert_eq!(metrics[0].kind, verification::MetricKind::PsdRms);
        assert_eq!(metrics[0].unit, "m/s^2");
        assert!((metrics[0].value - 2. * 127f64.sqrt()).abs() < 1e-12);
        assert_eq!(metrics[1].kind, verification::MetricKind::CumulativeThreeSigma);
        assert_eq!(metrics[1].value, accumulated.y[127]);

        let synthesized = workspace.derive_batch(BatchDerivation { result: PsdResult::ApproximateTime, ..batch.clone() }, || false).unwrap()[0];
        let approximation = workspace.curve(synthesized).unwrap();
        let samples = approximation.data.as_real().unwrap().y;
        let sample_rms = (samples.iter().map(|value| value * value).sum::<f64>() / samples.len() as f64).sqrt();
        let metrics = verification::metrics(approximation);
        assert_eq!(metrics[0].kind, verification::MetricKind::PsdRms);
        assert_eq!(metrics[1].kind, verification::MetricKind::SyntheticTimeRms);
        assert!((metrics[1].value - sample_rms).abs() < 1e-12);

        let foundation = BatchDerivation { result: PsdResult::Foundation, ..batch };
        let id = workspace.derive_batch(foundation.clone(), || false).unwrap()[0];
        let curve = workspace.curve(id).unwrap();
        assert_eq!(curve.trace, TraceKind::ThirdOctave);
        assert_eq!(curve.unit, "um/s");
        let data = curve.data.as_real().unwrap();
        let expected = crate::ground::third_octave_velocity(&frequencies, &[4.; 128], 1.);
        assert_eq!(data.x, expected.x);
        assert_eq!(data.y, expected.y);
        let metrics = verification::metrics(curve);
        assert_eq!(metrics[1].kind, verification::MetricKind::ThirdOctavePeak);
        assert_eq!(metrics[1].unit, "um/s");
        assert_eq!(metrics[1].value, data.y.iter().copied().reduce(f64::max).unwrap());
        assert_eq!(workspace.curve(source_id).unwrap().data.as_real().unwrap().y, vec![1.; 128]);
        let before = workspace.document.curves.len();
        assert!(workspace.derive_batch(BatchDerivation { output_unit: "V^2/Hz".into(), ..foundation }, || false).is_err());
        assert_eq!(before, workspace.document.curves.len());
        workspace.execute(Command::Undo).unwrap();
        assert!(workspace.curve(id).is_err());
    }
    #[test]
    fn approximate_time_uses_only_positive_psd_points() {
        let mut curve = power("输入", "(m/s^2)^2/Hz", 1.);
        curve.data = CurveData::Real {
            x: vec![0., 1., 2., 3., 4., 5., 6.],
            y: vec![Some(99.), Some(0.), Some(2.), None, Some(1.), Some(0.), Some(0.)],
        };
        let time = PsdResult::ApproximateTime.plot_variant(&curve, None).unwrap().unwrap();
        let waveform = time.data.as_real().unwrap();
        assert_eq!(waveform.x.len(), 32);
        assert_eq!(waveform.x[1], 1. / 12.);
        let variance = waveform.y.iter().map(|y| y * y).sum::<f64>() / 32.;
        assert!((variance - 3.).abs() < 1e-12);

        curve.data = CurveData::Real { x: vec![2.], y: vec![Some(2.)] };
        assert!(PsdResult::ApproximateTime.plot_variant(&curve, None).is_err());
    }
    #[test]
    fn magnitude_only_transfer_supports_psd_and_rejects_time_domain_derivation() {
        let mut workspace = Workspace::default();
        let psd = workspace.add(power("PSD", "V^2/Hz", 1.)).unwrap();
        let time = workspace.add(WorkspaceCurve {
            id: 0, name: "原始时程".into(), trace: TraceKind::Time, unit: "V".into(),
            data: CurveData::real(RealCurve { x: vec![0., 0.125, 0.25, 0.375], y: vec![-1., 1., 1., -1.] }),
            provenance: Default::default(), nonpositive_clipped: false,
        }).unwrap();
        let transfer = workspace.add(WorkspaceCurve {
            id: 0, name: "FRF 幅值".into(), trace: TraceKind::Frf, unit: "V/V".into(),
            data: CurveData::complex(ComplexCurve { x: vec![1., 100.], y: vec![Complex64::from(2.); 2] }),
            provenance: Provenance { metadata: [("frf_encoding".into(), "magnitude_only_db".into())].into(), ..Default::default() },
            nonpositive_clipped: false,
        }).unwrap();
        let result = workspace.execute(Command::DerivePower { psd, transfer, name: "PSD 派生".into(),
            output_unit: "V^2/Hz".into(), options: Default::default(), coherence_id: None }).unwrap().unwrap();
        assert_eq!(workspace.curve(result).unwrap().data.as_real().unwrap().y, vec![4.; 3]);
        let time_result = workspace.execute(Command::DeriveTime { time, transfer, name: "时域派生".into(),
            output_unit: "V".into(), options: Default::default() });
        assert!(time_result.unwrap_err().to_string().contains("需要带相位"));
    }
    #[test]
    fn psd_ratio_transfer_preserves_direction_and_endpoint_units() {
        let mut workspace = Workspace::default();
        let mut base = power("Base", "(m/s^2)^2/Hz", 1.);
        base.data = CurveData::Real { x: vec![0., 2., 3., 4., 8.], y: vec![Some(1.), Some(1.), None, Some(1.), Some(1.)] };
        base.provenance.source_files.push("base.vna".into());
        let mut response = power("Response", "N^2/Hz", 4.);
        response.data = CurveData::real(RealCurve { x: vec![1., 3., 4., 6.], y: vec![0., 4., 4., 4.] });
        response.provenance.source_files.push("response.vna".into());
        let ids = workspace.add_curves(vec![base, response]).unwrap();
        let [base, response] = [ids[0], ids[1]];
        let transfer = workspace.execute(Command::PsdTransfer { base, response, name: "".into() }).unwrap().unwrap();
        let curve = workspace.curve(transfer).unwrap();
        assert!(!curve.has_transfer_phase());
        assert_eq!(curve.psd_ratio_units(), Some(("m/s^2", "N")));
        assert_eq!(curve.provenance.parent_ids, [base, response]);
        assert_eq!(curve.provenance.source_files, ["base.vna", "response.vna"]);
        let bins = curve.data.as_transfer().unwrap();
        assert_eq!(bins.x, [3., 4., 6.]);
        assert_eq!(bins.y, [Complex64::from(2.); 3]);
        let invalid = workspace.execute(Command::DerivePower { psd: response, transfer,
            name: "Wrong direction".into(), output_unit: "N^2/Hz".into(), options: Default::default(), coherence_id: None });
        assert!(invalid.is_err());
        let result = workspace.execute(Command::DerivePower { psd: response, transfer,
            name: "Inverse".into(), output_unit: "(m/s^2)^2/Hz".into(),
            options: DerivationOptions { direction: crate::curves::Direction::TopToBase, ..Default::default() },
            coherence_id: None }).unwrap().unwrap();
        assert_eq!(workspace.curve(result).unwrap().data.as_real().unwrap().y, vec![1.; 3]);
    }

    #[test]
    fn manual_transfer_points_survive_workspace_roundtrip_and_edits() {
        let mut workspace = Workspace::default();
        let points = RealCurve { x: vec![10., 100.], y: vec![0., 20.] };
        let transfer = workspace.execute(Command::ManualTransfer { name: "".into(), control: points.clone() })
            .unwrap().unwrap();
        let mut reopened = Workspace::from_document(serde_json::from_value(
            serde_json::to_value(&workspace.document).unwrap()).unwrap()).unwrap();
        let curve = reopened.curve(transfer).unwrap();
        assert!(!curve.has_transfer_phase());
        assert_eq!(curve.transfer_control_points().unwrap().y, points.y);
        let grid = curve.data.as_transfer().unwrap();
        assert_eq!(grid.x.len(), 512);
        assert!((grid.y[511].re - 10.).abs() < 1e-12);
        let edited = RealCurve { x: vec![20., 200.], y: vec![0., 0.] };
        reopened.execute(Command::ApplyDbProfile { id: transfer, control: edited.clone() }).unwrap();
        assert_eq!(reopened.curve(transfer).unwrap().transfer_control_points().unwrap().x, edited.x);
        assert_eq!(reopened.curve(transfer).unwrap().data.axis().last(), Some(&200.));
        assert!(!reopened.curve(transfer).unwrap().has_transfer_phase());
        reopened.execute(Command::Undo).unwrap();
        assert_eq!(reopened.curve(transfer).unwrap().transfer_control_points().unwrap().x, points.x);
    }

    #[test]
    fn edited_control_points_persist_with_the_curve_and_undo_restores_both() {
        let mut workspace = Workspace::default();
        let psd = workspace.add(power("PSD", "V^2/Hz", 1.)).unwrap();
        let frequency = vec![1., 10., 100.];
        let phase = [0.2, -0.7, 1.3];
        let transfer = workspace.add(WorkspaceCurve {
            id: 0, name: "FRF".into(), trace: TraceKind::Frf, unit: "1".into(),
            data: CurveData::complex(ComplexCurve {
                x: frequency.clone(),
                y: phase.map(|angle| Complex64::from_polar(2., angle)).to_vec(),
            }),
            provenance: Default::default(), nonpositive_clipped: false,
        }).unwrap();
        let control = RealCurve { x: vec![1., 12., 100.], y: vec![-6., 2., 6.] };
        for id in [psd, transfer] {
            workspace.execute(Command::ApplyDbProfile { id, control: control.clone() }).unwrap();
        }
        let persisted = serde_json::to_value(&workspace.document).unwrap();
        let restored = Workspace::from_document(serde_json::from_value(persisted).unwrap()).unwrap();
        for id in [psd, transfer] {
            let points = restored.curve(id).unwrap().db_control_points().unwrap();
            assert_eq!(points.x, control.x);
            assert_eq!(points.y, control.y);
        }
        let bins = restored.curve(transfer).unwrap().data.as_transfer().unwrap();
        assert_eq!(bins.x, frequency);
        for (bin, expected) in bins.y.iter().zip(phase) {
            assert!((bin.arg() - expected).abs() < 1e-12);
        }
        workspace.execute(Command::Undo).unwrap();
        assert!(workspace.curve(transfer).unwrap().db_control_points().is_none());
        assert!(workspace.curve(psd).unwrap().db_control_points().is_some());
    }

    #[test]
    fn reapplying_db_profile_can_widen_the_band_and_reset_from_saved_original() {
        let mut workspace = Workspace::default();
        let original = CurveData::Complex {
            x: vec![1., 2., 3., 4., 5.],
            y: (0..5).map(|index| Some(Complex64::from_polar(2., 0.2 * index as f64))).collect(),
        };
        let id = workspace.add(WorkspaceCurve {
            id: 0, name: "FRF".into(), trace: TraceKind::Frf, unit: "1".into(), data: original.clone(),
            provenance: Default::default(), nonpositive_clipped: false,
        }).unwrap();
        workspace.execute(Command::ApplyDbProfile { id, control: RealCurve { x: vec![2., 4.], y: vec![0., 0.] } }).unwrap();
        assert_eq!(workspace.curve(id).unwrap().data.axis(), [2., 3., 4.]);
        let stored = serde_json::to_vec(&workspace.document).unwrap();
        let mut restored = Workspace::from_document(serde_json::from_slice(&stored).unwrap()).unwrap();
        restored.execute(Command::ApplyDbProfile { id, control: RealCurve { x: vec![1., 5.], y: vec![6., 6.] } }).unwrap();
        let widened = restored.curve(id).unwrap().data.as_transfer().unwrap();
        assert_eq!(widened.x, [1., 2., 3., 4., 5.]);
        for (index, value) in widened.y.iter().enumerate() {
            assert!((value.arg() - 0.2 * index as f64).abs() < 1e-12);
        }
        restored.execute(Command::ResetDbProfile { id }).unwrap();
        assert!(!restored.curve(id).unwrap().can_reset_db_profile());
        assert!(restored.curve(id).unwrap().db_control_points().is_none());
        assert_eq!(serde_json::to_value(&restored.curve(id).unwrap().data).unwrap(), serde_json::to_value(original).unwrap());
        restored.execute(Command::Undo).unwrap();
        assert!(restored.curve(id).unwrap().can_reset_db_profile());
        restored.execute(Command::Redo).unwrap();
        assert!(!restored.curve(id).unwrap().can_reset_db_profile());
    }
    #[test]
    fn editing_is_undoable_and_failed_operations_leave_document_unchanged(){
        let mut workspace=Workspace::default();
        let a=workspace.execute(Command::Add{curve:power("A","m^2/Hz",3.0)}).unwrap().unwrap();
        let b=workspace.execute(Command::Add{curve:power("B","m^2/Hz",1.0)}).unwrap().unwrap();
        let result=workspace.execute(Command::AddPower{left:a,right:b,name:"A-B".into(),subtract:true}).unwrap().unwrap();
        assert_eq!(workspace.curve(result).unwrap().data.as_real().unwrap().y,vec![2.0;3]);
        workspace.execute(Command::Undo).unwrap();
        assert!(workspace.curve(result).is_err());
        workspace.execute(Command::Redo).unwrap();
        assert!(workspace.curve(result).is_ok());
        let before=serde_json::to_string(&workspace.document).unwrap();
        assert!(workspace.execute(Command::Delete{ids:vec![999]}).is_err());
        assert_eq!(before,serde_json::to_string(&workspace.document).unwrap());
    }
    #[test]
    fn complex_phase_and_missing_positions_round_trip_without_fake_data(){
        let data=CurveData::complex(ComplexCurve{x:vec![1.0,2.0,3.0],
            y:vec![Complex64::new(1.0,2.0),Complex64::new(f64::NAN,f64::NAN),Complex64::new(2.0,-1.0)]});
        data.validate().unwrap();
        let encoded=serde_json::to_string(&data).unwrap();
        let restored:CurveData=serde_json::from_str(&encoded).unwrap();
        assert!(encoded.contains("null"));
        assert!(restored.as_complex().is_err());
        assert!(matches!(restored,CurveData::Complex{y,..}if y[1].is_none()&&y[0]==Some(Complex64::new(1.0,2.0))));
    }
    #[test]
    fn physical_units_and_unique_names_are_enforced(){
        let mut workspace=Workspace::default();
        let a=workspace.execute(Command::Add{curve:power("A","m^2/Hz",1.0)}).unwrap().unwrap();
        let b=workspace.execute(Command::Add{curve:power("A","N^2/Hz",1.0)}).unwrap().unwrap();
        assert_eq!(workspace.curve(b).unwrap().name,"A (2)");
        assert!(workspace.execute(Command::AddPower{left:a,right:b,name:"invalid".into(),subtract:false}).is_err());
    }
}
