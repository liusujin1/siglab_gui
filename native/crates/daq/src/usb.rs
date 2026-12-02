use crate::Backend;
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, HashSet, VecDeque}, ffi::{c_char, c_void},
    mem::ManuallyDrop, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant}};
use vna_core::{library::Library, protocol::{ChannelProbe, Device, UsbProbe}, Error, Frame, Result, SessionConfig};
use windows_sys::Win32::{Foundation::{CloseHandle, WAIT_OBJECT_0},
    System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject}};

const VID: u16 = 0x0547;
const PID: u16 = 0x1003;
const QUALIFIED_DESCRIPTOR: &str = "21442100011804040001f400ffffd8f000002710ff800000007fffff000081160d";
const QUALIFIED_FIRMWARE: &str = "2156070200800d";
const SETTLE_SAMPLES: f64 = 128.0;
const SETTLE_MARGIN_SECONDS: f64 = 0.005;
const ADC_MIN: i32 = -8388608;
const ADC_MAX: i32 = 8388607;
const WIRE_CHANNELS: usize = 4;
const SCAN_BYTES: usize = WIRE_CHANNELS * std::mem::size_of::<i32>();

#[path = "usb_dasp.rs"]
pub mod dasp;

#[derive(Default)]
struct StartupZeros {
    samples: u64,
    complete: bool,
}

#[derive(Default)]
struct SampleStream {
    bytes: VecDeque<u8>,
    received: u64,
    last_short: Option<(u64, usize, usize)>,
}

impl SampleStream {
    fn append(&mut self, bytes: &[u8], requested: usize) {
        if bytes.len() < requested {
            self.last_short = Some((self.received, bytes.len(), requested));
        }
        self.received += bytes.len() as u64;
        self.bytes.extend(bytes.iter().copied());
    }

    fn read_scan(&mut self, sample: u64) -> Result<[i32; WIRE_CHANNELS]> {
        let mut scan = [0; WIRE_CHANNELS];
        for (channel, count) in scan.iter_mut().enumerate() {
            let mut bytes = [0; 4];
            for byte in &mut bytes { *byte = self.bytes.pop_front().unwrap(); }
            *count = i32::from_le_bytes(bytes);
            if !(ADC_MIN..=ADC_MAX).contains(count) {
                let offset = sample * SCAN_BYTES as u64 + channel as u64 * 4;
                let short = self.last_short.map_or_else(|| "无".into(), |(start, length, requested)| {
                    format!("偏移 {start}，实际 {length}/{requested} 字节")
                });
                return Err(Error::Backend(format!(
                    "USB 样本不符合有符号 24 位格式（样本序号 {sample}，物理通道 ai{channel}，字节偏移 {offset}，\
                    原始字节 {}，最近一次短传输：{short}）", hex(&bytes))));
            }
        }
        Ok(scan)
    }
}

impl StartupZeros {
    fn observe(&mut self, scan: &[i32; 4]) {
        if !self.complete {
            self.complete = scan.iter().any(|value| *value != 0);
            if !self.complete { self.samples += 1; }
        }
    }
}

struct Input {
    index: usize,
    volts_per_count: f64,
    zero_count: f64,
    name: String,
    mode: String,
    full_scale_v: f64,
    mode_byte: u8,
    fixed_mode: bool,
}

impl Input {
    fn volts(&self, counts: i32) -> f64 { (f64::from(counts) - self.zero_count) * self.volts_per_count }
}

fn settle(start: Instant, minimum: Duration, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::Acquire) { return false; }
        let remaining = minimum.saturating_sub(start.elapsed());
        if remaining.is_zero() { return true; }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
    }
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct Descriptor {
    length: u8, kind: u8, usb: u16, class: u8, subclass: u8, protocol: u8,
    packet: u8, vid: u16, pid: u16, release: u16,
    manufacturer: u8, product: u8, serial: u8, configurations: u8,
}
#[repr(C, packed)]
struct UsbDevice {
    next: *mut UsbDevice, previous: *mut UsbDevice, filename: [c_char; 512], bus: *mut c_void,
    descriptor: Descriptor, config: *mut c_void, device: *mut c_void, number: u8,
    children_count: u8, children: *mut c_void,
}
#[repr(C, packed)]
struct Bus {
    next: *mut Bus, previous: *mut Bus, dirname: [c_char; 512], devices: *mut UsbDevice,
    location: u32, root: *mut c_void,
}
type Handle = *mut c_void;
type Init = unsafe extern "C" fn();
type Int = unsafe extern "C" fn() -> i32;
type Busses = unsafe extern "C" fn() -> *mut Bus;
type Open = unsafe extern "C" fn(*mut UsbDevice) -> Handle;
type Close = unsafe extern "C" fn(Handle) -> i32;
type Interface = unsafe extern "C" fn(Handle, i32) -> i32;
type StringRead = unsafe extern "C" fn(Handle, i32, *mut c_char, usize) -> i32;
type ReadDescriptor = unsafe extern "C" fn(Handle, u8, u8, *mut c_void, i32) -> i32;
type Bulk = unsafe extern "C" fn(Handle, i32, *mut c_char, i32, i32) -> i32;
type Setup = unsafe extern "C" fn(Handle, *mut Handle, u8) -> i32;
type Submit = unsafe extern "C" fn(Handle, *mut c_char, i32) -> i32;
type Reap = unsafe extern "C" fn(Handle, i32) -> i32;
type Free = unsafe extern "C" fn(*mut Handle) -> i32;

struct Api {
    _library: Library, init: Init, find_busses: Int, find_devices: Int, busses: Busses,
    open: Open, close: Close, claim: Interface, release: Interface, string: StringRead,
    descriptor: ReadDescriptor, write: Bulk, read: Bulk, clear_halt: Interface,
    setup: Setup, submit: Submit, reap: Reap, cancel: Close, free: Free,
}
impl Api {
    fn load() -> Result<Self> {
        let library = Library::system("libusb0.dll")?;
        unsafe {
            Ok(Self { init: library.symbol(b"usb_init\0")?, find_busses: library.symbol(b"usb_find_busses\0")?,
                find_devices: library.symbol(b"usb_find_devices\0")?, busses: library.symbol(b"usb_get_busses\0")?,
                open: library.symbol(b"usb_open\0")?, close: library.symbol(b"usb_close\0")?,
                claim: library.symbol(b"usb_claim_interface\0")?, release: library.symbol(b"usb_release_interface\0")?,
                string: library.symbol(b"usb_get_string_simple\0")?, descriptor: library.symbol(b"usb_get_descriptor\0")?,
                write: library.symbol(b"usb_bulk_write\0")?, read: library.symbol(b"usb_bulk_read\0")?,
                clear_halt: library.symbol(b"usb_clear_halt\0")?, setup: library.symbol(b"usb_bulk_setup_async\0")?,
                submit: library.symbol(b"usb_submit_async\0")?, reap: library.symbol(b"usb_reap_async_nocancel\0")?,
                cancel: library.symbol(b"usb_cancel_async\0")?, free: library.symbol(b"usb_free_async\0")?,
                _library: library })
        }
    }
    fn candidates(&self) -> Result<Vec<*mut UsbDevice>> {
        unsafe {
            (self.init)(); checked((self.find_busses)(), "enumerate buses")?;
            checked((self.find_devices)(), "enumerate devices")?;
            let mut bus = (self.busses)();
            let mut seen_busses = HashSet::new(); let mut result = vec![];
            while !bus.is_null() {
                if !seen_busses.insert(bus as usize) || seen_busses.len() > 4096 {
                    return Err(Error::Backend("Invalid USB bus list".into()));
                }
                let mut device = (*bus).devices; let mut seen = HashSet::new();
                while !device.is_null() {
                    if !seen.insert(device as usize) || seen.len() > 4096 {
                        return Err(Error::Backend("Invalid USB device list".into()));
                    }
                    let descriptor = (*device).descriptor;
                    if descriptor.vid == VID && descriptor.pid == PID { result.push(device); }
                    device = (*device).next;
                }
                bus = (*bus).next;
            }
            Ok(result)
        }
    }
}
fn checked(code: i32, operation: &str) -> Result<i32> {
    if code < 0 { Err(Error::Backend(format!("USB {operation} failed: {code}"))) } else { Ok(code) }
}
pub fn enumerate() -> Result<Vec<Device>> {
    let api = Api::load()?;
    Ok(api.candidates()?.iter().enumerate().map(|(index, _)| Device {
        name: index.to_string(), backend: "usb".into(), product_type: "USB2404V10 (0547:1003)".into(),
        ai_channels: (0..4).map(|i| format!("ai{i}")).collect(), supports_output: false,
        supports_iepe: true, calibration_verified: false, is_simulated: Some(false),
    }).collect())
}
pub fn request(command: u8, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > 250 { return Err(Error::Invalid("USB payload too large".into())); }
    let mut frame = vec![0x21, command, payload.len() as u8 + 5]; frame.extend_from_slice(payload);
    frame.push(frame.iter().fold(0u8, |a, b| a.wrapping_add(*b))); frame.push(13);
    if frame.len() % 2 != 0 { frame.push(0); }
    Ok(frame)
}
fn reply(raw: &[u8], command: u8, ack: bool) -> Result<()> {
    let valid = if ack {
        raw.len() == 6 && raw[..4] == [0x21, command, b'O', b'K']
    } else {
        raw.len() >= 6 && raw[..2] == [0x21, command] && raw[2] as usize == raw.len()
    };
    if !valid || raw.last() != Some(&13)
        || raw[raw.len()-2] != raw[..raw.len()-2].iter().fold(0u8, |a, b| a.wrapping_add(*b)) {
        return Err(Error::Backend(format!("Invalid USB command/reply 0x{command:02x}")));
    }
    Ok(())
}
fn hex(bytes: &[u8]) -> String { bytes.iter().map(|b| format!("{b:02x}")).collect() }
fn unhex(text: &str) -> Result<Vec<u8>> {
    if text.len() % 2 != 0 || !text.is_ascii() { return Err(Error::Invalid("Invalid profile hex".into())); }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i+2],16)
        .map_err(|_| Error::Invalid("Invalid profile hex".into()))).collect()
}
pub fn divisor(descriptor: &[u8], requested: f64) -> Result<(u32, f64)> {
    reply(descriptor, 0x44, false)?;
    if descriptor.len() != 33 || !requested.is_finite() || requested <= 0.0 {
        return Err(Error::Invalid("Invalid USB clock/rate".into()));
    }
    let selector = descriptor[30];
    let (clock, factor) = match selector {
        0 | 0x81 | 0x86 => (64000.0, 1.0), 0x82 => (1000000.0, 2.0),
        0x84 => (128000.0, 1.0), 0x87 => (100000.0, 1.0), 0x88 => (48000.0, 1.0),
        0x89 => (1000000.0, 1.0), 0x8a => (96000.0, 1.0),
        0x83 => return Err(Error::Invalid("USB selector 0x83 is not qualified".into())),
        _ => (i32::from_be_bytes(descriptor[8..12].try_into().unwrap()) as f64 / 2.0, 1.0),
    };
    let value = clock / (factor * requested) + 0.4;
    if !(1.0..4294967296.0).contains(&value) { return Err(Error::Invalid("USB divisor out of range".into())); }
    let value = value as u32; Ok((value, clock / (factor * value as f64)))
}

pub struct Usb {
    api: ManuallyDrop<Api>, buffer: ManuallyDrop<Vec<u8>>, handle: Handle,
    context: Handle, pending: bool, running: bool, uncertain: bool, claimed: bool,
    profile: serde_json::Value, session: SessionConfig,
    rate: f64, stream: SampleStream, index: u64, samples: u64, started_ns: u64,
    lease: isize, selected: Vec<Input>,
    profile_digest: String, device_identity: String,
    startup_zeros: Option<StartupZeros>, settled_seconds: f64,
}
const BUILTIN_USB2404_PROFILE: &[u8] = include_bytes!("../../../../profiles/USB2404_DASP_modes.json");

pub fn read_profile(path: &std::path::Path) -> Result<(Vec<u8>, serde_json::Value)> {
    use std::io::Read;
    const LIMIT: u64 = 1024 * 1024;
    let bytes = match std::fs::File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(LIMIT + 1).read_to_end(&mut bytes)?;
            bytes
        }
        Err(err)
            if err.kind() == std::io::ErrorKind::NotFound
                && path.file_name().and_then(|name| name.to_str()) == Some("USB2404_DASP_modes.json") =>
        {
            BUILTIN_USB2404_PROFILE.to_vec()
        }
        Err(err) => return Err(err.into()),
    };
    let profile = validate_profile(&bytes)?;
    Ok((bytes, profile))
}

fn validate_profile(bytes: &[u8]) -> Result<serde_json::Value> {
    const LIMIT: usize = 1024 * 1024;
    if bytes.len() > LIMIT {
        return Err(Error::Invalid("USB 配置超过 1 MiB".into()));
    }
    let profile: serde_json::Value =
        serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))?;
    if profile["schema_version"] != 1 || profile["transport"] != "usb"
        || (profile["verified"] != true && profile["qualification"] != "dasp_parameters") {
        return Err(Error::Invalid("USB 需要已核实的设备配置或 DASP 兼容配置".into()));
    }
    if profile["descriptor_hex"] != QUALIFIED_DESCRIPTOR || profile["firmware_hex"] != QUALIFIED_FIRMWARE {
        return Err(Error::Invalid("USB 配置中的设备描述或固件不受支持".into()));
    }
    let declared = profile["qualification"] == "dasp_parameters";
    if declared && profile["verified"] != false {
        return Err(Error::Invalid("DASP 声明不能标为已经独立验证".into()));
    }
    let channels = profile["channels"].as_array().filter(|channels| channels.len() == 4)
        .ok_or_else(|| Error::Invalid("USB 配置必须描述四个通道".into()))?;
    for (index, channel) in channels.iter().enumerate() {
        let options = channel["options"].as_array().filter(|options| !options.is_empty())
            .ok_or_else(|| Error::Invalid(format!("USB 通道 {} 缺少输入模式", index + 1)))?;
        let fixed = channel["input_mode"] == "device_fixed_unknown"
            && channel["mode_control"].is_null() && options.len() == 1;
        if declared && !fixed && (channel["mode_control"] != "usb2404_coupling"
            || channel["iepe_supply"] != "device_fixed"
            || !(channel["iepe_current_ma"].is_null() || channel["iepe_current_ma"].as_f64() == Some(0.))
            || options.len() != 2 || options[0]["coupling"] == options[1]["coupling"]) {
            return Err(Error::Invalid(format!("DASP 通道 {} 的可写模式未核实", index + 1)));
        }
        if channel["wire_number"] != index || channel["channel_type"] != 0 || options.iter().any(|option| {
            let valid_mode = if fixed {
                option["coupling"] == "dc" && option["configuration_hex"].as_str()
                    .and_then(|code| unhex(code).ok()).is_some_and(|bytes| bytes.len() == 1)
            } else {
                matches!((option["coupling"].as_str(), option["configuration_hex"].as_str()),
                    (Some("dc"), Some("00")) | (Some("bias"), Some("01")))
            };
            !valid_mode
                || !option["volts_per_count"].as_f64().is_some_and(|scale| scale > 0.)
                || !option["full_scale_v"].as_f64().is_some_and(|range| range > 0.)
                || (declared && (option["full_scale_v"].as_f64() != Some(10.)
                    || option["zero_count"].as_f64() != Some(0.)
                    || !option["volts_per_count"].as_f64().is_some_and(|scale| {
                        let nominal = 20. / 16_777_216.;
                        (scale - nominal).abs() <= nominal * 1e-12
                    })))
        }) {
            return Err(Error::Invalid(format!("USB 通道 {} 的模式、量程或标定无效", index + 1)));
        }
    }
    Ok(profile)
}

impl Usb {
    pub fn new(profile: &str) -> Result<Self> {
        let (profile_bytes, profile) = read_profile(std::path::Path::new(profile))?;
        Self::open_driver(profile, format!("{:x}", Sha256::digest(profile_bytes)))
    }
    fn open_driver(profile: serde_json::Value, profile_digest: String) -> Result<Self> {
        Ok(Self { api: ManuallyDrop::new(Api::load()?), buffer: ManuallyDrop::new(vec![0;512]),
            handle: std::ptr::null_mut(), context: std::ptr::null_mut(), pending: false, running: false,
            uncertain: false, claimed: false, profile, session: SessionConfig::default(),
            rate: 0.0, stream: SampleStream::default(), index: 0, samples: 0, started_ns: 0, lease: 0, selected: vec![],
            profile_digest, device_identity: String::new(),
            startup_zeros: None, settled_seconds: 0.0 })
    }
    fn exchange(&mut self, command: u8, payload: &[u8], ack: bool) -> Result<Vec<u8>> {
        self.exchange_with_timeout(command, payload, ack, 2000)
    }
    fn exchange_with_timeout(&mut self, command: u8, payload: &[u8], ack: bool, timeout_ms: i32) -> Result<Vec<u8>> {
        if self.handle.is_null() { return Err(Error::Backend("USB is not open".into())); }
        if command == 0x53 { self.uncertain = true; }
        let mut request = request(command, payload)?;
        let count = unsafe { (self.api.write)(self.handle, 0x08, request.as_mut_ptr() as _, request.len() as i32, timeout_ms) };
        checked(count, "command write")?;
        if count as usize != request.len() { return Err(Error::Backend("Partial USB command write".into())); }
        let mut response = [0u8; 128];
        let count = unsafe { (self.api.read)(self.handle, 0x86, response.as_mut_ptr() as _, response.len() as i32, timeout_ms) };
        let count = checked(count, "command read")? as usize;
        if count > response.len() { return Err(Error::Backend("USB response exceeds buffer".into())); }
        reply(&response[..count], command, ack)?;
        if command == 0x50 { self.uncertain = false; self.running = false; }
        Ok(response[..count].to_vec())
    }
    fn open_device(&mut self, index: usize) -> Result<()> {
        let name: Vec<u16> = "Local\\PythonVNA.Native.USB2404".encode_utf16().chain(Some(0)).collect();
        self.lease = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if self.lease == 0 || unsafe { WaitForSingleObject(self.lease, 0) } != WAIT_OBJECT_0 {
            return Err(Error::Backend("USB2404 is busy or previous ownership needs recovery".into()));
        }
        let candidate = *self.api.candidates()?.get(index).ok_or_else(|| Error::Backend("USB2404 device was not found".into()))?;
        self.handle = unsafe { (self.api.open)(candidate) };
        if self.handle.is_null() { return Err(Error::Backend("USB open failed; check vendor-software ownership".into())); }
        checked(unsafe { (self.api.claim)(self.handle, 0) }, "claim interface")?; self.claimed = true;
        let descriptor = unsafe { (*candidate).descriptor };
        let mut text = [0u8; 256];
        let n = checked(unsafe { (self.api.string)(self.handle, descriptor.product as i32, text.as_mut_ptr() as _, text.len()) }, "product string")? as usize;
        if n > text.len() || &text[..n] != b"USB2404V10" {
            return Err(Error::Backend("Unqualified USB product".into()));
        }
        let filename = unsafe { (*candidate).filename };
        let path: Vec<_> = filename.iter().copied().take_while(|&byte| byte != 0).map(|byte| byte as u8).collect();
        self.device_identity = format!("{index}:{}", hex(&path));
        if descriptor.serial != 0 {
            let n = unsafe { (self.api.string)(self.handle, descriptor.serial as i32, text.as_mut_ptr() as _, text.len()) };
            if n > 0 && (n as usize) <= text.len() {
                self.device_identity.push(':');
                self.device_identity.push_str(&hex(&text[..n as usize]));
            }
        }
        let mut data = [0u8; 4096];
        let n = checked(unsafe { (self.api.descriptor)(self.handle, 2, 0, data.as_mut_ptr() as _, data.len() as i32) }, "configuration descriptor")? as usize;
        validate_endpoints(data.get(..n).ok_or_else(|| Error::Backend("Invalid USB descriptor length".into()))?)?;
        Ok(())
    }
    fn connect(&mut self, index: usize) -> Result<()> {
        self.open_device(index)?;
        let descriptor = self.exchange(0x44, &[], false)?;
        let firmware = self.exchange(0x56, &[], false)?;
        if hex(&descriptor) != QUALIFIED_DESCRIPTOR || hex(&firmware) != QUALIFIED_FIRMWARE {
            return Err(Error::Backend("USB descriptor/firmware differs from the qualified device".into()));
        }
        Ok(())
    }
    fn submit(&mut self) -> Result<()> {
        if self.context.is_null() {
            checked(unsafe { (self.api.setup)(self.handle, &mut self.context, 0x82) }, "setup async read")?;
        }
        checked(unsafe { (self.api.submit)(self.context, self.buffer.as_mut_ptr() as _, self.buffer.len() as i32) }, "submit async read")?;
        self.pending = true; Ok(())
    }
    fn drain(&mut self) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(1);
        while self.pending && Instant::now() < deadline {
            let n = unsafe { (self.api.reap)(self.context, 50) };
            if n != -116 { self.pending = false; }
        }
        if self.pending {
            checked(unsafe { (self.api.cancel)(self.context) }, "cancel read")?;
            let deadline = Instant::now() + Duration::from_secs(2);
            while unsafe { (self.api.reap)(self.context, 50) } == -116 {
                if Instant::now() >= deadline {
                    self.uncertain = true;
                    return Err(Error::Backend("USB cancellation unconfirmed; native buffers retained until host exit".into()));
                }
            }
            self.pending = false;
        }
        if !self.context.is_null() { checked(unsafe { (self.api.free)(&mut self.context) }, "free async context")?; }
        self.context = std::ptr::null_mut(); Ok(())
    }
}
impl Backend for Usb {
    fn configure(&mut self, session: &SessionConfig, device: Option<&str>) -> Result<f64> {
        session.validate()?;
        if session.acquisition.excitation.enabled { return Err(Error::Invalid("USB2404 AO is not qualified".into())); }
        if !self.handle.is_null() { return Err(Error::Backend("Create a fresh USB host for each configuration".into())); }
        self.connect(device.unwrap_or("0").parse().map_err(|_| Error::Invalid("Invalid USB index".into()))?)?;
        let descriptor = unhex(QUALIFIED_DESCRIPTOR)?;
        let (_, rate) = divisor(&descriptor, session.acquisition.sample_rate)?;
        self.rate = rate; self.session = session.clone(); self.session.acquisition.sample_rate = rate;
        let channels = self.profile["channels"].as_array().ok_or_else(|| Error::Invalid("Profile has no channels".into()))?;
        if channels.len() != WIRE_CHANNELS { return Err(Error::Invalid("USB2404 profile must describe all four streams".into())); }
        for channel in session.ai_channels.iter().filter(|c| c.enabled) {
            let physical = channel.physical_name.rsplit('/').next().unwrap_or(&channel.name);
            let index: usize = physical.trim_start_matches("ai").parse().map_err(|_| Error::Invalid("Invalid USB physical channel".into()))?;
            let settings = channels.get(index).ok_or_else(|| Error::Invalid("USB channel is outside profile".into()))?;
            if settings["wire_number"].as_u64() != Some(index as u64) { return Err(Error::Invalid("USB stream order mismatch".into())); }
            let option = settings["options"].as_array().and_then(|options| options.iter().find(|o| o["coupling"] == channel.coupling))
                .ok_or_else(|| Error::Invalid("USB mode is absent from qualified profile".into()))?;
            let mode_byte = option["configuration_hex"].as_str().and_then(|code| u8::from_str_radix(code, 16).ok())
                .ok_or_else(|| Error::Invalid("USB 模式配置字节无效".into()))?;
            let volts_per_count = option["volts_per_count"].as_f64().filter(|value| *value > 0.0)
                .ok_or_else(|| Error::Invalid("Missing or invalid USB voltage scale".into()))?;
            let full_scale_v = option["full_scale_v"].as_f64().filter(|value| *value > 0.0)
                .ok_or_else(|| Error::Invalid("Missing or invalid USB nominal range".into()))?;
            self.selected.push(Input {
                index, volts_per_count, full_scale_v, mode: channel.coupling.clone(),
                zero_count: option["zero_count"].as_f64().unwrap_or(0.0), name: channel.name.clone(),
                mode_byte, fixed_mode: settings["input_mode"] == "device_fixed_unknown",
            });
        }
        Ok(rate)
    }
    fn start(&mut self) -> Result<()> {
        self.start_cancellable(&AtomicBool::new(false))?;
        Ok(())
    }
    fn start_cancellable(&mut self, stop: &AtomicBool) -> Result<bool> {
        if self.running || self.uncertain { return Err(Error::Backend("USB state is not confirmed stopped".into())); }
        // Validate every channel before changing any electrical setting.
        let mut modes = vec![];
        let configured: Vec<_> = self.selected.iter()
            .map(|input| (input.index as u8, input.mode_byte, input.fixed_mode)).collect();
        for (index, desired, fixed) in configured {
            if stop.load(Ordering::Acquire) { return Ok(false); }
            let descriptor = self.exchange(0x41, &[index], false)?;
            if descriptor.len() != 8 || descriptor[3] != index || descriptor[4..6] != [0, 1] {
                return Err(Error::Backend("USB channel type/length differs from qualification".into()));
            }
            let current = self.exchange(0x42, &[index], false)?;
            if current.len() != 7 || current[3] != index { return Err(Error::Backend("Invalid USB channel configuration reply".into())); }
            if needs_mode_change(index, desired, current[4], fixed)? { modes.push((index, desired)); }
        }
        for (channel, desired) in modes {
            if stop.load(Ordering::Acquire) { return Ok(false); }
            self.exchange(0x43, &[channel, desired], true)?;
            let back = self.exchange(0x42, &[channel], false)?;
            if back.len() != 7 || back[3] != channel || back[4] != desired { return Err(Error::Backend("USB mode readback mismatch".into())); }
        }
        let (divisor, _) = divisor(&unhex(QUALIFIED_DESCRIPTOR)?, self.session.acquisition.sample_rate)?;
        let mut payload = unhex(self.profile["init_ad_payload_hex"].as_str().unwrap_or(""))?;
        if payload.len() != 13 || payload[4] != 1 || payload[5..9] != [15,0,0,0] || payload[9..] != [0,0,0,0] {
            return Err(Error::Invalid("USB InitAD payload differs from the qualified layout".into()));
        }
        payload[..4].copy_from_slice(&divisor.to_be_bytes());
        if stop.load(Ordering::Acquire) { return Ok(false); }
        self.exchange(0x49, &payload, true)?;
        let initialized = Instant::now();
        let size = ((self.rate * SCAN_BYTES as f64 * 0.1) as usize / 512 * 512).clamp(512,16384);
        *self.buffer = vec![0; size];
        checked(unsafe { (self.api.clear_halt)(self.handle, 0x82) }, "clear stream endpoint")?;
        if !settle(initialized, Duration::from_secs_f64(SETTLE_SAMPLES / self.rate + SETTLE_MARGIN_SECONDS), stop) {
            return Ok(false);
        }
        self.settled_seconds = initialized.elapsed().as_secs_f64();
        self.startup_zeros = self.selected.iter().all(|input| input.zero_count == 0.0).then(StartupZeros::default);
        self.exchange(0x53, &[], true)?;
        self.running = true; self.uncertain = false; self.started_ns = vna_formats::recording::unix_ns();
        self.samples = 0; self.index = 0; self.stream = SampleStream::default(); self.submit()?;
        Ok(true)
    }
    fn read(&mut self, stop: &AtomicBool) -> Result<Option<Frame>> {
        if !self.running || stop.load(Ordering::Acquire) { return Ok(None); }
        let deadline = Instant::now() + Duration::from_secs(5);
        let scans = (self.rate * 0.025).round().max(1.0) as usize;
        let needed = scans * SCAN_BYTES;
        while self.stream.bytes.len() < needed {
            if stop.load(Ordering::Acquire) { return Ok(None); }
            if Instant::now() >= deadline { return Err(Error::Backend("USB stream timed out".into())); }
            if !self.pending { self.submit()?; }
            let n = unsafe { (self.api.reap)(self.context, 50) };
            if n == -116 { continue; }
            self.pending = false;
            let n = checked(n, "sample read")? as usize;
            if n == 0 || n > self.buffer.len() { return Err(Error::Backend("Invalid USB sample block length".into())); }
            self.stream.append(&self.buffer[..n], self.buffer.len());
            if !stop.load(Ordering::Acquire) { self.submit()?; }
        }
        let mut volts = vec![Vec::with_capacity(scans); self.selected.len()];
        for offset in 0..scans {
            let raw = self.stream.read_scan(self.samples + offset as u64)?;
            if let Some(zeros) = &mut self.startup_zeros { zeros.observe(&raw); }
            for (i, input) in self.selected.iter().enumerate() { volts[i].push(input.volts(raw[input.index])); }
        }
        let mut frame = Frame { sample_rate: self.rate, channel_names: self.selected.iter().map(|input| input.name.clone()).collect(),
            volts, frame_index: self.index, start_unix_ns: self.started_ns + (self.samples as f64 * 1e9 / self.rate) as u64,
            metadata: [("backend".into(), serde_json::json!("usb")),
                ("calibration_verified".into(), self.profile["verified"].clone()),
                ("conversion_basis".into(), serde_json::json!("explicit_profile")),
                ("sample_start_index".into(), self.samples.into()),
                ("startup_settle".into(), serde_json::json!({"method": "init_ad_before_start", "sample_rate": self.rate,
                    "sample_periods": SETTLE_SAMPLES, "margin_seconds": SETTLE_MARGIN_SECONDS,
                    "minimum_seconds": SETTLE_SAMPLES / self.rate + SETTLE_MARGIN_SECONDS,
                    "elapsed_seconds": self.settled_seconds, "completed": true})),
                ("stream_continuity_verified".into(), serde_json::json!(false))].into_iter().collect::<BTreeMap<_,_>>() };
        let identities: BTreeMap<_, _> = self.selected.iter().map(|input| (&input.name, serde_json::json!([
            self.device_identity, self.profile_digest, input.index, input.mode,
            input.volts_per_count, input.zero_count, input.full_scale_v
        ]))).collect();
        let rails: BTreeMap<_, _> = self.selected.iter().map(|input| (&input.name, [input.volts(ADC_MIN), input.volts(ADC_MAX)])).collect();
        frame.metadata.insert("usb_dc_identities".into(), serde_json::to_value(identities)?);
        frame.metadata.insert("usb_adc_rails".into(), serde_json::to_value(&rails)?);
        let verified = self.profile["qualification"] == "physical_verified";
        let ranges: BTreeMap<_, _> = self.selected.iter().map(|input| (&input.name, [-input.full_scale_v, input.full_scale_v])).collect();
        frame.metadata.insert(if verified { "channel_hardware_ranges" } else { "channel_nominal_ranges" }.into(),
            serde_json::to_value(ranges)?);
        if let Some(zeros) = &self.startup_zeros {
            frame.metadata.insert("startup_zero_prefix".into(), serde_json::json!({
                "policy": vna_core::dc_stream::STARTUP_ZERO_POLICY,
                "channels": ["ai0", "ai1", "ai2", "ai3"], "samples": zeros.samples, "complete": zeros.complete,
            }));
        }
        self.samples += scans as u64; self.index += 1; Ok(Some(frame))
    }
    fn stop(&mut self) -> Result<()> {
        if self.handle.is_null() { return Ok(()); }
        self.drain()?;
        if self.running || self.uncertain {
            self.uncertain = true; self.exchange(0x50, &[], true)?;
        }
        self.running = false; Ok(())
    }
    fn state_uncertain(&self) -> bool { self.uncertain }
}
impl Drop for Usb {
    fn drop(&mut self) {
        if self.stop().is_err() && self.pending {
            // Both allocations remain valid while the driver could still own them.
            return;
        }
        unsafe {
            if !self.handle.is_null() {
                if self.claimed { (self.api.release)(self.handle, 0); }
                (self.api.close)(self.handle);
            }
            if self.lease != 0 { ReleaseMutex(self.lease); CloseHandle(self.lease); }
            ManuallyDrop::drop(&mut self.buffer); ManuallyDrop::drop(&mut self.api);
        }
    }
}

fn needs_mode_change(channel: u8, desired: u8, current: u8, fixed: bool) -> Result<bool> {
    if fixed && current != desired {
        return Err(Error::Backend(format!("USB 通道 {channel} 的只读电气配置已变化，请重新探测")));
    }
    Ok(current != desired)
}

pub fn probe(index: u8, channels: &[u8], timeout_ms: u16, stop: &AtomicBool) -> Result<Option<UsbProbe>> {
    if index >= 16 || !(100..=10_000).contains(&timeout_ms)
        || channels.len() > 4 || channels.iter().any(|channel| *channel >= 4)
        || channels.iter().copied().collect::<HashSet<_>>().len() != channels.len() {
        return Err(Error::Invalid("USB 设备序号、查询通道或超时无效".into()));
    }
    if stop.load(Ordering::Acquire) { return Ok(None); }
    let mut usb = Usb::open_driver(serde_json::Value::Null, String::new())?;
    usb.open_device(usize::from(index))?;
    read_probe(index, channels, |command, argument| {
        if stop.load(Ordering::Acquire) { return Ok(None); }
        usb.exchange_with_timeout(command, argument, false, i32::from(timeout_ms)).map(Some)
    })
}

fn read_probe(
    index: u8, channels: &[u8],
    mut read: impl FnMut(u8, &[u8]) -> Result<Option<Vec<u8>>>,
) -> Result<Option<UsbProbe>> {
    let Some(descriptor) = read(0x44, &[])? else { return Ok(None); };
    if descriptor.len() != 33 || descriptor[3] != 0 || descriptor[5] != 24 || descriptor[7] != 4
        || !(1..=4).contains(&descriptor[6]) || channels.iter().any(|channel| *channel >= descriptor[6]) {
        return Err(Error::Backend("USB 描述或查询通道超出支持范围".into()));
    }
    let part = |start| i32::from_be_bytes([descriptor[start], descriptor[start + 1], descriptor[start + 2], descriptor[start + 3]]);
    if part(8) <= 0 || part(12) >= part(16) || part(20) != ADC_MIN || part(24) != ADC_MAX {
        return Err(Error::Backend("USB 描述中的 ADC 或电压范围无效".into()));
    }
    let Some(firmware) = read(0x56, &[])? else { return Ok(None); };
    if firmware.len() != 7 {
        return Err(Error::Backend("USB 固件响应长度无效".into()));
    }
    let mut report = UsbProbe {
        index, descriptor_hex: hex(&descriptor), firmware_hex: hex(&firmware), channels: BTreeMap::new(),
    };
    for &channel in channels {
        let Some(descriptor) = read(0x41, &[channel])? else { return Ok(None); };
        if descriptor.len() != 8 || descriptor[3] != channel || !(1..=122).contains(&descriptor[5]) {
            return Err(Error::Backend(format!("USB 通道 {channel} 描述无效")));
        }
        let Some(configuration) = read(0x42, &[channel])? else { return Ok(None); };
        if configuration.len() != usize::from(descriptor[5]) + 6 || configuration[3] != channel {
            return Err(Error::Backend(format!("USB 通道 {channel} 当前配置长度或通道号不匹配")));
        }
        report.channels.insert(channel, ChannelProbe {
            channel_type: descriptor[4], config_bytes: descriptor[5],
            current_configuration_hex: hex(&configuration[4..configuration.len() - 2]),
        });
    }
    Ok(Some(report))
}

fn validate_endpoints(data: &[u8]) -> Result<()> {
    if data.len() < 9 || data[1] != 2 || u16::from_le_bytes([data[2],data[3]]) as usize != data.len() {
        return Err(Error::Backend("Invalid USB configuration descriptor".into()));
    }
    let mut offset = 0; let mut interface = false; let mut endpoints = BTreeMap::new();
    while offset < data.len() {
        let length = data[offset] as usize;
        if length < 2 || offset + length > data.len() { return Err(Error::Backend("Truncated USB descriptor".into())); }
        let item = &data[offset..offset+length];
        if item[1] == 4 && length >= 9 { interface = item[2..4] == [0,0]; }
        if item[1] == 5 && interface && length >= 7 {
            endpoints.insert(item[2], (item[3] & 3, u16::from_le_bytes([item[4],item[5]])));
        }
        offset += length;
    }
    if [0x08,0x86,0x82].iter().zip([128,128,512]).any(|(ep,size)| endpoints.get(ep) != Some(&(2,size))) {
        return Err(Error::Backend("USB endpoints differ from the qualified layout".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn packed_abi_matches_libusb_header() {
        assert_eq!(std::mem::size_of::<Descriptor>(), 18);
        let device = std::mem::MaybeUninit::<UsbDevice>::uninit();
        let base = device.as_ptr();
        unsafe {
            assert_eq!(std::ptr::addr_of!((*base).descriptor) as usize - base as usize, 536);
            assert_eq!(std::ptr::addr_of!((*base).config) as usize - base as usize, 554);
        }
    }
    #[test]
    fn command_checksum_and_clock_match_python() {
        assert_eq!(request(b'D', &[]).unwrap(), vec![0x21,0x44,5,0x6a,13,0]);
        let descriptor = unhex(QUALIFIED_DESCRIPTOR).unwrap();
        assert_eq!(divisor(&descriptor, 1000.0).unwrap(), (64,1000.0));
        assert!(divisor(&descriptor, f64::NAN).is_err());
        assert!(reply(&[0x21,b'S',b'O',b'K',0,13], b'S', true).is_err());
    }
    #[test]
    fn sample_stream_preserves_split_scans_and_reports_invalid_word_location() {
        let good = [ADC_MIN, ADC_MAX, -1, 17];
        let bad = [0, 17, 0x0080_0000, 0];
        let wire: Vec<u8> = good.into_iter().chain(bad).flat_map(i32::to_le_bytes).collect();
        let mut stream = SampleStream::default();
        stream.append(&wire[..13], 16);
        stream.append(&wire[13..29], 16);
        stream.append(&wire[29..], 3);
        assert_eq!(stream.read_scan(0).unwrap(), good);
        let error = stream.read_scan(1).unwrap_err().to_string();
        for detail in ["样本序号 1", "物理通道 ai2", "字节偏移 24", "00008000", "偏移 0，实际 13/16 字节"] {
            assert!(error.contains(detail), "{error}");
        }
    }
    #[test]
    fn usb_probe_reads_descriptor_firmware_and_selected_channels_only() {
        let mut commands = Vec::new();
        let report = read_probe(2, &[3, 0], |command, payload| {
            commands.push((command, payload.to_vec()));
            Ok(Some(match command {
                0x44 => unhex(QUALIFIED_DESCRIPTOR)?,
                0x56 => unhex(QUALIFIED_FIRMWARE)?,
                0x41 => vec![0x21, command, 8, payload[0], 0, 1, 0, 13],
                0x42 => vec![0x21, command, 7, payload[0], if payload[0] == 3 { 7 } else { 1 }, 0, 13],
                _ => panic!("Unexpected USB probe command"),
            }))
        }).unwrap().unwrap();
        assert_eq!(commands, [(0x44, vec![]), (0x56, vec![]), (0x41, vec![3]), (0x42, vec![3]),
            (0x41, vec![0]), (0x42, vec![0])]);
        assert_eq!(report.index, 2);
        assert_eq!(report.channels[&3].current_configuration_hex, "07");
        assert_eq!(report.channels[&0].current_configuration_hex, "01");
    }
    #[test]
    fn usb_probe_cancel_discards_partial_report_and_fixed_mode_cannot_be_changed() {
        let report = read_probe(0, &[0], |command, _| match command {
            0x44 => unhex(QUALIFIED_DESCRIPTOR).map(Some),
            0x56 => Ok(None),
            _ => panic!("Cancelled probe sent another command"),
        }).unwrap();
        assert!(report.is_none());
        assert!(!needs_mode_change(0, 7, 7, true).unwrap());
        assert!(needs_mode_change(0, 7, 0, true).is_err());
        assert!(needs_mode_change(0, 1, 0, false).unwrap());
    }
    #[test]
    fn inactive_wire_channel_ends_the_zero_prefix_and_real_later_zeros_are_preserved() {
        let mut zeros = StartupZeros::default();
        zeros.observe(&[0, 0, 0, 0]);
        zeros.observe(&[0, 0, 0, 0]);
        assert_eq!(zeros.samples, 2);
        assert!(!zeros.complete);
        zeros.observe(&[0, 0, 0, 123]);
        zeros.observe(&[0, 0, 0, 0]);
        assert!(zeros.complete);
        assert_eq!(zeros.samples, 2);
    }
    #[test]
    fn adc_settle_obeys_the_start_lower_bound_and_cancellation() {
        let stop = AtomicBool::new(false);
        let start = Instant::now();
        let minimum = Duration::from_millis(10);
        assert!(settle(start, minimum, &stop));
        assert!(start.elapsed() >= minimum);
        stop.store(true, Ordering::Release);
        assert!(!settle(Instant::now(), Duration::from_secs(1), &stop));
    }
    #[test]
    fn missing_default_usb_profile_falls_back_to_embedded_dasp_profile() {
        let missing_default = std::env::temp_dir().join("nonexistent_vna_dir").join("USB2404_DASP_modes.json");
        let (bytes, profile) = read_profile(&missing_default).expect("embedded USB2404 profile fallback should succeed");
        assert!(!bytes.is_empty());
        assert_eq!(profile["transport"], "usb");
        let other_missing = std::env::temp_dir().join("nonexistent_vna_dir").join("other.json");
        assert!(read_profile(&other_missing).is_err(), "unrelated missing profile must still fail");
    }
}
