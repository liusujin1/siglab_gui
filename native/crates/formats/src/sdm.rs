use crate::tables::{Cell, Table};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{collections::BTreeMap, fs::File, io::Read, path::Path, sync::atomic::{AtomicBool, Ordering}};
use vna_core::{traces::TraceKind, workspace::{CurveData, Provenance, WorkspaceCurve}, Error, Result};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct Sampling {
    pub sample_frequency_hz: f64,
    pub update_rate: u32,
}

impl Sampling {
    pub fn effective_rate(self) -> Result<f64> {
        let effective = self.sample_frequency_hz / f64::from(self.update_rate);
        if !(1e-6..=100_000_000.).contains(&self.sample_frequency_hz) ||
            !(1..=1_000_000).contains(&self.update_rate) || effective < 1e-6 {
            return Err(Error::Invalid("SDM 采样频率或更新倍率无效".into()));
        }
        Ok(effective)
    }
}

pub fn automatic_sampling(table: &Table) -> Option<Sampling> {
    if table.metadata.get("import_kind")?.as_str() != "ide_sdm" { return None; }
    let metadata = &table.metadata;
    if let Some(frequency) = metadata.get("header_sample_frequency_hz").and_then(|value| value.parse().ok()) {
        let update_rate = metadata.get("header_update_rate").and_then(|value| value.parse().ok()).unwrap_or(1);
        return Some(Sampling { sample_frequency_hz: frequency, update_rate });
    }
    Some(Sampling { sample_frequency_hz: metadata.get("sample_rate")?.parse().ok()?, update_rate: 1 })
}

pub(crate) fn apply_sampling(table: &mut Table, sampling: Sampling, cancel: &AtomicBool) -> Result<()> {
    if automatic_sampling(table).is_none() {
        return Err(Error::Invalid("采样频率和更新倍率仅适用于 IDE SDM".into()));
    }
    let rate = sampling.effective_rate()?;
    let sample_count = table.rows.len();
    if !(64..=1_048_576).contains(&sample_count) || table.headers.first().map(String::as_str) != Some("time_s") {
        return Err(Error::Invalid("SDM 时域表格形状无效".into()));
    }
    let encoded = table.metadata.get("native_attached_curves")
        .ok_or_else(|| Error::Invalid("SDM 表格缺少存档频谱".into()))?;
    let mut curves: Vec<WorkspaceCurve> = serde_json::from_str(encoded)?;
    let frequency_step = rate / sample_count as f64;
    let resize_axis = |frequency: &mut Vec<f64>| -> Result<()> {
        if frequency.len() != sample_count / 2 {
            return Err(Error::Invalid("SDM 存档频谱点数与时程不一致".into()));
        }
        for (index, value) in frequency.iter_mut().enumerate() {
            if index % 4096 == 0 { check(cancel)?; }
            *value = index as f64 * frequency_step;
        }
        Ok(())
    };
    for curve in &mut curves {
        check(cancel)?;
        match &mut curve.data {
            CurveData::Real { x, .. } | CurveData::Complex { x, .. } => resize_axis(x)?,
        }
        curve.provenance.metadata.insert("sample_frequency_hz".into(), json!(sampling.sample_frequency_hz));
        curve.provenance.metadata.insert("update_rate".into(), json!(sampling.update_rate));
        curve.provenance.metadata.insert("effective_sample_rate_hz".into(), json!(rate));
        curve.data.validate()?;
    }
    for (index, row) in table.rows.iter_mut().enumerate() {
        if index % 4096 == 0 { check(cancel)?; }
        let time = row.first_mut().ok_or_else(|| Error::Invalid("SDM 表格缺少横轴".into()))?;
        *time = Cell::Number(index as f64 / rate);
    }
    table.metadata.insert("sample_rate".into(), rate.to_string());
    table.metadata.insert("sdm_sampling".into(), serde_json::to_string(&sampling)?);
    table.metadata.insert("native_attached_curves".into(), serde_json::to_string(&curves)?);
    Ok(())
}

struct Cursor<'a> { data: &'a [u8], offset: usize }
impl<'a> Cursor<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        let end = self.offset.checked_add(count).ok_or_else(|| Error::Invalid("SDM 偏移溢出".into()))?;
        let result = self.data.get(self.offset..end).ok_or_else(|| Error::Invalid("SDM 记录被截断".into()))?;
        self.offset = end;
        Ok(result)
    }
    fn u32(&mut self) -> Result<u32> { Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap())) }
    fn numbers(&mut self, count: usize) -> Result<Vec<f64>> {
        let bytes = count.checked_mul(8).ok_or_else(|| Error::Invalid("SDM 数据长度溢出".into()))?;
        let values: Vec<_> = self.bytes(bytes)?.chunks_exact(8)
            .map(|v| f64::from_le_bytes(v.try_into().unwrap())).collect();
        if values.iter().any(|v| !v.is_finite()) { return Err(Error::Invalid("SDM 包含非有限数值".into())); }
        Ok(values)
    }
}
struct Record { name: String, values: Vec<f64> }
fn find(data: &[u8], marker: &[u8]) -> Option<usize> { data.windows(marker.len()).position(|v| v == marker) }
fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(Error::Invalid("已取消 SDM 导入".into())) } else { Ok(()) }
}
fn complex(record: &Record) -> Vec<Complex64> {
    record.values.chunks_exact(2).map(|v| Complex64::new(v[0], v[1])).collect()
}
fn real(record: &Record) -> Vec<f64> { record.values.iter().step_by(2).copied().collect() }
fn blocks(data: &[u8], samples: usize, cancel: &AtomicBool) -> Result<Vec<Vec<Record>>> {
    let mut offset = 0;
    let mut result = vec![];
    let mut total = 0usize;
    while let Some(relative) = find(&data[offset..], b"CB_1.0") {
        check(cancel)?;
        let mut reader = Cursor { data, offset: offset + relative + 6 };
        let count = reader.u32()? as usize;
        let _flags = reader.u32()?;
        if !(1..=256).contains(&count) { return Err(Error::Invalid("SDM CB 通道数无效".into())); }
        total = total.checked_add(count * samples).ok_or_else(|| Error::Invalid("SDM 数据长度溢出".into()))?;
        if total > 32_000_000 || result.len() >= 64 { return Err(Error::Invalid("SDM 记录超出内存限制".into())); }
        let mut records = vec![];
        for _ in 0..count {
            check(cancel)?;
            let length = reader.bytes(1)?[0] as usize;
            let name = String::from_utf8_lossy(reader.bytes(length)?).to_string();
            let enabled = reader.u32()? != 0;
            reader.bytes(16)?;
            let values = reader.numbers(samples)?;
            if enabled || values.iter().any(|v| *v != 0.) { records.push(Record { name, values }); }
        }
        offset = reader.offset;
        result.push(records);
    }
    Ok(result)
}
fn sample_records(data: &[u8], cancel: &AtomicBool) -> Result<Option<Vec<Vec<f64>>>> {
    let Some(offset) = find(data, b"\x02SB") else { return Ok(None); };
    let mut reader = Cursor { data, offset: offset + 3 };
    let count = reader.u32()? as usize;
    let samples = reader.u32()? as usize;
    let _timestamp = reader.u32()?;
    if !(2..=256).contains(&count) || !(2..=1_048_576).contains(&samples) || count * samples > 8_000_000 {
        return Err(Error::Invalid("SDM 原始采样块通道数或样本数无效".into()));
    }
    let mut values = vec![];
    for channel in 0..count {
        check(cancel)?;
        reader.bytes(16)?;
        let row = reader.numbers(samples)?;
        if channel < 2 { values.push(row); }
    }
    Ok(Some(values))
}
fn headers(data: &[u8]) -> Result<(usize, f64, f64, Option<u32>, Option<u32>)> {
    let si = find(data, b"SI_1.0").ok_or_else(|| Error::Invalid("SDM 缺少 SI 头".into()))?;
    let ei = find(data, b"EI_1.0").ok_or_else(|| Error::Invalid("SDM 缺少 EI 头".into()))?;
    let mut reader = Cursor { data, offset: si + 6 };
    let _version = reader.u32()?;
    let samples = reader.u32()? as usize;
    if !(64..=1_048_576).contains(&samples) || samples % 2 != 0 {
        return Err(Error::Invalid("SDM SI 样本数无效".into()));
    }
    let update = Cursor { data, offset: si + 18 }.u32().ok().filter(|v| (1..=1_000_000).contains(v));
    let sample_frequency = if data.starts_with(b"\x02CI") {
        let mut reader = Cursor { data, offset: 3 };
        for index in 0..3 {
            let length = reader.bytes(1)?[0] as usize;
            reader.bytes(length)?;
            if index == 0 { reader.bytes(4)?; }
        }
        Some(reader.u32()?).filter(|v| (1..=100_000_000).contains(v))
    } else { None };
    let direct = Cursor { data, offset: ei + 70 }.numbers(1).ok()
        .and_then(|v| v.first().copied()).filter(|v| *v > 1e-6 && *v < 1000.);
    let header_df = direct.or_else(|| {
        let end = find(&data[ei..], b"\x02SB").map_or(data.len().min(ei + 120), |n| ei + n);
        (ei + 6..end.saturating_sub(7)).step_by(4).find_map(|offset| {
            Cursor { data, offset }.numbers(1).ok().map(|v| v[0]).filter(|v| *v > 1e-6 && *v < 1.)
        })
    }).ok_or_else(|| Error::Invalid("SDM 缺少可信频率分辨率，未猜测采样率".into()))?;
    let rate = match (sample_frequency, update) {
        (Some(rate), Some(update)) => rate as f64 / update as f64,
        _ => header_df * samples as f64,
    };
    Ok((samples, rate, header_df, sample_frequency, update))
}
pub(crate) fn table(path: &Path, cancel: &AtomicBool) -> Result<Table> {
    check(cancel)?;
    let file = File::open(path)?;
    if file.metadata()?.len() > 256 * 1024 * 1024 { return Err(Error::Invalid("SDM 文件超过 256 MiB".into())); }
    let mut data = vec![];
    file.take(256 * 1024 * 1024 + 1).read_to_end(&mut data)?;
    if data.len() > 256 * 1024 * 1024 { return Err(Error::Invalid("SDM 文件读取期间超过限制".into())); }
    let (samples, rate, header_df, sample_frequency, update) = headers(&data)?;
    let blocks = blocks(&data, samples, cancel)?;
    let pair = blocks.iter().find(|records| records.len() == 2)
        .ok_or_else(|| Error::Invalid("SDM 未找到唯一输入/响应信号对".into()))?;
    let names = crate::tables::normalize(&[pair[0].name.clone(), pair[1].name.clone()]);
    let paired: Vec<_> = blocks.iter().filter_map(|records| {
        let input = records.iter().find(|v| v.name == pair[0].name);
        let response = records.iter().find(|v| v.name == pair[1].name);
        input.zip(response)
    }).collect();
    let response: Vec<_> = blocks.iter().filter(|records| !records.iter().any(|v| v.name == pair[0].name))
        .filter_map(|records| records.iter().find(|v| v.name == pair[1].name)).collect();
    let raw = sample_records(&data, cancel)?;
    let time_source = if raw.is_some() { "sdm_raw" } else { "spectrum_ifft" };
    let values = if let Some(raw) = raw {
        if raw.iter().any(|row| row.len() != samples) { return Err(Error::Invalid("SDM 原始采样数与 SI 头不一致".into())); }
        raw
    } else {
        [paired[0].0, paired[0].1].iter().map(|record| {
            let mut bins = complex(record);
            bins.push(Complex64::new(0., 0.));
            Ok(vna_core::dsp::inverse_real(&bins, samples)?.into_iter().map(|v| v * samples as f64 / 2.).collect())
        }).collect::<Result<Vec<Vec<f64>>>>()?
    };
    let frequency: Vec<_> = (0..samples / 2).map(|i| i as f64 * rate / samples as f64).collect();
    let source = path.to_string_lossy().to_string();
    let provenance = Provenance {
        description: "IDE SDM 保存的实测频谱；未从时域重算".into(), source_files: vec![source.clone()],
        metadata: BTreeMap::from([("import_kind".into(), json!("ide_sdm")),
            ("header_df_hz".into(), json!(header_df)), ("sample_frequency_hz".into(), json!(sample_frequency)),
            ("update_rate".into(), json!(update)), ("time_source".into(), json!(time_source))]),
        ..Default::default()
    };
    let make = |name: String, trace: TraceKind, unit: &str, data: CurveData| {
        let mut provenance = provenance.clone();
        if matches!(trace, TraceKind::Frf | TraceKind::Coherence) {
            crate::point_map::set_transfer_channels(&mut provenance.metadata, 1, 2, "V", "V");
        }
        WorkspaceCurve { id: 0, name, trace, unit: unit.into(), data, provenance, nonpositive_clipped: false }
    };
    let mut curves = vec![];
    for (index, record) in [paired[0].0, paired[0].1].iter().enumerate() {
        curves.push(make(format!("{} FFT", names[index]), TraceKind::Fft, "V",
            CurveData::Complex { x: frequency.clone(), y: complex(record).into_iter().map(Some).collect() }));
    }
    if let Some(pair) = paired.get(1) {
        for (index, record) in [pair.0, pair.1].iter().enumerate() {
            let values = real(record);
            if values.iter().any(|v| *v < 0.) { return Err(Error::Invalid("SDM 功率谱出现负值".into())); }
            curves.push(make(format!("{} 功率谱", names[index]), TraceKind::Autospectrum, "V^2",
                CurveData::Real { x: frequency.clone(), y: values.into_iter().map(Some).collect() }));
        }
    }
    if let Some(record) = response.first() {
        curves.push(make(format!("{} / {}", names[1], names[0]), TraceKind::Frf, "V/V",
            CurveData::Complex { x: frequency.clone(), y: complex(record).into_iter().map(Some).collect() }));
    }
    if let Some(record) = response.get(1) {
        let values = real(record);
        if record.values.iter().skip(1).step_by(2).all(|v| *v == 0.) && values.iter().all(|v| *v >= -1e-9 && *v <= 1.000001) {
            curves.push(make(format!("{} 相干性", names[1]), TraceKind::Coherence, "",
                CurveData::Real { x: frequency, y: values.into_iter().map(Some).collect() }));
        }
    }
    // FRF is the first attached view; FFT/power/coherence remain selectable in the workspace.
    curves.sort_by_key(|v| usize::from(v.trace != TraceKind::Frf));
    for curve in &curves { curve.data.validate()?; }
    check(cancel)?;
    let mut metadata = BTreeMap::from([
        ("import_kind".into(), "ide_sdm".into()), ("sample_rate".into(), rate.to_string()),
        ("plot_kind".into(), "time".into()), ("time_source".into(), time_source.into()),
        ("native_attached_curves".into(), serde_json::to_string(&curves)?),
        ("header_df_hz".into(), header_df.to_string()),
    ]);
    if let (Some(frequency), Some(update_rate)) = (sample_frequency, update) {
        metadata.insert("header_sample_frequency_hz".into(), frequency.to_string());
        metadata.insert("header_update_rate".into(), update_rate.to_string());
    } else {
        metadata.insert("header_sample_frequency_hz".into(), rate.to_string());
        metadata.insert("header_update_rate".into(), "1".into());
    }
    if time_source == "spectrum_ifft" {
        metadata.insert("warning".into(), "SDM 未保存原始时域，时域图为保存的 FFT 反变换，不能替代原始记录".into());
    }
    let mut headers = vec!["time_s".into()];
    headers.extend(names.iter().map(|v| format!("{v}[V]")));
    let rows = (0..samples).map(|i| vec![Cell::Number(i as f64 / rate),
        Cell::Number(values[0][i]), Cell::Number(values[1][i])]).collect();
    Ok(Table { name: path.file_name().unwrap_or_default().to_string_lossy().into(), headers, rows, metadata })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrupted_headers_cannot_allocate_unbounded_samples() {
        let mut data = b"SI_1.0".to_vec();
        data.extend(2u32.to_le_bytes()); data.extend(u32::MAX.to_le_bytes()); data.extend(b"EI_1.0");
        assert!(headers(&data).is_err());
        let mut cursor = Cursor { data: &[0; 16], offset: usize::MAX };
        assert!(cursor.numbers(1).is_err());
        assert!(Cursor { data: &[0; 8], offset: 0 }.numbers(2).is_err());
    }
}
