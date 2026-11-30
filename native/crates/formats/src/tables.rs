use crate::{format_error,session};
use calamine::{open_workbook_auto,Data,Reader};
use serde::{Deserialize,Serialize};
use std::{collections::BTreeMap,fs::File,io::{BufReader, Read},path::Path,sync::atomic::{AtomicBool, Ordering}};
use vna_core::{Error,Result};
const META_SHEET:&str="PythonVNAMeta";
pub(crate) const TEXT_TABLE_CELL_LIMIT: usize = 8_000_000;

pub fn is_workbook(path: &Path) -> bool {
    path.extension().and_then(|value| value.to_str()).is_some_and(|extension| {
        ["xlsx", "xls", "xlsb", "ods"].iter().any(|format| extension.eq_ignore_ascii_case(format))
    })
}

#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(tag="kind",content="value",rename_all="snake_case")]
pub enum Cell{Number(f64),Text(String),Bool(bool),DateTime(f64),Empty}
impl Cell{
    pub fn text(&self)->String{match self{
        Self::Number(v)|Self::DateTime(v)=>v.to_string(),Self::Text(v)=>v.clone(),Self::Bool(v)=>v.to_string(),Self::Empty=>String::new(),
    }}
    pub fn number(&self)->Option<f64>{match self{
        Self::Number(v)=>v.is_finite().then_some(*v),
        Self::DateTime(v)=>v.is_finite().then_some(*v),
        Self::Text(v)=>v.trim().parse::<f64>().ok().filter(|v|v.is_finite()),_=>None,
    }}
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Table{
    pub name:String,pub headers:Vec<String>,pub rows:Vec<Vec<Cell>>,
    #[serde(default)]pub metadata:BTreeMap<String,String>,
}
pub(crate) fn normalize(headers:&[String])->Vec<String>{
    let mut result=vec![];
    for (i,header) in headers.iter().enumerate(){
        let name=if header.trim().is_empty(){format!("Col {}",i+1)}else{header.trim().to_string()};
        let mut unique=name.clone();let mut index=2;
        while result.contains(&unique){unique=format!("{name} ({index})");index+=1;}
        result.push(unique);
    }result
}
pub fn read_text(path:&Path)->Result<String>{
    const BYTE_LIMIT: u64 = 256 * 1024 * 1024;
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if size > BYTE_LIMIT {
        return Err(Error::Invalid("单个文本文件超过 256 MiB".into()));
    }
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(BYTE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > BYTE_LIMIT {
        return Err(Error::Invalid("单个文本文件超过 256 MiB".into()));
    }
    decode_text(bytes)
}
fn decode_text(bytes: Vec<u8>) -> Result<String> {
    let error = match String::from_utf8(bytes) {
        Ok(mut text) => {
            let bom_len = text.len() - text.trim_start_matches('\u{feff}').len();
            if bom_len > 0 { text.drain(..bom_len); }
            return Ok(text);
        }
        Err(error) => error,
    };
    let bytes = error.as_bytes();
    if bytes.starts_with(&[0xff,0xfe])||bytes.starts_with(&[0xfe,0xff]){
        let encoding=if bytes[0]==0xff{encoding_rs::UTF_16LE}else{encoding_rs::UTF_16BE};
        let (text,_,errors)=encoding.decode(bytes);
        if errors{return Err(Error::Invalid("UTF-16 文本包含无效编码".into()));}return Ok(text.into_owned());
    }
    let (text,_,errors)=encoding_rs::GB18030.decode(bytes);
    if !errors{return Ok(text.into_owned());}
    let (text,_,errors)=encoding_rs::WINDOWS_1252.decode(bytes);
    if errors{return Err(Error::Invalid("无法识别文本编码".into()));}Ok(text.into_owned())
}
pub fn parse_text(name:&str,text:&str)->Result<Table>{
    parse_text_cancellable(name, text, &AtomicBool::new(false))
}

pub(crate) fn parse_text_cancellable(name: &str, text: &str, cancel: &AtomicBool) -> Result<Table> {
    let mut table = Table { name: name.into(), headers: Vec::new(), rows: Vec::new(), metadata: BTreeMap::new() };
    let mut data = String::new();
    let check_cancel = || {
        if cancel.load(Ordering::Relaxed) { Err(Error::Invalid("已取消读取文本表格".into())) } else { Ok(()) }
    };
    for (index, line) in text.lines().enumerate() {
        if index % 1024 == 0 { check_cancel()?; }
        let line = line.trim();
        if line.is_empty() { continue; }
        if let Some(comment) = line.strip_prefix('#') {
            if let Some((key, value)) = comment.split_once('=') {
                table.metadata.insert(key.trim().to_lowercase(), value.trim().into());
            }
        } else {
            data.push_str(line);
            data.push('\n');
        }
    }
    let first = data.lines().next().ok_or_else(|| Error::Invalid("表格为空".into()))?;
    let delimiter = [b',', b'\t', b';'].into_iter().find(|&byte| first.contains(char::from(byte)));
    if let Some(delimiter) = delimiter {
        let mut reader = csv::ReaderBuilder::new().has_headers(false).flexible(true).delimiter(delimiter)
            .trim(csv::Trim::All).from_reader(data.as_bytes());
        let mut record = csv::StringRecord::new();
        while reader.read_record(&mut record).map_err(format_error)? {
            check_cancel()?;
            push_text_row(&mut table, record.iter())?;
        }
    } else {
        for line in data.lines() {
            check_cancel()?;
            push_text_row(&mut table, line.split_whitespace())?;
        }
    }
    if table.headers.is_empty() { return Err(Error::Invalid("没有表格行".into())); }
    Ok(table)
}

fn push_text_row<'a>(table: &mut Table, fields: impl Iterator<Item = &'a str> + Clone) -> Result<()> {
    if table.headers.is_empty() {
        let width = fields.clone().count();
        if !(1..=4096).contains(&width) {
            return Err(Error::Invalid("单个文本表格需要 1 到 4096 列".into()));
        }
        if fields.clone().any(|value| value.parse::<f64>().is_err()) {
            table.headers = normalize(&fields.map(String::from).collect::<Vec<_>>());
            return Ok(());
        }
        table.headers = (1..=width).map(|index| format!("CH{index}")).collect();
    }
    let width = table.headers.len();
    if (table.rows.len() + 1).saturating_mul(width) > TEXT_TABLE_CELL_LIMIT {
        return Err(Error::Invalid("单个文本表格超过 800 万单元格，请拆分原文件".into()));
    }
    let mut cells = Vec::with_capacity(width);
    for value in fields {
        if cells.len() == width {
            return Err(Error::Invalid("表格数据列数超过表头，请检查分隔符".into()));
        }
        cells.push(if value.trim().is_empty() {
            Cell::Empty
        } else if let Ok(number) = value.parse::<f64>() {
            if number.is_finite() { Cell::Number(number) } else { Cell::Empty }
        } else {
            Cell::Text(value.into())
        });
    }
    cells.resize(width, Cell::Empty);
    table.rows.push(cells);
    Ok(())
}
pub fn workbook_sheets(path:&Path)->Result<Vec<String>>{
    let workbook = open_checked_workbook(path, &AtomicBool::new(false))?;
    Ok(workbook.sheet_names().into_iter().filter(|v|v!=META_SHEET).collect())
}
pub fn read_workbook(path:&Path,sheet:Option<&str>)->Result<Table>{
    read_workbook_with_preference(path, sheet, None)
}
pub(crate) fn read_workbook_with_preference(path:&Path,sheet:Option<&str>,preferred:Option<&str>)->Result<Table>{
    inspect_workbook(path, sheet, preferred, &AtomicBool::new(false)).map(|(table, _)| table)
}

fn check_workbook_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("已取消读取工作簿".into())); }
    Ok(())
}

fn open_checked_workbook(path: &Path, cancel: &AtomicBool) -> Result<calamine::Sheets<BufReader<File>>> {
    check_workbook_cancelled(cancel)?;
    let file = File::open(path)?;
    if file.metadata()?.len() > 256 * 1024 * 1024 {
        return Err(Error::Invalid("工作簿超过 256 MiB".into()));
    }
    let extension = path.extension().and_then(|value| value.to_str()).unwrap_or_default().to_ascii_lowercase();
    if matches!(extension.as_str(), "xlsx" | "xlsb" | "ods") {
        let mut archive = zip::ZipArchive::new(file).map_err(format_error)?;
        let mut total = 0u64;
        for index in 0..archive.len() {
            check_workbook_cancelled(cancel)?;
            total = total.saturating_add(archive.by_index_raw(index).map_err(format_error)?.size());
            if total > 512 * 1024 * 1024 {
                return Err(Error::Invalid("工作簿解压后超过 512 MiB".into()));
            }
        }
    }
    let workbook = open_workbook_auto(path).map_err(format_error)?;
    check_workbook_cancelled(cancel)?;
    Ok(workbook)
}

pub(crate) fn inspect_workbook(path: &Path, sheet: Option<&str>, preferred: Option<&str>,
    cancel: &AtomicBool) -> Result<(Table, Vec<String>)> {
    let mut workbook = open_checked_workbook(path, cancel)?;
    let names = workbook.sheet_names().into_iter().filter(|name| name != META_SHEET).collect::<Vec<_>>();
    let name=sheet.map(String::from)
        .or_else(||preferred.and_then(|name| names.iter().find(|sheet|sheet.eq_ignore_ascii_case(name)).cloned()))
        .or_else(||names.first().cloned())
        .ok_or_else(||Error::Invalid("工作簿没有工作表".into()))?;
    let range=workbook.worksheet_range(&name).map_err(format_error)?;
    check_workbook_cancelled(cancel)?;
    let (height,width)=range.get_size();
    if height<2||width==0||width>4096||height.checked_mul(width).map_or(true,|v|v>8_000_000){return Err(Error::Invalid("工作表为空或超过 800 万单元格".into()));}
    let convert=|v:&Data|->Result<Cell>{Ok(match v{
        Data::Int(v)=>Cell::Number(*v as f64),Data::Float(v)if v.is_finite()=>Cell::Number(*v),
        Data::String(v)|Data::DateTimeIso(v)|Data::DurationIso(v)=>Cell::Text(v.clone()),Data::Bool(v)=>Cell::Bool(*v),
        Data::DateTime(v)if v.is_duration()=>Cell::Number(v.as_f64()*86400.),
        Data::DateTime(v)=>{
            let utc=v.as_datetime().ok_or_else(||Error::Invalid("Excel 日期超出可表示范围".into()))?.and_utc();
            Cell::DateTime(utc.timestamp()as f64+utc.timestamp_subsec_nanos()as f64/1e9)
        }
        Data::Empty=>Cell::Empty,
        Data::Error(error)=>return Err(Error::Invalid(format!("Excel 包含错误单元格：{error}"))),
        _=>Cell::Empty,
    })};
    let mut rows = Vec::with_capacity(height);
    for (index, row) in range.rows().enumerate() {
        if index % 128 == 0 { check_workbook_cancelled(cancel)?; }
        rows.push(row.iter().map(convert).collect::<Result<Vec<_>>>()?);
    }
    let first=rows.remove(0);let header=first.iter().any(|v|matches!(v,Cell::Text(_)));
    let headers=if header{normalize(&first.iter().map(Cell::text).collect::<Vec<_>>())}
        else{rows.insert(0,first);(1..=width).map(|i|format!("CH{i}")).collect()};
    let mut metadata=BTreeMap::new();
    if workbook.sheet_names().iter().any(|v|v==META_SHEET){
        let meta=workbook.worksheet_range(META_SHEET).map_err(format_error)?;
        if meta.get_size().0>10000{return Err(Error::Invalid("工作簿元数据条目过多".into()));}
        let mut chunks:BTreeMap<String,BTreeMap<usize,String>>=BTreeMap::new();
        for row in meta.rows().skip(1){
            check_workbook_cancelled(cancel)?;
            if row.len()>=3&&matches!(&row[0],Data::String(v)if v==&name){
                if let (Data::String(key),Data::String(value))=(&row[1],&row[2]){
                    let part=match row.get(3){
                        None|Some(Data::Empty)=>None,
                        Some(Data::Int(v))if *v>=0&&*v<10000=>Some(*v as usize),
                        Some(Data::Float(v))if *v>=0.&&*v<10000.&&v.fract()==0.=>Some(*v as usize),
                        _=>return Err(Error::Invalid("工作簿元数据分段号无效".into())),
                    };
                    if let Some(part)=part{
                        if metadata.contains_key(key)||chunks.entry(key.clone()).or_default().insert(part,value.clone()).is_some(){
                            return Err(Error::Invalid("工作簿元数据包含重复分段".into()));
                        }
                    }else if chunks.contains_key(key)||metadata.insert(key.clone(),value.clone()).is_some(){
                        return Err(Error::Invalid("工作簿元数据键重复".into()));
                    }
                }
            }
        }
        for (key,parts) in chunks{
            if parts.keys().copied().enumerate().any(|(expected,part)|expected!=part){
                return Err(Error::Invalid("工作簿元数据分段缺失".into()));
            }
            metadata.insert(key,parts.into_values().collect::<String>());
        }
    }
    check_workbook_cancelled(cancel)?;
    Ok((Table{name,headers,rows,metadata}, names))
}
pub fn write_workbook(path:&Path,tables:&[Table])->Result<()>{
    write_workbook_cancellable(path, tables, &AtomicBool::new(false))
}

pub fn write_workbook_cancellable(path: &Path, tables: &[Table], cancel: &AtomicBool) -> Result<()> {
    if tables.is_empty(){return Err(Error::Invalid("没有可导出的工作表".into()));}
    let check_cancel = || {
        if cancel.load(Ordering::Relaxed) {
            Err(Error::Invalid("已取消导出工作簿".into()))
        } else {
            Ok(())
        }
    };
    session::atomic_write_cancellable(path, cancel, |file| {
        let mut workbook=rust_xlsxwriter::Workbook::new();
        let date_format=rust_xlsxwriter::Format::new().set_num_format("yyyy-mm-dd hh:mm:ss.000");
        for table in tables{
            check_cancel()?;
            if table.name==META_SHEET||table.headers.is_empty()||table.headers.len()>16384||table.rows.len()>=1_048_576 {
                return Err(Error::Invalid("Excel 行列数或表格形状无效".into()));
            }
            let sheet=workbook.add_worksheet();sheet.set_name(&table.name).map_err(format_error)?;
            for (i,header) in table.headers.iter().enumerate(){sheet.write_string(0,i as u16,header).map_err(format_error)?;}
            for (r,row) in table.rows.iter().enumerate(){
                check_cancel()?;
                if row.len()!=table.headers.len(){return Err(Error::Invalid("Excel 行列数或表格形状无效".into()));}
                for (c,cell) in row.iter().enumerate(){match cell{
                    Cell::Number(v)if v.is_finite()=>{sheet.write_number(r as u32+1,c as u16,*v).map_err(format_error)?;}
                    Cell::DateTime(v)if v.is_finite()=>{sheet.write_number_with_format(r as u32+1,c as u16,*v/86400.+25569.,&date_format).map_err(format_error)?;}
                    Cell::Text(v)=>{sheet.write_string(r as u32+1,c as u16,v).map_err(format_error)?;}
                    Cell::Bool(v)=>{sheet.write_boolean(r as u32+1,c as u16,*v).map_err(format_error)?;}
                    Cell::Empty=>{},_=>return Err(Error::Invalid("Excel 导出包含非有限数值".into())),
                }}
            }
        }
        if tables.iter().any(|v|!v.metadata.is_empty()){
            let sheet=workbook.add_worksheet();sheet.set_name(META_SHEET).map_err(format_error)?;
            for (column,name) in ["Sheet","Key","Value","Part"].iter().enumerate(){sheet.write_string(0,column as u16,*name).map_err(format_error)?;}
            let mut row=1u32;
            for table in tables{for (key,value) in &table.metadata{
                check_cancel()?;
                // Excel limits one cell to 32,767 UTF-16 units; spectra can exceed it.
                let mut chunks=vec![];let mut chunk=String::new();let mut units=0;
                for character in value.chars(){
                    if units+character.len_utf16()>30000{chunks.push(std::mem::take(&mut chunk));units=0;}
                    units+=character.len_utf16();chunk.push(character);
                }
                chunks.push(chunk);
                for (part,chunk) in chunks.iter().enumerate(){
                    if row>=10000{return Err(Error::Invalid("工作簿元数据超过 9999 行".into()));}
                    sheet.write_string(row,0,&table.name).map_err(format_error)?;
                    sheet.write_string(row,1,key).map_err(format_error)?;sheet.write_string(row,2,chunk).map_err(format_error)?;
                    sheet.write_number(row,3,part as f64).map_err(format_error)?;row+=1;
                }
            }}
        }
        check_cancel()?;
        workbook.save_to_writer(file).map_err(format_error)?;
        check_cancel()
    })
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn workbook_preview_rejects_corrupt_packages_and_checks_cancel_before_opening() {
        let folder = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(true);
        let missing = folder.path().join("未读取.xlsx");
        let error = inspect_workbook(&missing, None, None, &cancel).unwrap_err();
        assert!(error.to_string().contains("已取消"));
        cancel.store(false, Ordering::Relaxed);
        for extension in ["xlsx", "xlsb", "ods"] {
            let invalid = folder.path().join(format!("损坏.{extension}"));
            std::fs::write(&invalid, b"not a workbook").unwrap();
            assert!(inspect_workbook(&invalid, None, None, &cancel).is_err());
        }
    }
    #[test]
    fn xlsx_roundtrip_keeps_unicode_booleans_numbers_blanks_and_sheet_selection(){
        let root=tempfile::tempdir().unwrap();let path=root.path().join("中文.xlsx");
        let tables=vec![Table{name:"PointMap".into(),headers:vec!["测点".into(),"坐标".into(),"启用".into()],
            rows:vec![vec![Cell::Text("A&B <点>".into()),Cell::Number(1.25),Cell::Bool(true)],
                vec![Cell::Text("P2".into()),Cell::Empty,Cell::Bool(false)]],metadata:Default::default()}];
        write_workbook(&path,&tables).unwrap();
        assert_eq!(workbook_sheets(&path).unwrap(),vec!["PointMap"]);
        let actual=read_workbook(&path,Some("PointMap")).unwrap();
        assert_eq!(actual.headers,tables[0].headers);assert_eq!(actual.rows[0][0].text(),"A&B <点>");
        assert_eq!(actual.rows[0][1].number(),Some(1.25));assert!(matches!(actual.rows[1][1],Cell::Empty));
        assert!(read_workbook(&path,Some("missing")).is_err());
        let bytes=std::fs::read(&path).unwrap();
        assert!(write_workbook_cancellable(&path, &tables, &AtomicBool::new(true)).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let mut bad=tables;bad[0].rows[0][1]=Cell::Number(f64::NAN);
        assert!(write_workbook(&path,&bad).is_err());assert_eq!(std::fs::read(path).unwrap(),bytes);
    }
    #[test]
    fn long_complex_metadata_is_chunked_without_truncating_unicode(){
        let root=tempfile::tempdir().unwrap();let path=root.path().join("spectra.xlsx");
        let text=format!("{}{}{}", "相位".repeat(15000),char::from_u32(0x1f4c8).unwrap(),"复数".repeat(22000));
        let table=Table{name:"Data".into(),headers:vec!["x".into(),"y".into()],
            rows:vec![vec![Cell::Number(0.),Cell::Number(1.)],vec![Cell::Number(1.),Cell::Number(2.)]],
            metadata:BTreeMap::from([("attached".into(),text)])};
        write_workbook(&path,&[table.clone()]).unwrap();
        let actual=read_workbook(&path,None).unwrap();
        assert_eq!(actual.metadata,table.metadata);
    }
}
