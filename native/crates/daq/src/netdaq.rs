use crate::Backend;
use serde::Deserialize;
use std::{
    collections::HashSet,
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use vna_core::{protocol::{ChannelProbe, NetDaqProbe}, trigger, Error, Frame, Result, SessionConfig};

const IO_TIMEOUT: Duration = Duration::from_secs(2);
const READ_POLL: Duration = Duration::from_millis(40);
const STOP_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_PROFILE_BYTES: u64 = 1024 * 1024;

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn failure(message: impl Into<String>) -> Error {
    Error::Backend(message.into())
}

#[derive(Deserialize)]
struct Profile {
    schema_version: u32,
    verified: bool,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    qualification: Option<String>,
    model: String,
    evidence: String,
    descriptor_hex: String,
    stream_format: StreamFormat,
    init_ad_payload_hex: String,
    divisor_offset: usize,
    max_sample_rate: f64,
    channels: Vec<Channel>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StreamFormat { Packed24, Raw16, Raw24, Raw32 }

impl StreamFormat {
    fn bytes(self) -> usize {
        match self { Self::Raw16 => 2, Self::Packed24 | Self::Raw24 => 3, Self::Raw32 => 4 }
    }
}

#[derive(Deserialize)]
struct Channel {
    wire_number: u8,
    channel_type: u8,
    input_mode: String,
    iepe_current_ma: Option<f64>,
    options: Vec<Calibration>,
}

#[derive(Clone, Deserialize)]
struct Calibration {
    full_scale_v: f64,
    coupling: String,
    volts_per_count: f64,
    zero_count: f64,
    coupling_index: Option<u8>,
    gain_index: Option<u8>,
    configuration_hex: Option<String>,
    #[serde(default)]
    iepe_enabled: Option<bool>,
    #[serde(default)]
    iepe_current_ma: Option<f64>,
}

fn unhex(text: &str) -> Result<Vec<u8>> {
    let digits: Vec<_> = text.bytes().filter(|ch| !ch.is_ascii_whitespace()).collect();
    if digits.len() % 2 != 0 {
        return Err(invalid("NetDAQ 配置中的十六进制数据不完整"));
    }
    digits.chunks_exact(2).map(|pair| {
        let digit = |byte: u8| char::from(byte).to_digit(16).map(|value| value as u8);
        match (digit(pair[0]), digit(pair[1])) {
            (Some(a), Some(b)) => Ok((a << 4) | b),
            _ => Err(invalid("NetDAQ 配置中的十六进制数据无效")),
        }
    }).collect()
}

fn bit_fields(kind: u8) -> Option<(u8, u8, u8)> {
    match kind { 0 => Some((1, 6, 1)), 6 => Some((3, 12, 2)), 8 => Some((15, 112, 4)), _ => None }
}

fn clock(descriptor: &[u8]) -> Result<(f64, f64)> {
    if descriptor.len() != 33 || !descriptor.starts_with(b"!D!") {
        return Err(invalid("NetDAQ 设备描述必须为 33 字节 !D! 响应"));
    }
    match (descriptor[3], descriptor[30]) {
        (1, _) => Ok((50_000., 1.)),
        (0, 0 | 0x81) => Ok((64_000., 1.)),
        (0, 0x82) => Ok((1_000_000., 2.)),
        (0, 0x84) => Ok((128_000., 1.)),
        (0, 0x85) => Ok((5_000., 1.)),
        _ => Err(invalid("NetDAQ 设备时钟类型不受支持")),
    }
}

impl Profile {
    fn read(path: &Path) -> Result<(Self, Vec<u8>, Vec<u8>)> {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?.take(MAX_PROFILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_PROFILE_BYTES {
            return Err(invalid("NetDAQ 配置超过 1 MiB"));
        }
        let value: Self = serde_json::from_slice(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))?;
        let descriptor = unhex(&value.descriptor_hex)?;
        let setup = unhex(&value.init_ad_payload_hex)?;
        clock(&descriptor)?;
        if value.schema_version != 1 || !value.verified || value.transport.as_deref().unwrap_or("tcp") != "tcp"
            || value.qualification.as_deref().unwrap_or("physical_verified") != "physical_verified"
            || value.model.trim().is_empty() || value.evidence.trim().is_empty()
            || setup.len() != 13 || value.divisor_offset > 9
            || !value.max_sample_rate.is_finite() || value.max_sample_rate <= 0.
            || !(1..=64).contains(&value.channels.len())
            || (matches!(value.stream_format, StreamFormat::Packed24) != (descriptor[7] == 3)) {
            return Err(invalid("NetDAQ TCP 需要已核实的设备配置、采集通道与 InitAD 模板"));
        }
        let mut wires = HashSet::new();
        for channel in &value.channels {
            if !wires.insert(channel.wire_number) || channel.options.is_empty()
                || !matches!(channel.input_mode.as_str(), "iepe" | "voltage_single_ended_dc" | "voltage_single_ended_ac"
                    | "voltage_differential_dc" | "quarter_bridge" | "half_bridge" | "full_bridge")
                || (channel.input_mode == "iepe" && !channel.iepe_current_ma.is_some_and(|v| v.is_finite() && v > 0.)) {
                return Err(invalid("NetDAQ 通道类型、电流或硬件通道号无效"));
            }
            for option in &channel.options {
                if !option.full_scale_v.is_finite() || option.full_scale_v <= 0.
                    || !option.volts_per_count.is_finite() || option.volts_per_count <= 0.
                    || !option.zero_count.is_finite() || !matches!(option.coupling.as_str(), "ac" | "dc" | "bias")
                    || option.iepe_enabled.is_some() || option.iepe_current_ma.is_some() {
                    return Err(invalid("NetDAQ 通道校准、量程或耦合配置无效"));
                }
                if let Some((coupling_mask, gain_mask, shift)) = bit_fields(channel.channel_type) {
                    if !option.coupling_index.is_some_and(|v| v <= coupling_mask)
                        || !option.gain_index.is_some_and(|v| v <= (gain_mask >> shift)) {
                        return Err(invalid("NetDAQ 耦合或量程索引超出通道位域"));
                    }
                } else if channel.options.len() != 1
                    || unhex(option.configuration_hex.as_deref().unwrap_or(""))?.is_empty() {
                    return Err(invalid("NetDAQ 只读通道需要唯一的已采集配置"));
                }
            }
        }
        Ok((value, descriptor, setup))
    }
}

#[derive(Clone)]
struct Endpoint { host: String, control: u16, stream: u16, timeout: Duration }

impl Endpoint {
    fn parse(value: &str) -> Result<Self> {
        let fields: Vec<_> = value.split(',').map(str::trim).collect();
        if !matches!(fields.len(), 1 | 3 | 4) || fields[0].is_empty() || fields[0].len() > 253
            || fields[0].chars().any(|ch| ch.is_whitespace() || matches!(ch, '/' | '\\' | '\0')) {
            return Err(invalid("请输入 NetDAQ 地址，或 地址,控制端口,数据端口"));
        }
        let port = |index| fields.get(index).and_then(|value: &&str| value.parse::<u16>().ok()).filter(|v| *v != 0)
            .ok_or_else(|| invalid("NetDAQ 端口无效"));
        let (control, stream) = if fields.len() == 1 { (60000, 60003) } else { (port(1)?, port(2)?) };
        let timeout = match fields.get(3) {
            Some(text) => text.parse::<f64>().ok().filter(|value| (0.1..=10.).contains(value))
                .map(Duration::from_secs_f64).ok_or_else(|| invalid("NetDAQ 超时必须在 0.1 至 10 秒之间"))?,
            None => IO_TIMEOUT,
        };
        Ok(Self { host: fields[0].to_owned(), control, stream, timeout })
    }

    fn connect(&self, port: u16, timeout: Duration) -> Result<TcpStream> {
        let deadline = Instant::now() + timeout;
        for address in (self.host.as_str(), port).to_socket_addrs()? {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else { break };
            if let Ok(stream) = TcpStream::connect_timeout(&address, remaining.max(Duration::from_millis(1))) {
                stream.set_read_timeout(Some(READ_POLL.min(timeout)))?;
                stream.set_write_timeout(Some(READ_POLL.min(timeout)))?;
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
        }
        Err(failure(format!("NetDAQ 无法连接 {} 端口 {port}", self.host)))
    }
}

fn checksum(bytes: &[u8]) -> u8 { bytes.iter().copied().fold(0, u8::wrapping_add) }

fn interrupted(error: &io::Error) -> bool {
    matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
}

fn receive(stream: &mut TcpStream, bytes: &mut [u8], deadline: Instant, stop: Option<&AtomicBool>) -> Result<bool> {
    let mut count = 0;
    while count < bytes.len() {
        if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) { return Ok(false); }
        if Instant::now() >= deadline {
            return Err(failure(format!("NetDAQ 读取超时 ({count}/{} 字节)", bytes.len())));
        }
        match stream.read(&mut bytes[count..]) {
            Ok(0) => return Err(failure(format!("NetDAQ 断开连接 ({count}/{} 字节)", bytes.len()))),
            Ok(size) => count += size,
            Err(error) if interrupted(&error) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(true)
}

fn command(stream: &mut TcpStream, code: u8, data: &[u8], count: usize, timeout: Duration) -> Result<Vec<u8>> {
    let length = u8::try_from(data.len() + 5).map_err(|_| invalid("NetDAQ 命令过长"))?;
    let mut frame = vec![b'!', code, length];
    frame.extend_from_slice(data);
    frame.extend([checksum(&frame), 13]);
    if length % 2 != 0 { frame.push(0); }
    let deadline = Instant::now() + timeout;
    let mut request = frame.as_slice();
    while !request.is_empty() {
        if Instant::now() >= deadline { return Err(failure("NetDAQ 写入控制命令超时")); }
        match stream.write(request) {
            Ok(0) => return Err(failure("NetDAQ 控制连接已断开")),
            Ok(sent) => request = &request[sent..],
            Err(error) if interrupted(&error) => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut response = vec![0; if count == 0 { 3 } else { count }];
    receive(stream, &mut response, deadline, None)?;
    if count == 0 {
        let length = response[2] as usize;
        if length < 6 { return Err(failure("NetDAQ 控制响应长度无效")); }
        response.resize(length, 0);
        receive(stream, &mut response[3..], deadline, None)?;
    }
    Ok(response)
}

fn ack(stream: &mut TcpStream, code: u8, payload: &[u8], timeout: Duration) -> Result<()> {
    let response = command(stream, code, payload, 6, timeout)?;
    if response[..4] != [b'!', code, b'O', b'K'] || checksum(&response[..4]) != response[4] || response[5] != 13 {
        return Err(failure(format!("NetDAQ 未确认命令 {}", char::from(code))));
    }
    Ok(())
}

fn channel_check(raw: &[u8], code: u8, wire: u8) -> Result<()> {
    if raw.len() < 6 || raw[..4] != [b'!', code, raw.len() as u8, wire]
        || raw[raw.len() - 1] != 13 || raw[raw.len() - 2] != checksum(&raw[..raw.len() - 2]) {
        return Err(failure(format!("NetDAQ 通道 {wire} 响应无效")));
    }
    Ok(())
}

pub fn probe(address: &str, channels: &[u8]) -> Result<NetDaqProbe> {
    if channels.len() > 64 || channels.iter().collect::<HashSet<_>>().len() != channels.len() {
        return Err(invalid("通道号必须是互不重复的 0 至 255 整数，最多 64 个"));
    }
    let endpoint = Endpoint::parse(address)?;
    let mut connection = endpoint.connect(endpoint.control, endpoint.timeout)?;
    let timeout = endpoint.timeout;
    let descriptor = command(&mut connection, b'D', &[], 33, timeout)?;
    if !descriptor.starts_with(b"!D!") {
        return Err(invalid("NetDAQ 设备描述必须为 33 字节 !D! 响应"));
    }
    let firmware = command(&mut connection, b'V', &[], 7, timeout)?;
    let hex = |value: &[u8]| value.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
    let mut report = NetDaqProbe {
        descriptor_hex: hex(&descriptor),
        firmware_hex: hex(&firmware),
        channels: Default::default(),
    };
    for &wire in channels {
        let channel = command(&mut connection, b'A', &[wire], 8, timeout)?;
        channel_check(&channel, b'A', wire)?;
        let configuration = command(&mut connection, b'B', &[wire], 0, timeout)?;
        channel_check(&configuration, b'B', wire)?;
        report.channels.insert(wire, ChannelProbe {
            channel_type: channel[4],
            config_bytes: channel[5],
            current_configuration_hex: hex(&configuration[4..configuration.len() - 2]),
        });
    }
    Ok(report)
}

pub fn validate_address(address: &str) -> Result<()> {
    Endpoint::parse(address).map(|_| ())
}

pub fn preview_profile(path: &Path) -> Result<String> {
    let (profile, _, _) = Profile::read(path)?;
    Ok(format!("{}\n已核实的 TCP 配置 · {} 通道 · 最高 {} Hz",
        profile.model, profile.channels.len(), profile.max_sample_rate))
}

pub struct ChannelControls {
    pub writable: bool,
    pub iepe_current_ma: Option<f64>,
    pub choices: Vec<(String, f64)>,
}

pub fn channel_controls(path: &Path) -> Result<(String, Vec<ChannelControls>)> {
    let (profile, _, _) = Profile::read(path)?;
    let channels = profile.channels.into_iter().map(|channel| ChannelControls {
        writable: bit_fields(channel.channel_type).is_some(),
        iepe_current_ma: channel.iepe_current_ma.filter(|_| channel.input_mode == "iepe"),
        choices: channel.options.into_iter().map(|option| (option.coupling, option.full_scale_v)).collect(),
    }).collect();
    Ok((profile.model, channels))
}

struct Selection { index: usize, name: String, calibration: Calibration }

pub struct NetDaq {
    profile: Profile,
    descriptor: Vec<u8>,
    setup: Vec<u8>,
    endpoint: Option<Endpoint>,
    control: Option<TcpStream>,
    stream: Option<TcpStream>,
    selected: Vec<Selection>,
    pending: Vec<u8>,
    rate: f64,
    read_samples: usize,
    frame_index: u64,
    sample_index: u64,
    start_ns: u64,
    may_be_running: bool,
    uncertain: bool,
}

impl NetDaq {
    pub fn open(path: &Path) -> Result<Self> {
        let (profile, descriptor, setup) = Profile::read(path)?;
        Ok(Self { profile, descriptor, setup, endpoint: None, control: None, stream: None, selected: vec![],
            pending: vec![], rate: 0., read_samples: 0, frame_index: 0, sample_index: 0, start_ns: 0,
            may_be_running: false, uncertain: false })
    }

    fn start_checked(&mut self) -> Result<()> {
        let endpoint = self.endpoint.as_ref().ok_or_else(|| invalid("请先配置 NetDAQ TCP"))?;
        let control = self.control.as_mut().ok_or_else(|| invalid("请先连接 NetDAQ TCP"))?;
        let timeout = endpoint.timeout;
        let mut writes = Vec::new();
        for item in &self.selected {
            let channel = &self.profile.channels[item.index];
            let wire = channel.wire_number;
            let descriptor = command(control, b'A', &[wire], 8, timeout)?;
            channel_check(&descriptor, b'A', wire)?;
            if descriptor[4] != channel.channel_type {
                return Err(failure(format!("NetDAQ 通道 {wire} 的设备类型与核实配置不一致")));
            }
            let current = command(control, b'B', &[wire], 0, timeout)?;
            channel_check(&current, b'B', wire)?;
            let blob = &current[4..current.len() - 2];
            if let Some((coupling, gain, shift)) = bit_fields(channel.channel_type) {
                let width = if channel.channel_type == 8 { descriptor[5].saturating_sub(1) as usize } else { 1 };
                if width == 0 || blob.len() <= width {
                    return Err(failure(format!("NetDAQ 通道 {wire} 的配置长度无效")));
                }
                let mut payload = vec![wire];
                payload.extend_from_slice(&blob[1..=width]);
                let coupling_index = item.calibration.coupling_index
                    .ok_or_else(|| invalid(format!("NetDAQ 通道 {wire} 缺少耦合索引")))?;
                let gain_index = item.calibration.gain_index
                    .ok_or_else(|| invalid(format!("NetDAQ 通道 {wire} 缺少增益索引")))?;
                payload[1] = (payload[1] & !(coupling | gain))
                    | coupling_index | (gain_index << shift);
                writes.push(payload);
            } else if blob != unhex(item.calibration.configuration_hex.as_deref().unwrap_or(""))? {
                return Err(failure(format!("NetDAQ 通道 {wire} 的只读配置已变化")));
            }
        }
        for payload in writes { ack(control, b'C', &payload, timeout)?; }
        ack(control, b'I', &self.setup, timeout)?;
        self.stream = Some(endpoint.connect(endpoint.stream, timeout)?);
        self.may_be_running = true;
        if let Err(error) = ack(control, b'S', &[], timeout) {
            self.control = None;
            return Err(error);
        }
        self.start_ns = vna_formats::recording::unix_ns();
        Ok(())
    }
}

impl Backend for NetDaq {
    fn configure(&mut self, session: &SessionConfig, device: Option<&str>) -> Result<f64> {
        self.stop()?;
        session.validate()?;
        let acquisition = &session.acquisition;
        if acquisition.excitation.enabled {
            return Err(invalid("NetDAQ TCP 不支持激励输出"));
        }
        let triggered = trigger::Mode::parse(&acquisition.trigger)? != trigger::Mode::Free;
        if acquisition.frame_size.saturating_mul(self.profile.channels.len()) > 8_000_000 {
            return Err(invalid("NetDAQ 帧超过 800 万通道样本"));
        }
        let mut indices = HashSet::new();
        let selected: Vec<_> = session.ai_channels.iter().filter(|channel| channel.enabled).map(|channel| {
            let index = channel.name.strip_prefix("ai").and_then(|name| name.parse::<usize>().ok())
                .filter(|index| indices.insert(*index))
                .ok_or_else(|| invalid(format!("无效或重复的 NetDAQ 通道 {}", channel.name)))?;
            let profile = self.profile.channels.get(index)
                .ok_or_else(|| invalid(format!("NetDAQ 配置不存在通道 {}", channel.name)))?;
            let iepe = profile.input_mode == "iepe";
            if channel.iepe_enabled != iepe
                || (iepe && (!channel.iepe_current_ma.is_finite()
                    || profile.iepe_current_ma.map_or(true, |expected| (expected - channel.iepe_current_ma).abs() > 1e-6))) {
                return Err(invalid(format!("{} 的 IEPE 模式或电流与只读设备配置不符", channel.name)));
            }
            let calibration = profile.options.iter().find(|value| {
                value.coupling.eq_ignore_ascii_case(&channel.coupling)
                    && (value.full_scale_v - channel.full_scale).abs() <= 1e-8 * value.full_scale_v
            }).ok_or_else(|| invalid(format!("{} 的硬件量程或耦合未经核实", channel.name)))?;
            Ok(Selection { index, name: channel.name.clone(), calibration: calibration.clone() })
        }).collect::<Result<_>>()?;
        let (clock, factor) = clock(&self.descriptor)?;
        let divisor = clock / (factor * acquisition.sample_rate) + 0.4;
        if !(1. ..4_294_967_296.).contains(&divisor) || acquisition.sample_rate > self.profile.max_sample_rate {
            return Err(invalid("NetDAQ 请求采样率超出核实范围"));
        }
        let divisor = divisor as u32;
        let rate = clock / (factor * f64::from(divisor));
        if rate > self.profile.max_sample_rate {
            return Err(invalid("NetDAQ 实际采样率超出核实范围"));
        }
        let endpoint = Endpoint::parse(device.unwrap_or(""))?;
        let mut control = endpoint.connect(endpoint.control, endpoint.timeout)?;
        let descriptor = command(&mut control, b'D', &[], 33, endpoint.timeout)?;
        if descriptor != self.descriptor {
            return Err(failure("NetDAQ 设备描述与核实配置不一致"));
        }
        self.setup[self.profile.divisor_offset..self.profile.divisor_offset + 4].copy_from_slice(&divisor.to_le_bytes());
        self.selected = selected;
        self.rate = rate;
        // Send short raw blocks to the shared trigger buffer at the negotiated rate.
        self.read_samples = if triggered {
            acquisition.frame_size.min(((rate * 0.05) as usize).max(1))
        } else {
            acquisition.frame_size
        };
        self.frame_index = 0;
        self.sample_index = 0;
        self.endpoint = Some(endpoint);
        self.control = Some(control);
        Ok(rate)
    }

    fn start(&mut self) -> Result<()> {
        if self.may_be_running { return Err(failure("NetDAQ 已在采集")); }
        if let Err(error) = self.start_checked() {
            if let Err(stop) = self.stop() { return Err(failure(format!("{error}; {stop}"))); }
            return Err(error);
        }
        Ok(())
    }

    fn read(&mut self, stop: &AtomicBool) -> Result<Option<Frame>> {
        let stream = self.stream.as_mut().ok_or_else(|| failure("NetDAQ 数据连接未建立"))?;
        let format = self.profile.stream_format;
        let width = format.bytes();
        let stride = width * self.profile.channels.len();
        let needed = self.read_samples * stride;
        let duration = Duration::try_from_secs_f64(self.read_samples as f64 / self.rate)
            .map_err(|_| invalid("NetDAQ 帧读取时长无效"))?;
        let timeout = self.endpoint.as_ref().map_or(IO_TIMEOUT, |endpoint| endpoint.timeout);
        let deadline = Instant::now().checked_add(duration + timeout)
            .ok_or_else(|| invalid("NetDAQ 读取时限超出范围"))?;
        while self.pending.len() < needed {
            let length = if matches!(format, StreamFormat::Packed24) {
                let mut header = [0; 6];
                if !receive(stream, &mut header, deadline, Some(stop))? { return Ok(None); }
                let magic = u32::from_le_bytes(header[..4].try_into().unwrap());
                let length = usize::from(u16::from_le_bytes(header[4..].try_into().unwrap()));
                if magic != 0xffff_aaaa || length == 0 || length % 3 != 0 {
                    return Err(failure("NetDAQ packed24 数据头无效"));
                }
                length
            } else { needed - self.pending.len() };
            let offset = self.pending.len();
            self.pending.resize(offset + length, 0);
            if !receive(stream, &mut self.pending[offset..], deadline, Some(stop))? {
                self.pending.clear();
                return Ok(None);
            }
        }
        let volts = self.selected.iter().map(|channel| {
            self.pending[..needed].chunks_exact(stride).map(|sample| {
                let offset = channel.index * width;
                let raw = &sample[offset..offset + width];
                let value = match width {
                    2 => i32::from(i16::from_le_bytes(raw.try_into().unwrap())),
                    3 => i32::from_le_bytes([0, raw[0], raw[1], raw[2]]) >> 8,
                    _ => i32::from_le_bytes(raw.try_into().unwrap()),
                };
                (f64::from(value) - channel.calibration.zero_count) * channel.calibration.volts_per_count
            }).collect()
        }).collect();
        self.pending.drain(..needed);
        let frame = Frame {
            sample_rate: self.rate, channel_names: self.selected.iter().map(|channel| channel.name.clone()).collect(),
            volts, frame_index: self.frame_index,
            start_unix_ns: self.start_ns.saturating_add((self.sample_index as f64 * 1e9 / self.rate).round() as u64),
            metadata: [("backend".into(), "netdaq".into()), ("device_model".into(), self.profile.model.clone().into()),
                ("sample_start_index".into(), self.sample_index.into())].into(),
        };
        frame.validate()?;
        self.frame_index += 1;
        self.sample_index += self.read_samples as u64;
        Ok(Some(frame))
    }

    fn stop(&mut self) -> Result<()> {
        if self.uncertain {
            return Err(failure("上次 NetDAQ 停止未确认，请核对设备状态"));
        }
        let stopped = if self.may_be_running {
            let control = self.control.take().map(Ok).unwrap_or_else(|| {
                let endpoint = self.endpoint.as_ref()
                    .ok_or_else(|| failure("NetDAQ 控制连接端点缺失"))?;
                endpoint.connect(endpoint.control, STOP_TIMEOUT)
            });
            control.and_then(|mut connection| ack(&mut connection, b'P', &[], STOP_TIMEOUT))
        } else { Ok(()) };
        self.may_be_running = false;
        self.stream = None;
        self.control = None;
        self.pending.clear();
        self.uncertain = stopped.is_err();
        stopped
    }

    fn state_uncertain(&self) -> bool { self.uncertain }
}
