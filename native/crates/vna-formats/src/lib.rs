use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    path::Path,
};
use vna_core::{RawFrame, MAX_CHANNELS, MAX_FRAME_VALUES};

const PREFIX: &str = "#PythonVNA-Raw-1 ";
const MAX_CSV_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
struct CsvMetadata {
    actual_sample_rate: f64,
    sequence: u64,
    first_sample: u64,
    metadata: BTreeMap<String, String>,
}

/// Create a new snapshot. Never truncate a user's existing file on failure.
pub fn save_raw_csv(path: &Path, frame: &RawFrame) -> Result<(), String> {
    frame.validate()?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    let result = (|| {
        let metadata = CsvMetadata {
            actual_sample_rate: frame.actual_sample_rate,
            sequence: frame.sequence,
            first_sample: frame.first_sample,
            metadata: frame.metadata.clone(),
        };
        writeln!(
            file,
            "{PREFIX}{}",
            serde_json::to_string(&metadata).map_err(|e| e.to_string())?
        )
        .map_err(|e| e.to_string())?;
        {
            let mut writer = csv::WriterBuilder::new().from_writer(&mut file);
            let mut header = vec!["time_s".to_string()];
            header.extend(frame.channel_names.clone());
            writer.write_record(header).map_err(|e| e.to_string())?;
            for index in 0..frame.volts[0].len() {
                let mut row = vec![((frame.first_sample + index as u64) as f64
                    / frame.actual_sample_rate)
                    .to_string()];
                row.extend(frame.volts.iter().map(|v| v[index].to_string()));
                writer.write_record(row).map_err(|e| e.to_string())?;
            }
            writer.flush().map_err(|e| e.to_string())?;
        }
        file.sync_all().map_err(|e| e.to_string())
    })();
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// Preview interchange format, intentionally not advertised as legacy CSV/VNA.
pub fn load_raw_csv(path: &Path) -> Result<RawFrame, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() > MAX_CSV_BYTES {
        return Err("CSV snapshot exceeds the 256 MiB preview limit".into());
    }
    let mut input = BufReader::new(file);
    let mut first = String::new();
    // Bound metadata before deserializing or allocating data columns.
    (&mut input)
        .take(65_537)
        .read_line(&mut first)
        .map_err(|e| e.to_string())?;
    if first.len() > 65_536 {
        return Err("CSV metadata is too large".into());
    }
    let json = first
        .trim_end()
        .trim_start_matches('\u{feff}')
        .strip_prefix(PREFIX)
        .ok_or("This preview opens PythonVNA native raw CSV snapshots only")?;
    let metadata: CsvMetadata = serde_json::from_str(json).map_err(|e| e.to_string())?;
    let mut reader = csv::ReaderBuilder::new().from_reader(input);
    let header = reader.headers().map_err(|e| e.to_string())?.clone();
    if header.len() < 2 || header.len() > MAX_CHANNELS + 1 || header.get(0) != Some("time_s") {
        return Err("CSV requires time_s followed by ordered channel columns".into());
    }
    let names: Vec<_> = header.iter().skip(1).map(String::from).collect();
    let mut volts: Vec<Vec<f64>> = names.iter().map(|_| Vec::new()).collect();
    for (index, record) in reader.records().enumerate() {
        if index >= MAX_FRAME_VALUES / names.len() {
            return Err("CSV sample count exceeds frame limit".into());
        }
        let row = record.map_err(|e| e.to_string())?;
        let time = row[0].parse::<f64>().map_err(|e| e.to_string())?;
        let sample = metadata
            .first_sample
            .checked_add(index as u64)
            .ok_or("CSV sample index overflow")?;
        let expected = sample as f64 / metadata.actual_sample_rate;
        if !time.is_finite()
            || !expected.is_finite()
            || (time - expected).abs() > 1e-9 * expected.abs().max(1.0)
        {
            return Err(format!(
                "Time column disagrees with actual rate at row {}",
                index + 3
            ));
        }
        for channel in 0..names.len() {
            volts[channel].push(row[channel + 1].parse::<f64>().map_err(|e| e.to_string())?);
        }
    }
    let frame = RawFrame {
        actual_sample_rate: metadata.actual_sample_rate,
        sequence: metadata.sequence,
        first_sample: metadata.first_sample,
        channel_names: names,
        volts,
        metadata: metadata.metadata,
    };
    frame.validate()?;
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn csv_round_trip_preserves_order_unicode_raw_volts_and_provenance() {
        let folder = std::env::temp_dir().join(format!("vna-native-csv-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("测量 快照.csv");
        let _ = std::fs::remove_file(&path);
        let frame = RawFrame {
            actual_sample_rate: 2560.125,
            sequence: 7,
            first_sample: 12345,
            channel_names: vec!["ai1,\"参考\"".into(), "ai0".into()],
            volts: vec![vec![1e-12, -2.123456789012345, 0.0], vec![3.0, 2.0, -1.0]],
            metadata: BTreeMap::from([("source".into(), "simulated".into())]),
        };
        save_raw_csv(&path, &frame).unwrap();
        assert_eq!(load_raw_csv(&path).unwrap(), frame);
        assert!(save_raw_csv(&path, &frame).is_err());
        assert_eq!(load_raw_csv(&path).unwrap(), frame);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn malformed_and_irregular_time_inputs_are_rejected() {
        let path = std::env::temp_dir().join(format!("vna-native-bad-{}.csv", std::process::id()));
        std::fs::write(&path, "#PythonVNA-Raw-1 {\"actual_sample_rate\":1000,\"sequence\":0,\"first_sample\":0,\"metadata\":{}}\ntime_s,ai0\n0,1\n1,2\n").unwrap();
        assert!(load_raw_csv(&path).unwrap_err().contains("Time column"));
        std::fs::remove_file(path).unwrap();
    }
}
