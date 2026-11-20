use crate::{
    analysis::AnalysisResult,
    curves::{self, ComplexCurve, DerivationOptions},
    ground::RealCurve, traces::{PowerDisplay, TraceKind, ValueMode}, Error, Result,
};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[path = "workspace_verification.rs"]
pub mod verification;

#[derive(Debug,Clone,Serialize,Deserialize)]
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
        if x.is_empty()||x.len()>2_097_152||x.iter().any(|v|!v.is_finite())||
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

#[derive(Serialize, Deserialize)]
struct DbProfileSource {
    data: CurveData,
    manual_points: Option<RealCurve>,
}

impl WorkspaceCurve {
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
    }

    fn retained_points(&self) -> usize {
        let original = self.provenance.metadata.get(DB_PROFILE_SOURCE)
            .and_then(|source| source["data"]["x"].as_array()).map_or(0, Vec::len);
        self.data.axis().len().saturating_add(original)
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
    pub fn validate(&self)->Result<()>{
        if self.format!="pythonvna-native-workspace"||self.version!=1||self.curves.len()>1024||self.next_id==0{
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
            if total>16_000_000{return Err(Error::Invalid("Workspace exceeds the in-memory value limit".into()));}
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
    pub document:Document,
    undo:Vec<Document>,
    redo:Vec<Document>,
}
impl Default for Workspace{fn default()->Self{Self{document:Document::default(),undo:vec![],redo:vec![]}}}
impl Workspace{
    pub fn from_document(document:Document)->Result<Self>{
        document.validate()?;Ok(Self{document,undo:vec![],redo:vec![]})
    }
    pub fn from_history(document: Document, history: History) -> Result<Self> {
        document.validate()?;
        history.validate()?;
        let mut document = document;
        for snapshot in history.undo.iter().chain(&history.redo) {
            document.next_id = document.next_id.max(snapshot.next_id);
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
            self.undo.push(self.document.clone());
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
        let mut candidate=self.document.clone();
        Self::register_log_source(&mut candidate,&mut curve)?;
        candidate.next_id=next;candidate.curves.push(curve);
        candidate.validate()?;
        self.checkpoint();self.document=candidate;Ok(id)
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
        if curves.is_empty(){return Err(Error::Invalid("没有待导入曲线".into()));}
        let mut document=self.document.clone();let mut ids=vec![];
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
        document.validate()?;self.checkpoint();self.document=document;Ok(ids)
    }
    pub fn adjust_source_frequency_axes(&mut self, replacements: &[(u64, WorkspaceCurve)]) -> Result<()> {
        let by_id: std::collections::HashMap<_, _> = replacements.iter().map(|(id, curve)| (*id, curve)).collect();
        for document in std::iter::once(&mut self.document).chain(self.undo.iter_mut()).chain(self.redo.iter_mut()) {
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
        for document in std::iter::once(&mut self.document).chain(self.undo.iter_mut()).chain(self.redo.iter_mut()) {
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
                    edited.document.curves.push(fresh);
                    edited.document.next_id = id + 1;
                    edited.execute(Command::ApplyDbProfile { id, control })?;
                    fresh = edited.document.curves.pop().unwrap();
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
            .filter(|(key, _)| key.as_str() != DB_PROFILE_SOURCE)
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
        let source = self.curve(id)?;
        let transfer = self.curve(transfer_id)?;
        if source.trace != trace || transfer.trace != TraceKind::Frf || output_unit.trim().is_empty() {
            return Err(Error::Invalid("派生需要匹配的输入曲线、复数 FRF 和结果单位".into()));
        }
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
        let input = source.data.as_real()?;
        let description = if transfer.has_transfer_phase() { "复数 FRF 派生" } else { "幅值传递率派生" };
        let transfer = transfer.data.as_transfer()?;
        let mut provenance = self.parent(id, transfer_id, description)?;
        let mut options = options.clone();
        if let Some(quantity) = &options.output_quantity {
            let unit = quantity.conversion()?.unit;
            let expected = if trace == TraceKind::Psd { crate::units::density(&unit) } else { unit };
            if output_unit != expected {
                return Err(Error::Invalid(format!("配方物理量换算的结果单位应为 {expected}")));
            }
        }
        if let Some(coherence_id) = coherence_id {
            let coherence = self.curve(coherence_id)?;
            if trace != TraceKind::Psd || coherence.trace != TraceKind::Coherence {
                return Err(Error::Invalid("PSD 相干性修正需要相干性曲线".into()));
            }
            options.coherence = Some(coherence.data.as_real()?);
            provenance.parent_ids.push(coherence_id);
        }
        let result = match trace {
            TraceKind::Psd => curves::derive_power(&input, &transfer, &options)?,
            TraceKind::Time => {
                if source.provenance.metadata.contains_key("log_source") {
                    return Err(Error::Invalid("原始日志不适用于时域 FRF 派生".into()));
                }
                let sample_rate = crate::resample::uniform_rate(&input.x)?;
                provenance.metadata.insert("sample_rate_hz".into(), sample_rate.into());
                if source.provenance.metadata.get("synthetic").is_some_and(|value| value == true) {
                    provenance.metadata.insert("synthetic".into(), true.into());
                }
                curves::derive_time(&input, sample_rate, &transfer, &options)?
            }
            _ => return Err(Error::Invalid("仅支持 PSD 或时域曲线派生".into())),
        };
        record_derivation(&mut provenance, &options);
        let mut curve = WorkspaceCurve { id: 0, name, trace, unit: output_unit, data: CurveData::real(result),
            provenance, nonpositive_clipped: false };
        verification::record(&mut curve, None)?;
        Ok(curve)
    }

    pub fn derive_batch(&mut self, batch: BatchDerivation, cancelled: impl Fn() -> bool) -> Result<Vec<u64>> {
        if batch.targets.is_empty() || batch.targets.len() > 128 {
            return Err(Error::Invalid("请选择 1 到 128 条曲线进行批量派生".into()));
        }
        if batch.result != PsdResult::Psd && batch.trace != TraceKind::Psd {
            return Err(Error::Invalid("所选结果类型需要 PSD 输入".into()));
        }
        let first = self.curve(batch.targets[0])?;
        let approximate = batch.trace == TraceKind::Psd && batch.result == PsdResult::ApproximateTime;
        let amplitude_unit = |curve: &WorkspaceCurve| match curve.trace {
            TraceKind::Psd => crate::units::density_base(&curve.unit),
            TraceKind::Time if approximate => Some(curve.unit.replace('²', "^2").replace(' ', "")),
            _ => None,
        };
        let input_unit = amplitude_unit(first);
        let mut seen = HashSet::new();
        let mut total_points = 0usize;
        let mut result = Vec::new();
        for id in batch.targets {
            if cancelled() { return Err(Error::Invalid("已取消批量派生".into())); }
            let source = self.curve(id)?;
            let valid_input = if approximate {
                input_unit.is_some() && amplitude_unit(source) == input_unit
            } else {
                source.trace == batch.trace && source.unit == first.unit
            };
            if !seen.insert(id) || !valid_input {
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
            let template = if batch.name_template.trim().is_empty() { "{name} · {mode}" } else { &batch.name_template };
            let name = template.split("{name}").map(|part| part.replace("{mode}", mode))
                .collect::<Vec<_>>().join(&source.name);
            let direct_time = approximate && source.trace == TraceKind::Time;
            let (trace, output_unit, coherence_id) = if direct_time {
                let unit = crate::units::density_base(&batch.output_unit)
                    .ok_or_else(|| Error::Invalid("近似时域批量派生需要明确的结果 PSD 密度单位".into()))?;
                (TraceKind::Time, unit, None)
            } else {
                (batch.trace, batch.output_unit.clone(), batch.coherence_id)
            };
            let mut curve = self.derived_curve(id, batch.transfer, name, output_unit, trace, &batch.options, coherence_id)?;
            if !direct_time {
                batch.result.apply(&mut curve, source)?;
            }
            total_points += curve.data.axis().len();
            if total_points > 16_000_000 {
                return Err(Error::Invalid("批量派生结果超过工作区容量".into()));
            }
            result.push(curve);
        }
        if cancelled() { return Err(Error::Invalid("已取消批量派生".into())); }
        self.add_curves(result)
    }

    pub fn execute(&mut self,command:Command)->Result<Option<u64>>{
        let id=match command{
            Command::Add{curve}=>Some(self.add(curve)?),
            Command::Rename{id,name}=>{
                self.curve(id)?;let name=self.unique_name(&name,Some(id));
                if name.len()>1024{return Err(Error::Invalid("Curve name is too long".into()));}
                self.checkpoint();self.document.curves.iter_mut().find(|v|v.id==id).unwrap().name=name;Some(id)
            }
            Command::Delete{ids}=>{
                for id in &ids{self.curve(*id)?;}
                self.checkpoint();self.document.curves.retain(|v|!ids.contains(&v.id));None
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
                if Self::values(&self.document) - old_points + data.axis().len() + original_points > 16_000_000 {
                    return Err(Error::Invalid("保存编辑前的数据会超过曲线工作区容量".into()));
                }
                self.checkpoint();
                let curve=self.document.curves.iter_mut().find(|v|v.id==id).unwrap();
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
                let original = self.curve(id)?.saved_db_profile()?
                    .ok_or_else(|| Error::Invalid("当前曲线未保存编辑前的数据".into()))?;
                original.data.validate()?;
                let manual_points = original.manual_points.map(serde_json::to_value).transpose()?;
                self.checkpoint();
                let curve = self.document.curves.iter_mut().find(|curve| curve.id == id).unwrap();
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
                let old=self.undo.pop().ok_or_else(||Error::Invalid("No workspace undo history".into()))?;
                let next=self.document.next_id.max(old.next_id);
                self.redo.push(std::mem::replace(&mut self.document,old));self.document.next_id=next;None
            }
            Command::Redo=>{
                let next=self.redo.pop().ok_or_else(||Error::Invalid("No workspace redo history".into()))?;
                let identity=self.document.next_id.max(next.next_id);
                self.undo.push(std::mem::replace(&mut self.document,next));self.document.next_id=identity;None
            }
        };
        self.limit_history();
        Ok(id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchDerivation {
    pub targets: Vec<u64>,
    pub transfer: u64,
    pub name_template: String,
    pub output_unit: String,
    pub trace: TraceKind,
    #[serde(default)]
    pub result: PsdResult,
    pub options: DerivationOptions,
    pub coherence_id: Option<u64>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PsdResult { #[default] Psd, Cumulative, Foundation, ApproximateTime }

impl PsdResult {
    fn apply(self, curve: &mut WorkspaceCurve, source: &WorkspaceCurve) -> Result<()> {
        if self == Self::Psd { return Ok(()); }
        let quantity = crate::units::density_base(&curve.unit)
            .ok_or_else(|| Error::Invalid("请输入派生 PSD 的密度单位，例如 (m/s^2)^2/Hz".into()))?;
        let psd = curve.data.as_real()?;
        let (trace, unit, data) = match self {
            Self::Psd => return Ok(()),
            Self::Cumulative => (TraceKind::Cumulative, quantity.to_owned(), crate::ground::cumulative(&psd.x, &psd.y)),
            Self::Foundation => {
                let physical = crate::units::physical(&quantity);
                if !matches!(physical.kind, crate::units::Kind::Motion(_)) {
                    return Err(Error::Invalid("地基振动需要明确的加速度、速度或位移 PSD 单位".into()));
                }
                let rbw = median_spacing(&psd.x);
                let si: Vec<_> = psd.y.iter().map(|power| power * physical.scale.powi(2)).collect();
                let acceleration = crate::units::acceleration_psd(&physical, &psd.x, &si);
                let data = crate::ground::third_octave_velocity(&psd.x, &acceleration, rbw);
                (TraceKind::ThirdOctave, "um/s".to_owned(), data)
            }
            Self::ApproximateTime => {
                let step = median_spacing(&psd.x);
                let highest = *psd.x.last().unwrap();
                let minimum_rate = 2.0 * (highest + step);
                let source_rate = source.provenance.metadata.get("sample_rate_hz").and_then(serde_json::Value::as_f64)
                    .unwrap_or_default();
                let rate = minimum_rate.max(source_rate);
                let count = (rate / step).round().clamp(32., 30_000.) as usize;
                let count = count + (count % 2);
                let seed = 0u64;
                let data = crate::resample::synthesize(&psd, rate, count, seed)?;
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
        curve.trace = trace;
        curve.unit = unit;
        curve.data = CurveData::real(data);
        curve.provenance.metadata.insert("derived_psd_result".into(), serde_json::to_value(self)?);
        verification::record(curve, None)?;
        Ok(())
    }
}

pub(crate) fn median_spacing(frequencies: &[f64]) -> f64 {
    let mut steps: Vec<f64> = frequencies.windows(2).map(|pair| pair[1] - pair[0]).collect();
    steps.sort_unstable_by(f64::total_cmp);
    (steps[(steps.len() - 1) / 2] + steps[steps.len() / 2]) / 2.0
}

fn record_derivation(provenance: &mut Provenance, options: &DerivationOptions) {
    provenance.metadata.insert("derivation".into(), serde_json::json!({
        "direction": options.direction,
        "input_factor": options.input_factor,
        "transfer_factor": options.transfer_factor,
        "frequency_min_hz": options.frequency_min_hz,
        "frequency_max_hz": options.frequency_max_hz,
        "regularization_floor": options.regularization_floor,
        "coherence_correction": options.coherence.is_some(),
        "transfer_profile": options.transfer_profile,
        "output_quantity": options.output_quantity,
    }));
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
    Ok(BatchResult{can_undo:workspace.can_undo(),can_redo:workspace.can_redo(),document:workspace.document,results})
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
