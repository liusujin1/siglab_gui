use crate::{workspace::{CurveData, WorkspaceCurve}, Error, Result};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug,Clone,Serialize,Deserialize,PartialEq)]
pub struct Group { pub name:String, pub indices:Vec<usize>, pub labels:Vec<String> }
#[derive(Debug,Clone,Serialize,Deserialize,PartialEq)]
pub struct Source {
    pub file_name:String,
    pub headers:Vec<String>,
    pub groups:Vec<Group>,
    pub raw_time_text:Vec<String>,
    pub rows:usize,
    pub sample_axis:bool,
}
impl Source {
    pub fn validate(&self)->Result<()> {
        if self.headers.is_empty()||self.headers.len()>4096||self.rows==0||self.rows>2_097_152
            ||(!self.raw_time_text.is_empty()&&self.raw_time_text.len()!=self.rows)||self.groups.len()>256 {
            return Err(Error::Invalid("日志数据源的行列数或时间戳长度无效".into()));
        }
        for group in &self.groups {
            if group.name.is_empty()||group.indices.len()!=group.labels.len()
                ||group.indices.iter().any(|i|*i>=self.headers.len()) {
                return Err(Error::Invalid("日志分组列索引或显示名称无效".into()));
            }
        }
        Ok(())
    }
}
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(default)]
pub struct Options {
    pub channels:Vec<usize>,
    pub group:usize,
    pub start:usize,
    pub end:Option<usize>,
    pub demean:bool,
}
impl Default for Options {
    fn default()->Self{Self{channels:vec![],group:0,start:1,end:None,demean:false}}
}

pub fn cursor_timestamp<'a>(source: &'a Source, options: &Options, axis: &[f64], x: f64) -> Option<&'a str> {
    if axis.is_empty() || !x.is_finite() || source.raw_time_text.is_empty() { return None; }
    let right = axis.partition_point(|&value| value < x).min(axis.len() - 1);
    let left = right.saturating_sub(1);
    let nearest = if (x - axis[left]).abs() <= (x - axis[right]).abs() { left } else { right };
    selection_timestamp(source, options, nearest)
}

pub fn selection_timestamp<'a>(source: &'a Source, options: &Options, row: usize) -> Option<&'a str> {
    let (start, end) = options.ordered_range(source.rows);
    let index = start.checked_sub(1)?.checked_add(row)?;
    if index >= end { return None; }
    source.raw_time_text.get(index).map(String::as_str).filter(|value| !value.is_empty())
}

impl Options {
    fn ordered_range(&self, rows: usize) -> (usize, usize) {
        let end = self.end.unwrap_or(rows);
        (self.start.min(end), self.start.max(end))
    }

    pub fn normalize_range(&mut self, rows: usize) {
        let (start, end) = self.ordered_range(rows);
        if self.start != start {
            self.start = start;
            self.end = Some(end);
        }
    }
}

pub fn select(source:&Source,curves:&[WorkspaceCurve],options:&Options,cancel:&AtomicBool)->Result<Vec<WorkspaceCurve>> {
    select_from(source, curves.iter(), options, cancel)
}

pub fn select_from<'a>(
    source: &Source,
    curves: impl Iterator<Item = &'a WorkspaceCurve> + Clone,
    options: &Options,
    cancel: &AtomicBool,
) -> Result<Vec<WorkspaceCurve>> {
    source.validate()?;
    let group=source.groups.get(options.group).ok_or_else(||Error::Invalid("请选择有效日志分组".into()))?;
    let (start, end) = options.ordered_range(source.rows);
    if start==0||end>source.rows||options.channels.is_empty()
        ||options.channels.iter().any(|i|!group.indices.contains(i)) {
        return Err(Error::Invalid("日志样本范围或所选通道无效".into()));
    }
    let mut seen=std::collections::HashSet::new();
    let mut result=vec![];
    for channel in &options.channels {
        if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消日志绘图".into()));}
        if !seen.insert(*channel){return Err(Error::Invalid("日志通道重复选择".into()));}
        let original=curves.clone().find(|curve|curve.provenance.metadata.get("log_channel").and_then(serde_json::Value::as_u64)==Some(*channel as u64))
            .ok_or_else(||Error::Invalid("工作区日志原始通道已被删除，请重新导入日志".into()))?;
        let CurveData::Real{x,y}=&original.data else{return Err(Error::Invalid("日志曲线不是实数数据".into()))};
        if x.len()!=source.rows||y.len()!=source.rows{return Err(Error::Invalid("日志曲线长度和原始样本范围不同".into()));}
        let position=group.indices.iter().position(|v|v==channel).unwrap();
        let mut values=y[start-1..end].to_vec();
        if options.demean {
            let (sum,count)=values.iter().flatten().fold((0.,0usize),|(sum,n),v|(sum+v,n+1));
            if count>0{let mean=sum/count as f64;for value in values.iter_mut().flatten(){*value-=mean;}}
        }
        let mut curve = WorkspaceCurve {
            id: original.id,
            name: group.labels[position].clone(),
            trace: original.trace,
            unit: original.unit.clone(),
            provenance: original.provenance.clone(),
            nonpositive_clipped: original.nonpositive_clipped,
            data: CurveData::Real { x: x[start-1..end].to_vec(), y: values },
        };
        curve.provenance.metadata.insert("log_selection".into(),serde_json::json!(options));
        curve.data.validate()?;result.push(curve);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{traces::TraceKind,workspace::Provenance};
    #[test]
    fn sample_range_is_one_based_inclusive_and_demeaning_preserves_gaps_and_originals() {
        let source=Source{file_name:"log".into(),headers:vec!["CH01".into()],groups:vec![
            Group{name:"Legacy Floor FF".into(),indices:vec![0],labels:vec!["XFF".into()]}],
            raw_time_text:vec![],rows:4,sample_axis:true};
        let original=WorkspaceCurve{id:1,name:"CH01".into(),trace:TraceKind::Time,unit:"um".into(),
            data:CurveData::Real{x:vec![1.,2.,3.,4.],y:vec![Some(10.),Some(20.),None,Some(40.)]},
            provenance:Provenance{metadata:[("log_channel".into(),serde_json::json!(0))].into_iter().collect(),..Default::default()},
            nonpositive_clipped:false};
        let rows=select(&source,&[original.clone()],&Options{channels:vec![0],start:4,end:Some(2),demean:true,..Default::default()},
            &AtomicBool::new(false)).unwrap();
        assert_eq!(rows[0].name,"XFF");
        assert!(matches!(&rows[0].data,CurveData::Real{x,y}if x==&vec![2.,3.,4.]&&y==&vec![Some(-10.),None,Some(10.)]));
        assert!(matches!(&original.data,CurveData::Real{y,..}if y[0]==Some(10.)));
        assert!(select(&source,&[original],&Options{channels:vec![0],..Default::default()},&AtomicBool::new(true)).is_err());
    }

    #[test]
    fn cursor_keeps_source_timestamp_for_gapped_and_reversed_selection() {
        let source = Source {
            file_name: "log".into(), headers: vec!["CH01".into()], groups: vec![], rows: 5, sample_axis: false,
            raw_time_text: ["t0", "t1", "t2", "t3", "t4"].map(String::from).to_vec(),
        };
        let options = Options { start: 5, end: Some(3), ..Default::default() };
        let axis = [2., 20., 21.];
        assert_eq!(cursor_timestamp(&source, &options, &axis, 3.), Some("t2"));
        assert_eq!(cursor_timestamp(&source, &options, &axis, 19.), Some("t3"));
        assert_eq!(cursor_timestamp(&source, &options, &axis, 21.), Some("t4"));
    }
}
