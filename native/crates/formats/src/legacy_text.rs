use crate::{
    external_import::{self, Imported, Kind, Options},
    format_error,
    tables::{self, Cell, Table},
};
use num_complex::Complex64;
use serde_json::json;
use std::{collections::{BTreeMap, HashSet}, path::{Component, Path, PathBuf}, sync::{atomic::{AtomicBool, Ordering}, OnceLock}};
use vna_core::{
    traces::TraceKind,
    workspace::{CurveData, Provenance, WorkspaceCurve},
    Dataset, Error, Result,
};

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(Error::Invalid("已取消历史数据导入".into()))
    } else {
        Ok(())
    }
}

fn csv_row(line: &str) -> Result<Vec<String>> {
    let mut reader = csv::ReaderBuilder::new().has_headers(false)
        .flexible(true).trim(csv::Trim::All).from_reader(line.as_bytes());
    reader.records().next().transpose().map_err(format_error)
        .map(|record| record.map_or_else(Vec::new, |v| v.iter().map(String::from).collect()))
}

fn number(text: &str) -> Result<f64> {
    text.trim().parse::<f64>().ok().filter(|v| v.is_finite())
        .ok_or_else(|| Error::Invalid(format!("历史数据包含无效数值：{text}")))
}

fn positive_header(lines: &[&str], expression: &str) -> Result<Option<f64>> {
    let expression = regex::Regex::new(expression).map_err(format_error)?;
    for line in lines {
        if let Some(capture) = expression.captures(line) {
            let value = number(&capture[1])?;
            if value <= 0. { return Err(Error::Invalid("历史数据采样率或周期必须为正数".into())); }
            return Ok(Some(value));
        }
    }
    Ok(None)
}

pub(crate) fn table(path: &Path, text: &str, cancel: &AtomicBool) -> Result<Option<Table>> {
    check_cancel(cancel)?;
    let lines: Vec<_> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    let first = lines.first().copied().unwrap_or("").trim().to_lowercase();
    if first.starts_with("period(ms)") { return hac_trace(path, &lines, cancel).map(Some); }
    if let Some(index) = lines.iter().take(80).position(|line| line.trim().eq_ignore_ascii_case("data:")) {
        let headers = csv_row(lines.get(index + 1).copied().unwrap_or(""))?;
        if headers.iter().any(|v| v.eq_ignore_ascii_case("magnitude response")) {
            return hac_transfer(path, &lines, index, headers, cancel).map(Some);
        }
    }
    let index_extension = path.extension().and_then(|value| value.to_str())
        .map_or(false, |value| value.eq_ignore_ascii_case("rpt") || value.eq_ignore_ascii_case("para"));
    if index_extension || first.contains("trace data file") {
        if let Some(merged) = cangfu_index(path, &lines, cancel)? { return Ok(Some(merged)); }
    }
    if first.contains("graphic_viewer") || first.contains("trace data file") {
        return cangfu(path, &lines, cancel).map(Some);
    }
    vibration_table(path, &lines, cancel)
}

fn name(path: &Path) -> String { path.file_name().unwrap_or_default().to_string_lossy().into() }

fn vibration_fields(line: &str) -> Vec<String> {
    let line = line.trim();
    if line.contains('\t') {
        return line.split('\t').map(|field| field.trim().into()).collect();
    }
    if let Some(delimiter) = [';', ','].into_iter().find(|delimiter| line.contains(*delimiter)) {
        return csv::ReaderBuilder::new().has_headers(false).trim(csv::Trim::All)
            .delimiter(delimiter as u8).from_reader(line.as_bytes()).records().next()
            .and_then(std::result::Result::ok)
            .map_or_else(Vec::new, |record| record.iter().map(String::from).collect());
    }
    line.split_whitespace().map(String::from).collect()
}

fn vibration_table(path: &Path, lines: &[&str], cancel: &AtomicBool) -> Result<Option<Table>> {
    let stem = path.file_stem().and_then(|value| value.to_str()).unwrap_or("").to_ascii_lowercase();
    let mut is_signal = stem.contains("_sine_") || stem.contains("_sff_");
    for line in lines.iter().take(24) {
        let text = line.to_ascii_lowercase();
        let fields = vibration_fields(&text);
        let sine_header = fields.len() >= 6 && fields.iter().any(|field| field.contains("_prox"))
            && fields.iter().any(|field| field.contains("_geo"));
        let feedforward_header = fields.len() >= 4 && fields.iter().any(|field| field == "x_acc[um/s^2]");
        if text.contains("sine test") || text.contains("feedforward signal test") || sine_header || feedforward_header {
            is_signal = true;
            break;
        }
    }
    let update_pattern = r"(?i)^\s*Update(?:\s+Rate)?\s*:\s*([-+0-9.eE]+)";
    let named_pairs = ["ivhf_", "ivhfa_", "ivhs_", "ivhsa_"].iter().any(|prefix| stem.starts_with(prefix));
    let update_header = lines.iter().take(60).any(|line| {
        line.split_once(':').is_some_and(|(key, _)| matches!(key.trim().to_ascii_lowercase().as_str(), "update" | "update rate"))
    });
    let numeric_row = |line: &str| {
        let fields = vibration_fields(line);
        if fields.is_empty() { return None; }
        fields.iter().map(|field| field.parse::<f64>().ok().filter(|value| value.is_finite())).collect::<Option<Vec<_>>>()
    };
    if !is_signal && !named_pairs && !(update_header && lines.iter().take(60)
        .any(|line| numeric_row(line).is_some_and(|row| row.len() == 12))) {
        return Ok(None);
    }
    let (start, width) = lines.iter().enumerate().find_map(|(index, line)| {
        let row = numeric_row(line)?;
        (is_signal || (row.len() >= 2 && row.len() % 2 == 0)).then_some((index, row.len()))
    }).ok_or_else(|| Error::Invalid("振动文件没有有效的数据段".into()))?;
    if width > 256 { return Err(Error::Invalid("振动文件通道数超过 256".into())); }
    let mut columns = vec![Vec::new(); width];
    for (index, line) in lines.iter().enumerate().skip(start) {
        if index % 1024 == 0 { check_cancel(cancel)?; }
        let values = numeric_row(line).filter(|row| row.len() == width)
            .ok_or_else(|| Error::Invalid(format!("振动文件第 {} 行列数或数值无效", index + 1)))?;
        if (columns[0].len() + 1).saturating_mul(width + 1) > 8_000_000 {
            return Err(Error::Invalid("振动文件超过 800 万单元格".into()));
        }
        for (column, value) in columns.iter_mut().zip(values) { column.push(value); }
    }
    let headers = lines[..start].iter().rev().find_map(|line| {
        let tokens = vibration_fields(line);
        let required = if is_signal { (width / 2).max(2) } else { width / 2 };
        (tokens.len() >= width && tokens[..width].iter()
            .filter(|token| token.bytes().any(|byte| byte.is_ascii_alphabetic())).count() >= required)
            .then(|| tokens[..width].to_vec())
    }).unwrap_or_else(|| (0..width).map(|index| {
        if is_signal { format!("Col {}", index + 1) } else {
            format!("Pair{}_{}", index / 2 + 1, if index % 2 == 0 { "in" } else { "out" })
        }
    }).collect());
    let headers = tables::normalize(&headers);
    let count = columns[0].len();
    let mut metadata = BTreeMap::new();
    let mut output_headers = vec![if is_signal { "sample_index".into() } else { "time_s".into() }];
    output_headers.extend(headers.clone());
    if is_signal {
        metadata.insert("import_kind".into(), "ivsa_signal".into());
        metadata.insert("plot_kind".into(), "xy".into());
        let rows = (0..count).map(|index| std::iter::once(Cell::Number((index + 1) as f64))
            .chain(columns.iter().map(|column| Cell::Number(column[index]))).collect()).collect();
        return Ok(Some(Table { name: name(path), headers: output_headers, rows, metadata }));
    }
    if count < 8 { return Err(Error::Invalid("配对频响计算至少需要 8 个样本".into())); }
    let update = positive_header(&lines[..start], update_pattern)?
        .ok_or_else(|| Error::Invalid("配对振动文件缺少 Update".into()))?;
    let rate = 5000. / update;
    static SAMPLES_PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    let samples_pattern = SAMPLES_PATTERN.get_or_init(|| {
        regex::Regex::new(r"(?i)^\s*Samples\s*:\s*([-+0-9.eE]+)").expect("valid static regex")
    });
    let samples = lines[..start].iter().find_map(|line| {
        samples_pattern.captures(line).and_then(|capture| capture[1].parse::<f64>().ok())
            .filter(|samples| samples.is_finite() && *samples >= 8.)
    });
    let block = samples.map_or(2048, |samples| samples.round() as usize).min(count);
    let source = path.to_string_lossy().into_owned();
    let mut curves = Vec::with_capacity(width / 2);
    for (pair_index, pair) in columns.chunks_exact(2).enumerate() {
        check_cancel(cancel)?;
        let estimate = vna_core::dsp::welch(&pair[0], &pair[1], rate, block, 0.,
            vna_core::dsp::Window::HannSymmetric, false)?;
        let left = &headers[pair_index * 2];
        let right = &headers[pair_index * 2 + 1];
        let common: String = left.chars().zip(right.chars()).take_while(|(left, right)| left == right)
            .map(|(value, _)| value).collect();
        let label = common.trim_end_matches(['_', '-', '/', ' ']);
        let (_, reference_unit) = external_import::label_unit(left);
        let (_, response_unit) = external_import::label_unit(right);
        let mut provenance = Provenance {
            description: "配对时域 Matlab tfestimate".into(), source_files: vec![source.clone()],
            metadata: BTreeMap::from([("sample_rate_hz".into(), json!(rate)), ("fft_size".into(), json!(block)),
                ("reference_column".into(), json!(left)), ("response_column".into(), json!(right))]),
            ..Default::default()
        };
        crate::point_map::set_transfer_channels(&mut provenance.metadata, pair_index * 2 + 1,
            pair_index * 2 + 2, &reference_unit, &response_unit);
        let curve = WorkspaceCurve {
            id: 0, name: if label.is_empty() { left.clone() } else { label.into() }, trace: TraceKind::Frf,
            unit: if response_unit.is_empty() || reference_unit.is_empty() { String::new() }
                else { format!("{response_unit}/{reference_unit}") },
            data: CurveData::Complex { x: estimate.frequencies[1..].to_vec(),
                y: estimate.frf[1..].iter().map(|value| (value.re.is_finite() && value.im.is_finite()).then_some(*value)).collect() },
            provenance,
            nonpositive_clipped: false,
        };
        curve.data.validate()?;
        curves.push(curve);
    }
    let rows = (0..count).map(|index| std::iter::once(Cell::Number(index as f64 / rate))
        .chain(columns.iter().map(|column| Cell::Number(column[index]))).collect()).collect();
    metadata.extend([("import_kind".into(), "ivh_transfer".into()), ("plot_kind".into(), "time".into()),
        ("sample_rate".into(), rate.to_string()), ("update".into(), update.to_string()),
        ("native_attached_curves".into(), serde_json::to_string(&curves)?)]);
    Ok(Some(Table { name: name(path), headers: output_headers, rows, metadata }))
}

fn cangfu_index(path: &Path, lines: &[&str], cancel: &AtomicBool) -> Result<Option<Table>> {
    static REFERENCE_PATTERN: OnceLock<regex::Regex> = OnceLock::new();
    let reference_pattern = REFERENCE_PATTERN.get_or_init(|| {
        regex::Regex::new(r#"(?i)(?:"([^"]+\.dat)"|([^\s";]+\.dat))\s*;?\s*$"#).expect("valid static regex")
    });
    let mut references = lines.iter().filter_map(|line| {
        let capture = reference_pattern.captures(line)?;
        capture.get(1).or_else(|| capture.get(2)).map(|value| value.as_str())
    }).peekable();
    if references.peek().is_none() { return Ok(None); }
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    let mut seen = HashSet::new();
    let mut inputs = Vec::new();
    let mut total_cells = 0usize;
    let mut channel_count = 0usize;
    for reference in references {
        check_cancel(cancel)?;
        let normalized = reference.replace('\\', "/");
        let tail = Path::new(&normalized);
        let leaf = tail.file_name().ok_or_else(|| Error::Invalid("苍孚索引中的数据文件名无效".into()))?;
        let mut candidates = Vec::new();
        if tail.components().all(|component| matches!(component, Component::CurDir | Component::Normal(_))) {
            candidates.push(parent.join(tail));
        }
        if let Some((_, relative)) = normalized.split_once("Ctrl_Error_Trace_Data/") {
            let relative = Path::new(relative);
            if relative.components().all(|component| matches!(component, Component::Normal(_))) {
                candidates.push(parent.join("Ctrl_Error_Trace_Data").join(relative));
            }
        }
        candidates.push(parent.join(leaf));
        let referenced = candidates.into_iter().filter_map(|candidate| candidate.canonicalize().ok())
            .find(|candidate| candidate.starts_with(&parent) && candidate.is_file())
            .ok_or_else(|| Error::Invalid(format!("苍孚索引缺少配套数据文件：{reference}")))?;
        if !seen.insert(referenced.clone()) { continue; }
        let text = tables::read_text(&referenced)?;
        let data: Vec<_> = text.lines().filter(|line| !line.trim().is_empty()).collect();
        let input = cangfu(&referenced, &data, cancel)?;
        channel_count += input.headers.len() - 1;
        total_cells += input.headers.len() * input.rows.len();
        if channel_count > 256 || total_cells > 8_000_000 {
            return Err(Error::Invalid("苍孚索引的累计通道或样本数超过导入上限".into()));
        }
        let relative = referenced
            .strip_prefix(&parent)
            .map_err(|_| Error::Invalid(format!("苍孚索引引用路径超出目录：{reference}")))?
            .to_path_buf();
        inputs.push((relative, input));
    }

    let Some((_, reference)) = inputs.first() else {
        return Ok(None);
    };
    let rate = number(&reference.metadata["sample_rate"])?;
    let count = inputs.iter().map(|(_, input)| input.rows.len()).min().unwrap_or(0);
    if count == 0 {
        return Err(Error::Invalid("苍孚索引引用的数据为空".into()));
    }
    let axis = |input: &Table, index: usize| -> Result<f64> {
        input.rows.get(index)
            .and_then(|row| row.first())
            .and_then(|cell| cell.number())
            .ok_or_else(|| Error::Invalid("苍孚记录缺少有效时间列".into()))
    };
    let ref_start = axis(reference, 0)?;
    let mut headers = vec!["time_s".into()];
    let mut rows = Vec::with_capacity(count);
    for index in 0..count {
        rows.push(vec![Cell::Number(axis(reference, index)? - ref_start)]);
    }
    let mut source_names: Vec<PathBuf> = vec![];
    for (source, mut input) in inputs {
        check_cancel(cancel)?;
        let source_rate = number(&input.metadata["sample_rate"])?;
        let start = axis(&input, 0)?;
        let width = input.headers.len().saturating_sub(1);
        let stem = source.file_stem().unwrap_or_default().to_string_lossy();
        headers.extend(input.headers.drain(1..).map(|header| format!("{stem}_{header}")));
        if (rate - source_rate).abs() > rate * 1e-8 {
            return Err(Error::Invalid(format!("苍孚索引引用了采样率不同的数据：{}", source.display())));
        }
        for (row_index, (target, values)) in rows.iter_mut().zip(input.rows.into_iter()).enumerate() {
            if row_index % 4096 == 0 { check_cancel(cancel)?; }
            let expected = (row_index as f64) / rate;
            let sample_time = values.first().and_then(|cell| cell.number())
                .ok_or_else(|| Error::Invalid(format!("苍孚记录缺少时间值：{}", source.display())))?;
            if (sample_time - start - expected).abs() > 1e-4 / rate {
                return Err(Error::Invalid(format!("苍孚记录缺少样本或时间网格不均匀：{}", source.display())));
            }
            target.extend(values.into_iter().skip(1).take(width));
        }
        source_names.push(source);
    }
    Ok(Some(Table {
        name: name(path),
        headers: tables::normalize(&headers),
        rows,
        metadata: BTreeMap::from([
            ("import_kind".into(), "cangfu_trace".into()),
            ("cangfu_source".into(), "index_file".into()),
            ("sample_rate".into(), rate.to_string()),
            ("referenced_files".into(), serde_json::to_string(&source_names)?),
            ("plot_kind".into(), "time".into()),
        ]),
    }))
}

pub const HAC_GROUPS: [&str; 7] = ["位移", "速度", "前馈", "温度", "WS", "Motor", "P"];

pub fn hac_group_indices(headers: &[String], group: &str) -> Vec<usize> {
    let group = group.to_ascii_lowercase();
    headers.iter().enumerate().filter_map(|(index, name)| {
        let name = name.trim().to_ascii_lowercase();
        let matched = if group == "p" {
            name.strip_prefix('p').is_some_and(|tail| tail.starts_with(|character: char| character.is_ascii_digit()))
        } else {
            name.starts_with(&group)
        };
        matched.then_some(index)
    }).collect()
}

fn hac_trace(path: &Path, lines: &[&str], cancel: &AtomicBool) -> Result<Table> {
    if lines.len() < 4 { return Err(Error::Invalid("HAC 时域文件过短".into())); }
    let period = csv_row(lines[0])?;
    let period = number(period.get(1).ok_or_else(|| Error::Invalid("HAC 缺少 Period(ms)".into()))?)?;
    if period <= 0. { return Err(Error::Invalid("HAC 采样周期必须为正数".into())); }
    let mut headers = csv_row(lines[1])?;
    while headers.last().map_or(false, |v| v.is_empty()) { headers.pop(); }
    if headers.len() < 2 || !headers[0].eq_ignore_ascii_case("time") {
        return Err(Error::Invalid("HAC 缺少 time 和通道表头".into()));
    }
    let mut rows = Vec::new();
    let mut timestamps = Vec::new();
    for (index, line) in lines.iter().enumerate().skip(2) {
        check_cancel(cancel)?;
        let mut values = csv_row(line)?;
        while values.last().map_or(false, |v| v.is_empty()) { values.pop(); }
        if values.len() != headers.len() {
            return Err(Error::Invalid(format!("HAC 第 {} 行列数不一致，未静默丢弃数据", index + 1)));
        }
        timestamps.push(values[0].clone());
        let mut row = vec![Cell::Empty];
        row.extend(values.iter().skip(1).map(|v| number(v).map(Cell::Number)).collect::<Result<Vec<_>>>()?);
        rows.push(row);
        if rows.len().saturating_mul(headers.len()) > 8_000_000 {
            return Err(Error::Invalid("HAC 数据超过 800 万单元格".into()));
        }
    }
    let parsed: Option<Vec<f64>> = timestamps.iter()
        .map(|value| external_import::timestamp(&Cell::Text(value.clone()))).collect();
    let time: Vec<_> = parsed.unwrap_or_else(|| (0..rows.len()).map(|i| i as f64 * period / 1000.).collect());
    if time.windows(2).any(|p| p[1] <= p[0]) {
        return Err(Error::Invalid("HAC 时间戳没有严格递增，未排序或补零".into()));
    }
    let regular = time.windows(2).all(|p| (p[1] - p[0] - period / 1000.).abs() <= 1e-6f64.max(period / 1000. * 1e-4));
    for (row, time) in rows.iter_mut().zip(time) { row[0] = Cell::Number(time); }
    headers[0] = "time_s".into();
    let mut metadata = BTreeMap::from([
        ("import_kind".into(), "hac_trace".into()),
        ("sample_rate".into(), (1000. / period).to_string()),
        ("period_ms".into(), period.to_string()),
        ("raw_time_text".into(), serde_json::to_string(&timestamps)?),
        ("plot_kind".into(), if regular { "time" } else { "log" }.into()),
    ]);
    if !regular { metadata.insert("warning".into(), "HAC 时间戳存在采样间隔缺口，仅作为日志曲线导入".into()); }
    Ok(Table { name: name(path), headers: tables::normalize(&headers), rows, metadata })
}

fn hac_transfer(path: &Path, lines: &[&str], start: usize, headers: Vec<String>, cancel: &AtomicBool) -> Result<Table> {
    for required in ["frequency", "magnitude response", "phase response", "coherence"] {
        if !headers.iter().any(|v| v.eq_ignore_ascii_case(required)) {
            return Err(Error::Invalid(format!("HAC 传递函数缺少 {required} 列")));
        }
    }
    if headers.len() < 6 { return Err(Error::Invalid("HAC 传递函数缺少原始信号列".into())); }
    let mut rows = vec![];
    for (index, line) in lines.iter().enumerate().skip(start + 2) {
        check_cancel(cancel)?;
        let mut values = csv_row(line)?;
        while values.last().map_or(false, |v| v.is_empty()) { values.pop(); }
        if values.len() != headers.len() {
            return Err(Error::Invalid(format!("HAC 传递函数第 {} 行列数不一致", index + 1)));
        }
        rows.push(values.iter().map(|v| number(v).map(Cell::Number)).collect::<Result<Vec<_>>>()?);
        if rows.len().saturating_mul(headers.len()) > 8_000_000 {
            return Err(Error::Invalid("HAC 传递函数超过 800 万单元格".into()));
        }
    }
    let raw_header = lines[..start].join("\n");
    let mut metadata = BTreeMap::from([
        ("import_kind".into(), "hac_transfer".into()),
        ("raw_header".into(), raw_header),
    ]);
    if let Some(rate) = positive_header(&lines[..start], r"(?i)^\s*sample frequency\s*:\s*([-+0-9.eE]+)")? {
        metadata.insert("sample_rate".into(), rate.to_string());
    }
    Ok(Table { name: name(path), headers: tables::normalize(&headers), rows, metadata })
}

pub(crate) fn import_hac_transfer(path: &Path, table: Table, options: &Options, cancel: &AtomicBool) -> Result<Imported> {
    check_cancel(cancel)?;
    if !matches!(options.kind, Kind::Auto | Kind::Frf) || options.axis_column.is_some()
        || !options.infer_axis || !options.value_columns.is_empty() {
        return Err(Error::Invalid("HAC 传递函数按文件定义同时导入原始信号、复数 FRF 和相干性；请使用自动类型及默认列".into()));
    }
    let find = |key: &str| table.headers.iter().position(|v| v.eq_ignore_ascii_case(key))
        .ok_or_else(|| Error::Invalid(format!("HAC 传递函数缺少 {key}")));
    let frequency = find("frequency")?;
    let magnitude = find("magnitude response")?;
    let phase = find("phase response")?;
    let coherence = find("coherence")?;
    if table.rows.len() < 2 { return Err(Error::Invalid("HAC 传递函数至少需要两个频率点".into())); }
    let values = |column: usize| table.rows.iter().map(|r| r[column].number()
        .ok_or_else(|| Error::Invalid("HAC 传递函数数值缺失".into()))).collect::<Result<Vec<_>>>();
    let frequencies = values(frequency)?;
    if frequencies[0] < 0. || frequencies.windows(2).any(|p| p[1] <= p[0]) {
        return Err(Error::Invalid("HAC 频率必须为非负且严格递增".into()));
    }
    let transfer: Vec<_> = values(magnitude)?.into_iter().zip(values(phase)?)
        .map(|(db, phase)| Some(Complex64::from_polar(10f64.powf(db / 20.), phase.to_radians()))).collect();
    let coherence = values(coherence)?;
    if coherence.iter().any(|v| *v < -1e-9 || *v > 1.000001) {
        return Err(Error::Invalid("HAC 相干性不在 0 到 1 范围内".into()));
    }
    let mut provenance = Provenance { description: "HAC 实测复数传递函数与相干性".into(),
        source_files: vec![path.to_string_lossy().into()],
        metadata: BTreeMap::from([("source_metadata".into(), json!(table.metadata))]), ..Default::default() };
    crate::point_map::set_transfer_channels(&mut provenance.metadata, 1, 2,
        if options.unit.is_empty() { "V" } else { "" }, if options.unit.is_empty() { "V" } else { "" });
    let curves = vec![
        WorkspaceCurve { id: 0, name: format!("{} / {}", table.headers[1], table.headers[0]),
            trace: TraceKind::Frf, unit: if options.unit.is_empty() { "V/V".into() } else { options.unit.clone() },
            data: CurveData::Complex { x: frequencies.clone(), y: transfer },
            provenance: provenance.clone(), nonpositive_clipped: false },
        WorkspaceCurve { id: 0, name: format!("{} 相干性", table.headers[1]),
            trace: TraceKind::Coherence, unit: String::new(),
            data: CurveData::Real { x: frequencies, y: coherence.into_iter().map(Some).collect() },
            provenance, nonpositive_clipped: false },
    ];
    for curve in &curves { curve.data.validate()?; }
    let mut warnings = vec![];
    let dataset = if let Some(rate) = table.metadata.get("sample_rate") {
        let dataset = Dataset { title: name(path), sample_rate: number(rate)?,
            channel_names: table.headers[..2].to_vec(), values: vec![values(0)?, values(1)?],
            units: vec!["V".into(); 2],
            metadata: BTreeMap::from([("import_kind".into(), json!("hac_transfer")),
                ("raw_header".into(), json!(table.metadata.get("raw_header")))]) };
        dataset.frame(0, 0, dataset.values[0].len())?;
        Some(std::sync::Arc::new(dataset))
    } else {
        warnings.push("HAC 未声明实际采样率，保留原始表格但不推测时域采样率".into());
        None
    };
    check_cancel(cancel)?;
    Ok(Imported { kind: Kind::Frf, source: path.to_string_lossy().into(), table,
        dataset, curves, warnings, options: None })
}

fn cangfu(path: &Path, lines: &[&str], cancel: &AtomicBool) -> Result<Table> {
    let numeric = |line: &str| -> Option<Vec<f64>> {
        let values: Option<Vec<_>> = line.split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .filter(|v| !v.is_empty()).map(|v| v.parse::<f64>().ok().filter(|v| v.is_finite())).collect();
        values.filter(|v| v.len() >= 2)
    };
    let (start, width) = lines
        .iter()
        .enumerate()
        .find_map(|(index, line)| numeric(line).map(|values| (index, values.len())))
        .ok_or_else(|| Error::Invalid("Cangfu 文件未找到数值数据行".into()))?;
    if width > 257 { return Err(Error::Invalid("Cangfu 通道数超过 256".into())); }
    let mut rows = vec![];
    for (index, line) in lines.iter().enumerate().skip(start) {
        check_cancel(cancel)?;
        let row = numeric(line).filter(|v| v.len() == width)
            .ok_or_else(|| Error::Invalid(format!("Cangfu 第 {} 行无效或缺少通道", index + 1)))?;
        rows.push(row);
        if rows.len().saturating_mul(width) > 8_000_000 { return Err(Error::Invalid("Cangfu 数据过大".into())); }
    }
    if rows.len() < 2 || rows.windows(2).any(|p| p[1][0] <= p[0][0]) {
        return Err(Error::Invalid("Cangfu 样本索引必须至少两个且严格递增".into()));
    }
    let scalar = r"([-+]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][-+]?\d+)?)";
    let rate = positive_header(&lines[..start], &format!(r"(?i)sample\s*(?:rate|frequency)\s*[:=]\s*{scalar}"))?;
    let period = positive_header(&lines[..start], &format!(r"(?i)period\s*\(?\s*ms\s*\)?\s*[:=]\s*{scalar}"))?;
    let rate = rate.or_else(|| period.map(|v| 1000. / v)).unwrap_or_else(|| {
        let mut differences: Vec<_> = rows.windows(2).map(|p| p[1][0] - p[0][0]).collect();
        differences.sort_by(f64::total_cmp);
        let n = differences.len();
        1. / if n % 2 == 0 { (differences[n / 2 - 1] + differences[n / 2]) / 2. } else { differences[n / 2] }
    });
    static IDENTIFIER: OnceLock<regex::Regex> = OnceLock::new();
    let identifier = IDENTIFIER.get_or_init(|| {
        regex::Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("valid static regex")
    });
    let names: Vec<_> = lines[..start].iter().map(|v| v.trim()).filter(|v| identifier.is_match(v)).collect();
    let units: Vec<_> = lines[..start].iter().map(|v| v.trim())
        .filter(|v| v.starts_with('[') && v.ends_with(']')).collect();
    let mut headers = vec!["time_s".into()];
    for channel in 0..width - 1 {
        let label = if names.len() >= width - 1 { names[names.len() - (width - 1) + channel].to_string() }
            else { format!("Ch {}", channel + 1) };
        headers.push(format!("{label}{}", units.get(channel).copied().unwrap_or("")));
    }
    let sample_index: Vec<_> = rows.iter().map(|r| r[0]).collect();
    let rows = rows.into_iter().map(|mut row| { row[0] /= rate; row.into_iter().map(Cell::Number).collect() }).collect();
    Ok(Table { name: name(path), headers: tables::normalize(&headers), rows,
        metadata: BTreeMap::from([("import_kind".into(), "cangfu_trace".into()),
            ("sample_rate".into(), rate.to_string()), ("sample_index".into(), serde_json::to_string(&sample_index)?),
            ("raw_header".into(), lines[..start].join("\n")), ("plot_kind".into(), "time".into())]) })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hac_bad_rows_and_cancel_cannot_silently_remove_samples() {
        let path = Path::new("hac.csv");
        let text = "Period(ms),10\ntime,X[V]\nunknown,1\nunknown2,2\nunknown3,3\n";
        let cancel = AtomicBool::new(false);
        let parsed = table(path, text, &cancel).unwrap().unwrap();
        let data = external_import::from_table(path, parsed, &Options::default(), &cancel).unwrap().dataset.unwrap();
        assert_eq!(data.sample_rate, 100.);
        assert_eq!(data.values, vec![vec![1., 2., 3.]]);
        assert!(table(path, &text.replace("unknown2,2", "unknown2,nan"), &cancel).is_err());
        assert!(table(path, text, &AtomicBool::new(true)).is_err());
    }
    #[test]
    fn hac_real_timestamp_gap_is_kept_as_log_instead_of_uniform_fft() {
        let path = Path::new("gap.csv");
        let cancel = AtomicBool::new(false);
        let parsed = table(path, "Period(ms),10\ntime,Motor_A[V],P7[V],Probe[V],位移X[um]\n2026-11-18 01:00:00.000,1,2,3,4\n2026-11-18 01:00:00.010,2,3,4,5\n2026-11-18 01:00:00.030,3,4,5,6", &cancel).unwrap().unwrap();
        let imported = external_import::from_table(path, parsed, &Options::default(), &cancel).unwrap();
        assert!(imported.dataset.is_none());
        assert_eq!(imported.kind, Kind::Log);
        assert!(matches!(&imported.curves[0].data, CurveData::Real { x, .. } if x.len() == 3));
        let headers = imported.table.headers[1..].to_vec();
        let source = crate::sensor_logs::source(path, headers.clone(), &imported.table, 0).unwrap();
        let groups: Vec<_> = source.groups.iter().map(|group| (group.name.as_str(), group.indices.as_slice())).collect();
        assert_eq!(groups, [("位移", &[3][..]), ("Motor", &[0]), ("P", &[1]), ("All Channels", &[0, 1, 2, 3])]);
        assert_eq!(hac_group_indices(&headers, "P"), [1]);
    }
}
