use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
};
use vna_core::{RawFrame, MAX_CHANNELS, MAX_FRAME_VALUES};

const MAGIC: &[u8; 8] = b"VNAIPC01";
const MAX_HEADER: usize = 65_536;

#[derive(Serialize, Deserialize)]
struct Header {
    actual_sample_rate: f64,
    sequence: u64,
    first_sample: u64,
    channel_names: Vec<String>,
    samples_per_channel: usize,
    metadata: BTreeMap<String, String>,
}

pub fn write_frame(output: &mut impl Write, frame: &RawFrame) -> Result<(), String> {
    frame.validate()?;
    let header = serde_json::to_vec(&Header {
        actual_sample_rate: frame.actual_sample_rate,
        sequence: frame.sequence,
        first_sample: frame.first_sample,
        channel_names: frame.channel_names.clone(),
        samples_per_channel: frame.volts[0].len(),
        metadata: frame.metadata.clone(),
    })
    .map_err(|e| e.to_string())?;
    if header.len() > MAX_HEADER {
        return Err("IPC header exceeds limit".into());
    }
    let mut packet =
        Vec::with_capacity(12 + header.len() + frame.volts.len() * frame.volts[0].len() * 8);
    packet.extend_from_slice(MAGIC);
    packet.extend_from_slice(&(header.len() as u32).to_le_bytes());
    packet.extend_from_slice(&header);
    for channel in &frame.volts {
        for value in channel {
            packet.extend_from_slice(&value.to_le_bytes());
        }
    }
    output.write_all(&packet).map_err(|e| e.to_string())?;
    output.flush().map_err(|e| e.to_string())
}

pub fn read_frame(input: &mut impl Read) -> Result<RawFrame, String> {
    let mut magic = [0; 8];
    input.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if &magic != MAGIC {
        return Err("Unsupported acquisition protocol version".into());
    }
    let mut length = [0; 4];
    input.read_exact(&mut length).map_err(|e| e.to_string())?;
    let length = u32::from_le_bytes(length) as usize;
    if length > MAX_HEADER {
        return Err("IPC header exceeds limit".into());
    }
    let mut header = vec![0; length];
    input.read_exact(&mut header).map_err(|e| e.to_string())?;
    let header: Header = serde_json::from_slice(&header).map_err(|e| e.to_string())?;
    let channels = header.channel_names.len();
    if channels == 0
        || channels > MAX_CHANNELS
        || header.samples_per_channel < 2
        || header.samples_per_channel > MAX_FRAME_VALUES / channels
    {
        return Err("Invalid IPC frame dimensions".into());
    }
    let mut payload = vec![0; channels * header.samples_per_channel * 8];
    input.read_exact(&mut payload).map_err(|e| e.to_string())?;
    let volts = payload
        .chunks_exact(header.samples_per_channel * 8)
        .map(|row| {
            row.chunks_exact(8)
                .map(|v| f64::from_le_bytes(v.try_into().unwrap()))
                .collect()
        })
        .collect();
    let frame = RawFrame {
        actual_sample_rate: header.actual_sample_rate,
        sequence: header.sequence,
        first_sample: header.first_sample,
        channel_names: header.channel_names,
        volts,
        metadata: header.metadata,
    };
    frame.validate()?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn binary_round_trip_rejects_truncation_and_version_mismatch() {
        let frame = crate::simulated_frame(12, 1024).unwrap();
        let mut packet = Vec::new();
        write_frame(&mut packet, &frame).unwrap();
        assert_eq!(read_frame(&mut Cursor::new(&packet)).unwrap(), frame);
        assert!(read_frame(&mut Cursor::new(&packet[..packet.len() - 1])).is_err());
        packet[7] = b'2';
        assert!(read_frame(&mut Cursor::new(&packet)).is_err());
    }

    #[test]
    fn huge_headers_are_rejected_before_allocation() {
        let mut packet = MAGIC.to_vec();
        packet.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(read_frame(&mut Cursor::new(packet))
            .unwrap_err()
            .contains("limit"));
    }
}
