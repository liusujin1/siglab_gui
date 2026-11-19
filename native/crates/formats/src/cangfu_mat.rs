use crate::{
    mat::{MatReader, MatValue},
    tables::{self, Cell, Table},
};
use std::{collections::BTreeMap, path::Path, sync::atomic::{AtomicBool, Ordering}};
use vna_core::{
    dsp::{self, Window},
    traces::TraceKind,
    workspace::{CurveData, Provenance, WorkspaceCurve},
    Error, Result,
};

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(Error::Invalid("已取消苍孚 MAT 导入".into())) }
    else { Ok(()) }
}

pub fn sidecar(path: &Path, text: &str, cancel: &AtomicBool) -> Result<Option<Table>> {
    if !path.extension().and_then(|ext| ext.to_str()).map_or(false, |ext| ext.eq_ignore_ascii_case("txt")) {
        return Ok(None);
    }
    let title = text.lines().find(|line| !line.trim().is_empty()).unwrap_or("").trim().to_ascii_lowercase();
    check_cancel(cancel)?;
    let mat = path.with_extension("mat");
    if title != "independent tracing" && title != "open loop transfer function test"
        && !(mat.is_file() && title.contains("transfer function")) {
        return Ok(None);
    }
    let values = MatReader::open(&mat)?.read_all()?;
    table_with_sidecar(&mat, &values, text, cancel)?
        .map(Some).ok_or_else(|| Error::Invalid("配套 MAT 中缺少 trace_data 和 trace_info".into()))
}

pub fn table(path: &Path, values: &BTreeMap<String, MatValue>, cancel: &AtomicBool) -> Result<Option<Table>> {
    if !values.contains_key("trace_data") || !values.contains_key("trace_info") { return Ok(None); }
    let sidecar = path.with_extension("txt");
    let text = if sidecar.is_file() { tables::read_text(&sidecar)? } else { String::new() };
    table_with_sidecar(path, values, &text, cancel)
}

fn table_with_sidecar(path: &Path, values: &BTreeMap<String, MatValue>, text: &str,
    cancel: &AtomicBool) -> Result<Option<Table>> {
    check_cancel(cancel)?;
    let (Some(data), Some(info)) = (values.get("trace_data"), values.get("trace_info")) else { return Ok(None) };
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let title = lines.next().unwrap_or("");
    let sidecar: BTreeMap<_, _> = lines.filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim())).collect();
    let filename = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    let mode = info.field("type").map(MatValue::text).unwrap_or("").trim().to_ascii_lowercase();
    let number = |field: Option<&MatValue>| -> Option<f64> {
        let value = field?;
        let number = value.numbers().first().copied().or_else(|| value.text().trim().parse().ok())?;
        (number.is_finite() && number > 0.).then_some(number)
    };
    let mut metadata = BTreeMap::from([
        ("import_kind".into(), "cangfu_trace".into()),
        ("source_mat".into(), path.to_string_lossy().into_owned()),
        ("sidecar_title".into(), title.into()),
    ]);
    let fields: Vec<_> = match data {
        MatValue::Struct { values, .. } => values.iter().collect(),
        MatValue::Cell { values, .. } => values.iter().filter_map(MatValue::fields).collect(),
        _ => vec![],
    };
    if mode.starts_with("independent") || title.eq_ignore_ascii_case("independent tracing")
        || fields.iter().any(|field| field.contains_key("trace")) {
        let mut channels = Vec::new();
        let mut headers = vec!["time_s".into()];
        let mut rate: Option<f64> = None;
        for (index, field) in fields.iter().enumerate() {
            check_cancel(cancel)?;
            let Some(MatValue::Numeric { real, imaginary, .. }) = field.get("trace") else { continue };
            if real.len() < 2 || !imaginary.is_empty() || real.iter().any(|sample| !sample.is_finite()) {
                return Err(Error::Invalid("苍孚独立时域通道包含无效数据".into()));
            }
            if let Some(current) = number(field.get("fs")) {
                if rate.map_or(false, |prior| (prior - current).abs() > prior * 1e-8) {
                    return Err(Error::Invalid("苍孚独立时域记录的通道采样率不同".into()));
                }
                rate.get_or_insert(current);
            }
            let signal = field.get("signal").map(MatValue::text).unwrap_or("").trim();
            let fallback = format!("trace{:02}", index + 1);
            let sidecar_key = format!("trace{}", index + 1);
            let label = if signal.is_empty() || signal.eq_ignore_ascii_case("undefined") {
                sidecar.get(&sidecar_key).copied().unwrap_or(&fallback)
            } else { signal };
            headers.push(label.into());
            channels.push(real);
        }
        let count = channels.iter().map(|channel| channel.len()).min()
            .ok_or_else(|| Error::Invalid("苍孚独立 MAT 缺少有效时域通道".into()))?;
        if count > 1_048_576 || channels.len() > 256 || count * headers.len() > 8_000_000 {
            return Err(Error::Invalid("苍孚独立 MAT 超过样本上限".into()));
        }
        let rate = rate.or_else(|| number(info.field("fs"))).unwrap_or(1.);
        let mut rows = Vec::with_capacity(count);
        for index in 0..count {
            if index % 4096 == 0 { check_cancel(cancel)?; }
            rows.push(std::iter::once(Cell::Number(index as f64 / rate))
                .chain(channels.iter().map(|channel| Cell::Number(channel[index]))).collect());
        }
        metadata.extend([("cangfu_source".into(), "mat_independent".into()),
            ("sample_rate".into(), rate.to_string()), ("plot_kind".into(), "time".into())]);
        return Ok(Some(Table { name: filename, headers: tables::normalize(&headers), rows, metadata }));
    }

    let rate = number(info.field("fs")).or_else(|| sidecar.get("sampling frequency").and_then(|value| {
        let rate: f64 = value.split_whitespace().next()?.parse().ok()?;
        (rate.is_finite() && rate > 0.).then_some(rate)
    })).unwrap_or(1.);
    let elements = data.elements();
    let [excitation, response, ..] = elements.as_slice() else {
        return Err(Error::Invalid("苍孚环路 MAT 缺少激励或响应".into()));
    };
    let (excitation_count, excitation) = matrix_columns(excitation)?;
    let (response_count, response) = matrix_columns(response)?;
    let block = excitation_count.min(response_count);
    let repeats = excitation.len().min(response.len());
    if block < 8 || repeats == 0 || block * repeats > 8_000_000 {
        return Err(Error::Invalid("苍孚环路记录的长度或重复次数无效".into()));
    }
    let mut input = Vec::with_capacity(block * repeats);
    let mut output = Vec::with_capacity(block * repeats);
    for (excitation, response) in excitation.iter().zip(&response) {
        check_cancel(cancel)?;
        for (&source, &target) in excitation[..block].iter().zip(&response[..block]) {
            if source.is_finite() && target.is_finite() {
                input.push(source);
                output.push(target);
            }
        }
    }
    if input.len() < block { return Err(Error::Invalid("苍孚环路记录缺少有效样本".into())); }
    let estimate = dsp::welch(&input, &output, rate, block, 0., Window::HannSymmetric, false)?;
    check_cancel(cancel)?;
    let loop_info = info.field("loopinfo").map(MatValue::text).filter(|value| !value.trim().is_empty()).unwrap_or(title);
    let mut loop_name = info.field("loop").map(MatValue::text).unwrap_or("").trim();
    let mut axis = info.field("axis_str").map(MatValue::text).unwrap_or("").trim();
    if let Some((name, direction)) = loop_info.split_once(':') {
        if !name.trim().is_empty() { loop_name = name.trim(); }
        if !direction.trim().is_empty() { axis = direction.trim(); }
    }
    let prefix = [loop_name, axis].into_iter().filter(|value| !value.is_empty()).collect::<Vec<_>>().join(" ");
    let label = format!("{} 传递函数", if prefix.is_empty() { "Cangfu" } else { &prefix });
    let rows: Vec<_> = estimate.frequencies.iter().zip(estimate.frf).zip(estimate.coherence)
        .filter(|((frequency, transfer), coherence)| **frequency > 0. && transfer.re.is_finite()
            && transfer.im.is_finite() && coherence.is_finite())
        .map(|((frequency, transfer), coherence)| [*frequency, transfer.re, transfer.im, coherence]
            .into_iter().map(Cell::Number).collect()).collect();
    if rows.is_empty() { return Err(Error::Invalid("苍孚环路记录无法计算有效传递函数".into())); }
    metadata.extend([("cangfu_source".into(), "mat_loop_tf".into()),
        ("sample_rate".into(), rate.to_string()), ("cangfu_average_count".into(), repeats.to_string()),
        ("plot_kind".into(), "transfer".into())]);
    Ok(Some(Table { name: filename, headers: vec!["frequency_hz".into(),
        format!("{label} 实部"), format!("{label} 虚部"), "相干性".into()], rows, metadata }))
}

fn matrix_columns(value: &MatValue) -> Result<(usize, Vec<&[f64]>)> {
    let MatValue::Numeric { dims, real, imaginary } = value else {
        return Err(Error::Invalid("苍孚环路记录必须是实数矩阵".into()));
    };
    if !imaginary.is_empty() || dims.len() != 2 || dims.contains(&0) {
        return Err(Error::Invalid("苍孚环路记录的矩阵维度无效".into()));
    }
    let count = if dims[0] == 1 { dims[1] } else { dims[0] };
    Ok((count, real.chunks_exact(count).filter(|column| column.iter().any(|value| value.is_finite())).collect()))
}

pub fn transfer_curves(path: &Path, table: &Table, cancel: &AtomicBool) -> Result<Vec<WorkspaceCurve>> {
    use num_complex::Complex64;
    if table.headers.len() != 4 || table.rows.iter().any(|row| row.len() != 4) {
        return Err(Error::Invalid("苍孚环路传递函数表格列数无效".into()));
    }
    let mut frequency = Vec::with_capacity(table.rows.len());
    let mut transfer = Vec::with_capacity(table.rows.len());
    let mut coherence = Vec::with_capacity(table.rows.len());
    for (index, row) in table.rows.iter().enumerate() {
        if index % 4096 == 0 { check_cancel(cancel)?; }
        let value = |column: usize| row[column].number()
            .ok_or_else(|| Error::Invalid("苍孚环路传递函数表格包含无效数据".into()));
        frequency.push(value(0)?);
        transfer.push(Some(Complex64::new(value(1)?, value(2)?)));
        coherence.push(Some(value(3)?));
    }
    if frequency.first().map_or(true, |value| *value <= 0.) {
        return Err(Error::Invalid("苍孚环路传递函数频率必须为正".into()));
    }
    let provenance = Provenance { description: "Cangfu get_looptf".into(),
        source_files: vec![path.to_string_lossy().into_owned()], ..Default::default() };
    let label = table.headers[1].trim_end_matches(" 实部");
    let curves = vec![
        WorkspaceCurve { id: 0, name: label.into(), trace: TraceKind::Frf, unit: String::new(),
            data: CurveData::Complex { x: frequency.clone(), y: transfer }, provenance: provenance.clone(),
            nonpositive_clipped: false },
        WorkspaceCurve { id: 0, name: format!("{label} 相干性"), trace: TraceKind::Coherence, unit: String::new(),
            data: CurveData::Real { x: frequency, y: coherence }, provenance, nonpositive_clipped: false },
    ];
    for curve in &curves { curve.data.validate()?; }
    Ok(curves)
}
