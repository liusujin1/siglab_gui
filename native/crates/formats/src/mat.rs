use std::{collections::BTreeMap, ffi::{c_char, c_void, CStr, CString}, io::{Read, Seek, SeekFrom}, path::Path};
use vna_core::{Dataset, Error, Frame, Measurement, Result, SessionConfig};
use serde::{Deserialize, Serialize};
use std::sync::{atomic::{AtomicBool, Ordering}, Arc, Mutex, MutexGuard};

type Handle = *mut c_void;
type Close = unsafe extern "C" fn(Handle) -> i32;
type Next = unsafe extern "C" fn(Handle) -> Handle;
type Free = unsafe extern "C" fn(Handle);
type Int = unsafe extern "C" fn(Handle) -> i32;
type Count = unsafe extern "C" fn(Handle) -> usize;
type Dims = unsafe extern "C" fn(Handle) -> *const usize;
type Name = unsafe extern "C" fn(Handle) -> *const c_char;
type FieldName = unsafe extern "C" fn(Handle, usize) -> *const c_char;
type Field = unsafe extern "C" fn(Handle, *const c_char, usize) -> Handle;
type Cell = unsafe extern "C" fn(Handle, usize) -> Handle;
type Numbers = unsafe extern "C" fn(Handle, *mut f64, *mut f64, usize) -> i32;
type Bytes = unsafe extern "C" fn(Handle, *mut u8, usize) -> i32;
type NewText = unsafe extern "C" fn(*const c_char, *mut u16, usize, usize) -> Handle;

const ABI: u32 = 4;
const NATIVE_METADATA: &str = "PythonVNANative_json";
pub(crate) static FORMAT_ACCESS: Mutex<()> = Mutex::new(());

extern "C" {
    fn vna_format_abi() -> u32;
    fn vna_mat_open(path: *const c_char) -> Handle;
    fn vna_mat_create(path: *const c_char) -> Handle;
    fn vna_mat_close(file: Handle) -> i32;
    fn vna_mat_next(file: Handle) -> Handle;
    fn vna_var_free(value: Handle);
    fn vna_var_name(value: Handle) -> *const c_char;
    fn vna_var_class(value: Handle) -> i32;
    fn vna_var_rank(value: Handle) -> i32;
    fn vna_var_dims(value: Handle) -> *const usize;
    fn vna_var_complex(value: Handle) -> i32;
    fn vna_var_type(value: Handle) -> i32;
    fn vna_var_bytes(value: Handle) -> usize;
    fn vna_var_copy_bytes(value: Handle, output: *mut u8, count: usize) -> i32;
    fn vna_var_fields(value: Handle) -> usize;
    fn vna_var_field_name(value: Handle, field: usize) -> *const c_char;
    fn vna_var_field(value: Handle, field: *const c_char, index: usize) -> Handle;
    fn vna_var_cell(value: Handle, index: usize) -> Handle;
    fn vna_var_numbers(value: Handle, real: *mut f64, imaginary: *mut f64, count: usize) -> i32;
    fn vna_new_numbers(name: *const c_char, rank: i32, dims: *mut usize, real: *mut f64, imaginary: *mut f64) -> Handle;
    fn vna_new_text(name: *const c_char, text: *mut u16, rows: usize, columns: usize) -> Handle;
    fn vna_new_struct_count(name: *const c_char, rank: i32, dims: *mut usize, fields: *const *const c_char, count: u32) -> Handle;
    fn vna_set_field(value: Handle, field: *const c_char, index: usize, child: Handle);
    fn vna_mat_write(file: Handle, value: Handle) -> i32;
}

#[derive(Serialize,Deserialize)]
struct NativeMetadata {
    version: u32,
    title: String,
    sample_rate: f64,
    channel_names: Vec<String>,
    units: Vec<String>,
    metadata: BTreeMap<String,serde_json::Value>,
}

pub(crate) fn check_abi() -> Result<()> {
    if unsafe { vna_format_abi() } != ABI {
        return Err(Error::Invalid("Unsupported format bridge ABI".into()));
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub enum MatValue {
    Numeric { dims: Vec<usize>, real: Vec<f64>, imaginary: Vec<f64> },
    Text(String),
    TextRows(Vec<String>),
    Struct { dims: Vec<usize>, values: Vec<BTreeMap<String, MatValue>> },
    Cell { dims: Vec<usize>, values: Vec<MatValue> },
    Empty,
}
impl MatValue {
    pub fn numbers(&self) -> &[f64] {
        match self { Self::Numeric { real, .. } => real, _ => &[] }
    }
    pub fn text(&self) -> &str {
        match self {
            Self::Text(value) => value,
            Self::TextRows(rows) => rows.first().map_or("", String::as_str),
            _ => "",
        }
    }
    pub fn fields(&self) -> Option<&BTreeMap<String, MatValue>> {
        match self {
            Self::Struct { values, .. } => values.first(),
            Self::Cell { values, .. } if values.len() == 1 => values[0].fields(),
            _ => None,
        }
    }
    pub fn field(&self, name: &str) -> Option<&Self> { self.fields()?.get(name) }
    pub fn elements(&self) -> Vec<&Self> {
        match self { Self::Cell { values, .. } => values.iter().collect(), _ => vec![self] }
    }
}

pub struct MatReader {
    _guard: MutexGuard<'static,()>,
    handle: Handle,
    close: Close,
    next: Next,
    free: Free,
    class: Int,
    rank: Int,
    dims: Dims,
    is_complex: Int,
    fields: Count,
    name: Name,
    field_name: FieldName,
    field: Field,
    cell: Cell,
    numbers: Numbers,
    data_type: Int,
    bytes: Count,
    copy_bytes: Bytes,
}
impl MatReader {
    pub fn open(path: &Path) -> Result<Self> {
        let guard = FORMAT_ACCESS.lock().unwrap_or_else(|e|e.into_inner());
        check_abi()?;
        unsafe {
            let path_string = CString::new(path.to_string_lossy().as_bytes()).map_err(super::format_error)?;
            let handle = vna_mat_open(path_string.as_ptr());
            if handle.is_null() { return Err(Error::Invalid(format!("Cannot open MAT file: {}", path.display()))); }
            Ok(Self {
                _guard: guard,
                handle,
                close: vna_mat_close,
                next: vna_mat_next,
                free: vna_var_free,
                class: vna_var_class,
                rank: vna_var_rank,
                dims: vna_var_dims,
                is_complex: vna_var_complex,
                fields: vna_var_fields,
                name: vna_var_name,
                field_name: vna_var_field_name,
                field: vna_var_field,
                cell: vna_var_cell,
                numbers: vna_var_numbers,
                data_type: vna_var_type,
                bytes: vna_var_bytes,
                copy_bytes: vna_var_copy_bytes,
            })
        }
    }
    pub fn read_all(&self) -> Result<BTreeMap<String, MatValue>> {
        let mut result = BTreeMap::new();
        let mut remaining = 32_000_000usize;
        loop {
            let value = unsafe { (self.next)(self.handle) };
            if value.is_null() { break; }
            let name = unsafe { (self.name)(value) };
            let key = if name.is_null() { String::new() } else { unsafe { CStr::from_ptr(name) }.to_string_lossy().into() };
            let decoded = unsafe { self.decode(value, 0, &mut remaining) };
            unsafe { (self.free)(value); }
            result.insert(key, decoded?);
        }
        Ok(result)
    }
    unsafe fn decode(&self, value: Handle, depth: usize, budget: &mut usize) -> Result<MatValue> {
        if value.is_null() { return Ok(MatValue::Empty); }
        if depth > 64 { return Err(Error::Invalid("MAT nesting exceeds 64 levels".into())); }
        let rank = (self.rank)(value);
        if !(0..=32).contains(&rank) { return Err(Error::Invalid("Invalid MAT rank".into())); }
        let dims_ptr = (self.dims)(value);
        if rank > 0 && dims_ptr.is_null() { return Err(Error::Invalid("Missing MAT dimensions".into())); }
        let dims = if rank == 0 { vec![] } else { std::slice::from_raw_parts(dims_ptr, rank as usize).to_vec() };
        let count = dims.iter().try_fold(1usize, |n, d| n.checked_mul(*d))
            .ok_or_else(|| Error::Invalid("MAT dimensions overflow".into()))?;
        if count > *budget { return Err(Error::Invalid("MAT data exceeds native preview memory limit".into())); }
        *budget -= count;
        match (self.class)(value) {
            0 => Ok(MatValue::Empty),
            1 => (0..count).map(|index| self.decode((self.cell)(value, index), depth + 1, budget))
                .collect::<Result<Vec<_>>>().map(|values| MatValue::Cell { dims, values }),
            2 => {
                let fields = (self.fields)(value);
                if fields > 4096 { return Err(Error::Invalid("Too many MAT struct fields".into())); }
                let mut objects = Vec::with_capacity(count);
                for index in 0..count {
                    let mut object = BTreeMap::new();
                    for field in 0..fields {
                        let name = (self.field_name)(value, field);
                        if name.is_null() { return Err(Error::Invalid("Missing MAT field name".into())); }
                        let child = (self.field)(value, name, index);
                        object.insert(CStr::from_ptr(name).to_string_lossy().into(),
                            self.decode(child, depth + 1, budget)?);
                    }
                    objects.push(object);
                }
                Ok(MatValue::Struct { dims, values: objects })
            }
            4 => {
                let count = (self.bytes)(value);
                if count > 32_000_000 { return Err(super::format_error("MAT text exceeds preview limit")); }
                let mut bytes = vec![0;count];
                if (self.copy_bytes)(value,bytes.as_mut_ptr(),count) != 0 {
                    return Err(super::format_error("Cannot decode MAT text"));
                }
                let text = match (self.data_type)(value) {
                    1 | 2 | 16 => String::from_utf8(bytes).map_err(super::format_error)?,
                    3 | 4 | 17 if count % 2 == 0 => {
                        let text: Vec<_> = bytes.chunks_exact(2).map(|v|u16::from_ne_bytes(v.try_into().unwrap())).collect();
                        if let [rows, columns] = dims.as_slice() {
                            if *rows > 1 && *columns > 0 && text.len() == rows * columns {
                                let rows = (0..*rows).map(|row| {
                                    let units: Vec<_> = text.iter().skip(row).step_by(*rows).copied().collect();
                                    String::from_utf16(&units).map_err(super::format_error)
                                }).collect::<Result<Vec<_>>>()?;
                                return Ok(MatValue::TextRows(rows));
                            }
                        }
                        String::from_utf16(&text).map_err(super::format_error)?
                    }
                    5 | 6 | 18 if count % 4 == 0 => bytes.chunks_exact(4).map(|v|
                        char::from_u32(u32::from_ne_bytes(v.try_into().unwrap()))
                            .ok_or_else(||super::format_error("Invalid UTF32 character")))
                        .collect::<Result<String>>()?,
                    kind => return Err(super::format_error(format!("Unsupported MAT text type {kind}"))),
                };
                if dims.len() == 2 && dims[0] > 1 && dims[1] > 0 && text.chars().count() == dims[0] * dims[1] {
                    let mut rows = vec![String::new(); dims[0]];
                    for (index, character) in text.chars().enumerate() {
                        rows[index % dims[0]].push(character);
                    }
                    Ok(MatValue::TextRows(rows))
                } else {
                    Ok(MatValue::Text(text.trim_end_matches('\0').into()))
                }
            }
            6..=15 => {
                let mut real = vec![0.0; count];
                let mut imaginary = if (self.is_complex)(value) != 0 { vec![0.0; count] } else { vec![] };
                if count > 0 && (self.numbers)(value, real.as_mut_ptr(),
                    if imaginary.is_empty() { std::ptr::null_mut() } else { imaginary.as_mut_ptr() }, count) != 0 {
                    return Err(Error::Invalid("Cannot decode MAT numeric payload".into()));
                }
                Ok(MatValue::Numeric { dims, real, imaginary })
            }
            _ if count == 0 => Ok(MatValue::Empty),
            class => Err(Error::Invalid(format!("Unsupported MAT class {class}"))),
        }
    }
}
impl Drop for MatReader { fn drop(&mut self) { unsafe { (self.close)(self.handle); } } }

pub enum AnalysisSource {
    Dataset(Dataset),
    Legacy(Dataset, Vec<vna_core::workspace::WorkspaceCurve>, Option<Arc<crate::recorded_vna::RecordedSpectra>>),
    Cangfu(crate::external_import::Imported),
}

fn hdf5_signature_offset(path: &Path) -> Result<Option<u64>> {
    use std::io::ErrorKind::UnexpectedEof;
    let mut file = std::fs::File::open(path)?;
    let mut signature = [0; 8];
    for offset in std::iter::once(0).chain((9..=16).map(|power| 1 << power)) {
        file.seek(SeekFrom::Start(offset))?;
        match file.read_exact(&mut signature) {
            Ok(()) if signature == *b"\x89HDF\r\n\x1a\n" => return Ok(Some(offset)),
            Ok(()) => {}
            Err(error) if error.kind() == UnexpectedEof => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(None)
}

pub fn load_for_analysis(path: &Path, fs_hint: f64, cancel: &std::sync::atomic::AtomicBool) -> Result<AnalysisSource> {
    load_source(path, fs_hint, cancel, false).map(|(source, _)| source)
}

type MeasurementSource = (AnalysisSource, Option<Result<crate::legacy_vna::LegacyAcquisition>>);

pub fn load_for_test(path: &Path, fs_hint: f64, cancel: &AtomicBool) -> Result<MeasurementSource> {
    load_source(path, fs_hint, cancel, true)
}

fn load_source(path: &Path, fs_hint: f64, cancel: &AtomicBool, restore_acquisition: bool) -> Result<MeasurementSource> {
    let hdf5 = hdf5_signature_offset(path)?;
    let read_hdf5 = || crate::hdf5::read(path, cancel).map(|(dataset, curves)| {
        let source = if curves.is_empty() { AnalysisSource::Dataset(dataset) } else { AnalysisSource::Legacy(dataset, curves, None) };
        (source, None)
    });
    if hdf5 == Some(0) { return read_hdf5(); }
    let result = load_mat_source(path, fs_hint, cancel, restore_acquisition);
    if result.is_err() && hdf5.is_some() { return read_hdf5().or(result); }
    result
}

fn load_mat_source(path: &Path, fs_hint: f64, cancel: &AtomicBool, restore_acquisition: bool) -> Result<MeasurementSource> {
    let values = MatReader::open(path)?.read_all()?;
    if let Some(table) = crate::cangfu_mat::table(path, &values, cancel)? {
        let imported = crate::external_import::from_table(path, table, &Default::default(), cancel)?;
        return Ok((AnalysisSource::Cangfu(imported), None));
    }
    let matlab_limits = crate::legacy_vna::matlab_view_limits(path);
    let source = analysis_from_values(path, fs_hint, &values, cancel, matlab_limits, None)?;
    let acquisition = (restore_acquisition && values.contains_key("SLm"))
        .then(|| crate::legacy_vna::parse_measurement_settings(&values, matlab_limits));
    Ok((source, acquisition))
}

pub fn capture_for_analysis(path: &Path, session: &SessionConfig, frame: &Frame, measurement: Option<&Measurement>,
    cancel: &AtomicBool) -> Result<AnalysisSource> {
    let values = crate::legacy_vna::measurement_variables(session, Some(frame), measurement, None, None)?;
    analysis_from_values(path, frame.sample_rate, &values, cancel, false, None)
}

pub(crate) fn analysis_from_values(path: &Path, fs_hint: f64, values: &BTreeMap<String, MatValue>,
    cancel: &AtomicBool, matlab_view_limits: bool, spectrum_density: Option<(f64, f64)>) -> Result<AnalysisSource> {
    let mut dataset = dataset_from_values(path, fs_hint, values, cancel, true, matlab_view_limits)?;
    if let Some(slm) = values.get("SLm") {
        let mut catalog = Dataset { title: dataset.title.clone(), sample_rate: dataset.sample_rate,
            channel_names: vec![], values: vec![], units: vec![], metadata: BTreeMap::new() };
        crate::legacy_vna::read_channels(&mut catalog, values, slm, matlab_view_limits, true)?;
        if let Some((bandwidth, window_correction)) = spectrum_density {
            for metadata in [&mut catalog.metadata, &mut dataset.metadata] {
                metadata.insert("stored_rbw_hz".into(), serde_json::json!(bandwidth));
                metadata.insert("legacy_window_power_correction".into(), serde_json::json!(window_correction));
            }
        }
        let curves = crate::legacy_vna::stored_curves_with_samples(path, slm, &catalog, &dataset, cancel)?;
        let archived = crate::recorded_vna::RecordedSpectra::read(values, slm, &catalog, &dataset.channel_names)?;
        if dataset.values.is_empty() && curves.is_empty() && !archived.has_modal_samples() {
            return Err(Error::Invalid("VNA 文件不含可读取的时程或存档谱；采集设置请通过配置导入打开".into()));
        }
        if dataset.values.is_empty() {
            dataset = catalog;
        } else if let Some(display) = catalog.metadata.remove("legacy_display") {
            dataset.metadata.insert("legacy_display".into(), display);
        }
        Ok(AnalysisSource::Legacy(dataset, curves, Some(Arc::new(archived))))
    } else {
        Ok(AnalysisSource::Dataset(dataset))
    }
}

pub fn load_dataset(path: &Path, fs_hint: f64) -> Result<Dataset> {
    let hdf5 = hdf5_signature_offset(path)?;
    let read_hdf5 = || crate::hdf5::read(path, &Default::default()).map(|(dataset, _)| dataset);
    if hdf5 == Some(0) { return read_hdf5(); }
    let result = load_mat_dataset(path, fs_hint);
    if result.is_err() && hdf5.is_some() { return read_hdf5().or(result); }
    result
}

fn load_mat_dataset(path: &Path, fs_hint: f64) -> Result<Dataset> {
    let values = MatReader::open(path)?.read_all()?;
    if let Some(table) = crate::cangfu_mat::table(path, &values, &Default::default())? {
        let imported = crate::external_import::from_table(path, table, &Default::default(), &Default::default())?;
        return imported.dataset.map(std::sync::Arc::unwrap_or_clone)
            .ok_or_else(|| Error::Invalid("苍孚环路 MAT 不包含可用于回放的时域数据".into()));
    }
    dataset_from_values(path, fs_hint, &values, &Default::default(), false, crate::legacy_vna::matlab_view_limits(path))
}

fn dataset_from_values(path: &Path, fs_hint: f64, values: &BTreeMap<String, MatValue>, cancel: &AtomicBool,
    allow_spectral_only: bool, matlab_view_limits: bool) -> Result<Dataset> {
    if let Some(header) = values.get(NATIVE_METADATA) {
        let header: NativeMetadata = serde_json::from_str(header.text())?;
        if header.version != 1 { return Err(super::format_error("Unsupported native MAT document")); }
        let matrix = values.get("raw_volts").ok_or_else(||super::format_error("Missing raw_volts matrix"))?;
        let (dims,real) = match matrix {
            MatValue::Numeric{dims,real,imaginary} if imaginary.is_empty() => (dims,real),
            _ => return Err(super::format_error("raw_volts must be a real matrix")),
        };
        if dims.len() != 2 || dims[1] != header.channel_names.len() || dims[0] < 2 {
            return Err(super::format_error("MAT channel order or dimensions do not match metadata"));
        }
        let dataset = Dataset {
            title: header.title, sample_rate: header.sample_rate, channel_names: header.channel_names,
            values: real.chunks_exact(dims[0]).map(|v|v.to_vec()).collect(),
            units: header.units, metadata: header.metadata,
        };
        dataset.frame(0,0,dims[0])?;
        return Ok(dataset);
    }
    let mut dataset = Dataset { title: path.file_name().unwrap_or_default().to_string_lossy().into(),
        sample_rate: fs_hint, channel_names: vec![], values: vec![], units: vec![], metadata: BTreeMap::new() };
    if let Some(slm) = values.get("SLm") {
        crate::legacy_vna::read_channels(&mut dataset, values, slm, matlab_view_limits, false)?;
        if allow_spectral_only && dataset.values.is_empty() {
            return Ok(dataset);
        }
    } else {
        if let Some(dataset) = simulink_dataset(path, values, cancel)? { return Ok(dataset); }
        // Numeric matrices use MATLAB column-major layout; preserve channel columns.
        for (name, value) in values {
            if let MatValue::Numeric { dims, real, imaginary } = value {
                if real.len() < 2 || !imaginary.is_empty() || name.eq_ignore_ascii_case("time") || name == "t" { continue; }
                let rows = dims.first().copied().unwrap_or(real.len());
                let columns = if dims.len() > 1 { dims[1] } else { 1 };
                if rows > 1 && columns > 1 {
                    for index in 0..columns {
                        dataset.channel_names.push(format!("{name}:{}", index + 1));
                        dataset.values.push(real[index * rows..(index + 1) * rows].to_vec());
                    }
                } else { dataset.channel_names.push(name.clone()); dataset.values.push(real.clone()); }
            }
        }
        for key in ["time", "t"] {
            if let Some(times) = values.get(key).map(MatValue::numbers) {
                if times.len() > 1 && times[1] > times[0] { dataset.sample_rate = 1.0 / (times[1] - times[0]); }
            }
        }
    }
    if dataset.values.is_empty() { return Err(Error::Invalid("MAT file has no supported time-domain arrays".into())); }
    let n = dataset.values[0].len();
    if dataset.values.iter().any(|v|v.len() != n) {
        return Err(super::format_error("MAT channel lengths differ; refusing to truncate data"));
    }
    dataset.frame(0, 0, n)?;
    Ok(dataset)
}

fn simulink_dataset(path: &Path, values: &BTreeMap<String, MatValue>, cancel: &AtomicBool) -> Result<Option<Dataset>> {
    let named_time = values.keys().any(|name| crate::hdf5::time_key(name));
    let structured = values.values().any(|value| matches!(value, MatValue::Struct { .. } | MatValue::Cell { .. }));
    if !(named_time || structured) { return Ok(None); }
    let mut reader = SimulinkReader { signals: crate::hdf5::SignalRecords::new(cancel), cancel };
    reader.fields("", values, None, 0)?;
    if reader.signals.is_empty() { Ok(None) } else { reader.signals.finish(path).map(Some) }
}

struct SimulinkReader<'a> {
    signals: crate::hdf5::SignalRecords<'a>,
    cancel: &'a AtomicBool,
}

impl SimulinkReader<'_> {
    fn fields(&mut self, name: &str, fields: &BTreeMap<String, MatValue>, time: Option<&Arc<Vec<f64>>>, depth: usize) -> Result<()> {
        let local_time = fields.iter().find_map(|(field, value)| {
            if !crate::hdf5::time_key(field) { return None; }
            match value {
                MatValue::Numeric { dims, real, imaginary } if imaginary.is_empty()
                    && dims.iter().filter(|&&dimension| dimension > 1).count() == 1
                    && crate::hdf5::increasing_time(real) => Some(Arc::new(real.clone())),
                _ => None,
            }
        });
        let time = local_time.as_ref().or(time);
        for (field, value) in fields {
            if field.starts_with('#') || crate::hdf5::time_key(field) { continue; }
            let label = if name.is_empty() { field.clone() }
                else if field.eq_ignore_ascii_case("data") || field.eq_ignore_ascii_case("values") { name.to_owned() }
                else { format!("{name}.{field}") };
            self.collect(&label, value, time, depth + 1)?;
        }
        Ok(())
    }

    fn collect(&mut self, name: &str, value: &MatValue, time: Option<&Arc<Vec<f64>>>, depth: usize) -> Result<()> {
        if self.cancel.load(Ordering::Relaxed) { return Err(super::format_error("已取消读取 Simulink MAT")); }
        if depth > 32 { return Err(super::format_error("Simulink MAT 结构嵌套过深")); }
        match value {
            MatValue::Struct { values, .. } => {
                for (index, fields) in values.iter().enumerate() {
                    let candidate = if values.len() == 1 { name.to_owned() } else { format!("{name}_{}", index + 1) };
                    let label = fields.iter().find_map(|(field, value)| {
                        matches!(field.to_ascii_lowercase().as_str(), "name" | "label" | "blockname" | "blockpath")
                            .then(|| value.text().trim()).filter(|text| !text.is_empty())
                    }).unwrap_or(&candidate);
                    self.fields(label, fields, time, depth)?;
                }
            }
            MatValue::Cell { values, .. } => {
                for (index, value) in values.iter().enumerate() {
                    let label = if values.len() == 1 { name.to_owned() } else { format!("{name}_{}", index + 1) };
                    self.collect(&label, value, time, depth + 1)?;
                }
            }
            MatValue::Numeric { dims, real, imaginary } if dims.len() == 2 && real.len() >= 2 => {
                let (rows, columns) = (dims[0], dims[1]);
                let matrix = |data: &[f64]| crate::hdf5::Matrix {
                    rows, columns,
                    values: (0..rows).flat_map(|row| (0..columns).map(move |column| data[column * rows + row])).collect(),
                };
                if imaginary.iter().any(|value| value.abs() > 1e-12 || !value.is_finite()) {
                    self.signals.append(&format!("{name}.real"), matrix(real), time)?;
                    self.signals.append(&format!("{name}.imag"), matrix(imaginary), time)?;
                } else {
                    self.signals.append(name, matrix(real), time)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

pub fn write_dataset(path: &Path, dataset: &Dataset) -> Result<()> {
    let samples = dataset.values.first().map_or(0,Vec::len);
    dataset.frame(0,0,samples)?;
    let metadata = NativeMetadata {
        version: 1, title: dataset.title.clone(), sample_rate: dataset.sample_rate,
        channel_names: dataset.channel_names.clone(), units: dataset.units.clone(),
        metadata: dataset.metadata.clone(),
    };
    let mut text: Vec<u16> = serde_json::to_string(&metadata)?.encode_utf16().collect();
    let mut time: Vec<_> = (0..samples).map(|i|i as f64 / dataset.sample_rate).collect();
    let mut data: Vec<_> = dataset.values.iter().flatten().copied().collect();
    let _guard = FORMAT_ACCESS.lock().unwrap_or_else(|e|e.into_inner());
    check_abi()?;
    unsafe {
        super::session::atomic_path_write(path,|temporary| {
            let path = CString::new(temporary.to_string_lossy().as_bytes()).map_err(super::format_error)?;
            let handle = vna_mat_create(path.as_ptr());
            if handle.is_null() { return Err(super::format_error("Cannot create MAT staging file")); }
            let result = (|| {
                let mut dimensions = [samples,dataset.channel_names.len()];
                let matrix = vna_new_numbers(b"raw_volts\0".as_ptr() as _,2,dimensions.as_mut_ptr(),
                    data.as_mut_ptr(),std::ptr::null_mut());
                let mut dimensions = [samples,1];
                let axis = vna_new_numbers(b"time\0".as_ptr() as _,2,dimensions.as_mut_ptr(),
                    time.as_mut_ptr(),std::ptr::null_mut());
                let header = vna_new_text(b"PythonVNANative_json\0".as_ptr() as _,text.as_mut_ptr(),1,text.len());
                let mut failed = false;
                for variable in [matrix,axis,header] {
                    if variable.is_null() { failed = true; }
                    else {
                        if !failed && vna_mat_write(handle,variable) != 0 { failed = true; }
                        vna_var_free(variable);
                    }
                }
                if failed { return Err(super::format_error("MAT variable write failed")); }
                Ok(())
            })();
            let closed = vna_mat_close(handle);
            result?;
            if closed != 0 { return Err(super::format_error("MAT close failed")); }
            Ok(())
        })
    }
}

struct OwnedVariable(Handle, Free);
impl Drop for OwnedVariable {
    fn drop(&mut self) {
        if !self.0.is_null() { unsafe { (self.1)(self.0) }; }
    }
}

pub(crate) fn write_variables(path: &Path, variables: BTreeMap<String, MatValue>) -> Result<()> {
    struct Writer {
        free: Free,
        numbers: unsafe extern "C" fn(*const c_char, i32, *mut usize, *mut f64, *mut f64) -> Handle,
        text: NewText,
        structure: unsafe extern "C" fn(*const c_char, i32, *mut usize, *const *const c_char, u32) -> Handle,
        set: unsafe extern "C" fn(Handle, *const c_char, usize, Handle),
    }
    impl Writer {
        unsafe fn new_variable(&self, name: &str, value: MatValue) -> Result<OwnedVariable> {
            let name = CString::new(name).map_err(super::format_error)?;
            let handle = match value {
                MatValue::Numeric { mut dims, mut real, mut imaginary } => {
                    let imaginary = if imaginary.is_empty() { std::ptr::null_mut() } else { imaginary.as_mut_ptr() };
                    (self.numbers)(name.as_ptr(), dims.len() as i32, dims.as_mut_ptr(), real.as_mut_ptr(), imaginary)
                }
                MatValue::Empty => (self.numbers)(name.as_ptr(), 2, [0, 0].as_mut_ptr(),
                    std::ptr::null_mut(), std::ptr::null_mut()),
                MatValue::Text(text) => {
                    let mut text: Vec<_> = text.encode_utf16().collect();
                    (self.text)(name.as_ptr(), text.as_mut_ptr(), 1, text.len())
                }
                MatValue::TextRows(rows) => {
                    let columns = rows.iter().map(|row| row.encode_utf16().count()).max().unwrap_or(0);
                    let mut text = vec![u16::from(b' '); rows.len() * columns];
                    for (row, value) in rows.iter().enumerate() {
                        for (column, unit) in value.encode_utf16().enumerate() {
                            text[row + column * rows.len()] = unit;
                        }
                    }
                    (self.text)(name.as_ptr(), text.as_mut_ptr(), rows.len(), columns)
                }
                MatValue::Struct { mut dims, values } => {
                    let fields: std::collections::BTreeSet<_> = values.iter().flat_map(|row| row.keys().cloned()).collect();
                    let names = fields.into_iter().map(|field| CString::new(field).map_err(super::format_error))
                        .collect::<Result<Vec<_>>>()?;
                    let pointers: Vec<_> = names.iter().map(|field| field.as_ptr()).collect();
                    let root = (self.structure)(name.as_ptr(), dims.len() as i32, dims.as_mut_ptr(),
                        pointers.as_ptr(), pointers.len() as u32);
                    if root.is_null() { return Err(super::format_error("Cannot allocate MAT struct")); }
                    let root = OwnedVariable(root, self.free);
                    for (index, mut row) in values.into_iter().enumerate() {
                        for field in &names {
                            let key = field.to_str().map_err(super::format_error)?;
                            let mut child = self.new_variable(key, row.remove(key).unwrap_or(MatValue::Empty))?;
                            (self.set)(root.0, field.as_ptr(), index, child.0);
                            child.0 = std::ptr::null_mut();
                        }
                    }
                    return Ok(root);
                }
                _ => return Err(super::format_error("This MAT output type is unsupported")),
            };
            if handle.is_null() { return Err(super::format_error("Cannot allocate MAT variable")); }
            Ok(OwnedVariable(handle, self.free))
        }
    }

    let _guard = FORMAT_ACCESS.lock().unwrap_or_else(|error| error.into_inner());
    check_abi()?;
    unsafe {
        let writer = Writer {
            free: vna_var_free,
            numbers: vna_new_numbers,
            text: vna_new_text,
            structure: vna_new_struct_count,
            set: vna_set_field,
        };
        super::session::atomic_path_write(path, |temporary| {
            let name = CString::new(temporary.to_string_lossy().as_bytes()).map_err(super::format_error)?;
            let file = vna_mat_create(name.as_ptr());
            if file.is_null() { return Err(super::format_error("Cannot create VNA staging file")); }
            let result = (|| {
                for (name, value) in variables {
                    let variable = writer.new_variable(&name, value)?;
                    if vna_mat_write(file, variable.0) != 0 { return Err(super::format_error(format!("Cannot write MAT variable {name}"))); }
                }
                Ok(())
            })();
            let closed = vna_mat_close(file);
            result?;
            if closed != 0 { return Err(super::format_error("MAT close failed")); }
            Ok(())
        })
    }
}
