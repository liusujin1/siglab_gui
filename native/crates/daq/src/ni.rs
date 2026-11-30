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

pub fn normalize_iepe_current_amps(current_ma: f64) -> Result<f64> {
    if !current_ma.is_finite() || current_ma < 0.0 {
        return Err(Error::Invalid("IEPE excitation current must be a finite non-negative value".into()));
    }
    let effective_ma = if current_ma == 0.0 { 2.1 } else { current_ma };
    let target_ma = if (effective_ma - 2.1).abs() <= effective_ma.abs() { 2.1 } else { 0.0 };
    Ok(target_ma / 1000.0)
}

pub fn validate_session_for_device(session: &SessionConfig, selected: &Device) -> Result<()> {
    session.validate()?;
    if session.acquisition.excitation.enabled {
        return Err(Error::Invalid("NI AO is not qualified in native preview; excitation remains disabled".into()));
    }
    for channel in session.ai_channels.iter().filter(|c| c.enabled) {
        if channel.iepe_enabled || channel.coupling.eq_ignore_ascii_case("bias") {
            if !selected.supports_iepe {
                return Err(Error::Backend(format!(
                    "Selected NI device '{}' ({}) has no qualified IEPE support",
                    selected.name, selected.product_type
                )));
            }
            normalize_iepe_current_amps(channel.iepe_current_ma)?;
        }
    }
    Ok(())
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
    state_uncertain: bool,
}
impl Ni {
    pub fn new() -> Result<Self> {
        Ok(Self { library: Library::system("nicaiu.dll")?, task: std::ptr::null_mut(),
            session: SessionConfig::default(), sample_rate: 0.0, index: 0, samples: 0, start_ns: 0,
            running: false, state_uncertain: false })
    }
    fn clear(&mut self) -> Result<()> {
        if self.task.is_null() {
            self.running = false;
            return Ok(());
        }
        let task = std::mem::replace(&mut self.task, std::ptr::null_mut());
        self.running = false;
        let result = unsafe {
            let clear: TaskAction = self.library.symbol(b"DAQmxClearTask\0")?;
            check(&self.library, clear(task))
        };
        self.state_uncertain = result.is_err();
        result
    }
    fn configure_task(&mut self, session: &SessionConfig, selected: &Device) -> Result<f64> {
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
                if channel.iepe_enabled || channel.coupling.eq_ignore_ascii_case("bias") {
                    let set_source: ChannelInt = self.library.symbol(b"DAQmxSetAIExcitSrc\0")?;
                    let set_type: ChannelInt = self.library.symbol(b"DAQmxSetAIExcitVoltageOrCurrent\0")?;
                    let set_value: ChannelFloat = self.library.symbol(b"DAQmxSetAIExcitVal\0")?;
                    let current_amps = normalize_iepe_current_amps(channel.iepe_current_ma)?;
                    check(&self.library, set_type(self.task, name.as_ptr(), 10134))?;
                    check(&self.library, set_source(self.task, name.as_ptr(), 10200))?;
                    check(&self.library, set_value(self.task, name.as_ptr(), current_amps))?;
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
        validate_session_for_device(session, selected)?;
        self.session = session.clone();
        match self.configure_task(session, selected) {
            Ok(rate) => Ok(rate),
            Err(error) => {
                let _ = self.clear();
                Err(error)
            }
        }
    }
    fn start(&mut self) -> Result<()> {
        if self.task.is_null() { return Err(Error::Backend("NI task is not configured".into())); }
        unsafe {
            let start: TaskAction = self.library.symbol(b"DAQmxStartTask\0")?;
            check(&self.library, start(self.task))?;
        }
        self.start_ns = vna_formats::recording::unix_ns(); self.samples = 0; self.index = 0;
        self.running = true; self.state_uncertain = false; Ok(())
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
        self.running = false;
        let result = unsafe {
            let stop: TaskAction = self.library.symbol(b"DAQmxStopTask\0")?;
            check(&self.library, stop(self.task))
        };
        self.state_uncertain = result.is_err();
        result
    }
    fn state_uncertain(&self) -> bool { self.state_uncertain }
}
impl Drop for Ni { fn drop(&mut self) { let _ = self.stop(); let _ = self.clear(); } }

#[cfg(test)]
mod tests {
    use super::*;

    fn device(product_type: &str, supports_iepe: bool, supports_output: bool) -> Device {
        Device {
            name: "DevTest".into(),
            backend: "ni".into(),
            product_type: product_type.into(),
            ai_channels: (0..4).map(|i| format!("DevTest/ai{i}")).collect(),
            supports_iepe,
            supports_output,
            calibration_verified: false,
            is_simulated: Some(true),
        }
    }

    #[test]
    fn ni_preflight_rejects_unqualified_ao_and_unsupported_iepe_by_model() {
        let usb4431 = device("USB-4431", true, true);
        let usb6000 = device("USB-6000", false, false);

        let mut ao_session = SessionConfig::default();
        ao_session.acquisition.excitation.enabled = true;
        let ao_err = validate_session_for_device(&ao_session, &usb4431).unwrap_err().to_string();
        assert!(ao_err.contains("NI AO"));

        let mut iepe_session = SessionConfig::default();
        iepe_session.ai_channels[0].iepe_enabled = true;
        iepe_session.ai_channels[0].iepe_current_ma = 2.1;
        assert!(validate_session_for_device(&iepe_session, &usb4431).is_ok());
        let iepe_err = validate_session_for_device(&iepe_session, &usb6000).unwrap_err().to_string();
        assert!(iepe_err.contains("IEPE"));

        let mut bias_session = SessionConfig::default();
        bias_session.ai_channels[1].coupling = "BIAS".into();
        assert!(validate_session_for_device(&bias_session, &usb6000).is_err());
        assert!(validate_session_for_device(&bias_session, &usb4431).is_ok());
    }

    #[test]
    fn ni_iepe_current_normalizes_to_supported_values_and_rejects_invalid() {
        assert!((normalize_iepe_current_amps(0.0).unwrap() - 0.0021).abs() < 1e-12);
        assert!((normalize_iepe_current_amps(2.1).unwrap() - 0.0021).abs() < 1e-12);
        assert!((normalize_iepe_current_amps(4.0).unwrap() - 0.0021).abs() < 1e-12);
        assert!(normalize_iepe_current_amps(-0.5).is_err());
        assert!(normalize_iepe_current_amps(f64::NAN).is_err());
    }

    #[test]
    fn ni_backend_handles_missing_device_and_unconfigured_start_safely() {
        let Ok(mut ni) = Ni::new() else {
            return;
        };
        assert!(!ni.state_uncertain());
        assert!(ni.start().is_err());

        let mut ao_session = SessionConfig::default();
        ao_session.acquisition.excitation.enabled = true;
        assert!(ni.configure(&ao_session, Some("DevDoesNotExist")).is_err());
        assert!(ni.task.is_null());
        assert!(!ni.state_uncertain());

        let missing = ni.configure(&SessionConfig::default(), Some("DevDoesNotExist"));
        assert!(missing.is_err());
        assert!(ni.task.is_null());
        assert!(ni.start().is_err());
        assert!(!ni.state_uncertain());
    }
}
