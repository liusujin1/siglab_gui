use crate::{format_error, session};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs::File, io::{BufReader, Read, Write}, path::{Path, PathBuf}, sync::OnceLock};
use vna_core::{Dataset, Error, Frame, Result};

pub fn read_numeric_table(path: &Path, fs_hint: f64) -> Result<Dataset> {
    let file = File::open(path)?;
    let mut content = String::new();
    BufReader::new(file).read_to_string(&mut content)?;
    let first = content.lines().find(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .ok_or_else(|| Error::Invalid("Empty numeric file".into()))?;
    let delimiter = if first.contains('\t') { b'\t' } else if first.contains(';') { b';' } else { b',' };
    let whitespace = !first.contains(char::from(delimiter));
    let mut rows = vec![];
    if whitespace {
        for line in content.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
            rows.push(line.split_whitespace().map(String::from).collect::<Vec<_>>());
        }
    } else {
        let mut reader = csv::ReaderBuilder::new().has_headers(false).comment(Some(b'#'))
            .delimiter(delimiter).trim(csv::Trim::All).from_reader(content.as_bytes());
        for record in reader.records() { rows.push(record.map_err(format_error)?.iter().map(String::from).collect()); }
    }
    let first = rows.first().ok_or_else(|| Error::Invalid("Empty numeric file".into()))?;
    let columns = first.len();
    if columns == 0 { return Err(Error::Invalid("No numeric columns".into())); }
    let has_header = first.iter().any(|v| v.parse::<f64>().is_err());
    let headers: Vec<String> = if has_header { first.clone() } else { (0..columns).map(|i| format!("CH{}", i + 1)).collect() };
    let mut data = vec![vec![]; columns];
    for (row_index, row) in rows.iter().enumerate().skip(usize::from(has_header)) {
        if row.len() != columns { return Err(Error::Invalid(format!("Column count changed at row {}", row_index + 1))); }
        for (index, cell) in row.iter().enumerate() {
            let value = cell.parse::<f64>().map_err(|_| Error::Invalid(format!("Invalid numeric cell at row {}", row_index + 1)))?;
            if !value.is_finite() { return Err(Error::Invalid(format!("Nonfinite numeric cell at row {}", row_index + 1))); }
            data[index].push(value);
        }
    }
    let first_label = headers[0].to_ascii_lowercase();
    let time_column = columns > 1 && (first_label == "t" || first_label.contains("time") || first_label.contains("时间"));
    let sample_rate = if time_column && data[0].len() >= 2 {
        let steps: Vec<_> = data[0].windows(2).map(|v| v[1] - v[0]).collect();
        if steps.iter().any(|dt| *dt <= 0.0) { return Err(Error::Invalid("Time column must increase".into())); }
        let interval=steps.iter().sum::<f64>()/steps.len()as f64;
        if steps.iter().any(|dt|(*dt-interval).abs()>1e-8f64.max(interval*1e-4)) {
            return Err(Error::Invalid("Time column has gaps or irregular sampling; spectral analysis requires uniform samples".into()));
        }
        1.0 / interval
    } else { fs_hint };
    if !sample_rate.is_finite() || sample_rate <= 0.0 { return Err(Error::Invalid("Invalid table sample rate".into())); }
    let start = usize::from(time_column);
    let mut metadata=std::collections::BTreeMap::new();
    if time_column {
        if let Some(value)=data[0].first(){metadata.insert("time_origin_seconds".into(),serde_json::json!(value));}
    }
    let dataset = Dataset { title: path.file_name().unwrap_or_default().to_string_lossy().into(),
        sample_rate, channel_names: headers[start..].to_vec(), values: data[start..].to_vec(),
        units: vec![], metadata };
    dataset.frame(0, 0, dataset.values.first().map_or(0, Vec::len))?;
    Ok(dataset)
}

pub fn write_csv(path: &Path, frame: &Frame) -> Result<()> {
    let n = frame.validate()?;
    session::atomic_write(path, |file| {
        let mut csv = csv::Writer::from_writer(file);
        let origin=frame.metadata.get("time_origin_seconds").and_then(serde_json::Value::as_f64)
            .unwrap_or_else(||frame.metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64).unwrap_or(0)as f64/frame.sample_rate);
        csv.write_record(std::iter::once("time_seconds").chain(frame.channel_names.iter().map(String::as_str))).map_err(format_error)?;
        for i in 0..n {
            csv.write_record(std::iter::once((origin+i as f64/frame.sample_rate).to_string())
                .chain(frame.volts.iter().map(|v| v[i].to_string()))).map_err(format_error)?;
        }
        csv.flush()?;
        Ok(())
    })
}

const README_LIMIT: usize = 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConditionReadme {
    pub number: Option<String>,
    pub path: Option<PathBuf>,
    pub text: String,
    pub condition: Option<String>,
}

impl ConditionReadme {
    pub fn validate(&self) -> Result<()> {
        if self.text.len() > README_LIMIT || self.condition.as_ref().is_some_and(|value| value.len() > README_LIMIT)
            || self.number.as_ref().is_some_and(|value| value.len() > 1024) {
            return Err(Error::Invalid("工况说明或 readme 超过大小限制".into()));
        }
        Ok(())
    }

    pub fn notes<'a>(&'a self, embedded_notes: &'a str) -> &'a str {
        self.condition.as_deref().filter(|text| !text.is_empty()).unwrap_or(embedded_notes)
    }
}

pub fn read_condition_notes(path: &Path, recording: bool) -> ConditionReadme {
    let directory_source = recording && path.is_dir();
    let parent = path.parent().unwrap_or(Path::new("."));
    let numbered = if recording && !directory_source { parent } else { path };
    let mut number = condition_number(numbered)
        .or_else(|| (recording && !directory_source).then(|| condition_number(path)).flatten())
        .map(str::to_owned);
    let directories = if directory_source {
        [Some(path), Some(parent)]
    } else {
        [Some(parent), if recording { parent.parent() } else { None }]
    };
    let source = directories.into_iter().flatten()
        .flat_map(|directory| ["readme.txt", "README.txt", "README.md", "readme.md", "readme"]
            .into_iter().map(move |name| directory.join(name)))
        .find_map(|candidate| read_readme(&candidate).ok().map(|text| (candidate, text)));
    let Some((readme_path, text)) = source else {
        return ConditionReadme { number, ..Default::default() };
    };
    let mut condition = number.as_deref()
        .and_then(|number| condition_for_number(&text, number))
        .map(str::to_owned);
    if condition.is_none() && recording && !directory_source {
        if let Some(num) = condition_number(path) {
            if let Some(found) = condition_for_number(&text, num) {
                number = Some(num.to_owned());
                condition = Some(found.to_owned());
            }
        }
    }
    if condition.is_none() {
        let fallback_num = number.is_none().then(|| {
            leading_condition_number(numbered)
                .or_else(|| (recording && !directory_source).then(|| leading_condition_number(path)).flatten())
        }).flatten();
        if let Some(num) = fallback_num {
            if let Some(found) = condition_for_number(&text, num) {
                number = Some(num.to_owned());
                condition = Some(found.to_owned());
            }
        }
    }
    if condition.is_none() {
        condition = condition_for_path(&text, numbered)
            .or_else(|| (recording && !directory_source).then(|| condition_for_path(&text, path)).flatten())
            .map(str::to_owned);
    }
    ConditionReadme { number, path: Some(readme_path), text, condition }
}

pub fn condition_number(path: &Path) -> Option<&str> {
    static NUMBER: OnceLock<regex::Regex> = OnceLock::new();
    let number = NUMBER.get_or_init(|| regex::Regex::new(r"\d+$").unwrap());
    path.file_stem().and_then(|stem| stem.to_str())
        .and_then(|stem| number.find(stem)).map(|matched| matched.as_str())
}

fn leading_condition_number(path: &Path) -> Option<&str> {
    static LEADING: OnceLock<regex::Regex> = OnceLock::new();
    let leading = LEADING.get_or_init(|| regex::Regex::new(r"^(\d+)(?:[\s_\-\.(（\[【]|$)").unwrap());
    let stem = path.file_stem().and_then(|stem| stem.to_str())?;
    leading.captures(stem)?.get(1).map(|matched| matched.as_str())
}

fn read_readme_bytes(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take((README_LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    if bytes.len() > README_LIMIT {
        return Err(Error::Invalid("readme 超过 1 MiB".into()));
    }
    Ok(bytes)
}

fn decode_readme(bytes: &[u8]) -> Result<String> {
    let decoded = if let Ok(text) = std::str::from_utf8(bytes) {
        text.trim_start_matches('\u{feff}').to_owned()
    } else if bytes.starts_with(&[0xff, 0xfe]) || bytes.starts_with(&[0xfe, 0xff]) {
        let encoding = if bytes[0] == 0xff { encoding_rs::UTF_16LE } else { encoding_rs::UTF_16BE };
        let (text, _, _) = encoding.decode(bytes);
        text.trim_start_matches('\u{feff}').to_owned()
    } else {
        let rest = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
        let (gb, gb_errors) = encoding_rs::GB18030.decode_without_bom_handling(rest);
        if !gb_errors {
            gb.trim_start_matches('\u{feff}').to_owned()
        } else {
            let utf8 = String::from_utf8_lossy(rest);
            let gb_bad = gb.chars().filter(|&ch| ch == '\u{fffd}').count();
            let utf8_bad = utf8.chars().filter(|&ch| ch == '\u{fffd}').count();
            if gb_bad < utf8_bad {
                gb.trim_start_matches('\u{feff}').to_owned()
            } else {
                utf8.trim_start_matches('\u{feff}').to_owned()
            }
        }
    };
    if decoded.len() > README_LIMIT {
        return Err(Error::Invalid("readme 解码后超过 1 MiB".into()));
    }
    Ok(decoded)
}

fn read_readme(path: &Path) -> Result<String> {
    decode_readme(&read_readme_bytes(path)?)
}

#[derive(Clone)]
pub struct ReadmeEditor {
    path: PathBuf,
    number: String,
    original: Option<Vec<u8>>,
    text: String,
}

impl ReadmeEditor {
    pub fn supports(vna: &Path) -> bool {
        vna.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vna"))
            && condition_number(vna).is_some()
    }

    pub fn open(vna: &Path) -> Result<Self> {
        if !Self::supports(vna) {
            return Err(Error::Invalid("请先打开或保存带编号的 VNA 文件".into()));
        }
        Self::read(vna)
    }

    pub fn read(source: &Path) -> Result<Self> {
        let path = source.with_file_name("readme.txt");
        let original = read_optional_readme(&path)?;
        let text = original.as_deref().map(decode_readme).transpose()?.unwrap_or_default();
        if text.contains('\0') {
            return Err(Error::Invalid("readme 包含无法在编辑器中显示的空字符".into()));
        }
        Ok(Self { path, number: condition_number(source).unwrap_or_default().into(), original, text })
    }

    pub fn path(&self) -> &Path { &self.path }

    pub fn text(&self) -> &str { &self.text }

    fn preview_changed(&self, text: &str) -> bool {
        text != self.text.replace("\r\n", "\n").replace('\r', "\n")
    }

    pub fn save_condition(&self, text: &str, notes: &str, notes_edited: bool) -> Result<(String, ConditionReadme)> {
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let matched = condition_for_number(&text, &self.number);
        let (notes, text) = match matched {
            Some(value) if value == notes || self.preview_changed(&text) && !notes_edited => (value.to_owned(), text),
            _ => (notes.to_owned(), update_condition_readme_text(&text, &self.number, notes)),
        };
        let text = if text.is_empty() { text } else { format!("{}\n", text.trim_end_matches(python_space)) };
        let readme = self.save(&text)?;
        Ok((notes, readme))
    }

    pub fn save(&self, text: &str) -> Result<ConditionReadme> {
        let text = text.replace("\r\n", "\n");
        if text.len() + 3 > README_LIMIT || text.contains('\0') {
            return Err(Error::Invalid("readme 含有无效字符或超过 1 MiB".into()));
        }
        let check = || {
            if read_optional_readme(&self.path)? != self.original {
                return Err(Error::Invalid("readme 已被其他程序修改，请复制当前草稿，再重新打开文件".into()));
            }
            Ok(())
        };
        check()?;
        if self.original.is_none() || text != self.text.replace("\r\n", "\n") {
            session::atomic_write(&self.path, |file| {
                file.write_all(b"\xef\xbb\xbf")?;
                file.write_all(text.as_bytes())?;
                check()
            })?;
        }
        let condition = condition_for_number(&text, &self.number).map(str::to_owned);
        let number = (!self.number.is_empty()).then(|| self.number.clone());
        Ok(ConditionReadme { number, path: Some(self.path.clone()), text, condition })
    }
}

fn read_optional_readme(path: &Path) -> Result<Option<Vec<u8>>> {
    match read_readme_bytes(path) {
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

pub fn condition_for_number<'a>(text: &'a str, number: &str) -> Option<&'a str> {
    let lines = readme_lines(text);
    if let Some(entry) = find_condition(&condition_entries(lines.clone()), number) {
        return Some(entry.condition);
    }
    find_relaxed_condition(&lines, number)
}

fn python_space(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '\u{1c}'..='\u{1f}' | '\u{feff}')
}

fn readme_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (index, ch) in text.char_indices() {
        if !matches!(ch, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            continue;
        }
        if index >= start {
            lines.push(&text[start..index]);
            start = index + ch.len_utf8();
            if ch == '\r' && text.as_bytes().get(start) == Some(&b'\n') {
                start += 1;
            }
        }
    }
    if start < text.len() { lines.push(&text[start..]); }
    lines
}

#[derive(Clone, Copy)]
struct ConditionLine<'a> {
    index: usize,
    identifiers: &'a str,
    condition: &'a str,
}

fn condition_line(index: usize, line: &str) -> Option<ConditionLine<'_>> {
    static ENTRY: OnceLock<regex::Regex> = OnceLock::new();
    let entry = ENTRY.get_or_init(|| regex::Regex::new(
        r"^(\d+(?:[\s\x1c-\x1f]*[,，、][\s\x1c-\x1f]*\d+)*)[\s\x1c-\x1f]*[:：][\s\x1c-\x1f]*(.*)$"
    ).unwrap());
    let matches = entry.captures(line.trim_matches(python_space))?;
    Some(ConditionLine {
        index, identifiers: matches.get(1)?.as_str(), condition: matches.get(2)?.as_str().trim_matches(python_space),
    })
}

type ConditionEntries<'a> = BTreeMap<&'a str, (usize, ConditionLine<'a>)>;

fn condition_entries(lines: Vec<&str>) -> ConditionEntries<'_> {
    let mut entries = BTreeMap::new();
    let mut order = 0;
    for (index, line) in lines.into_iter().enumerate() {
        let Some(line) = condition_line(index, line) else { continue };
        for identifier in line.identifiers.split([',', '，', '、']).map(|part| part.trim_matches(python_space)) {
            let entry = entries.entry(identifier).or_insert((order, line));
            entry.1 = line;
            order += 1;
        }
    }
    entries
}

pub fn decimal_digit(ch: char) -> Option<u8> {
    if ch.is_ascii_digit() { return Some(ch as u8 - b'0'); }
    static DIGIT: OnceLock<regex::Regex> = OnceLock::new();
    let digit = DIGIT.get_or_init(|| regex::Regex::new(r"^\d$").unwrap());
    let is_decimal = |ch: char| digit.is_match(ch.encode_utf8(&mut [0; 4]));
    if !is_decimal(ch) { return None; }
    // Unicode decimal digits are assigned in ordered sets of ten.
    let index = (0..ch as u32).rev().map_while(char::from_u32).take_while(|ch| is_decimal(*ch)).count();
    Some((index % 10) as u8)
}

fn numeric_number(number: &str) -> Option<(bool, String)> {
    let number = number.trim_matches(char::is_whitespace);
    let negative = number.starts_with('-');
    let mut digits = String::new();
    let mut needs_digit = true;
    for ch in number.strip_prefix(['+', '-']).unwrap_or(number).chars() {
        if ch == '_' && !needs_digit {
            needs_digit = true;
            continue;
        }
        digits.push(char::from(b'0' + decimal_digit(ch)?));
        needs_digit = false;
    }
    if needs_digit { return None; }
    let magnitude = digits.trim_start_matches('0').to_owned();
    Some((negative && !magnitude.is_empty(), magnitude))
}

fn find_condition<'a>(entries: &ConditionEntries<'a>, number: &str) -> Option<ConditionLine<'a>> {
    if let Some((_, line)) = entries.get(number) { return Some(*line); }
    let numeric = numeric_number(number)?;
    entries.iter().filter(|(id, _)| numeric_number(id).as_ref() == Some(&numeric))
        .min_by_key(|(_, (order, _))| order).map(|(_, (_, line))| *line)
}

fn number_u64(text: &str) -> Option<u64> {
    let (negative, magnitude) = numeric_number(text)?;
    if negative { return None; }
    if magnitude.is_empty() { return Some(0); }
    magnitude.parse::<u64>().ok()
}

fn identifier_token_matches(token: &str, number: &str, target: Option<u64>) -> bool {
    let token = token.trim_matches(python_space);
    if token.is_empty() { return false; }
    if token == number { return true; }
    if let Some((start, end)) = token.split_once(['-', '–', '—', '~', '～']) {
        let Some(target) = target else { return false; };
        let Some(lo) = number_u64(start) else { return false; };
        let Some(hi) = number_u64(end) else { return false; };
        let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        return hi.saturating_sub(lo) <= 1000 && (lo..=hi).contains(&target);
    }
    target.is_some() && number_u64(token) == target
}

fn find_relaxed_condition<'a>(lines: &[&'a str], number: &str) -> Option<&'a str> {
    static COLON_RANGE: OnceLock<regex::Regex> = OnceLock::new();
    static RELAXED_DELIM: OnceLock<regex::Regex> = OnceLock::new();
    let colon_range = COLON_RANGE.get_or_init(|| regex::Regex::new(
        r"^(?i:(?:[-*•#]|no\.?[\s\x1c-\x1f]*|编号[\s\x1c-\x1f]*|工况[\s\x1c-\x1f]*)[\s\x1c-\x1f]*)?[(（\[【]?(\d+(?:[\s\x1c-\x1f]*[-–—~～][\s\x1c-\x1f]*\d+)?(?:[\s\x1c-\x1f]*[,，、;；][\s\x1c-\x1f]*\d+(?:[\s\x1c-\x1f]*[-–—~～][\s\x1c-\x1f]*\d+)?)*)[)）\]】]?[\s\x1c-\x1f]*[:：][\s\x1c-\x1f]*(.*)$"
    ).unwrap());
    let relaxed_delim = RELAXED_DELIM.get_or_init(|| regex::Regex::new(
        r"^(?i:(?:[-*•#]|no\.?[\s\x1c-\x1f]*|编号[\s\x1c-\x1f]*|工况[\s\x1c-\x1f]*)[\s\x1c-\x1f]*)?[(（\[【]?(\d+(?:[\s\x1c-\x1f]*[-–—~～][\s\x1c-\x1f]*\d+)?(?:[\s\x1c-\x1f]*[,，、;；][\s\x1c-\x1f]*\d+(?:[\s\x1c-\x1f]*[-–—~～][\s\x1c-\x1f]*\d+)?)*)(?:[)）\]】][\s\x1c-\x1f]*|[\s\x1c-\x1f]*[.。、\-–—_][\s\x1c-\x1f]*|[\s\x1c-\x1f]+)(.+)$"
    ).unwrap());
    let target = number_u64(number);
    let mut colon_match = None;
    let mut relaxed_match = None;
    for &raw in lines {
        let trimmed = raw.trim_matches(python_space);
        if let Some(caps) = colon_range.captures(trimmed) {
            let ids = caps.get(1).map_or("", |m| m.as_str());
            let cond = caps.get(2).map_or("", |m| m.as_str()).trim_matches(python_space);
            if ids.split([',', '，', '、', ';', '；']).any(|tok| identifier_token_matches(tok, number, target)) {
                colon_match = Some(cond);
            }
            continue;
        }
        if let Some(caps) = relaxed_delim.captures(trimmed) {
            let ids = caps.get(1).map_or("", |m| m.as_str());
            let cond = caps.get(2).map_or("", |m| m.as_str()).trim_matches(python_space);
            if !cond.is_empty()
                && ids.split([',', '，', '、', ';', '；']).any(|tok| identifier_token_matches(tok, number, target))
            {
                relaxed_match = Some(cond);
            }
        }
    }
    colon_match.or(relaxed_match)
}

fn condition_for_path<'a>(text: &'a str, path: &Path) -> Option<&'a str> {
    let file_name = path.file_name().and_then(|name| name.to_str()).map(str::to_lowercase);
    let file_stem = path.file_stem().and_then(|stem| stem.to_str()).map(str::to_lowercase);
    if file_name.is_none() && file_stem.is_none() {
        return None;
    }
    let mut matched = None;
    for raw in readme_lines(text) {
        let trimmed = raw.trim_matches(python_space);
        let split = trimmed.split_once([':', '：', '\t']).or_else(|| {
            trimmed.split_once(|ch: char| ch.is_whitespace())
        });
        let Some((lhs, rhs)) = split else { continue };
        let key = lhs.trim_matches(python_space).to_lowercase();
        if key.is_empty() { continue; }
        let cond = rhs.trim_matches(python_space);
        if cond.is_empty() { continue; }
        if file_name.as_deref() == Some(key.as_str()) || file_stem.as_deref() == Some(key.as_str()) {
            matched = Some(cond);
        }
    }
    matched
}

pub fn update_condition_readme_text(text: &str, number: &str, notes: &str) -> String {
    let number = number.trim_matches(python_space);
    if number.is_empty() { return text.to_owned(); }
    let lines = readme_lines(text);
    let entries = condition_entries(lines.clone());
    let notes = notes.trim_matches(python_space);
    let mut lines = lines.into_iter().map(str::to_owned).collect::<Vec<_>>();
    if let Some(entry) = find_condition(&entries, number) {
        lines[entry.index] = format!("{}：{notes}", entry.identifiers);
    } else {
        let insertion = numeric_number(number).and_then(|(negative, magnitude)| {
            entries.iter().filter_map(|(id, (_, line))| {
                let (_, value) = numeric_number(id)?;
                (negative || (value.len(), value.as_str()) > (magnitude.len(), magnitude.as_str()))
                    .then_some(line.index)
            }).min()
        });
        lines.insert(insertion.unwrap_or(lines.len()), format!("{number}：{notes}"));
    }
    format!("{}\n", lines.join("\n").trim_end_matches(python_space))
}

pub struct ConditionSave {
    pub notes: String,
    readme: Option<ReadmeEdit>,
}

struct ReadmeEdit {
    path: PathBuf,
    original: Option<Vec<u8>>,
    replacement: String,
}

impl ConditionSave {
    pub fn prepare(vna_path: &Path, notes: &str, edited: bool) -> Result<Self> {
        Self::prepare_with_preview(vna_path, notes, edited, None)
    }

    pub fn prepare_with_preview(
        vna_path: &Path, notes: &str, edited: bool, preview: Option<(&ReadmeEditor, &str)>,
    ) -> Result<Self> {
        let Some(number) = condition_number(vna_path) else {
            return Ok(Self { notes: notes.into(), readme: None });
        };
        let directory = vna_path.parent().unwrap_or(Path::new("."));
        let path = directory.join("readme.txt");
        let original = read_optional_readme(&path)?;
        let original_text = original.as_deref().map(decode_readme).transpose()?.unwrap_or_default();
        let same_directory = preview.filter(|(editor, _)| editor.path == path
            || editor.path.parent().zip(path.parent()).is_some_and(|(left, right)|
                left.canonicalize().ok().zip(right.canonicalize().ok()).is_some_and(|(l, r)| l == r)));
        let dirty_preview = same_directory.is_some_and(|(editor, text)| editor.preview_changed(text));
        if dirty_preview && same_directory.is_some_and(|(editor, _)| editor.original != original) {
            return Err(Error::Invalid("readme 已被其他程序修改，请复制当前草稿，再刷新文件".into()));
        }
        let notes = if edited { notes } else {
            let preview_condition = same_directory.and_then(|(_, text)| condition_for_number(text, number));
            preview_condition.filter(|_| dirty_preview)
                .or_else(|| condition_for_number(&original_text, number)).or(preview_condition).unwrap_or(notes)
        };
        let text = update_condition_readme_text(&original_text, number, notes);
        if text.len() + 3 > README_LIMIT {
            return Err(Error::Invalid("保存后的 readme 超过 1 MiB".into()));
        }
        Ok(Self { notes: notes.into(), readme: Some(ReadmeEdit { path, original, replacement: text }) })
    }

    pub fn finish(self) -> Result<()> {
        if let Some(ReadmeEdit { path, original, replacement }) = self.readme {
            session::atomic_write(&path, |file| {
                file.write_all(b"\xef\xbb\xbf")?;
                file.write_all(replacement.as_bytes())?;
                if read_optional_readme(&path)? != original {
                    return Err(Error::Invalid("readme 已被其他程序修改".into()));
                }
                Ok(())
            }).map_err(|error| Error::Invalid(format!("VNA 已保存，更新 {} 失败：{error}", path.display())))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numbered_readme_matches_python_precedence_and_legacy_encoding() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("测量006.csv");
        let readme = root.path().join("readme.txt");
        let content = "6:备用工况\r\n005、006，007：主工况\r\n6：更新备用\r\n";
        let (encoded, _, failed) = encoding_rs::GBK.encode(content);
        assert!(!failed);
        std::fs::write(&readme, encoded.as_ref()).unwrap();
        let notes = read_condition_notes(&path, false);
        assert_eq!(notes.path.as_deref(), Some(readme.as_path()));
        assert_eq!(notes.number.as_deref(), Some("006"));
        assert_eq!(notes.text, content);
        assert_eq!(notes.notes("内嵌工况"), "主工况");
        let other = |name: &str| read_condition_notes(&root.path().join(name), false);
        assert_eq!(other("测量0006.csv").notes("内嵌工况"), "更新备用");
        assert_eq!(other("测量009.csv").notes("内嵌工况"), "内嵌工况");
        assert_eq!(other("无编号.csv").number, None);
    }

    #[test]
    fn readme_supports_ranges_relaxed_separators_filenames_and_mixed_bom_gbk() {
        let root = tempfile::tempdir().unwrap();
        let readme = root.path().join("readme.txt");
        let content = concat!(
            "说明：1号传感器地上，2号传感器大理石上：\n",
            "2026年11月27日测试\n",
            "001-003：锤击X向\n",
            "004~005: 锤击Y向\n",
            "006 工况六\n",
            "007\t工况七\n",
            "008. 工况八\n",
            "009、工况九\n",
            "(010) 工况十\n",
            "【011】工况十一\n",
            "012-工况十二\n",
            "工况13：前缀工况\n",
            "No.14: 英文编号\n",
            "sample.vna：样本工况\n",
            "自定义工况A: 名称匹配\n",
        );
        // UTF-8 BOM followed by GBK bytes must still decode cleanly instead of Windows-1252 mojibake.
        let (encoded, _, failed) = encoding_rs::GBK.encode(content);
        assert!(!failed);
        let mut mixed = vec![0xef, 0xbb, 0xbf];
        mixed.extend_from_slice(encoded.as_ref());
        std::fs::write(&readme, mixed).unwrap();

        let lookup = |name: &str| read_condition_notes(&root.path().join(name), false).condition;
        assert_eq!(lookup("001.vna").as_deref(), Some("锤击X向"));
        assert_eq!(lookup("002.vna").as_deref(), Some("锤击X向"));
        assert_eq!(lookup("003.vna").as_deref(), Some("锤击X向"));
        assert_eq!(lookup("004.vna").as_deref(), Some("锤击Y向"));
        assert_eq!(lookup("005.vna").as_deref(), Some("锤击Y向"));
        assert_eq!(lookup("006.vna").as_deref(), Some("工况六"));
        assert_eq!(lookup("007.vna").as_deref(), Some("工况七"));
        assert_eq!(lookup("008.vna").as_deref(), Some("工况八"));
        assert_eq!(lookup("009.vna").as_deref(), Some("工况九"));
        assert_eq!(lookup("010.vna").as_deref(), Some("工况十"));
        assert_eq!(lookup("011.vna").as_deref(), Some("工况十一"));
        assert_eq!(lookup("012.vna").as_deref(), Some("工况十二"));
        assert_eq!(lookup("013.vna").as_deref(), Some("前缀工况"));
        assert_eq!(lookup("014.vna").as_deref(), Some("英文编号"));
        assert_eq!(lookup("006_X.vna").as_deref(), Some("工况六"));
        assert_eq!(lookup("sample.vna").as_deref(), Some("样本工况"));
        assert_eq!(lookup("自定义工况A.csv").as_deref(), Some("名称匹配"));
        assert_eq!(lookup("2026.vna"), None);

        // Standalone numbered recording file in an unnumbered directory falls back to file stem number.
        let unnumbered = root.path().join("recordings");
        std::fs::create_dir(&unnumbered).unwrap();
        std::fs::copy(&readme, unnumbered.join("readme.txt")).unwrap();
        let rec_notes = read_condition_notes(&unnumbered.join("rec_002.dat"), true);
        assert_eq!(rec_notes.number.as_deref(), Some("002"));
        assert_eq!(rec_notes.condition.as_deref(), Some("锤击X向"));
    }

    #[test]
    fn recording_readme_uses_directory_identifier_and_path_precedence() {
        let root = tempfile::tempdir().unwrap();
        let recording = root.path().join("记录012");
        std::fs::create_dir(&recording).unwrap();
        std::fs::write(root.path().join("readme.txt"), "\u{feff}12：父目录\n").unwrap();
        assert_eq!(read_condition_notes(&recording, true).notes(""), "父目录");
        let local = recording.join("readme.txt");
        let utf16 = "\u{feff}012：记录目录\n".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<_>>();
        std::fs::write(&local, utf16).unwrap();
        for path in [recording.clone(), recording.join("manifest.json"), recording.join("segment_0001.dat")] {
            let notes = read_condition_notes(&path, true);
            assert_eq!(notes.number.as_deref(), Some("012"));
            assert_eq!(notes.path.as_deref(), Some(local.as_path()));
            assert_eq!(notes.notes(""), "记录目录");
        }
        std::fs::write(&local, vec![b'x'; README_LIMIT + 1]).unwrap();
        assert_eq!(read_condition_notes(&recording, true).notes(""), "父目录");
    }

    #[test]
    fn numbered_vna_save_keeps_existing_groups_and_detects_a_changed_readme() {
        let root = tempfile::tempdir().unwrap();
        let vna = root.path().join("测量006.VNA");
        let readme = root.path().join("readme.txt");
        let original = "工况索引\r\n004：前一工况\r\n6、007：已有工况\r\n008：后一工况\r\n";
        std::fs::write(&readme, original).unwrap();

        let existing = ConditionSave::prepare(&vna, "上一条备注", false).unwrap();
        assert_eq!(existing.notes, "已有工况");
        existing.finish().unwrap();
        assert_eq!(std::fs::read_to_string(&readme).unwrap(),
            "\u{feff}工况索引\n004：前一工况\n6、007：已有工况\n008：后一工况\n");

        let updated = ConditionSave::prepare(&vna, "新工况\n第二行", true).unwrap();
        assert_eq!(updated.notes, "新工况\n第二行");
        updated.finish().unwrap();
        let contents = read_readme(&readme).unwrap();
        assert_eq!(contents, "工况索引\n004：前一工况\n6、007：新工况\n第二行\n008：后一工况\n");
        assert_eq!(read_condition_notes(&vna, false).notes(""), "新工况");

        let pending = ConditionSave::prepare(&vna, "下一次写入", true).unwrap();
        std::fs::write(&readme, "其他程序写入\n").unwrap();
        assert!(pending.finish().unwrap_err().to_string().contains("VNA 已保存"));
        assert_eq!(std::fs::read_to_string(&readme).unwrap(), "其他程序写入\n");

        let unnamed = ConditionSave::prepare(&root.path().join("测量.VNA"), "普通备注", true).unwrap();
        unnamed.finish().unwrap();
        assert_eq!(std::fs::read_to_string(&readme).unwrap(), "其他程序写入\n");
    }

    #[test]
    fn condition_preview_matches_original_save_as_precedence_and_keeps_unrelated_edits_out() {
        let folder = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let source = folder.path().join("测量006.vna");
        let target = folder.path().join("测量007.vna");
        let other_target = other.path().join("测量007.vna");
        let path = source.with_file_name("readme.txt");
        let original = "006：当前\n007：磁盘记录\n008：旁行\n";
        std::fs::write(&path, original).unwrap();
        std::fs::write(other_target.with_file_name("readme.txt"), "007：其他目录\n").unwrap();
        let editor = ReadmeEditor::open(&source).unwrap();
        let draft = "006：当前\n007：草稿记录\n008：未提交的旁行改动\n";
        let select = |path, edited| ConditionSave::prepare_with_preview(
            path, "当前工况", edited, Some((&editor, draft)),
        ).unwrap();
        assert_eq!(select(&target, false).notes, "草稿记录");
        assert_eq!(select(&target, true).notes, "当前工况");
        assert_eq!(select(&other_target, false).notes, "其他目录");
        select(&target, false).finish().unwrap();
        assert_eq!(read_readme(&path).unwrap(), "006：当前\n007：草稿记录\n008：旁行\n");
        assert!(ConditionSave::prepare_with_preview(&target, "", false, Some((&editor, draft))).is_err());
        assert!(editor.save_condition(draft, "", false).is_err());
    }

    #[test]
    fn full_readme_editor_keeps_legacy_encoding_until_edited_and_detects_external_changes() {
        let folder = tempfile::tempdir().unwrap();
        let vna = folder.path().join("测量006.vna");
        let path = folder.path().join("readme.txt");
        let original = "006：原工况\r\n007：其他工况\r\n";
        let (legacy, _, _) = encoding_rs::GBK.encode(original);
        std::fs::write(&path, legacy.as_ref()).unwrap();
        let editor = ReadmeEditor::open(&vna).unwrap();
        assert_eq!(editor.text(), original);
        assert_eq!(editor.save(original).unwrap().condition.as_deref(), Some("原工况"));
        assert_eq!(std::fs::read(&path).unwrap(), legacy.as_ref());

        let updated = editor.save("备注\r\n006、008：新工况\r\n007：仍然保留\r\n").unwrap();
        assert_eq!(updated.condition.as_deref(), Some("新工况"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("\u{feff}{}", updated.text));
        assert!(editor.save("旧编辑器草稿").is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("\u{feff}{}", updated.text));

        std::fs::remove_file(&path).unwrap();
        let editor = ReadmeEditor::open(&vna).unwrap();
        assert!(editor.text().is_empty());
        std::fs::write(&path, "").unwrap();
        assert!(editor.save("006：创建工况").is_err());
        let editor = ReadmeEditor::open(&vna).unwrap();
        let oversized = "a".repeat(README_LIMIT);
        assert!(editor.save(&oversized).is_err());
        assert!(std::fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn quoted_csv_round_trip_and_time_axis() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("quoted.csv");
        let frame = Frame { sample_rate: 2000.0, channel_names: vec!["force, x".into()],
            volts: vec![vec![0.1, 2.0, -3.0]], frame_index: 0, start_unix_ns: 0, metadata: Default::default() };
        write_csv(&path, &frame).unwrap();
        let restored = read_numeric_table(&path, 1.0).unwrap();
        assert_eq!(restored.channel_names, frame.channel_names);
        assert_eq!(restored.values, frame.volts);
        assert!((restored.sample_rate - 2000.0).abs() < 1e-10);
    }
    #[test]
    fn nonzero_time_origin_survives_reexport_and_missing_samples_are_rejected() {
        let root=tempfile::tempdir().unwrap();
        let source=root.path().join("range.csv");
        std::fs::write(&source,b"time_seconds,ai0\n1000.010,1\n1000.011,2\n1000.012,3\n").unwrap();
        let dataset=read_numeric_table(&source,1.).unwrap();
        let result=vna_core::analysis::analyze(&dataset,&Default::default()).unwrap();
        assert!((result.time_axis[0]-1000.010).abs()<1e-10);
        let target=root.path().join("again.csv");
        write_csv(&target,&dataset.frame(0,0,3).unwrap()).unwrap();
        let restored=read_numeric_table(&target,1.).unwrap();
        assert_eq!(restored.metadata["time_origin_seconds"],dataset.metadata["time_origin_seconds"]);
        std::fs::write(&source,b"time_seconds,ai0\n0,1\n0.001,2\n0.01,3\n").unwrap();
        assert!(read_numeric_table(&source,1.).is_err());
    }
}
