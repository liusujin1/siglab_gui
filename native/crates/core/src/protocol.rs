use crate::{ChannelConfig, Error, Frame, Result, SessionConfig};
use serde::{de::{self, DeserializeOwned}, Deserialize, Deserializer, Serialize};
use std::{collections::BTreeMap, io::{Read, Write}};

pub const PROTOCOL_VERSION: u16 = 1;
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
const MAGIC: &[u8; 4] = b"VNAR";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    Enumerate,
    DiscoverHardware,
    ProbeNetDaq { device: String, #[serde(default)] channels: Vec<u8> },
    ProbeUsb { index: u8, channels: Vec<u8>, timeout_ms: u16 },
    Configure { backend: String, device: Option<String>, profile: Option<String>, session: SessionConfig },
    Start,
    Read,
    RequestStop,
    Close,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Ready,
    Devices { devices: Vec<Device> },
    UsbCandidates { devices: Vec<Device> },
    NetDaqProbed { report: NetDaqProbe },
    UsbProbed { report: Option<UsbProbe> },
    Configured {
        actual_sample_rate: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replay_channels: Option<Vec<ChannelConfig>>,
    },
    Started,
    Data,
    Frame { frame: Frame },
    Stopped,
    Closed,
    Error { message: String, device_state_uncertain: bool },
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub backend: String,
    pub product_type: String,
    pub ai_channels: Vec<String>,
    pub supports_output: bool,
    pub supports_iepe: bool,
    pub calibration_verified: bool,
    #[serde(default)]
    pub is_simulated: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsbProbe {
    pub index: u8,
    pub descriptor_hex: String,
    pub firmware_hex: String,
    #[serde(deserialize_with = "deserialize_probe_channels")]
    pub channels: BTreeMap<u8, ChannelProbe>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetDaqProbe {
    pub descriptor_hex: String,
    pub firmware_hex: String,
    #[serde(deserialize_with = "deserialize_probe_channels")]
    pub channels: BTreeMap<u8, ChannelProbe>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelProbe {
    #[serde(rename = "type")]
    pub channel_type: u8,
    pub config_bytes: u8,
    pub current_configuration_hex: String,
}

fn deserialize_probe_channels<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<BTreeMap<u8, ChannelProbe>, D::Error> {
    // A tagged IPC event buffers the JSON object keys as strings before decoding the payload.
    BTreeMap::<String, ChannelProbe>::deserialize(deserializer)?
        .into_iter()
        .map(|(number, report)| number.parse().map(|number| (number, report)).map_err(de::Error::custom))
        .collect()
}

#[cfg(test)]
#[test]
fn usb_probe_channel_keys_round_trip_through_tagged_event() {
    let report = UsbProbe {
        index: 0,
        descriptor_hex: String::new(),
        firmware_hex: String::new(),
        channels: BTreeMap::from([(3, ChannelProbe {
            channel_type: 0,
            config_bytes: 1,
            current_configuration_hex: "01".into(),
        })]),
    };
    let mut wire = Vec::new();
    write_message(&mut wire, &Event::UsbProbed { report: Some(report) }).unwrap();
    let Event::UsbProbed { report: Some(report) } = read_message(&mut wire.as_slice()).unwrap() else {
        panic!("expected USB probe report");
    };
    assert_eq!(report.channels[&3].current_configuration_hex, "01");
}

pub fn write_message<T: Serialize>(out: &mut impl Write, value: &T) -> Result<()> {
    let payload = serde_json::to_vec(value)?;
    if payload.len() > MAX_MESSAGE_BYTES { return Err(Error::Invalid("IPC message too large".into())); }
    out.write_all(MAGIC)?;
    out.write_all(&PROTOCOL_VERSION.to_le_bytes())?;
    out.write_all(&(payload.len() as u32).to_le_bytes())?;
    out.write_all(&payload)?;
    out.flush()?;
    Ok(())
}
pub fn read_message<T: DeserializeOwned>(input: &mut impl Read) -> Result<T> {
    let mut header = [0u8; 10];
    input.read_exact(&mut header)?;
    if &header[..4] != MAGIC || u16::from_le_bytes([header[4], header[5]]) != PROTOCOL_VERSION {
        return Err(Error::Invalid("Unsupported IPC protocol".into()));
    }
    let size = u32::from_le_bytes(header[6..10].try_into().unwrap()) as usize;
    if size > MAX_MESSAGE_BYTES { return Err(Error::Invalid("IPC payload exceeds limit".into())); }
    let mut payload = vec![0; size];
    input.read_exact(&mut payload)?;
    Ok(serde_json::from_slice(&payload)?)
}

/// Binary frames avoid formatting or parsing millions of sample values as JSON.
pub fn write_frame(out: &mut impl Write, frame: &Frame) -> Result<()> {
    let samples = frame.validate()?;
    let header = serde_json::json!({
        "sample_rate": frame.sample_rate, "channel_names": frame.channel_names,
        "frame_index": frame.frame_index, "start_unix_ns": frame.start_unix_ns,
        "metadata": frame.metadata, "samples": samples,
    });
    write_message(out, &header)?;
    let mut payload = Vec::with_capacity(samples * 8);
    for channel in &frame.volts {
        payload.clear();
        for sample in channel { payload.extend_from_slice(&sample.to_le_bytes()); }
        out.write_all(&payload)?;
    }
    out.flush()?;
    Ok(())
}
pub fn read_frame(input: &mut impl Read) -> Result<Frame> {
    let header: serde_json::Value = read_message(input)?;
    let samples = header["samples"].as_u64().ok_or_else(|| Error::Invalid("Missing IPC sample count".into()))? as usize;
    let channels: Vec<String> = serde_json::from_value(header["channel_names"].clone())?;
    if samples == 0 || samples > 1_048_576 || channels.is_empty() || channels.len() > 256
        || samples.checked_mul(channels.len()).map_or(true, |n| n > MAX_MESSAGE_BYTES / 8) {
        return Err(Error::Invalid("IPC frame size exceeds limit".into()));
    }
    let mut volts = vec![vec![0.0; samples]; channels.len()];
    let mut bytes = vec![0; samples * 8];
    for channel in &mut volts {
        input.read_exact(&mut bytes)?;
        for (value, encoded) in channel.iter_mut().zip(bytes.chunks_exact(8)) {
            *value = f64::from_le_bytes(encoded.try_into().unwrap());
        }
    }
    let frame = Frame {
        sample_rate: header["sample_rate"].as_f64().ok_or_else(|| Error::Invalid("Missing IPC sample rate".into()))?,
        channel_names: channels, volts,
        frame_index: header["frame_index"].as_u64().unwrap_or(0),
        start_unix_ns: header["start_unix_ns"].as_u64().unwrap_or(0),
        metadata: serde_json::from_value(header["metadata"].clone())?,
    };
    frame.validate()?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn version_and_length_are_checked_before_allocation() {
        let mut wire = vec![];
        write_message(&mut wire, &Command::Start).unwrap();
        assert!(matches!(read_message::<Command>(&mut wire.as_slice()).unwrap(), Command::Start));
        wire[4] = 99;
        assert!(read_message::<Command>(&mut wire.as_slice()).is_err());
        let mut oversized = b"VNAR\x01\0".to_vec();
        oversized.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_message::<Command>(&mut oversized.as_slice()).is_err());
    }
    #[test]
    fn truncated_frame_cannot_become_zero_filled_success() {
        let frame = Frame { sample_rate: 1000.0, channel_names: vec!["ai0".into()],
            volts: vec![vec![0.1, -0.2, 0.3]], frame_index: 2, start_unix_ns: 3, metadata: Default::default() };
        let mut wire = vec![]; write_frame(&mut wire, &frame).unwrap();
        let restored = read_frame(&mut wire.as_slice()).unwrap();
        assert_eq!(restored.volts, frame.volts);
        wire.pop();
        assert!(read_frame(&mut wire.as_slice()).is_err());
    }
}
