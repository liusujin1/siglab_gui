use crate::{format_error,tables::{self,Cell,Table}};
use num_complex::Complex64;
use serde::{Deserialize,Serialize};
use serde_json::json;
use std::{collections::BTreeMap,path::Path,sync::{Arc,atomic::{AtomicBool,Ordering}}};
use vna_core::{analysis::Calibration,traces::TraceKind,workspace::{CurveData,Provenance,WorkspaceCurve},Dataset,Error,Result};

#[path = "analysis_mat_import.rs"]
mod analysis_mat_import;

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum Kind{Auto,Time,Psd,Frf,Xy,Log}
impl Default for Kind{fn default()->Self{Self::Auto}}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnalysisKind {
    #[default]
    Auto,
    Time,
    Psd,
    Transfer,
}
#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum FrfEncoding{RealImag,MagnitudePhase,DecibelsPhase,MagnitudeOnlyDb}
impl Default for FrfEncoding{fn default()->Self{Self::RealImag}}
const MAGNITUDE_ONLY_WARNING: &str = "仅含幅值的传递曲线可用于 PSD 派生，时域传递、模态识别和耦合矩阵需要相位";
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(default)]
pub struct Options{
    pub kind:Kind,pub sample_rate:f64,pub sheet:Option<String>,pub axis_column:Option<usize>,pub infer_axis:bool,
    pub value_columns:Vec<usize>,pub unit:String,pub frf_encoding:FrfEncoding,pub phase_degrees:bool,
    pub sdm_sampling:Option<crate::sdm::Sampling>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub host_analysis: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub analysis_kind: Option<AnalysisKind>,
}
impl Default for Options{
    fn default()->Self{Self{kind:Kind::Auto,sample_rate:1000.,sheet:None,axis_column:None,infer_axis:true,value_columns:vec![],
        unit:String::new(),frf_encoding:Default::default(),phase_degrees:true,sdm_sampling:None,host_analysis:false,analysis_kind:None}}
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Imported{
    pub kind:Kind,pub source:String,pub table:Table,pub dataset:Option<Arc<Dataset>>,pub curves:Vec<WorkspaceCurve>,pub warnings:Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Options>,
}
pub fn curve_table(curve:&WorkspaceCurve,name:&str)->Result<Table>{
    curve.data.validate()?;
    let complex=matches!(&curve.data,CurveData::Complex{..});
    let axis=match curve.trace{TraceKind::Time|TraceKind::ImpulseResponse=>"time_s",TraceKind::Xy=>"x",_=>"frequency_hz"};
    let mut headers=vec![axis.into(),format!("{} [{}]",curve.name,curve.unit)];
    if complex{headers.push("imag".into());}
    let rows=match &curve.data{
        CurveData::Real{x,y}=>x.iter().zip(y).map(|(x,y)|vec![Cell::Number(*x),y.map_or(Cell::Empty,Cell::Number)]).collect(),
        CurveData::Complex{x,y}=>x.iter().zip(y).map(|(x,y)|vec![Cell::Number(*x),
            y.map_or(Cell::Empty,|v|Cell::Number(v.re)),y.map_or(Cell::Empty,|v|Cell::Number(v.im))]).collect(),
    };
    let metadata=BTreeMap::from([("native_curve".into(),serde_json::to_string(&crate::workspace::Header::from_curve(curve))?)]);
    Ok(Table{name:name.into(),headers,rows,metadata})
}
fn cancelled(cancel:&AtomicBool)->Result<()>{if cancel.load(Ordering::Relaxed){Err(Error::Invalid("已取消数据导入".into()))}else{Ok(())}}
pub(crate) fn label_unit(header:&str)->(String,String){
    if let Some(left)=header.rfind('[').filter(|_|header.ends_with(']')){
        (header[..left].trim().into(),header[left+1..header.len()-1].trim().into())
    }else if let Some(left)=header.rfind('(').filter(|_|header.ends_with(')')){
        let unit=header[left+1..header.len()-1].trim();
        if vna_core::units::physical(unit).kind!=vna_core::units::Kind::Other
            ||["V","mV","C","°C","Hz","s","ms"].contains(&unit){
            (header[..left].trim().into(),unit.into())
        }else{(header.trim().into(),String::new())}
    }else{(header.trim().into(),String::new())}
}
fn axis_kind(header:&str)->Option<Kind>{
    let lower=header.trim().to_lowercase().replace(' ',"");
    if ["f","freq","frequency","frequency_hz","频率"].contains(&lower.as_str())||lower.starts_with("freq(")||lower.starts_with("frequency["){Some(Kind::Psd)}
    else if ["t","time","time_s","time_seconds","time(s)","elapsed","elapsedtime","timestamp","datetime","sample_index","时间"].contains(&lower.as_str())
        ||lower.starts_with("time(")||lower.starts_with("time_"){Some(Kind::Time)}
    else{None}
}
pub fn timestamp(cell:&Cell)->Option<f64>{
    if let Some(value)=cell.number(){return Some(value);}
    let Cell::Text(value)=cell else{return None};
    if let Ok(date)=chrono::DateTime::parse_from_rfc3339(value.trim()){
        return Some(date.timestamp()as f64+date.timestamp_subsec_nanos()as f64/1e9);
    }
    for format in ["%Y-%m-%d %H:%M:%S%.f","%Y/%m/%d %H:%M:%S%.f","%Y%m%d %H:%M:%S%.f"]{
        if let Ok(date)=chrono::NaiveDateTime::parse_from_str(value.trim(),format){
            let date=date.and_utc();return Some(date.timestamp()as f64+date.timestamp_subsec_nanos()as f64/1e9);
        }
    }None
}
fn values(table:&Table,column:usize)->Vec<Option<f64>>{table.rows.iter().map(|row|row.get(column).and_then(Cell::number)).collect()}
fn axis_scale(header:&str,time:bool)->f64{
    let text=header.to_lowercase().replace(' ',"");
    if time{
        if ["[ms]","(ms)","_ms"].iter().any(|s|text.contains(s)){0.001}
        else if ["[us]","(us)","_us","[µs]","(µs)"].iter().any(|s|text.contains(s)){1e-6}
        else{1.}
    }else{
        let (_,unit)=label_unit(header);
        match unit.as_str(){"kHz"|"khz"|"KHz"=>1000.,"MHz"=>1e6,"mHz"=>0.001,_=>1.}
    }
}
fn axis(table:&Table,column:usize,time:bool,scale:f64)->Result<(Vec<f64>,f64)>{
    let mut result=vec![];
    for (i,row) in table.rows.iter().enumerate(){
        let cell=row.get(column);
        let value=cell.and_then(|v|if time{timestamp(v)}else{v.number()})
            .ok_or_else(||Error::Invalid(format!("第 {} 行横轴缺失或无效",i+2)))?;
        let value=if time&&cell.map_or(false,|v|matches!(v,Cell::DateTime(_))||v.number().is_none()){value}else{value*scale};
        result.push(value);
    }
    if result.is_empty()||result.windows(2).any(|p|p[1]<=p[0]){return Err(Error::Invalid("横轴需要有效且严格递增的点，未自动排序或去重".into()));}
    let origin=if time&&result[0].abs()>86400.{result[0]}else{0.};
    if origin!=0.{for value in &mut result{*value-=origin;}}
    Ok((result,origin))
}
pub(crate) fn uniform_rate(axis:&[f64])->Result<f64>{
    if axis.len()<2{return Err(Error::Invalid("等采样频谱至少需要两个时间点".into()));}
    let mean=(axis[axis.len()-1]-axis[0])/(axis.len()-1)as f64;
    if !mean.is_finite()||mean<=0.||axis.windows(2).any(|p|(p[1]-p[0]-mean).abs()>1e-7f64.max(mean*1e-4)){
        return Err(Error::Invalid("时间列有间隔缺失或不等间距；可按日志/XY 导入，不能直接做等采样频谱".into()));
    }Ok(1./mean)
}

fn import_legacy_plot(path: &Path, table: &Table, options: &Options, cancel: &AtomicBool)
    -> Result<Option<(Kind, Vec<WorkspaceCurve>, Vec<String>)>>
{
    let exported = table.metadata.get("python_vna_plot_export").map(String::as_str) == Some("1");
    if (!exported && options.analysis_kind.is_none()) || options.kind != Kind::Auto || options.axis_column.is_some()
        || !options.value_columns.is_empty() || !options.infer_axis {
        return Ok(None);
    }
    if options.analysis_kind == Some(AnalysisKind::Time) { return Ok(None); }
    let pairs: Vec<_> = table.headers.iter().enumerate().filter_map(|(column, header)| {
        let label = header.strip_suffix("_x").or_else(|| header.strip_suffix("_X"))
            .or_else(|| decorated_plot_axis(header).map(|(label, _)| label))?;
        let value_name = format!("{label}_y");
        let value = table.headers.iter().position(|header| header.eq_ignore_ascii_case(&value_name))?;
        Some((column, value, label))
    }).collect();
    if pairs.is_empty() || exported && pairs.len() * 2 != table.headers.len() {
        if exported && table.headers.iter().any(|name| name.ends_with("_x") || name.ends_with("_y")) {
            return Err(Error::Invalid("旧版绘图导出需要成对的 _x / _y 列".into()));
        }
        return Ok(None);
    }
    if pairs.len() > 256 {
        return Err(Error::Invalid("旧版绘图导出超过 256 条曲线".into()));
    }
    let explicit = table.metadata.get("plot_kind").map(String::as_str);
    let old_detached_kind = if exported && explicit == Some("unknown") {
        // Older independent graph windows wrote the kind as unknown but kept the standard title.
        match table.metadata.get("title").map(|title| title.trim().to_lowercase()).as_deref() {
            Some("trans" | "\u{4f20}\u{9012}\u{7387}") => Some("transfer"),
            Some("psd") => Some("psd"),
            Some("cumpsd") => Some("cumulative"),
            Some("coherence") => Some("coherence"),
            Some("time") => Some("time"),
            _ => None,
        }
    } else { None };
    let decorated = pairs.iter().any(|&(axis, _, _)| decorated_plot_axis(&table.headers[axis]).is_some());
    let inferred = match options.analysis_kind {
        Some(AnalysisKind::Psd) => Some("psd"),
        Some(AnalysisKind::Transfer) => Some("transfer"),
        Some(AnalysisKind::Auto) if !exported && explicit.is_none() => {
            if decorated {
                let is_frequency = pairs.iter().all(|&(axis, _, _)| {
                    decorated_plot_axis(&table.headers[axis]).is_some_and(|(_, label)| {
                        let label = label.to_lowercase();
                        label.contains("hz") || label.contains("rpm") || label.contains("频率")
                    })
                });
                is_frequency.then(|| named_plot_kind(path, table)).flatten().or(Some("xy"))
            } else {
                legacy_plot_kind(path, table, &pairs)
            }
        }
        _ => old_detached_kind.or(explicit),
    };
    if exported && options.analysis_kind == Some(AnalysisKind::Auto)
        && matches!(inferred, Some("cumulative" | "coherence"))
    {
        return legacy_derived_text(path, table, options, cancel).map(Some);
    }
    let (kind, trace) = match inferred {
        Some("time") => (Kind::Time, TraceKind::Time),
        Some("psd") => (Kind::Psd, TraceKind::Psd),
        Some("transfer") => (Kind::Frf, TraceKind::Frf),
        Some("cumulative") => (Kind::Xy, TraceKind::Cumulative),
        Some("foundation") => (Kind::Xy, TraceKind::ThirdOctave),
        Some("coherence") => (Kind::Xy, TraceKind::Coherence),
        Some("xy") => (Kind::Xy, TraceKind::Xy),
        _ if exported => (Kind::Xy, TraceKind::Xy),
        _ => return Ok(None),
    };
    let align_frequency = options.analysis_kind.is_some() && matches!(kind, Kind::Frf | Kind::Psd);
    let source = path.to_string_lossy().into_owned();
    let mut curves = Vec::new();
    let mut warnings = Vec::new();
    for (axis_column, value_column, label) in pairs {
        cancelled(cancel)?;
        let (name, mut unit) = label_unit(label);
        let axis_label = decorated_plot_axis(&table.headers[axis_column]).map(|(_, label)| label);
        let axis_unit = match axis_label.unwrap_or_default() {
            "kHz" => vna_core::traces::XAxisUnit::Kilohertz,
            "rpm" => vna_core::traces::XAxisUnit::Rpm,
            "krpm" => vna_core::traces::XAxisUnit::Krpm,
            _ => vna_core::traces::XAxisUnit::Native,
        };
        let mut x = Vec::new();
        let mut y = Vec::new();
        for row in &table.rows {
            let axis = row[axis_column].number();
            let value = row[value_column].number();
            match (axis, value) {
                (Some(axis), value) => {
                    x.push(if matches!(kind, Kind::Frf | Kind::Psd) { axis_unit.canonical(axis) } else { axis });
                    y.push(value);
                }
                (None, None) => {}
                (None, Some(_)) if !align_frequency =>
                    return Err(Error::Invalid(format!("曲线 {name} 的数据行缺少横轴"))),
                (None, Some(_)) => {}
            }
        }
        if x.is_empty() { continue; }
        if !align_frequency && matches!(kind, Kind::Frf | Kind::Psd) && x.iter().any(|value| *value < 0.) {
            return Err(Error::Invalid(format!("曲线 {name} 的频率不能为负数")));
        }
        let mut provenance = Provenance {
            description: "绘图数据导出".into(), source_files: vec![source.clone()],
            metadata: BTreeMap::from([("source_metadata".into(), json!(table.metadata))]),
            ..Default::default()
        };
        if let Some(label) = axis_label {
            provenance.metadata.insert("axis_label".into(), json!(label));
        }
        if trace == TraceKind::Frf {
            provenance.metadata.insert("frf_encoding".into(), json!(FrfEncoding::MagnitudeOnlyDb));
            if unit.eq_ignore_ascii_case("dB") { unit.clear(); }
        } else {
            if !align_frequency && trace == TraceKind::Psd && y.iter().flatten().any(|value| *value < 0.) {
                return Err(Error::Invalid(format!("曲线 {name} 的 PSD 需要非负密度值")));
            }
            if trace == TraceKind::ThirdOctave && unit.is_empty() { unit = "um/s".into(); }
        }
        curves.push(WorkspaceCurve { id: 0, name, trace,
            unit: if options.unit.is_empty() { unit } else { options.unit.clone() },
            data: CurveData::Real { x, y }, provenance,
            nonpositive_clipped: false });
    }
    if align_frequency && !curves.is_empty() {
        align_legacy_frequencies(&mut curves, trace == TraceKind::Psd, cancel)?;
    }
    if trace == TraceKind::Frf {
        for curve in &mut curves {
            let CurveData::Real { x, y } = &mut curve.data else { unreachable!() };
            let magnitude: Vec<_> = std::mem::take(y).into_iter().map(|value| {
                value.map(|db| 10f64.powf(db / 20.)).filter(|value| value.is_finite()).map(Complex64::from)
            }).collect();
            curve.data = CurveData::Complex { x: std::mem::take(x), y: magnitude };
        }
        if align_frequency {
            curves.retain(|curve| matches!(&curve.data, CurveData::Complex { y, .. }
                if y.iter().any(Option::is_some)));
        }
        warnings.push(MAGNITUDE_ONLY_WARNING.into());
    }
    if curves.is_empty() {
        return Err(Error::Invalid("旧版绘图导出中没有有效曲线".into()));
    }
    for curve in &curves {
        curve.data.validate()?;
    }
    Ok(Some((kind, curves, warnings)))
}

fn align_legacy_frequencies(curves: &mut [WorkspaceCurve], positive_values: bool, cancel: &AtomicBool) -> Result<()> {
    use vna_core::{ground::RealCurve, workspace::{MAX_WORKSPACE_CURVE_POINTS, MAX_WORKSPACE_POINTS}};

    let mut axes = Vec::new();
    for curve in curves.iter() {
        cancelled(cancel)?;
        let CurveData::Real { x, y } = &curve.data else { continue; };
        let axis: Vec<_> = x.iter().copied().zip(y).filter_map(|(value, sample)| {
            (value > 0. && sample.is_some()).then_some(value)
        }).collect();
        if axis.len() >= 2 {
            axes.push(axis);
        }
    }
    let first = axes.first().ok_or_else(|| Error::Invalid("绘图导出中没有有效的正频率轴".into()))?;
    let mut frequency = if axes.iter().all(|axis| axis.len() == first.len() && first.iter().zip(axis)
        .all(|(a, b)| (a - b).abs() <= 1e-12 + 1e-8 * a.abs()))
    {
        first.clone()
    } else {
        axes.into_iter().flatten().collect::<Vec<_>>()
    };
    frequency.sort_unstable_by(f64::total_cmp);
    frequency.dedup();
    if frequency.len() > MAX_WORKSPACE_CURVE_POINTS
        || frequency.len().saturating_mul(curves.len()) > MAX_WORKSPACE_POINTS
    {
        return Err(Error::Invalid("合并频率轴后超出工作区点数上限".into()));
    }

    for curve in curves {
        cancelled(cancel)?;
        let CurveData::Real { x, y } = &mut curve.data else { continue; };
        let mut points: Vec<_> = x.iter().copied().zip(std::mem::take(y)).filter_map(|(x, y)| {
            y.filter(|value| !positive_values || *value > 0.).map(|y| (x, y))
        }).collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        points.dedup_by(|a, b| a.0 == b.0);
        let (source_x, source_y) = points.into_iter().unzip();
        let source = RealCurve { x: source_x, y: source_y };
        if source.x.len() < 2 {
            *y = vec![None; frequency.len()];
        } else {
            let band = source.x[0]..=source.x[source.x.len() - 1];
            for (index, &target) in frequency.iter().enumerate() {
                if index % 4096 == 0 { cancelled(cancel)?; }
                y.push(band.contains(&target).then(|| vna_core::curves::interpolate(&source, target, false)));
            }
        }
        x.clone_from(&frequency);
    }
    Ok(())
}

fn legacy_derived_text(path: &Path, table: &Table, options: &Options, cancel: &AtomicBool)
    -> Result<(Kind, Vec<WorkspaceCurve>, Vec<String>)>
{
    use std::io::Read;

    // Python falls back to the headered time-table reader for these exported plot kinds.
    let columns = 0..table.headers.len();
    let time_column = columns.clone().filter(|&index| axis_kind(&table.headers[index]) == Some(Kind::Time))
        .chain(columns.clone()).find(|&column| {
            let axis: Vec<_> = table.rows.iter().filter_map(|row| row[column].number()).collect();
            if axis.len() < 3 { return false; }
            let count = (axis.len() - 1) as f64;
            let mean = (axis[axis.len() - 1] - axis[0]) / count;
            if !mean.is_finite() || axis.windows(2).any(|pair| pair[1] <= pair[0]) { return false; }
            let variance = axis.windows(2).map(|pair| (pair[1] - pair[0] - mean).powi(2)).sum::<f64>() / count;
            variance.sqrt() <= (0.05 * mean).max(1e-12)
        });
    let csv = path.extension().is_some_and(|value| value.eq_ignore_ascii_case("csv"));
    let mut provenance = Provenance {
        description: "普通文本导入".into(), source_files: vec![path.to_string_lossy().into_owned()],
        ..Default::default()
    };
    let mut curves = Vec::new();
    if let Some(axis) = time_column {
        let rows: Vec<_> = table.rows.iter().filter_map(|row| row[axis].number().map(|x| (x, row))).collect();
        let x: Vec<_> = rows.iter().map(|(x, _)| *x).collect();
        provenance.metadata.insert("axis_label".into(), json!(table.headers[axis]));
        for column in columns.filter(|&column| column != axis) {
            cancelled(cancel)?;
            let y: Vec<_> = rows.iter().map(|(_, row)| row[column].number()).collect();
            if y.iter().any(Option::is_some) {
                curves.push((table.headers[column].clone(), x.clone(), y));
            }
        }
    } else if csv {
        let mut bom = [0; 3];
        if std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut bom)).is_ok()
            && bom == [0xef, 0xbb, 0xbf]
        {
            return Err(Error::Invalid("累积谱和相干性不支持直接自动导入，普通 CSV 文本回退无法读取带 BOM 的文件".into()));
        }
        let rows: Vec<_> = table.rows.iter().filter(|row| row.iter().any(|cell| cell.number().is_some())).collect();
        let x: Vec<_> = (0..rows.len()).map(|index| index as f64 / options.sample_rate).collect();
        for column in columns {
            cancelled(cancel)?;
            curves.push((format!("Ch {}", column + 1), x.clone(), rows.iter().map(|row| row[column].number()).collect()));
        }
    } else {
        // The legacy DAT fallback uses whitespace as its separator. A comma-paired export is an empty time channel.
        let length = table.rows.len() + 1;
        let x = (0..length).map(|index| index as f64 / options.sample_rate).collect();
        curves.push(("Ch 1".into(), x, vec![None; length]));
    }
    let mut imported = Vec::new();
    for (name, x, y) in curves {
        let data = CurveData::Real { x, y };
        data.validate()?;
        imported.push(WorkspaceCurve { id: 0, name, trace: TraceKind::Time,
            unit: options.unit.clone(), data, provenance: provenance.clone(), nonpositive_clipped: false });
    }
    if imported.is_empty() {
        return Err(Error::Invalid("普通文本导入中没有可用数据列".into()));
    }
    Ok((Kind::Time, imported, Vec::new()))
}

fn decorated_plot_axis(header: &str) -> Option<(&str, &str)> {
    let (name, axis) = header.strip_suffix(')')?.rsplit_once("_x (")?;
    Some((name, axis))
}

fn named_plot_kind(path: &Path, table: &Table) -> Option<&'static str> {
    let names = std::iter::once(path.file_stem().unwrap_or_default().to_string_lossy().into_owned())
        .chain(table.headers.iter().cloned()).collect::<Vec<_>>().join(" ").to_lowercase();
    if ["transfer", "trans", "frf", "传递率", "傳遞率"].iter().any(|name| names.contains(name)) {
        return Some("transfer");
    }
    if ["psd", "autospectrum", "spectrum", "功率谱", "功率譜"].iter().any(|name| names.contains(name)) {
        return Some("psd");
    }
    None
}

fn legacy_plot_kind(path: &Path, table: &Table, pairs: &[(usize, usize, &str)]) -> Option<&'static str> {
    if let Some(kind) = named_plot_kind(path, table) { return Some(kind); }
    let mut all_frequency = true;
    for &(axis, value, _) in pairs {
        let mut points = table.rows.iter().filter_map(|row| row[axis].number().zip(row[value].number()));
        let Some((first, first_value)) = points.next() else { return None; };
        let (last, count, ordered, nonpositive) = points.fold(
            (first, 1, true, first_value <= 0.), |(previous, count, ordered, nonpositive), (x, y)| {
                (x, count + 1, ordered && x > previous, nonpositive || y <= 0.)
            },
        );
        let is_frequency = count >= 3 && ordered && first > 0. && last > 1.;
        if is_frequency && nonpositive { return Some("transfer"); }
        all_frequency &= is_frequency;
    }
    all_frequency.then_some("psd")
}

pub fn infer_columns(table: &Table, options: &Options) -> (Kind, Option<usize>) {
    let inferred = table.headers.iter().enumerate()
        .find_map(|(index, header)| axis_kind(&label_unit(header).0).map(|kind| (index, kind)));
    let kind = if options.kind != Kind::Auto {
        options.kind
    } else if let Some(explicit) = table.metadata.get("plot_kind") {
        match explicit.as_str() {
            "psd" => Kind::Psd, "transfer" => Kind::Frf, "time" => Kind::Time, "log" => Kind::Log,
            _ => Kind::Xy,
        }
    } else {
        match inferred {
            Some((_, Kind::Psd)) => Kind::Xy,
            Some((column, Kind::Time)) if table.rows.first().and_then(|row| row.get(column))
                .is_some_and(|cell| matches!(cell, Cell::Text(_) | Cell::DateTime(_))) => Kind::Log,
            _ => Kind::Time,
        }
    };
    let axis = options.axis_column.or_else(|| {
        if options.infer_axis {
            inferred.map(|(column, _)| column).or_else(|| (kind != Kind::Time).then_some(0))
        } else {
            None
        }
    });
    (kind, axis)
}

pub fn from_table(path:&Path,table:Table,options:&Options,cancel:&AtomicBool)->Result<Imported>{
    let mut imported = interpret_table(path, table, options, cancel)?;
    imported.options = Some(options.clone());
    Ok(imported)
}

fn analysis_table_options(table: &Table, mode: AnalysisKind, options: &Options) -> Options {
    let mut result = options.clone();
    if options.kind != Kind::Auto {
        return result;
    }
    if matches!(mode, AnalysisKind::Psd | AnalysisKind::Transfer) {
        result.kind = if mode == AnalysisKind::Psd { Kind::Psd } else { Kind::Frf };
        result.axis_column = Some(0);
        if mode == AnalysisKind::Transfer {
            result.frf_encoding = FrfEncoding::MagnitudeOnlyDb;
        }
        return result;
    }
    if mode == AnalysisKind::Auto && (table.metadata.contains_key("plot_kind") || inferred_axis(table).is_some()) {
        return result;
    }
    result.kind = Kind::Time;
    let named_time = table.headers.iter().position(|header| axis_kind(&label_unit(header).0) == Some(Kind::Time));
    let numeric_header = table.headers.iter().enumerate().all(|(index, header)| *header == format!("CH{}", index + 1));
    // A numeric file without column labels can only use its first column as time.
    let candidates = if numeric_header { 1 } else { table.headers.len() };
    let time_like = |column: usize| {
        table.rows.len() >= 3 && table.rows.iter().map(|row| row[column].number()).collect::<Option<Vec<_>>>()
            .is_some_and(|axis| uniform_rate(&axis).is_ok())
    };
    result.axis_column = named_time.or_else(|| {
        (table.headers.len() >= 2).then(|| (0..candidates).find(|&column| time_like(column))).flatten()
    });
    result.infer_axis = false;
    result
}

fn interpret_table(path:&Path,mut table:Table,options:&Options,cancel:&AtomicBool)->Result<Imported>{
    cancelled(cancel)?;
    if let Some(sampling) = options.sdm_sampling {
        crate::sdm::apply_sampling(&mut table, sampling, cancel)?;
    }
    if table.metadata.get("import_kind").map(String::as_str)==Some("hac_transfer"){
        return crate::legacy_text::import_hac_transfer(path,table,options,cancel);
    }
    if table.metadata.get("cangfu_source").map(String::as_str) == Some("mat_loop_tf") {
        if !matches!(options.kind, Kind::Auto | Kind::Frf) {
            return Err(Error::Invalid("苍孚环路文件需按传递函数导入".into()));
        }
        let curves = crate::cangfu_mat::transfer_curves(path, &table, cancel)?;
        return Ok(Imported { kind: Kind::Frf, source: path.to_string_lossy().into_owned(),
            table, dataset: None, curves, warnings: vec![], options: None });
    }
    if table.headers.is_empty()||table.rows.is_empty()||table.rows.iter().any(|r|r.len()!=table.headers.len())
        ||!options.sample_rate.is_finite()||options.sample_rate<=0.{return Err(Error::Invalid("导入表格、采样率或列形状无效".into()));}
    if let Some((kind, curves, warnings)) = import_legacy_plot(path, &table, options, cancel)? {
        return Ok(Imported { kind, source: path.to_string_lossy().into_owned(), table,
            dataset: None, curves, warnings, options: None });
    }
    if options.kind==Kind::Auto{
        if let Some(encoded)=table.metadata.get("native_curve"){
            let header:crate::workspace::Header=serde_json::from_str(encoded)?;
            if header.version!=1||table.headers.len()!=if header.complex{3}else{2}{return Err(Error::Invalid("原生曲线工作簿列数或版本无效".into()));}
            let (x,_)=axis(&table,0,false,1.)?;
            let data=if header.complex{
                let a=values(&table,1);let b=values(&table,2);
                let y=a.into_iter().zip(b).map(|(a,b)|match (a,b){
                    (Some(re),Some(im))=>Ok(Some(Complex64::new(re,im))),(None,None)=>Ok(None),
                    _=>Err(Error::Invalid("原生复数曲线工作簿某行缺少一个分量".into())),
                }).collect::<Result<Vec<_>>>()?;
                CurveData::Complex{x,y}
            }else{CurveData::Real{x,y:values(&table,1)}};
            data.validate()?;
            let curve=WorkspaceCurve{id:0,name:header.name,trace:header.trace,unit:header.unit,data,
                provenance:header.provenance,nonpositive_clipped:header.nonpositive_clipped};
            return Ok(Imported{kind:match curve.trace{TraceKind::Psd=>Kind::Psd,TraceKind::Frf=>Kind::Frf,TraceKind::Time=>Kind::Time,_=>Kind::Xy},
                source:path.to_string_lossy().into(),table,dataset:None,curves:vec![curve],warnings:vec![],options:None});
        }
    }
    let analysis_options = options.analysis_kind.map(|mode| analysis_table_options(&table, mode, options));
    let options = analysis_options.as_ref().unwrap_or(options);
    let (kind, axis_column) = infer_columns(&table, options);
    let columns=if options.value_columns.is_empty(){(0..table.headers.len()).filter(|i|Some(*i)!=axis_column).collect::<Vec<_>>()}else{options.value_columns.clone()};
    if columns.is_empty()||columns.len()>256||columns.iter().collect::<std::collections::HashSet<_>>().len()!=columns.len()
        ||columns.iter().any(|i|*i>=table.headers.len()||Some(*i)==axis_column)
        ||axis_column.map_or(false,|i|i>=table.headers.len()){return Err(Error::Invalid("所选横轴或数据列无效".into()));}
    let source=path.to_string_lossy().to_string();let mut warnings=table.metadata.get("warning").cloned().into_iter().collect::<Vec<_>>();
    if kind==Kind::Time{
        let declared_rate=table.metadata.get("sample_rate").map(|v|v.parse::<f64>().map_err(format_error)).transpose()?.unwrap_or(options.sample_rate);
        if !declared_rate.is_finite()||declared_rate<=0.{return Err(Error::Invalid("表格声明的采样率无效".into()));}
        let (time,origin)=if let Some(column)=axis_column{axis(&table,column,true,axis_scale(&table.headers[column],true))?}
            else{((0..table.rows.len()).map(|i|i as f64/declared_rate).collect(),0.)};
        let sample_rate=uniform_rate(&time)?;
        let mut raw=vec![];let mut names=vec![];let mut units=vec![];let selected_columns=columns.clone();
        for column in columns{
            cancelled(cancel)?;
            let values=values(&table,column).into_iter().map(|v|v.ok_or_else(||Error::Invalid(format!("{} 包含缺失值，未补零后做 FFT",table.headers[column])))).collect::<Result<Vec<_>>>()?;
            let (name,unit)=label_unit(&table.headers[column]);names.push(name);
            units.push(if options.unit.is_empty(){if unit.is_empty(){"V".into()}else{unit}}else{options.unit.clone()});raw.push(values);
        }
        let mut metadata=BTreeMap::new();metadata.insert("time_origin_seconds".into(),json!(origin+time[0]));
        metadata.insert("source_metadata".into(),json!(table.metadata));
        metadata.insert("source_table".into(),json!(table.name));metadata.insert("source_file".into(),json!(source));
        if table.metadata.get("import_kind").is_some_and(|kind| kind == "ide_trace") {
            metadata.insert("import_kind".into(), json!("ide_trace"));
        }
        if let Some(value)=table.metadata.get("channel_calibrations"){
            let all:Vec<Calibration>=serde_json::from_str(value)?;
            let mut calibrations=if all.len()==table.headers.len(){selected_columns.iter().map(|i|all[*i].clone()).collect::<Vec<_>>()}
                else if all.len()==names.len(){all}else{return Err(Error::Invalid("表格校准参数与所选通道不一致".into()));};
            if !options.unit.is_empty(){for calibration in &mut calibrations{calibration.unit=options.unit.clone();}}
            metadata.insert("channel_calibrations".into(),json!(calibrations));
        }
        let dataset=Dataset{title:path.file_name().unwrap_or_default().to_string_lossy().into(),sample_rate,channel_names:names,
            values:raw,units,metadata};
        dataset.frame(0,0,dataset.values[0].len())?;
        let curves:Vec<WorkspaceCurve>=table.metadata.get("native_attached_curves")
            .map(|encoded|serde_json::from_str(encoded)).transpose()?.unwrap_or_default();
        if curves.len()>256{return Err(Error::Invalid("历史文件附带曲线数量超过 256".into()));}
        for curve in &curves{curve.data.validate()?;}
        return Ok(Imported{kind,source,table,dataset:Some(Arc::new(dataset)),curves,warnings,options:None});
    }
    let axis_column=axis_column.ok_or_else(||Error::Invalid("频率或曲线导入需要横轴".into()))?;
    let scale=if matches!(kind,Kind::Psd|Kind::Frf|Kind::Log){axis_scale(&table.headers[axis_column],kind==Kind::Log)}else{1.};
    let (x,origin)=axis(&table,axis_column,kind==Kind::Log,scale)?;
    if matches!(kind,Kind::Psd|Kind::Frf)&&x.iter().any(|v|*v<0.){return Err(Error::Invalid("频率不能为负数".into()));}
    let mut metadata=BTreeMap::new();metadata.insert("axis_label".into(),json!(table.headers[axis_column]));
    metadata.insert("table".into(),json!(table.name));metadata.insert("time_origin_seconds".into(),json!(origin));
    if kind!=Kind::Log{metadata.insert("source_metadata".into(),json!(table.metadata));}
    let provenance=Provenance{description:format!("外部 {kind:?} 表格导入"),source_files:vec![source.clone()],metadata,..Default::default()};
    let mut curves=vec![];
    if kind==Kind::Frf{
        let encoding=if table.metadata.get("frf_kind").map(String::as_str)==Some("magnitude_db")
            ||(table.metadata.get("python_vna_plot_export").map(String::as_str)==Some("1")
                &&table.metadata.get("plot_kind").map(String::as_str)==Some("transfer")){FrfEncoding::MagnitudeOnlyDb}else{options.frf_encoding};
        let stride=if encoding==FrfEncoding::MagnitudeOnlyDb{1}else{2};
        if columns.len()%stride!=0{return Err(Error::Invalid("复数 FRF 需成对的实部/虚部或幅值/相位列".into()));}
        for pair in columns.chunks(stride){
            cancelled(cancel)?;
            let a=values(&table,pair[0]);let b=if stride==2{values(&table,pair[1])}else{vec![Some(0.);x.len()]};
            let y=a.into_iter().zip(b).map(|(a,b)|->Result<Option<Complex64>>{
                match (a,b){
                    (None,None)=>Ok(None),(None,Some(_))if stride==1=>Ok(None),
                    (Some(a),Some(b))=>{
                        let value=match encoding{
                            FrfEncoding::RealImag=>Complex64::new(a,b),
                            FrfEncoding::MagnitudePhase|FrfEncoding::DecibelsPhase|FrfEncoding::MagnitudeOnlyDb=>{
                                let amplitude=if matches!(encoding,FrfEncoding::DecibelsPhase|FrfEncoding::MagnitudeOnlyDb){10f64.powf(a/20.)}else{a};
                                if amplitude<0.{return Err(Error::Invalid("FRF 线性幅值不能为负数".into()));}
                                Complex64::from_polar(amplitude,if options.phase_degrees{b.to_radians()}else{b})
                            }
                        };
                        if !value.re.is_finite()||!value.im.is_finite(){return Err(Error::Invalid("FRF 幅值换算溢出".into()));}
                        Ok(Some(value))
                    }
                    _=>Err(Error::Invalid("FRF 某行仅有一个复数分量，未用零补齐".into())),
                }
            }).collect::<Result<Vec<_>>>()?;
            let (name,unit)=label_unit(&table.headers[pair[0]]);
            let mut provenance=provenance.clone();provenance.metadata.insert("frf_encoding".into(),json!(encoding));
            curves.push(WorkspaceCurve{id:0,name,trace:TraceKind::Frf,unit:if options.unit.is_empty(){unit}else{options.unit.clone()},
                data:CurveData::Complex{x:x.clone(),y},provenance,nonpositive_clipped:false});
        }
        if encoding==FrfEncoding::MagnitudeOnlyDb{
            warnings.push(MAGNITUDE_ONLY_WARNING.into());
        }
    }else{
        for (channel,column) in columns.iter().copied().enumerate(){
            cancelled(cancel)?;
            let y=values(&table,column);
            if kind==Kind::Psd&&y.iter().flatten().any(|v|*v<0.){return Err(Error::Invalid("PSD 密度必须为非负功率值，未将 dB 或幅值当作 PSD".into()));}
            if kind!=Kind::Log&&y.iter().flatten().count()<1{continue;}
            let (name,unit)=label_unit(&table.headers[column]);
            let mut provenance=provenance.clone();
            if kind==Kind::Log{provenance.metadata.insert("log_channel".into(),json!(channel));}
            curves.push(WorkspaceCurve{id:0,name,trace:match kind{Kind::Psd=>TraceKind::Psd,Kind::Log=>TraceKind::Time,_=>TraceKind::Xy},
                unit:if options.unit.is_empty(){unit}else{options.unit.clone()},data:CurveData::Real{x:x.clone(),y},
                provenance,nonpositive_clipped:false});
        }
    }
    if curves.is_empty(){return Err(Error::Invalid("未找到至少包含两个有效点的数据列".into()));}
    if kind==Kind::Log{
        use sha2::{Digest,Sha256};
        let headers=columns.iter().map(|i|table.headers[*i].clone()).collect();
        let info=crate::sensor_logs::source(path,headers,&table,axis_column)?;
        let mut identity=Sha256::new();identity.update(serde_json::to_vec(&info)?);
        for curve in &curves{
            identity.update(curve.unit.as_bytes());
            if let CurveData::Real{x,y}=&curve.data{
                identity.update((x.len()as u64).to_le_bytes());
                for value in x{identity.update(value.to_bits().to_le_bytes());}
                for value in y{
                    identity.update([u8::from(value.is_some())]);
                    if let Some(value)=value{identity.update(value.to_bits().to_le_bytes());}
                }
            }
        }
        let key=format!("{:x}",identity.finalize());
        for curve in &mut curves{curve.provenance.metadata.insert("log_source".into(),json!(key));}
        curves[0].provenance.metadata.insert("log_source_document".into(),serde_json::to_value(info)?);
    }
    for curve in &curves{curve.data.validate()?;}
    if curves.iter().any(|c|match &c.data{CurveData::Real{y,..}=>y.iter().any(Option::is_none),CurveData::Complex{y,..}=>y.iter().any(Option::is_none)}){
        warnings.push("缺失或非数值单元格保留为曲线缺口，未插值或补零".into());
    }
    Ok(Imported{kind,source,table,dataset:None,curves,warnings,options:None})
}
pub fn load(path:&Path,options:&Options,cancel:&AtomicBool)->Result<Imported>{
    let mut imported = read_source(path, options, cancel)?;
    let mut options = options.clone();
    if tables::is_workbook(path) {
        options.sheet = Some(imported.table.name.clone());
    }
    imported.options = Some(options);
    Ok(imported)
}

fn read_source(path:&Path,options:&Options,cancel:&AtomicBool)->Result<Imported>{
    cancelled(cancel)?;
    let extension=path.extension().and_then(|v|v.to_str()).unwrap_or("").to_lowercase();
    if extension=="sdm"{return from_table(path,crate::sdm::table(path,cancel)?,options,cancel);}
    if extension == "mat" {
        let values = crate::mat::MatReader::open(path)?.read_all()?;
        let table = if let Some(table) = crate::cangfu_mat::table(path, &values, cancel)? {
            table
        } else if matches!(options.analysis_kind, Some(AnalysisKind::Psd | AnalysisKind::Transfer)) {
            analysis_mat_import::frequency_table(path, &values, cancel)?
        } else {
            return Err(Error::Invalid("常规 MAT 请使用打开数据".into()));
        };
        return from_table(path, table, options, cancel);
    }
    let table=if tables::is_workbook(path){tables::inspect_workbook(path,options.sheet.as_deref(),None,cancel)?.0}
        else{
            let text=tables::read_text(path)?;
            if let Some(table) = crate::floor_ascii::parse(path, &text, cancel)? {
                return crate::floor_ascii::import(path, table, options, cancel);
            }
            if let Some(table) = crate::cangfu_mat::sidecar(path, &text, cancel)? {
                return from_table(path, table, options, cancel);
            }
            if text.starts_with("# pythonvna-native-curve "){
                let curve=crate::workspace::import_curve(path)?;
                let kind=match curve.trace{TraceKind::Time=>Kind::Time,TraceKind::Psd=>Kind::Psd,TraceKind::Frf=>Kind::Frf,_=>Kind::Xy};
                let table=curve_table(&curve,path.file_name().unwrap_or_default().to_string_lossy().as_ref())?;
                return Ok(Imported{kind,source:path.to_string_lossy().into(),
                    table,
                    dataset:None,curves:vec![curve],warnings:vec![],options:Some(options.clone())});
            }
            if let Some(table)=crate::sensor_logs::table(path,&text,cancel)?{
                return from_table(path,table,options,cancel);
            }
            if let Some(table)=crate::legacy_text::table(path,&text,cancel)?{
                return from_table(path,table,options,cancel);
            }
            if text.lines().next().map_or(false,|line|line.trim().to_lowercase().starts_with("sample frequency")){
                if !matches!(options.kind,Kind::Auto|Kind::Time){return Err(Error::Invalid("IDE Trace 是时域记录，请按时域导入后计算频谱".into()));}
                let options = Options { kind: Kind::Time, ..options.clone() };
                return from_table(path, ide_trace_table(path, &text, cancel)?, &options, cancel);
            }
            let table = tables::parse_text_cancellable(
                path.file_name().unwrap_or_default().to_string_lossy().as_ref(), &text, cancel,
            )?;
            if options.host_analysis && table.metadata.get("plot_kind").is_none()
                && table.metadata.get("python_vna_plot_export").is_none()
            {
                return host_text_table(path, table, &text, options, cancel);
            }
            table
        };
    from_table(path,table,options,cancel)
}

fn host_text_table(path: &Path, table: Table, text: &str, options: &Options, cancel: &AtomicBool) -> Result<Imported> {
    let first_line = text.lines().map(str::trim).find(|line| !line.is_empty() && !line.starts_with('#')).unwrap_or_default();
    let numeric_first_row = first_line.split(|character: char| character.is_whitespace() || [',', ';'].contains(&character))
        .filter(|field| !field.is_empty()).all(|field| field.parse::<f64>().is_ok());
    let explicit_axis = crate::sensor_logs::header_axis(&table.headers);
    let log_only = numeric_first_row || explicit_axis > 0;
    let mut original = table;
    let mut interpreted = Table {
        name: original.name.clone(),
        headers: vec!["sample_index".into()],
        rows: Vec::new(),
        metadata: original.metadata.clone(),
    };
    if numeric_first_row {
        original.headers = (1..=original.headers.len()).map(|index| format!("Col {index}")).collect();
    }
    interpreted.headers.extend(original.headers[explicit_axis..].iter().cloned());
    let mut time_text = Vec::new();
    let mut append = |index: usize, row: &[Cell]| -> Result<()> {
        if index % 1024 == 0 { cancelled(cancel)?; }
        let columns = &row[explicit_axis..];
        if log_only && !columns.iter().all(|cell| cell.number().is_some()) { return Ok(()); }
        time_text.push(row[..explicit_axis].iter().map(Cell::text).collect::<Vec<_>>().join(" "));
        interpreted.rows.push(std::iter::once(Cell::Number((interpreted.rows.len() + 1) as f64))
            .chain(columns.iter().cloned()).collect());
        Ok(())
    };
    if log_only {
        for (index, row) in std::mem::take(&mut original.rows).into_iter().enumerate() {
            append(index, &row)?;
        }
    } else {
        for (index, row) in original.rows.iter().enumerate() {
            append(index, row)?;
        }
    }
    interpreted.metadata.insert("log_axis".into(), "sample_index".into());
    interpreted.metadata.insert("raw_time_text".into(), serde_json::to_string(&time_text)?);
    let interpretation = Options { kind: Kind::Log, axis_column: Some(0), ..options.clone() };
    let mut imported = from_table(path, interpreted, &interpretation, cancel)?;
    if !log_only {
        original.metadata.insert("host_paired_table".into(), "1".into());
        imported.table = original;
    }
    Ok(imported)
}
pub fn inspect(path:&Path,sheet:Option<&str>,cancel:&AtomicBool)->Result<(Table,Vec<String>)>{
    cancelled(cancel)?;
    let extension=path.extension().and_then(|v|v.to_str()).unwrap_or("").to_lowercase();
    if extension=="sdm"{return Ok((crate::sdm::table(path,cancel)?,vec![]));}
    if extension == "mat" {
        let values = crate::mat::MatReader::open(path)?.read_all()?;
        let table = crate::cangfu_mat::table(path, &values, cancel)?
            .ok_or_else(|| Error::Invalid("常规 MAT 请使用打开数据".into()))?;
        return Ok((table, vec![]));
    }
    if tables::is_workbook(path){
        tables::inspect_workbook(path, sheet, None, cancel)
    }else{
        let text=tables::read_text(path)?;
        let table=if let Some(table)=crate::floor_ascii::parse(path,&text,cancel)?{table}
        else if let Some(table)=crate::cangfu_mat::sidecar(path,&text,cancel)?{table}
        else if let Some(table)=crate::sensor_logs::table(path,&text,cancel)?{table}
        else if let Some(table)=crate::legacy_text::table(path,&text,cancel)?{table}
        else if text.lines().next().map_or(false,|line|line.trim().to_lowercase().starts_with("sample frequency")){
            ide_trace_table(path,&text,cancel)?
        }else{tables::parse_text_cancellable(path.file_name().unwrap_or_default().to_string_lossy().as_ref(),&text,cancel)?};
        cancelled(cancel)?;Ok((table,vec![]))
    }
}
pub fn inferred_axis(table:&Table)->Option<usize>{table.headers.iter().position(|h|axis_kind(&label_unit(h).0).is_some())}

pub const IDE_SUFFIXES: [&str; 4] = ["PROX", "FB", "ACC", "POS"];

pub fn ide_suffix(name: &str) -> Option<usize> {
    static ANNOTATIONS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let annotations = ANNOTATIONS.get_or_init(|| regex::Regex::new(r"\([^)]*\)|\[[^]]*\]|\s+").unwrap());
    let normalized = annotations.replace_all(name, "").to_uppercase();
    IDE_SUFFIXES.iter().position(|suffix| normalized.ends_with(suffix))
}

pub fn is_ide_trace(dataset: &Dataset) -> bool {
    let kind = dataset.metadata.get("import_kind").or_else(|| {
        dataset.metadata.get("source_metadata").and_then(|metadata| metadata.get("import_kind"))
    });
    kind.and_then(serde_json::Value::as_str) == Some("ide_trace")
}

pub fn apply_ide_factors(
    dataset: &Dataset, options: &mut vna_core::analysis::AnalysisOptions, factors: [Option<f64>; 4],
) -> Result<usize> {
    if !is_ide_trace(dataset) || factors.iter().flatten().any(|factor| !factor.is_finite() || *factor == 0.) {
        return Err(Error::Invalid("IDE Trace 类型或后缀工程系数无效".into()));
    }
    let mut calibrations = options.calibrations.clone();
    if calibrations.is_empty() {
        calibrations = vna_core::analysis::AnalysisOptions::for_dataset(dataset)?.calibrations;
    }
    if calibrations.is_empty() {
        calibrations = dataset.channel_names.iter().enumerate().map(|(index, _)| Calibration {
            factor: 1., unit: dataset.units.get(index).cloned().unwrap_or_else(|| "V".into()),
        }).collect();
    }
    if calibrations.len() != dataset.channel_names.len() {
        return Err(Error::Invalid("IDE 校准数量与数据通道不一致".into()));
    }
    let mut affected = 0;
    for (calibration, name) in calibrations.iter_mut().zip(&dataset.channel_names) {
        if let Some(factor) = ide_suffix(name).and_then(|index| factors[index]) {
            calibration.factor = factor;
            affected += 1;
        }
    }
    if affected != 0 { options.calibrations = calibrations; }
    Ok(affected)
}

fn ide_trace_table(path:&Path,text:&str,cancel:&AtomicBool)->Result<Table>{
    let lines=text.lines().collect::<Vec<_>>();if lines.len()<6{return Err(Error::Invalid("IDE Trace 文件过短".into()));}
    let scalar=|line:&str,key:&str|->Result<f64>{
        let expression=regex::Regex::new(&format!(r"(?i)^\s*{}\s*:?\s*([-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?)",regex::escape(key))).map_err(format_error)?;
        let value:f64=expression.captures(line).and_then(|m|m.get(1)).ok_or_else(||Error::Invalid(format!("IDE 头缺少 {key}")))?
            .as_str().parse().map_err(format_error)?;
        if !value.is_finite()||value<=0.{return Err(Error::Invalid(format!("IDE {key} 无效")));}Ok(value)
    };
    let rate=scalar(lines[0],"sample frequency")?/scalar(lines[1],"undersample")?;
    let count=scalar(lines[2],"signal num")?;let samples=scalar(lines[3],"buffer length")?;
    if count.fract()!=0.||samples.fract()!=0.||count>256.||samples*count>8_000_000.{return Err(Error::Invalid("IDE 通道数或记录长度无效".into()));}
    let count=count as usize;let samples=samples as usize;
    let mut headers=lines[4].split(';').take(count).map(|v|v.trim().to_string()).collect::<Vec<_>>();
    while headers.len()<count{headers.push(format!("CH{}",headers.len()+1));}
    let mut rows=vec![];
    for line in lines.iter().skip(5).filter(|v|!v.trim().is_empty()){
        cancelled(cancel)?;
        let values=line.split_whitespace().map(|v|v.parse::<f64>().map_err(format_error)).collect::<Result<Vec<_>>>()?;
        if values.len()!=count||values.iter().any(|v|!v.is_finite()){return Err(Error::Invalid("IDE 数值行与通道数不一致".into()));}
        rows.push(values.into_iter().map(Cell::Number).collect::<Vec<_>>());
    }
    if rows.len()!=samples{return Err(Error::Invalid("IDE 数据行数与 Buffer length 不一致".into()));}
    let mut metadata=BTreeMap::new();metadata.insert("sample_rate".into(),rate.to_string());
    metadata.insert("import_kind".into(), "ide_trace".into());
    metadata.insert("plot_kind".into(), "time".into());
    let calibrations = headers.iter().map(|header| {
        let (name, unit) = label_unit(header);
        Calibration {
            factor: if ide_suffix(&name) == Some(0) { 3.75 } else { 1. },
            unit: if unit.is_empty() { "V".into() } else { unit },
        }
    }).collect::<Vec<_>>();
    metadata.insert("channel_calibrations".into(), serde_json::to_string(&calibrations)?);
    Ok(Table{name:path.file_name().unwrap_or_default().to_string_lossy().into(),headers,rows,metadata})
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn ide_trace_preserves_raw_channels_and_default_suffix_calibration() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("ide.txt");
        let header = "Sample frequency: 2048\nUndersample: 2\nSignal num: 4\nBuffer length: 64\nRotor Prox[um];Stage FB[V];Case ACC[Gs];Axis POS[mm]\n";
        let text = format!("{header}{}", "2 3 4 5\n".repeat(64));
        std::fs::write(&path, text).unwrap();
        let imported = load(&path, &Options::default(), &AtomicBool::new(false)).unwrap();
        assert_eq!(imported.table.metadata["import_kind"], "ide_trace");
        let dataset = imported.dataset.unwrap();
        assert_eq!(dataset.sample_rate, 1024.);
        assert_eq!(dataset.values.iter().map(|values| values[0]).collect::<Vec<_>>(), [2., 3., 4., 5.]);
        assert_eq!(dataset.channel_names.iter().map(|name| ide_suffix(name)).collect::<Vec<_>>(),
            [Some(0), Some(1), Some(2), Some(3)]);
        let defaults = vna_core::analysis::AnalysisOptions::for_dataset(&dataset).unwrap();
        assert_eq!(defaults.calibrations.iter().map(|entry| entry.factor).collect::<Vec<_>>(), [3.75, 1., 1., 1.]);
        assert_eq!(ide_suffix("X POS (mm)"), Some(3));
        assert_eq!(ide_suffix("X ACC REF"), None);
        let selected = load(&path, &Options { value_columns: vec![2, 0], ..Default::default() },
            &AtomicBool::new(false)).unwrap().dataset.unwrap();
        assert!(is_ide_trace(&selected));
        assert_eq!(selected.values.iter().map(|values| values[0]).collect::<Vec<_>>(), [4., 2.]);
        let calibration = vna_core::analysis::AnalysisOptions::for_dataset(&selected).unwrap().calibrations;
        assert_eq!([calibration[0].factor, calibration[1].factor], [1., 3.75]);
    }
    #[test]
    fn native_complex_curve_excel_roundtrip_keeps_units_missing_samples_and_provenance(){
        let root=tempfile::tempdir().unwrap();let path=root.path().join("curve.xlsx");
        let curve=WorkspaceCurve{id:1,name:"带相位".into(),trace:TraceKind::Frf,unit:"m/N".into(),
            data:CurveData::Complex{x:vec![1.,2.,3.],y:vec![Some(Complex64::new(1.,2.)),None,Some(Complex64::new(-3.,4.))]},
            provenance:Provenance{metadata:BTreeMap::from([("amplitude_warning".into(),json!("需校核"))]),..Default::default()},
            nonpositive_clipped:false};
        crate::workspace::export_curve(&path,&curve).unwrap();
        let imported=load(&path,&Default::default(),&AtomicBool::new(false)).unwrap();
        assert!(imported.dataset.is_none());assert_eq!(imported.curves[0].unit,"m/N");assert_eq!(imported.curves[0].trace,TraceKind::Frf);
        assert_eq!(serde_json::to_value(&imported.curves[0].data).unwrap(),serde_json::to_value(&curve.data).unwrap());
        assert_eq!(imported.curves[0].provenance.metadata,curve.provenance.metadata);
    }
    #[test]
    fn frequency_data_keeps_density_phase_and_gaps_without_fabricated_time(){
        let cancel=AtomicBool::new(false);let path=Path::new("频率.csv");
        let table=tables::parse_text("PSD","frequency_hz,P[(m/s^2)^2/Hz]\n1,4\n2,\n3,9\n").unwrap();
        let imported=from_table(path,table,&Options{kind:Kind::Psd,..Default::default()},&cancel).unwrap();
        assert!(imported.dataset.is_none());assert!(matches!(&imported.curves[0].data,CurveData::Real{y,..}if y==&vec![Some(4.),None,Some(9.)]));
        let table=tables::parse_text("FRF","frequency_hz,H_real[m/N],H_imag\n1,1,2\n2,,\n3,3,-4\n").unwrap();
        let imported=from_table(path,table,&Options{kind:Kind::Frf,..Default::default()},&cancel).unwrap();
        assert!(matches!(&imported.curves[0].data,CurveData::Complex{y,..}if y[0]==Some(Complex64::new(1.,2.))&&y[1].is_none()));
        let table=tables::parse_text("bad","f,real,imag\n1,1,\n2,2,3\n").unwrap();
        assert!(from_table(path,table,&Options{kind:Kind::Frf,..Default::default()},&cancel).is_err());
        assert!(load(path,&Default::default(),&AtomicBool::new(true)).is_err());
    }

    #[test]
    fn wizard_column_inference_matches_explicit_and_implicit_import_axes() {
        let cancel = AtomicBool::new(false);
        let table = tables::parse_text("XY", "Response,Frequency,Reference\n8,10,4\n16,20,8\n").unwrap();
        let path = Path::new("custom.csv");
        let options = Options {
            kind: Kind::Xy, axis_column: Some(1), infer_axis: false, value_columns: vec![0],
            ..Default::default()
        };
        assert_eq!(infer_columns(&table, &options), (Kind::Xy, Some(1)));
        let imported = from_table(path, table.clone(), &options, &cancel).unwrap();
        assert_eq!(imported.curves[0].data.axis(), [10., 20.]);
        assert_eq!(infer_columns(&table, &Options { kind: Kind::Time, infer_axis: false, ..Default::default() }),
            (Kind::Time, None));
        let unnamed = tables::parse_text("Implicit", "A,B\n1,2\n2,4\n").unwrap();
        assert_eq!(infer_columns(&unnamed, &Options { kind: Kind::Frf, ..Default::default() }), (Kind::Frf, Some(0)));
    }
    #[test]
    fn legacy_magnitude_plot_cannot_be_mistaken_for_measured_phase_after_roundtrip() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("transfer.csv");
        let table = tables::parse_text("Transfer",
            "# python_vna_plot_export=1\n# plot_kind=transfer\nfrequency_hz,H[dB]\n1,0\n2,20\n3,0\n").unwrap();
        let imported = from_table(&path, table, &Default::default(), &AtomicBool::new(false)).unwrap();
        let curve = &imported.curves[0];
        assert!(!curve.has_transfer_phase());
        assert!((curve.data.as_transfer().unwrap().y[1].norm() - 10.).abs() < 1e-12);
        crate::workspace::export_curve(&path, curve).unwrap();
        let restored = crate::workspace::import_curve(&path).unwrap();
        assert!(!restored.has_transfer_phase());
    }
    #[test]
    fn python_plot_exports_keep_each_axis_and_ignore_blank_padding() {
        let path = Path::new("legacy.csv");
        let cancel = AtomicBool::new(false);
        let table = tables::parse_text("Curves", concat!(
            "# python_vna_plot_export=1\n# plot_kind=psd\n",
            "A[V^2/Hz]_x,A[V^2/Hz]_y,B[V^2/Hz]_x,B[V^2/Hz]_y\n",
            "1,2,5,10\n2,,7,11\n3,8,,\n",
        )).unwrap();
        let imported = from_table(path, table, &Default::default(), &cancel).unwrap();
        assert!(imported.dataset.is_none());
        assert_eq!(imported.curves.len(), 2);
        assert!(matches!(&imported.curves[0].data, CurveData::Real { x, y }
            if x == &[1., 2., 3.] && y == &[Some(2.), None, Some(8.)]));
        assert!(matches!(&imported.curves[1].data, CurveData::Real { x, y }
            if x == &[5., 7.] && y == &[Some(10.), Some(11.)]));
        assert_eq!(imported.curves[1].unit, "V^2/Hz");
        assert_eq!(imported.curves[1].name, "B");
        let table = tables::parse_text("Missing axis",
            "# python_vna_plot_export=1\n# plot_kind=psd\nA_x,A_y\n1,2\n,10\n").unwrap();
        assert!(from_table(path, table, &Default::default(), &cancel).is_err());
        let table = tables::parse_text("Time",
            "# python_vna_plot_export=1\n# plot_kind=time\nA_x,A_y\n0.5,2\n1.0,10\n").unwrap();
        let time = from_table(path, table, &Default::default(), &cancel).unwrap();
        assert!(time.dataset.is_none());
        assert_eq!(time.curves[0].trace, TraceKind::Time);
        assert_eq!(time.curves[0].data.axis(), &[0.5, 1.0]);
    }
    #[test]
    fn analysis_auto_import_uses_the_legacy_text_fallback_for_derived_exports() {
        let root = tempfile::tempdir().unwrap();
        let options = Options { analysis_kind: Some(AnalysisKind::Auto), ..Default::default() };
        let cancel = AtomicBool::new(false);
        for kind in ["cumulative", "coherence"] {
            let text = format!("# python_vna_plot_export=1\n# plot_kind={kind}\nResponse_x,Response_y\n1,0.8\n10,1\n100,0.9\n");
            let csv = root.path().join(format!("{kind}.csv"));
            std::fs::write(&csv, format!("\u{feff}{text}")).unwrap();
            assert!(load(&csv, &options, &cancel).unwrap_err().to_string().contains("普通 CSV 文本回退"));
            let dat = root.path().join(format!("{kind}.dat"));
            std::fs::write(&dat, text).unwrap();
            let imported = load(&dat, &options, &cancel).unwrap();
            assert_eq!(imported.kind, Kind::Time);
            assert_eq!(imported.curves[0].name, "Ch 1");
            assert!(matches!(&imported.curves[0].data, CurveData::Real { y, .. } if y == &[None; 4]));
        }
    }
    #[test]
    fn time_import_uses_all_rows_and_retains_origin_while_irregular_logs_are_not_fft_data(){
        let cancel=AtomicBool::new(false);let path=Path::new("time.csv");
        let table=tables::parse_text("time","time_s,force[N],response[m/s^2]\n10,1,2\n10.01,3,4\n10.02,5,6\n").unwrap();
        let imported=from_table(path,table,&Default::default(),&cancel).unwrap();
        let data=imported.dataset.unwrap();assert!((data.sample_rate-100.).abs()<1e-8);assert_eq!(data.metadata["time_origin_seconds"],10.);
        assert_eq!(data.units,vec!["N","m/s^2"]);assert_eq!(data.values[1],vec![2.,4.,6.]);
        let table=tables::parse_text("log","time,signal\n0,1\n1,2\n3,3\n").unwrap();
        assert!(from_table(path,table.clone(),&Default::default(),&cancel).is_err());
        assert!(from_table(path,table,&Options{kind:Kind::Log,..Default::default()},&cancel).unwrap().dataset.is_none());
    }
}
