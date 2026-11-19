use crate::Backend;
use std::{ffi::{c_char, c_void, CStr, CString}, sync::atomic::{AtomicBool, Ordering}};
use vna_core::{library::Library, protocol::Device, Error, Frame, Result, SessionConfig};

type Task = *mut c_void;
type DeviceNames = unsafe extern "system" fn(*mut c_char, u32) -> i32;
type DeviceProperty = unsafe extern "system" fn(*const c_char, *mut c_char, u32) -> i32;
type DeviceBool = unsafe extern "system" fn(*const c_char, *mut u32) -> i32;
type TaskAction = unsafe extern "system" fn(Task) -> i32;
type ErrorInfo = unsafe extern "system" fn(*mut c_char, u32) -> i32;
type CreateTask = unsafe extern "system" fn(*const c_char, *mut Task) -> i32;
type AddVoltage = unsafe extern "system" fn(Task, *const c_char, *const c_char, i32, f64, f64, i32, *const c_char) -> i32;
type Timing = unsafe extern "system" fn(Task, *const c_char, f64, i32, i32, u64) -> i32;
type GetRate = unsafe extern "system" fn(Task, *mut f64) -> i32;
type ChannelInt = unsafe extern "system" fn(Task, *const c_char, i32) -> i32;
type ChannelFloat = unsafe extern "system" fn(Task, *const c_char, f64) -> i32;
type Read = unsafe extern "system" fn(Task, i32, f64, u32, *mut f64, u32, *mut i32, *mut c_void) -> i32;

fn check(library: &Library, code: i32) -> Result<()> {
    if code >= 0 { return Ok(()); }
    let mut buffer = vec![0u8; 8192];
    unsafe {
        if let Ok(info) = library.symbol::<ErrorInfo>(b"DAQmxGetExtendedErrorInfo\0") {
            info(buffer.as_mut_ptr() as _, buffer.len() as u32);
        }
    }
    let end = buffer.iter().position(|b| *b == 0).unwrap_or(buffer.len());
    Err(Error::Backend(format!("NI-DAQmx {code}: {}", String::from_utf8_lossy(&buffer[..end]))))
}
fn query(library: &Library, name: &'static [u8], device: &CString) -> Result<String> {
    let mut buffer = vec![0u8; 8192];
    unsafe {
        let function: DeviceProperty = library.symbol(name)?;
        check(library, function(device.as_ptr(), buffer.as_mut_ptr() as _, buffer.len() as u32))?;
    }
    Ok(unsafe { CStr::from_ptr(buffer.as_ptr() as _) }.to_string_lossy().into())
}
pub fn enumerate() -> Result<Vec<Device>> {
    let library = Library::system("nicaiu.dll")?;
    let mut buffer = vec![0u8; 8192];
    unsafe {
        let names: DeviceNames = library.symbol(b"DAQmxGetSysDevNames\0")?;
        check(&library, names(buffer.as_mut_ptr() as _, buffer.len() as u32))?;
    }
    let names = unsafe { CStr::from_ptr(buffer.as_ptr() as _) }.to_string_lossy();
    let mut devices = vec![];
    for name in names.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let device = CString::new(name).map_err(vna_formats::format_error)?;
        let product = query(&library, b"DAQmxGetDevProductType\0", &device)?;
        let ai = query(&library, b"DAQmxGetDevAIPhysicalChans\0", &device)?;
        let ao = query(&library, b"DAQmxGetDevAOPhysicalChans\0", &device).unwrap_or_default();
        let is_simulated = unsafe {
            library.symbol::<DeviceBool>(b"DAQmxGetDevIsSimulated\0").ok().and_then(|query| {
                let mut value = 0;
                if query(device.as_ptr(), &mut value) >= 0 { Some(value != 0) } else { None }
            })
        };
        devices.push(Device { name: name.into(), backend: "ni".into(), supports_iepe: product.contains("4431"),
            product_type: product, ai_channels: ai.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
            supports_output: !ao.trim().is_empty(), calibration_verified: false, is_simulated });
    }
    Ok(devices)
}

pub struct Ni {
    library: Library,
    task: Task,
    session: SessionConfig,
    sample_rate: f64,
    index: u64,
    samples: u64,
    start_ns: u64,
    running: bool,
}
impl Ni {
    pub fn new() -> Result<Self> {
        Ok(Self { library: Library::system("nicaiu.dll")?, task: std::ptr::null_mut(),
            session: SessionConfig::default(), sample_rate: 0.0, index: 0, samples: 0, start_ns: 0, running: false })
    }
    fn clear(&mut self) -> Result<()> {
        if self.task.is_null() { return Ok(()); }
        unsafe {
            let clear: TaskAction = self.library.symbol(b"DAQmxClearTask\0")?;
            check(&self.library, clear(self.task))?;
        }
        self.task = std::ptr::null_mut(); self.running = false; Ok(())
    }
}
impl Backend for Ni {
    fn configure(&mut self, session: &SessionConfig, device: Option<&str>) -> Result<f64> {
        session.validate()?;
        if session.acquisition.excitation.enabled {
            return Err(Error::Invalid("NI AO is not qualified in native preview; excitation remains disabled".into()));
        }
        self.clear()?;
        let devices = enumerate()?;
        let selected = match device {
            Some(name) => devices.iter().find(|d| d.name == name),
            None => devices.iter().find(|d| d.product_type.contains("4431")).or(devices.first()),
        }.ok_or_else(|| Error::Backend("No matching NI device".into()))?;
        self.session = session.clone();
        unsafe {
            let create: CreateTask = self.library.symbol(b"DAQmxCreateTask\0")?;
            check(&self.library, create(b"\0".as_ptr() as _, &mut self.task))?;
            let add: AddVoltage = self.library.symbol(b"DAQmxCreateAIVoltageChan\0")?;
            for channel in session.ai_channels.iter().filter(|c| c.enabled) {
                let physical = channel.physical_name.rsplit('/').next().unwrap_or(&channel.name);
                let physical = CString::new(format!("{}/{physical}", selected.name)).map_err(vna_formats::format_error)?;
                let name = CString::new(channel.name.as_str()).map_err(vna_formats::format_error)?;
                let range = if selected.product_type.contains("4431") { 10.0 } else { channel.full_scale.abs().max(0.01) };
                check(&self.library, add(self.task, physical.as_ptr(), name.as_ptr(), -1, -range, range, 10348, std::ptr::null()))?;
                let coupling = match channel.coupling.to_ascii_lowercase().as_str() { "dc" => 10050, _ => 10045 };
                let set_coupling: ChannelInt = self.library.symbol(b"DAQmxSetAICoupling\0")?;
                check(&self.library, set_coupling(self.task, name.as_ptr(), coupling))?;
                if channel.iepe_enabled || channel.coupling == "bias" {
                    if !selected.supports_iepe { return Err(Error::Backend("Selected NI device has no qualified IEPE support".into())); }
                    let set_source: ChannelInt = self.library.symbol(b"DAQmxSetAIExcitSrc\0")?;
                    let set_type: ChannelInt = self.library.symbol(b"DAQmxSetAIExcitVoltageOrCurrent\0")?;
                    let set_value: ChannelFloat = self.library.symbol(b"DAQmxSetAIExcitVal\0")?;
                    check(&self.library, set_type(self.task, name.as_ptr(), 10134))?;
                    check(&self.library, set_source(self.task, name.as_ptr(), 10200))?;
                    check(&self.library, set_value(self.task, name.as_ptr(), channel.iepe_current_ma / 1000.0))?;
                }
            }
            let timing: Timing = self.library.symbol(b"DAQmxCfgSampClkTiming\0")?;
            check(&self.library, timing(self.task, b"\0".as_ptr() as _, session.acquisition.sample_rate,
                10280, 10123, (session.acquisition.sample_rate as u64 * 4).max(session.acquisition.frame_size as u64 * 8)))?;
            let rate: GetRate = self.library.symbol(b"DAQmxGetSampClkRate\0")?;
            check(&self.library, rate(self.task, &mut self.sample_rate))?;
        }
        Ok(self.sample_rate)
    }
    fn start(&mut self) -> Result<()> {
        if self.task.is_null() { return Err(Error::Backend("NI task is not configured".into())); }
        unsafe {
            let start: TaskAction = self.library.symbol(b"DAQmxStartTask\0")?;
            check(&self.library, start(self.task))?;
        }
        self.start_ns = vna_formats::recording::unix_ns(); self.samples = 0; self.index = 0; self.running = true; Ok(())
    }
    fn read(&mut self, stop: &AtomicBool) -> Result<Option<Frame>> {
        if !self.running || stop.load(Ordering::Acquire) { return Ok(None); }
        let channels: Vec<_> = self.session.ai_channels.iter().filter(|c| c.enabled).collect();
        let count = (self.sample_rate * 0.025).ceil().max(1.0) as usize;
        let mut data = vec![0.0; count * channels.len()];
        let mut read = 0i32;
        let code = unsafe {
            let function: Read = self.library.symbol(b"DAQmxReadAnalogF64\0")?;
            function(self.task, count as i32, 0.05, 0, data.as_mut_ptr(), data.len() as u32, &mut read, std::ptr::null_mut())
        };
        if code == -200284 && read == 0 { return Ok(None); }
        check(&self.library, code)?;
        if read <= 0 || read as usize > count { return Err(Error::Backend("NI returned an invalid sample count".into())); }
        let read = read as usize;
        let volts = (0..channels.len()).map(|i| data[i * read..(i + 1) * read].to_vec()).collect();
        let frame = Frame { sample_rate: self.sample_rate, channel_names: channels.iter().map(|c| c.name.clone()).collect(),
            volts, frame_index: self.index, start_unix_ns: self.start_ns + (self.samples as f64 * 1e9 / self.sample_rate) as u64,
            metadata: [("backend".into(), serde_json::json!("ni")),
                ("stream_continuity_verified".into(), serde_json::json!(false))].into_iter().collect() };
        self.index += 1; self.samples += read as u64;
        Ok(Some(frame))
    }
    fn stop(&mut self) -> Result<()> {
        if !self.running { return Ok(()); }
        unsafe {
            let stop: TaskAction = self.library.symbol(b"DAQmxStopTask\0")?;
            check(&self.library, stop(self.task))?;
        }
        self.running = false; Ok(())
    }
}
impl Drop for Ni { fn drop(&mut self) { let _ = self.stop(); let _ = self.clear(); } }
