use crate::{format_error,tables::{self,Cell,Table}};
use regex::Regex;
use std::{collections::BTreeMap,path::Path,sync::{atomic::{AtomicBool,Ordering},OnceLock}};
use vna_core::{logs::{Group,Source},Error,Result};

fn fields(line:&str)->Result<Vec<String>> {
    let mut result = Vec::new();
    visit_fields(line, |value| {
        result.push(value.to_owned());
        Ok(())
    })?;
    Ok(result)
}

fn visit_fields(line: &str, mut visit: impl FnMut(&str) -> Result<()>) -> Result<()> {
    let delimiter = [',', ';'].into_iter().find(|&delimiter| line.contains(delimiter));
    match delimiter {
        Some(delimiter) if line.contains('"') => {
            let mut reader = csv::ReaderBuilder::new().has_headers(false).trim(csv::Trim::All)
                .delimiter(delimiter as u8).from_reader(line.as_bytes());
            let mut record = csv::StringRecord::new();
            if reader.read_record(&mut record).map_err(format_error)? {
                for value in &record { visit(value)?; }
            }
        }
        Some(delimiter) => {
            for value in line.split(delimiter) { visit(value.trim())?; }
        }
        None => {
            for value in line.split_whitespace() { visit(value)?; }
        }
    }
    Ok(())
}
fn numeric(token:&str)->Option<f64>{token.trim().parse::<f64>().ok().filter(|v|v.is_finite())}
fn canonical(header:&str)->Result<String>{
    static UNITS: OnceLock<Regex> = OnceLock::new();
    static WHITESPACE: OnceLock<Regex> = OnceLock::new();
    static SEPARATORS: OnceLock<Regex> = OnceLock::new();
    static DUPLICATE: OnceLock<Regex> = OnceLock::new();
    static VALVE: OnceLock<Regex> = OnceLock::new();
    static SENSOR: OnceLock<Regex> = OnceLock::new();
    let units = UNITS.get_or_init(|| Regex::new(r"\[[^]]*\]").expect("valid static regex"));
    let whitespace = WHITESPACE.get_or_init(|| Regex::new(r"\s+").expect("valid static regex"));
    let separators = SEPARATORS.get_or_init(|| Regex::new(r"[-./]+").expect("valid static regex"));
    let duplicate = DUPLICATE.get_or_init(|| Regex::new(r"_+").expect("valid static regex"));
    let valve = VALVE.get_or_init(|| Regex::new(r"(?i)\b(VALUE|VALVE)_(\d+)_").expect("valid static regex"));
    let sensor = SENSOR.get_or_init(|| Regex::new(r"^SN_(PS_|VS_|VFS_|TS_|WS\d*_|RS_|AC_|RESERVED)").expect("valid static regex"));
    let text=units.replace_all(header.trim().trim_matches('"'),"");
    let text=whitespace.replace_all(&text,"_");let text=separators.replace_all(&text,"_");
    let text=duplicate.replace_all(&text,"_");
    let text=valve.replace_all(&text,"${1}${2}_").trim_matches('_').to_uppercase();
    Ok(sensor.replace(&text,"$1").into_owned())
}
fn auto_prefix(header:&str)->String{
    let text=header.split('(').next().unwrap_or("").chars().filter(|c|!c.is_whitespace()).collect::<String>().to_uppercase();
    let parts=text.split(['_','-']).collect::<Vec<_>>();
    let prefix=if parts.len()>=2{format!("{}_{}",parts[0],parts[1])}
        else{text.chars().take_while(|c|c.is_ascii_alphabetic()).collect()};
    if prefix.len()<2||prefix=="AUTO"{String::new()}else{prefix}
}
pub fn groups(headers:&[String])->Result<Vec<Group>> {
    static GROUP_RULES: OnceLock<Vec<(&'static str, Regex)>> = OnceLock::new();
    static CATEGORY_RULES: OnceLock<Vec<(Regex, &'static [&'static str])>> = OnceLock::new();
    let rules = GROUP_RULES.get_or_init(|| {
        [
            ("BF Velocity", r"(?i)^(VEL_BF_|ACC_BF_)"),
            ("SF Velocity", r"(?i)^(VEL_SF_|ACC_SF_)"),
            ("PROX Position", r"(?i)^PROX_"),
            ("PS Motion", r"(?i)^PS_(POS|ACC)_"),
            ("Valve Output 1", r"(?i)^(VALUE1_|VALVE1_)"),
            ("Valve Output 2", r"(?i)^(VALUE2_|VALVE2_)"),
            ("Valve Output 3", r"(?i)^(VALUE3_|VALVE3_)"),
            ("Valve Output 4", r"(?i)^(VALUE4_|VALVE4_)"),
            ("Valve Output All", r"(?i)^(VALUE\d+_|VALVE\d+_)"),
            ("MT Actuator Force", r"(?i)^MT_AM\d+_"),
            ("MT Temperature", r"(?i)^MT_TM_"),
            ("INP FF", r"(?i)^INP[XYZ]FF"),
            ("INP FB", r"(?i)^INP[XYZ]\d+FB|^INP[XYZ][A-Z0-9]*FB"),
            ("INP PROX", r"(?i)^INP[HV]?PROX"),
            ("INP Stage", r"(?i)^INP[XY](POS|ACC)"),
            ("OUT Valve", r"(?i)^OUTV\d+"),
            ("OUT Force", r"(?i)^OUT[A-Z0-9]+_?N$|^OUT[A-Z0-9]+\(N\)"),
            ("TEMP", r"(?i)^TEMP($|_)"),
            ("PS Position", r"(?i)^PS_"),
            ("VS Velocity", r"(?i)^VS_"),
            ("VFS Filtered Velocity", r"(?i)^VFS_"),
            ("TS Temperature", r"(?i)^TS_"),
            ("WS/RS Stage", r"(?i)^(WS\d*_.*|RS_)"),
            ("AC Actuator Force", r"(?i)^AC_"),
            ("Reserved", r"(?i)^RESERVED"),
        ]
        .into_iter()
        .map(|(name, pat)| (name, Regex::new(pat).expect("valid static regex")))
        .collect()
    });
    let categories = CATEGORY_RULES.get_or_init(|| {
        vec![
            (
                Regex::new(r"^(INP|OUT|TEMP_)").expect("valid static regex"),
                &["INP FF","INP FB","INP PROX","INP Stage","OUT Valve","OUT Force","TEMP"][..],
            ),
            (
                Regex::new(r"^(VEL_BF_|ACC_BF_|VEL_SF_|ACC_SF_|PROX_|VALUE\d+_|VALVE\d+_|MT_)").expect("valid static regex"),
                &["BF Velocity","SF Velocity","PROX Position","PS Motion","Valve Output 1","Valve Output 2",
                  "Valve Output 3","Valve Output 4","Valve Output All","MT Actuator Force","MT Temperature"][..],
            ),
            (
                Regex::new(r"^(PS_|VS_|VFS_|TS_|WS\d*_?|RS_|AC_|RESERVED)").expect("valid static regex"),
                &["PS Position","VS Velocity","VFS Filtered Velocity","TS Temperature","WS/RS Stage","AC Actuator Force","Reserved"][..],
            ),
        ]
    });
    let names=headers.iter().map(|v|canonical(v)).collect::<Result<Vec<_>>>()?;
    let mut result:Vec<Group>=vec![];
    for (name, regex) in rules {
        let indices=names.iter().enumerate().filter_map(|(i,v)|regex.is_match(v).then_some(i)).collect::<Vec<_>>();
        if !indices.is_empty(){result.push(Group{name:(*name).into(),labels:indices.iter().map(|i|headers[*i].clone()).collect(),indices});}
    }
    let generic=names.iter().all(|v|!["INP","OUT","TEMP_","VEL_BF_","ACC_BF_","VEL_SF_","ACC_SF_","PROX_",
        "VALUE","VALVE","MT_","PS_","VS_","VFS_","TS_","WS","RS_","AC_","RESERVED"].iter().any(|prefix|v.starts_with(prefix)));
    if generic&&(headers.len()==34||headers.len()==55) {
        let mut legacy=|name:&str,indices:Vec<usize>,labels:Vec<&str>|{
            result.push(Group{name:name.into(),labels:indices.iter().enumerate().map(|(i,n)|labels.get(i).map_or_else(||headers[*n].clone(),|v|v.to_string())).collect(),indices});
        };
        legacy("Legacy Floor FF",(0..3).collect(),vec!["XFF","YFF","ZFF"]);
        if headers.len()==34 {
            legacy("Legacy Velocity FB",(3..9).collect(),vec!["Y1FB","Z1FB","X2FB","Z2FB","Y3FB","Z3FB"]);
            legacy("Legacy Position",(9..15).collect(),vec!["Z1","Z2","Z3","H1","H2","H3"]);
            legacy("Legacy Stage FF",(15..19).collect(),vec!["Xpos","Xacc","Ypos","Yacc"]);
            legacy("Legacy Valve Output",(19..22).collect(),vec!["Value V1","Value V2","Value V3"]);
            legacy("Legacy Motor Output",(22..28).collect(),vec!["Y1 Motor","Z1 Motor","X2 Motor","Z2 Motor","Y3 Motor","Z3 Motor"]);
            legacy("Legacy Motor Temperature",(28..34).collect(),vec!["Y1 Temp","Z1 Temp","X2 Temp","Z2 Temp","Y3 Temp","Z3 Temp"]);
        }else{
            legacy("Legacy Table ACC",(3..9).collect(),vec!["V1ACC","V2ACC","V3ACC","H1ACC","H2ACC","H3ACC"]);
            legacy("Legacy Position",(9..17).collect(),vec!["V1","V2","V3","V4","H1","H2","H3","H4"]);
            legacy("Legacy FFACC",(17..21).collect(),vec!["Xpos","Xacc","Ypos","Yacc"]);
            for (name,start) in [("Legacy Valve 1",21),("Legacy Valve 2",25),("Legacy Valve 3",29),("Legacy Valve 4",33)]{
                let number=(start-21)/4+1;
                let labels=["V1V2","V3V4","X1X2","Y1Y2"].iter().map(|suffix|format!("VALVE{number}-{suffix}")).collect::<Vec<_>>();
                legacy(name,(start..start+4).collect(),labels.iter().map(String::as_str).collect());
            }
            legacy("Legacy Motor Force",vec![37,39,41,43],vec!["MOTOR V1","MOTOR V2","MOTOR V3","MOTOR V4"]);
            legacy("Legacy Motor Temperature",(45..53).collect(),vec!["Temp V1","Temp Y1","Temp V2","Temp X2","Temp V3","Temp Y3","Temp V4","Temp X4"]);
        }
    }
    let mut automatic:Vec<(String,Vec<usize>)>=vec![];
    for (index,name) in headers.iter().enumerate(){
        let prefix=auto_prefix(name);if prefix.is_empty(){continue;}
        if let Some((_,indices))=automatic.iter_mut().find(|(name,_)|name==&prefix){indices.push(index);}
        else{automatic.push((prefix,vec![index]));}
    }
    for (prefix,indices) in automatic.into_iter().filter(|(_,v)|v.len()>=2){
        result.push(Group{name:format!("Auto {prefix}"),labels:indices.iter().map(|i|headers[*i].clone()).collect(),indices});
    }
    let mut best=0;let mut preferred=&[][..];
    for (pattern,order) in categories{
        let score=names.iter().filter(|name|pattern.is_match(name)).count();
        if score>best{best=score;preferred=order;}
    }
    let mut ordered=vec![];
    for name in preferred{
        if let Some(index)=result.iter().position(|group|group.name==*name){ordered.push(result.remove(index));}
    }
    ordered.extend(result);
    let mut result=ordered;
    result.push(Group{name:"All Channels".into(),indices:(0..headers.len()).collect(),labels:headers.to_vec()});
    Ok(result)
}
pub(crate) fn header_axis(fields:&[String])->usize{
    let lower=fields.first().map(|v|v.to_lowercase()).unwrap_or_default();
    if lower=="date"&&fields.get(1).map_or(false,|v|v.eq_ignore_ascii_case("time")){2}
    else if ["time","date","timestamp","datetime"].contains(&lower.as_str()){1}else{0}
}
fn grouped_headers(tokens:&[String],count:usize)->Result<Vec<String>> {
    if tokens.len()==count{return Ok(tokens.to_vec());}
    let starters=["VEL","ACC","PROX","PS","VALUE","VALVE","MT","INP","OUT","TEMP","VS","VFS","TS","WS","RS","AC","RESERVED"];
    let mut result:Vec<Vec<String>>=vec![];
    for (offset,token) in tokens.iter().enumerate(){
        let name=canonical(token)?;let first=name.split('_').next().unwrap_or("");
        let start=starters.iter().any(|v|first.starts_with(v));
        if result.is_empty()||(start&&tokens.len()-offset>=count-result.len()){
            result.push(vec![token.clone()]);
        }else{result.last_mut().unwrap().push(token.clone());}
        if result.len()==count{break;}
    }
    if result.len()!=count{return Err(Error::Invalid("日志复合表头无法与数据列数匹配，请检查表头".into()));}
    Ok(result.into_iter().map(|tokens|tokens.join("_")).collect())
}
pub(crate) fn table(path:&Path,text:&str,cancel:&AtomicBool)->Result<Option<Table>> {
    static TIMESTAMP: OnceLock<Regex> = OnceLock::new();
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).peekable();
    let Some(&first) = lines.peek() else { return Ok(None); };
    let timestamp=TIMESTAMP.get_or_init(|| Regex::new(r"^(?:\d{4}[-/]\d{2}[-/]\d{2}(?:[ T].*)?|\d{2}:\d{2}:\d{2}.*)$").expect("valid static regex"));
    let header=fields(first)?;
    if header.first().map_or(false,|v|["timestamp","datetime"].iter().any(|name|v.eq_ignore_ascii_case(name))){
        return Ok(None);
    }
    if header_axis(&header)==0&&!header.first().map_or(false,|v|timestamp.is_match(v)){return Ok(None);}
    let mut initial=None;
    for (index,line) in lines.clone().enumerate().take(128){
        let values=fields(line)?;let count=values.iter().rev().take_while(|v|numeric(v).is_some()).count();
        let prefix=values.len()-count;
        if count>0&&prefix>0&&values[..prefix].iter().any(|v|timestamp.is_match(v)){
            initial=Some((index,count,prefix));break;
        }
    }
    let Some((start,count,prefix))=initial else{return Ok(None)};
    if count>4095{return Err(Error::Invalid("日志数据列数超过 4095".into()));}
    let raw_headers=if start==0{(1..=count).map(|i|format!("Col {i}")).collect::<Vec<_>>()}
        else{
            let axis=header_axis(&header);
            let axis=if axis>0{axis}else{prefix};
            let tokens=header.get(axis..).ok_or_else(||Error::Invalid("日志表头缺少数据列".into()))?;
            grouped_headers(tokens,count)?
        };
    let mut headers=vec!["sample_index".into()];headers.extend(tables::normalize(&raw_headers));
    let mut rows=vec![];let mut times=vec![];
    for (index,line) in lines.enumerate().skip(start) {
        if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消日志导入".into()));}
        if (rows.len() + 1).saturating_mul(headers.len()) > tables::TEXT_TABLE_CELL_LIMIT {
            return Err(Error::Invalid("单个日志超过 800 万单元格，请拆分原文件".into()));
        }
        let wrong_width = || Error::Invalid(format!("日志第 {} 行列数不一致，未丢弃该行", index + 1));
        let mut time = String::new();
        let mut row = Vec::with_capacity(count + 1);
        row.push(Cell::Number(rows.len() as f64 + 1.));
        let mut column = 0;
        visit_fields(line, |value| {
            if column < prefix {
                if column != 0 { time.push(' '); }
                time.push_str(value);
            } else {
                if column >= prefix + count { return Err(wrong_width()); }
                row.push(if let Some(value) = numeric(value) {
                    Cell::Number(value)
                } else if value.is_empty() || ["nan", "na", "n/a", "null"].into_iter()
                    .any(|missing| value.eq_ignore_ascii_case(missing))
                {
                    Cell::Empty
                } else {
                    return Err(Error::Invalid(format!("日志第 {} 行数值无效：{value}", index + 1)));
                });
            }
            column += 1;
            Ok(())
        })?;
        if column != prefix + count { return Err(wrong_width()); }
        times.push(time);
        rows.push(row);
    }
    Ok(Some(Table{name:path.file_name().unwrap_or_default().to_string_lossy().into(),headers,rows,
        metadata:BTreeMap::from([("import_kind".into(),"sensor_log".into()),("plot_kind".into(),"log".into()),
            ("log_axis".into(),"sample_index".into()),("raw_time_text".into(),serde_json::to_string(&times)?),
            ("raw_header".into(),first.to_string())])}))
}
pub fn source(path:&Path,headers:Vec<String>,table:&Table,axis:usize)->Result<Source>{
    let raw_time_text=if let Some(encoded)=table.metadata.get("raw_time_text"){serde_json::from_str(encoded)?}
        else{table.rows.iter().map(|row|row[axis].text()).collect()};
    let groups=if table.metadata.get("import_kind").map(String::as_str) == Some("hac_trace") {
        crate::HAC_GROUPS.into_iter().filter_map(|name| {
            let indices = crate::hac_group_indices(&headers, name);
            (!indices.is_empty()).then(|| Group {
                name: name.into(), labels: indices.iter().map(|index| headers[*index].clone()).collect(), indices,
            })
        }).chain(std::iter::once(Group {
            name: "All Channels".into(), indices: (0..headers.len()).collect(), labels: headers.clone(),
        })).collect()
    } else {
        groups(&headers)?
    };
    let source=Source{file_name:path.to_string_lossy().into(),headers,groups,raw_time_text,rows:table.rows.len(),
        sample_axis:table.metadata.get("log_axis").map(String::as_str)==Some("sample_index")};
    source.validate()?;Ok(source)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn sn_and_legacy_groups_keep_display_names_without_losing_sensor_prefix(){
        let headers=["SN_PS_H1","PS_H2(um)","SN_VS_H1","SN_VFS_H1","SN_TS_H1","SN_WS1_X","SN_RS_Y","SN_AC_V1","SN_RESERVED1","SN_CUSTOM_A","SN_CUSTOM_B"].map(String::from);
        let rows=groups(&headers).unwrap();
        assert_eq!(rows.iter().find(|v|v.name=="PS Position").unwrap().indices,vec![0,1]);
        assert_eq!(rows.iter().find(|v|v.name=="Auto SN_CUSTOM").unwrap().indices,vec![9,10]);
        assert_eq!(rows[0].labels[0],"SN_PS_H1");
        let old=groups(&(1..=55).map(|i|format!("CH{i:02}")).collect::<Vec<_>>()).unwrap();
        assert_eq!(old.iter().find(|v|v.name=="Legacy Motor Force").unwrap().indices,vec![37,39,41,43]);
        assert_eq!(old.iter().find(|v|v.name=="Legacy Motor Temperature").unwrap().labels[0],"Temp V1");
    }
    #[test]
    fn mixed_tab_header_and_missing_samples_preserve_rows_and_exact_time_text(){
        let text="2025-11-25 14:30:32+0ms\tSN_PS_H1(um)  SN_VS_H1(um/s)\n-------------------\n2025-11-25 14:30:32+0ms 1 2\n2025-11-25 14:30:33+2ms nan 3";
        let table=table(Path::new("sensor.dat"),text,&AtomicBool::new(false)).unwrap().unwrap();
        assert_eq!(table.headers,vec!["sample_index","SN_PS_H1(um)","SN_VS_H1(um/s)"]);
        assert_eq!(table.rows.len(),2);assert!(matches!(table.rows[1][1],Cell::Empty));
        assert!(table.metadata["raw_time_text"].contains("14:30:33+2ms"));
    }
}
