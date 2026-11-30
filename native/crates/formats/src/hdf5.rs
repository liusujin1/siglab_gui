use crate::{format_error, mat, session};
use num_complex::Complex64;
use std::{ffi::{c_char, CString}, path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}};
use vna_core::{
    analysis::Calibration, ground::RealCurve, traces::TraceKind,
    workspace::{CurveData, Provenance, WorkspaceCurve}, Dataset, Frame, Measurement, Result, SessionConfig,
};

type Id = i64;
type Close = unsafe extern "C" fn(Id) -> i32;

struct Handle(Id, Close);

impl Handle {
    fn new(id: Id, close: Close, label: &str) -> Result<Self> {
        if id < 0 { return Err(format_error(format!("无法打开 HDF5 {label}"))); }
        Ok(Self(id, close))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if self.0 >= 0 { unsafe { (self.1)(self.0) }; }
    }
}

extern "C" {
    fn vna_h5_open(path: *const c_char, writing: i32) -> Id;
    fn vna_h5_close(file: Id) -> i32;
    fn vna_h5_rate(file: Id, rate: *mut f64, writing: i32) -> i32;
    fn vna_h5_group(parent: Id, name: *const c_char, writing: i32) -> Id;
    fn vna_h5_group_close(group: Id) -> i32;
    fn vna_h5_group_size(group: Id) -> i64;
    fn vna_h5_name(group: Id, index: u64, name: *mut c_char, capacity: usize) -> i64;
    fn vna_h5_vector(group: Id, name: *const c_char, values: *mut f64, capacity: usize, components: *mut i32) -> i64;
    fn vna_h5_real_matrix(group: Id, name: *const c_char, values: *mut f64, capacity: usize, dimensions: *mut u64) -> i64;
    fn vna_h5_write_vector(group: Id, name: *const c_char, values: *const f64, count: usize, components: i32) -> i32;
}

struct Api {
    open: unsafe extern "C" fn(*const c_char, i32) -> Id,
    close: Close,
    rate: unsafe extern "C" fn(Id, *mut f64, i32) -> i32,
    group: unsafe extern "C" fn(Id, *const c_char, i32) -> Id,
    close_group: Close,
    group_size: unsafe extern "C" fn(Id) -> i64,
    name: unsafe extern "C" fn(Id, u64, *mut c_char, usize) -> i64,
    vector: unsafe extern "C" fn(Id, *const c_char, *mut f64, usize, *mut i32) -> i64,
    real_matrix: unsafe extern "C" fn(Id, *const c_char, *mut f64, usize, *mut u64) -> i64,
    write_vector: unsafe extern "C" fn(Id, *const c_char, *const f64, usize, i32) -> i32,
}

impl Api {
    fn load() -> Result<Self> {
        mat::check_abi()?;
        Ok(Self {
            open: vna_h5_open,
            close: vna_h5_close,
            rate: vna_h5_rate,
            group: vna_h5_group,
            close_group: vna_h5_group_close,
            group_size: vna_h5_group_size,
            name: vna_h5_name,
            vector: vna_h5_vector,
            real_matrix: vna_h5_real_matrix,
            write_vector: vna_h5_write_vector,
        })
    }

    fn file(&self, path: &Path, writing: bool) -> Result<Handle> {
        let name = CString::new(path.to_string_lossy().as_bytes()).map_err(format_error)?;
        Handle::new(unsafe { (self.open)(name.as_ptr(), i32::from(writing)) }, self.close, "文件")
    }

    fn group(&self, parent: &Handle, name: &str, writing: bool) -> Result<Handle> {
        let key = CString::new(name).map_err(format_error)?;
        Handle::new(unsafe { (self.group)(parent.0, key.as_ptr(), i32::from(writing)) }, self.close_group, name)
    }

    fn names(&self, group: &Handle) -> Result<Vec<String>> {
        let count = unsafe { (self.group_size)(group.0) };
        if !(0..=1024).contains(&count) { return Err(format_error("HDF5 分组超出容量")); }
        (0..count as u64).map(|index| {
            let mut bytes = [0u8; 2049];
            let length = unsafe { (self.name)(group.0, index, bytes.as_mut_ptr().cast(), bytes.len()) };
            if !(1..2049).contains(&length) { return Err(format_error("HDF5 通道名无效")); }
            String::from_utf8(bytes[..length as usize].to_vec()).map_err(format_error)
        }).collect()
    }

    fn vector(&self, parent: &Handle, name: &str, remaining_scalars: usize) -> Result<(Vec<f64>, bool)> {
        let key = CString::new(name).map_err(format_error)?;
        let mut components = 0;
        let size = unsafe { (self.vector)(parent.0, key.as_ptr(), std::ptr::null_mut(), 0, &mut components) };
        if !(0..=2_097_152).contains(&size) || !matches!(components, 1 | 2)
            || size as usize * components as usize > remaining_scalars {
            return Err(format_error(format!("HDF5 一维数值数组 {name} 无效或超出容量")));
        }
        let mut values = vec![0.; size as usize * components as usize];
        if unsafe { (self.vector)(parent.0, key.as_ptr(), values.as_mut_ptr(), size as usize, &mut components) } != size {
            return Err(format_error(format!("无法读取 HDF5 数组 {name}")));
        }
        Ok((values, components == 2))
    }

    fn put(&self, parent: &Handle, name: &str, values: &[f64], complex: bool) -> Result<()> {
        if name.is_empty() || matches!(name, "." | "..") || name.contains('/') {
            return Err(format_error("HDF5 通道名不能包含斜杠"));
        }
        let key = CString::new(name).map_err(format_error)?;
        let components = if complex { 2 } else { 1 };
        let result = unsafe { (self.write_vector)(parent.0, key.as_ptr(), values.as_ptr(),
            values.len() / components, components as i32) };
        if result < 0 { return Err(format_error(format!("无法写入 HDF5 数组 {name}"))); }
        Ok(())
    }

    fn read_matrix(&self, parent: &Handle, name: &str, budget: &mut usize) -> Result<Option<Matrix>> {
        let key = CString::new(name).map_err(format_error)?;
        let mut shape = [0; 2];
        let points = unsafe { (self.real_matrix)(parent.0, key.as_ptr(), std::ptr::null_mut(), 0, shape.as_mut_ptr()) };
        if points < 1 { return Ok(None); }
        let count = points as usize;
        *budget = budget.checked_sub(count).ok_or_else(|| format_error("Simulink HDF5 数组超出读取容量"))?;
        let mut values = vec![0.; count];
        if unsafe { (self.real_matrix)(parent.0, key.as_ptr(), values.as_mut_ptr(), count, shape.as_mut_ptr()) } != points {
            return Err(format_error(format!("无法读取 HDF5 数组 {name}")));
        }
        Ok(Some(Matrix { rows: shape[0] as usize, columns: shape[1] as usize, values }))
    }
}

pub(crate) struct Matrix {
    pub rows: usize,
    pub columns: usize,
    pub values: Vec<f64>,
}

struct Records<'a> {
    api: &'a Api,
    remaining_arrays: usize,
    remaining_nodes: usize,
    signals: SignalRecords<'a>,
}

pub(crate) struct SignalRecords<'a> {
    cancel: &'a AtomicBool,
    channels: Vec<(String, Arc<Vec<f64>>, Vec<f64>)>,
}

pub(crate) fn time_key(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "t" | "time" | "tout" | "tout_sim" | "sim_time")
}

pub(crate) fn increasing_time(time: &[f64]) -> bool {
    (2..=1_048_576).contains(&time.len()) && time.iter().all(|value| value.is_finite())
        && time.windows(2).all(|pair| pair[1] > pair[0])
}

impl<'a> SignalRecords<'a> {
    pub(crate) fn new(cancel: &'a AtomicBool) -> Self {
        Self { cancel, channels: Vec::new() }
    }

    pub(crate) fn is_empty(&self) -> bool { self.channels.is_empty() }

    pub(crate) fn append(&mut self, name: &str, matrix: Matrix, time: Option<&Arc<Vec<f64>>>) -> Result<()> {
        let Matrix { rows, columns, values } = matrix;
        let embedded = || {
            if rows >= 2 && columns >= 2 {
                let first_column: Vec<_> = values.chunks_exact(columns).map(|row| row[0]).collect();
                if increasing_time(&first_column) { return Some((Arc::new(first_column), true)); }
                let first_row = &values[..columns];
                if increasing_time(first_row) { return Some((Arc::new(first_row.to_vec()), false)); }
            }
            None
        };
        let (time, sample_rows, first_signal) = match time {
            Some(time) if rows == time.len() => {
                let has_time = columns > 1 && values.chunks_exact(columns).zip(time.iter()).all(|(row, expected)| {
                    (row[0] - expected).abs() <= 1e-12 + 1e-8 * expected.abs()
                });
                (time.clone(), true, usize::from(has_time))
            }
            Some(time) if columns == time.len() => (time.clone(), false, 0),
            Some(_) => return Ok(()),
            None => match embedded() {
                Some((time, sample_rows)) => (time, sample_rows, 1),
                None => return Ok(()),
            },
        };
        let checked_channels = if sample_rows { columns } else { rows };
        if self.channels.len() + checked_channels - first_signal > 256 {
            return Err(format_error("Simulink 通道数超出容量"));
        }
        for index in first_signal..checked_channels {
            check_stop(self.cancel)?;
            let row = if sample_rows {
                values.chunks_exact(columns).map(|row| row[index]).collect::<Vec<_>>()
            } else {
                values[index * columns..(index + 1) * columns].to_vec()
            };
            if row.iter().any(|value| !value.is_finite()) {
                return Err(format_error(format!("Simulink 通道 {name} 含非有限数据")));
            }
            let label = if checked_channels - first_signal == 1 { name.to_owned() }
                else { format!("{name}_{}", index - first_signal + 1) };
            self.channels.push((label, time.clone(), row));
        }
        Ok(())
    }

    pub(crate) fn finish(self, path: &Path) -> Result<Dataset> {
        let time = self.channels.iter().fold(None, |longest: Option<&Arc<Vec<f64>>>, (_, time, _)| {
            if longest.map_or(true, |current| time.len() > current.len()) { Some(time) } else { longest }
        }).ok_or_else(|| format_error("未找到支持的 Simulink 时间序列"))?;
        let sample_rate = crate::external_import::uniform_rate(time)?;
        if time.len() * self.channels.len() > 8_000_000 {
            return Err(format_error("Simulink 对齐后的样本总数超出容量"));
        }
        let mut names = Vec::new();
        let mut values = Vec::new();
        let mut resampled = Vec::new();
        for (name, axis, row) in &self.channels {
            check_stop(self.cancel)?;
            let mut unique = name.clone();
            let mut suffix = 2;
            while names.contains(&unique) {
                unique = format!("{name}_{suffix}");
                suffix += 1;
            }
            let row = if axis == time { row.clone() }
                else {
                    let source = RealCurve { x: axis.as_ref().clone(), y: row.clone() };
                    resampled.push(unique.clone());
                    time.iter().map(|&target| vna_core::curves::interpolate(&source, target, false)).collect()
                };
            names.push(unique);
            values.push(row);
        }
        let dataset = Dataset { title: path.file_name().unwrap_or_default().to_string_lossy().into_owned(), sample_rate,
            channel_names: names, values, units: vec![], metadata: [
                ("source".into(), "simulink_mat".into()),
                ("time_origin_seconds".into(), time[0].into()),
                ("resampled_channels".into(), serde_json::to_value(resampled)?),
            ].into() };
        dataset.frame(0, 0, time.len())?;
        Ok(dataset)
    }
}

impl Records<'_> {
    fn walk(&mut self, parent: &Handle, name: &str, inherited_time: Option<&Arc<Vec<f64>>>, depth: usize) -> Result<()> {
        check_stop(self.signals.cancel)?;
        self.remaining_nodes = self.remaining_nodes.checked_sub(1).ok_or_else(|| format_error("Simulink HDF5 对象数量超出容量"))?;
        if depth > 8 { return Err(format_error("Simulink HDF5 分组嵌套过深")); }
        let names = self.api.names(parent)?;
        let mut local_time = None;
        for key in names.iter().filter(|key| time_key(key)) {
            if let Some(matrix) = self.api.read_matrix(parent, key, &mut self.remaining_arrays)? {
                if (matrix.rows == 1 || matrix.columns == 1) && increasing_time(&matrix.values) {
                    local_time = Some(Arc::new(matrix.values));
                    break;
                }
            }
        }
        let time = local_time.as_ref().or(inherited_time);
        for key in names.iter().filter(|key| !key.starts_with('#') && !time_key(key)) {
            check_stop(self.signals.cancel)?;
            self.remaining_nodes = self.remaining_nodes.checked_sub(1).ok_or_else(|| format_error("Simulink HDF5 对象数量超出容量"))?;
            let label = if name.is_empty() { key.clone() } else if key.eq_ignore_ascii_case("values") || key.eq_ignore_ascii_case("data") {
                name.to_owned()
            } else { format!("{name}.{key}") };
            if let Ok(group) = self.api.group(parent, key, false) {
                self.walk(&group, &label, time, depth + 1)?;
            } else if let Some(matrix) = self.api.read_matrix(parent, key, &mut self.remaining_arrays)? {
                self.signals.append(&label, matrix, time)?;
            }
        }
        Ok(())
    }
}

fn check_stop(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(format_error("已取消读取 HDF5")) } else { Ok(()) }
}

pub fn read(path: &Path, cancel: &AtomicBool) -> Result<(Dataset, Vec<WorkspaceCurve>)> {
    let _guard = mat::FORMAT_ACCESS.lock().unwrap_or_else(|error| error.into_inner());
    let api = Api::load()?;
    let file = api.file(path, false)?;
    check_stop(cancel)?;
    let root_names = api.names(&file)?;
    if !root_names.iter().any(|name| name == "time_data") {
        let mut records = Records { api: &api, remaining_arrays: 12_000_000,
            remaining_nodes: 2048, signals: SignalRecords::new(cancel) };
        records.walk(&file, "", None, 0)?;
        return Ok((records.signals.finish(path)?, vec![]));
    }
    let mut sample_rate = 0.;
    if unsafe { (api.rate)(file.0, &mut sample_rate, 0) } < 0 || !sample_rate.is_finite() || sample_rate <= 0. {
        return Err(format_error("HDF5 测量文件需要有效的 sample_rate 属性"));
    }
    let time = api.group(&file, "time_data", false)?;
    let (axis, complex) = api.vector(&time, "t", 1_048_576)?;
    if complex || axis.len() < 2 || axis.iter().enumerate().any(|(index, &value)| {
        !value.is_finite() || ((value - axis[0]) * sample_rate - index as f64).abs() > 1e-5
    }) {
        return Err(format_error("HDF5 时间轴与采样率不一致"));
    }
    let names: Vec<_> = api.names(&time)?.into_iter().filter(|name| name != "t").collect();
    if names.is_empty() || names.len() > 256 || names.len() * axis.len() > 8_000_000 {
        return Err(format_error("HDF5 时域通道或样本总数超出容量"));
    }
    let mut values = Vec::with_capacity(names.len());
    for name in &names {
        check_stop(cancel)?;
        let (row, complex) = api.vector(&time, name, axis.len())?;
        if complex || row.len() != axis.len() { return Err(format_error("HDF5 通道长度与时间轴不同")); }
        values.push(row);
    }
    let mut dataset = Dataset {
        title: path.file_stem().unwrap_or_default().to_string_lossy().into_owned(), sample_rate,
        channel_names: names.clone(), units: vec!["V".into(); names.len()], values,
        metadata: [("time_origin_seconds".into(), axis[0].into())].into(),
    };
    if root_names.iter().any(|name| name == "pythonvna_session") {
        let (payload, complex) = api.vector(&file, "pythonvna_session", 1_048_576)?;
        if complex || payload.iter().any(|&byte| !(0. ..=255.).contains(&byte) || byte.fract() != 0.) {
            return Err(format_error("HDF5 会话配置无效"));
        }
        let config: SessionConfig = serde_json::from_slice(&payload.into_iter().map(|byte| byte as u8).collect::<Vec<_>>())?;
        config.validate()?;
        let mut names_and_values: std::collections::BTreeMap<_, _> = names.into_iter().zip(std::mem::take(&mut dataset.values)).collect();
        dataset.channel_names = config.ai_channels.iter().filter(|channel| channel.enabled).map(|channel| channel.name.clone()).collect();
        if dataset.channel_names.len() != names_and_values.len() {
            return Err(format_error("HDF5 会话与采集通道不一致"));
        }
        dataset.values = dataset.channel_names.iter().map(|name| names_and_values.remove(name)
            .ok_or_else(|| format_error("HDF5 会话与采集通道不一致"))).collect::<Result<_>>()?;
        let calibration: Vec<_> = config.ai_channels.iter().filter(|channel| channel.enabled)
            .map(|channel| Calibration { factor: channel.eu_per_volt(), unit: channel.engineering_unit.clone() }).collect();
        dataset.units = calibration.iter().map(|value| value.unit.clone()).collect();
        dataset.title = config.title;
        dataset.metadata.insert("notes".into(), config.notes.into());
        dataset.metadata.insert("channel_calibrations".into(), serde_json::to_value(calibration)?);
    }
    if root_names.iter().any(|name| name == "pythonvna_voltage_processing") {
        let (payload, complex) = api.vector(&file, "pythonvna_voltage_processing", 1_048_576)?;
        if complex || payload.iter().any(|&byte| !(0. ..=255.).contains(&byte) || byte.fract() != 0.) {
            return Err(format_error("HDF5 电压处理信息无效"));
        }
        let processing: serde_json::Value = serde_json::from_slice(
            &payload.into_iter().map(|byte| byte as u8).collect::<Vec<_>>())?;
        for key in ["dc_removed", "dc_removal"] {
            if let Some(value) = processing.get(key) { dataset.metadata.insert(key.into(), value.clone()); }
        }
    }
    dataset.frame(0, 0, axis.len())?;
    let mut curves = Vec::new();
    if root_names.iter().any(|name| name == "spectra") {
        let spectra = api.group(&file, "spectra", false)?;
        let (frequency, complex) = api.vector(&spectra, "f", 1_048_576)?;
        if complex || frequency.iter().any(|value| !value.is_finite() || *value < 0.)
            || frequency.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(format_error("HDF5 频率轴无效"));
        }
        let spectrum_names = api.names(&spectra)?;
        let rbw = frequency.get(1).zip(frequency.first()).map(|(second, first)| second - first)
            .filter(|value| *value > 0. && value.is_finite()
                && frequency.windows(2).all(|pair| ((pair[1] - pair[0]) / value - 1.).abs() <= 1e-6));
        let mut budget = 8_000_000usize;
        let calibrations: Vec<Calibration> = dataset.metadata.get("channel_calibrations")
            .map(|value| serde_json::from_value(value.clone())).transpose()?.unwrap_or_default();
        let calibration = |name: &str| {
            let calibration = dataset.channel_names.iter().position(|value| value == name).and_then(|i| calibrations.get(i));
            calibration.map_or(("V".to_owned(), 1.), |value| (value.unit.clone(), value.factor))
        };
        for (parent, names, child, trace) in [
            (&spectra, &spectrum_names, "fft", TraceKind::Fft),
            (&spectra, &spectrum_names, "autospectrum", TraceKind::Autospectrum),
            (&file, &root_names, "frf", TraceKind::Frf),
            (&file, &root_names, "coherence", TraceKind::Coherence),
            (&file, &root_names, "cross_spectra", TraceKind::CrossSpectrum),
        ] {
            if !names.iter().any(|name| name == child) { continue; }
            let group = api.group(parent, child, false)?;
            for name in api.names(&group)? {
                check_stop(cancel)?;
                let (data, complex) = api.vector(&group, &name, budget)?;
                budget -= data.len();
                if data.is_empty() { continue; }
                let count = if complex { data.len() / 2 } else { data.len() };
                if count != frequency.len() { return Err(format_error(format!("HDF5 频谱 {name} 与频率轴不匹配"))); }
                let mut provenance = Provenance { description: "HDF5 测量频谱".into(),
                    source_files: vec![path.to_string_lossy().into_owned()], ..Default::default() };
                if matches!(trace, TraceKind::Autospectrum | TraceKind::CrossSpectrum) {
                    if let Some(rbw) = rbw { provenance.metadata.insert("archived_power_rbw_hz".into(), rbw.into()); }
                }
                if matches!(trace, TraceKind::Fft | TraceKind::Autospectrum) {
                    if let Some(index) = dataset.channel_names.iter().position(|value| value == &name) {
                        provenance.metadata.insert("source_response_number".into(), (index + 1).into());
                    }
                }
                if let Some((reference, response)) = name.split_once("->") {
                    let channel = |name: &str| dataset.channel_names.iter().position(|value| value == name)
                        .map(|index| index + 1);
                    if let (Some(reference_number), Some(response_number)) = (channel(reference), channel(response)) {
                        crate::point_map::set_transfer_channels(&mut provenance.metadata, reference_number,
                            response_number, &calibration(reference).0, &calibration(response).0);
                    }
                }
                let (unit, scale) = match trace {
                    TraceKind::Fft => calibration(&name),
                    TraceKind::Autospectrum => {
                        let (unit, factor) = calibration(&name);
                        (vna_core::units::squared(&unit), factor * factor)
                    }
                    TraceKind::Frf | TraceKind::CrossSpectrum => {
                        let (reference, response) = name.split_once("->").unwrap_or(("", ""));
                        let (input, input_factor) = calibration(reference);
                        let (output, output_factor) = calibration(response);
                        if trace == TraceKind::Frf {
                            (format!("{output}/{input}"), output_factor / input_factor)
                        } else {
                            (format!("{output}*{input}"), output_factor * input_factor)
                        }
                    }
                    _ => ("1".into(), 1.),
                };
                if !scale.is_finite() { return Err(format_error(format!("HDF5 通道 {name} 的频谱校准无效"))); }
                if trace == TraceKind::Autospectrum {
                    provenance.metadata.insert("source_autospectrum_scale".into(), scale.into());
                }
                let data = if complex {
                    CurveData::complex(vna_core::curves::ComplexCurve { x: frequency.clone(),
                        y: data.chunks_exact(2).map(|pair| Complex64::new(pair[0], pair[1]) * scale).collect() })
                } else { CurveData::real(RealCurve { x: frequency.clone(), y: data.into_iter().map(|v| v * scale).collect() }) };
                data.validate()?;
                curves.push(WorkspaceCurve { id: 0, name: format!("{name} · {child}"), unit, trace, data,
                    provenance,
                    nonpositive_clipped: false });
            }
        }
    }
    Ok((dataset, curves))
}

pub fn write(path: &Path, config: &SessionConfig, frame: &Frame, measurement: Option<&Measurement>) -> Result<()> {
    let count = frame.validate()?;
    let mut config = config.clone();
    config.acquisition.sample_rate = frame.sample_rate;
    config.acquisition.frame_size = count;
    let mut ordered = Vec::with_capacity(config.ai_channels.len());
    for name in &frame.channel_names {
        if name == "t" || name.contains("->") {
            return Err(format_error("HDF5 时域通道名与保留字段冲突"));
        }
        let channel = config.ai_channels.iter().find(|channel| channel.enabled && &channel.name == name)
            .ok_or_else(|| format_error("HDF5 原始通道与会话不匹配"))?;
        ordered.push(channel.clone());
    }
    if config.ai_channels.iter().filter(|channel| channel.enabled).count() != ordered.len() {
        return Err(format_error("HDF5 原始通道与会话不匹配"));
    }
    ordered.extend(config.ai_channels.into_iter().filter(|channel| !channel.enabled));
    config.ai_channels = ordered;
    config.validate()?;
    if let Some(measurement) = measurement {
        let frequencies = &measurement.frequencies;
        if measurement.sample_rate != frame.sample_rate || measurement.channel_names != frame.channel_names
            || frequencies.is_empty() || frequencies.iter().any(|f| !f.is_finite() || *f < 0.)
            || frequencies.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(format_error("HDF5 频谱与采集时程不匹配"));
        }
    }
    let payload: Vec<_> = serde_json::to_vec(&config)?.into_iter().map(f64::from).collect();
    if payload.len() > 1_048_576 { return Err(format_error("HDF5 会话配置超过 1 MiB")); }
    let voltage_processing = if frame.metadata.get("dc_removed").and_then(serde_json::Value::as_bool) == Some(true) {
        let info = serde_json::json!({"dc_removed": true, "dc_removal": frame.metadata.get("dc_removal")});
        let data: Vec<_> = serde_json::to_vec(&info)?.into_iter().map(f64::from).collect();
        if data.len() > 1_048_576 { return Err(format_error("HDF5 电压处理信息超过 1 MiB")); }
        Some(data)
    } else { None };
    let origin = frame.metadata.get("time_origin_seconds").and_then(serde_json::Value::as_f64).unwrap_or(0.);
    let axis: Vec<_> = (0..count).map(|i| origin + i as f64 / frame.sample_rate).collect();
    let _guard = mat::FORMAT_ACCESS.lock().unwrap_or_else(|error| error.into_inner());
    let api = Api::load()?;
    session::atomic_path_write(path, |temporary| {
        let mut file = api.file(temporary, true)?;
        let mut rate = frame.sample_rate;
        if unsafe { (api.rate)(file.0, &mut rate, 1) } < 0 {
            return Err(format_error("无法写入 HDF5 采样率"));
        }
        api.put(&file, "pythonvna_session", &payload, false)?;
        if let Some(data) = &voltage_processing { api.put(&file, "pythonvna_voltage_processing", data, false)?; }
        {
            let time = api.group(&file, "time_data", true)?;
            api.put(&time, "t", &axis, false)?;
            for (name, row) in frame.channel_names.iter().zip(&frame.volts) { api.put(&time, name, row, false)?; }
        }
        if let Some(measurement) = measurement {
            let spectra = api.group(&file, "spectra", true)?;
            api.put(&spectra, "f", &measurement.frequencies, false)?;
            let reference = &config.acquisition.reference_channel;
            for (parent, subgroup, rows, pairs) in [
                (&spectra, "fft", &measurement.fft, false),
                (&file, "frf", &measurement.frf, true),
                (&file, "cross_spectra", &measurement.cross_spectrum, true),
            ] {
                let group = api.group(parent, subgroup, true)?;
                for (name, row) in frame.channel_names.iter().zip(rows) {
                    if row.len() != measurement.frequencies.len() { return Err(format_error("HDF5 频谱长度无效")); }
                    let name = if pairs { format!("{reference}->{name}") } else { name.clone() };
                    let values: Vec<_> = row.iter().flat_map(|value| [value.re, value.im]).collect();
                    api.put(&group, &name, &values, true)?;
                }
            }
            for (parent, subgroup, rows, pairs) in [
                (&spectra, "autospectrum", &measurement.autospectrum, false),
                (&file, "coherence", &measurement.coherence, true),
            ] {
                let group = api.group(parent, subgroup, true)?;
                for (name, row) in frame.channel_names.iter().zip(rows) {
                    if row.len() != measurement.frequencies.len() { return Err(format_error("HDF5 频谱长度无效")); }
                    let name = if pairs { format!("{reference}->{name}") } else { name.clone() };
                    api.put(&group, &name, row, false)?;
                }
            }
        }
        let result = unsafe { (api.close)(file.0) };
        if result < 0 { return Err(format_error("HDF5 文件关闭失败")); }
        file.0 = -1;
        Ok(())
    })
}
