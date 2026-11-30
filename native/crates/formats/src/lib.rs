pub mod mat;
pub mod hdf5;
pub mod modal;
pub mod point_map;
pub mod recording;
mod recording_text;
pub mod session;
pub mod text;
pub mod workspace;
pub mod processing_export;
pub mod curve_points;
pub mod tables;
pub mod external_import;
mod floor_ascii;
mod legacy_text;
pub use legacy_text::{hac_group_indices, HAC_GROUPS};
mod cangfu_mat;
pub mod legacy_vna;
pub mod dasp;
pub mod recorded_vna;
pub mod sdm;
pub mod sensor_logs;
pub mod project;
pub mod updater;
mod updater_http;

use ndarray::{Array0, Array1};
use ndarray_npy::{NpzReader, NpzWriter};
use std::{fs::File, path::Path};
use vna_core::{Dataset, Error, Frame, Measurement, Result};

pub fn format_error(error: impl std::fmt::Display) -> Error {
    Error::Invalid(error.to_string())
}

pub fn load_dataset(path: &Path, fs_hint: f64) -> Result<Dataset> {
    if recording::is_recording_source(path)? {
        return recording::load_recording(path, None);
    }
    match path.extension().and_then(|v| v.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "csv" | "txt" | "dat" | "rpt" | "para" | "sdm" | "xlsx" | "xls" | "xlsb" | "ods" => external_import::load(path,
            &external_import::Options{sample_rate:fs_hint,..Default::default()},&std::sync::atomic::AtomicBool::new(false))?
            .dataset.map(|data|std::sync::Arc::try_unwrap(data).unwrap_or_else(|v|v.as_ref().clone()))
            .ok_or_else(||Error::Invalid("频率/日志曲线不含等采样时域数据，不能作为时域计算或采集回放源".into())),
        "npz" => read_npz(path),
        "vna" | "mat" => mat::load_dataset(path, fs_hint),
        "h5" | "hdf5" => hdf5::read(path, &Default::default()).map(|(dataset, _)| dataset),
        "json" => session::read_dataset(path),
        extension => Err(Error::Invalid(format!("Unsupported data format: {extension}"))),
    }
}

pub fn write_npz(path: &Path, frame: &Frame, measurement: Option<&Measurement>) -> Result<()> {
    let n = frame.validate()?;
    session::atomic_write(path, |file| {
        let mut writer = NpzWriter::new_compressed(file);
        writer.add_array("channel_order_utf8.npy",
            &Array1::from_vec(serde_json::to_vec(&frame.channel_names)?)).map_err(format_error)?;
        writer.add_array("native_metadata_utf8.npy",
            &Array1::from_vec(serde_json::to_vec(&frame.metadata)?)).map_err(format_error)?;
        writer.add_array("sample_rate.npy", &ndarray::arr0(frame.sample_rate)).map_err(format_error)?;
        let origin=frame.metadata.get("time_origin_seconds").and_then(serde_json::Value::as_f64).unwrap_or_else(||
            frame.metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64).unwrap_or(0)as f64/frame.sample_rate);
        writer.add_array("time_t.npy", &Array1::from_iter((0..n).map(|i| origin+i as f64 / frame.sample_rate))).map_err(format_error)?;
        for (name, samples) in frame.channel_names.iter().zip(&frame.volts) {
            writer.add_array(format!("time_{name}.npy"), &Array1::from_vec(samples.clone())).map_err(format_error)?;
        }
        if let Some(measurement) = measurement {
            for (name, values) in measurement.channel_names.iter().zip(&measurement.fft) {
                writer.add_array(format!("fft_{name}.npy"), &Array1::from_vec(values.clone())).map_err(format_error)?;
            }
        }
        writer.finish().map_err(format_error)?;
        Ok(())
    })
}

pub fn read_npz(path: &Path) -> Result<Dataset> {
    let mut reader = NpzReader::new(File::open(path)?).map_err(format_error)?;
    let sample_rate: Array0<f64> = reader.by_name("sample_rate.npy").map_err(format_error)?;
    let names = reader.names().map_err(format_error)?;
    let mut channels: Vec<String> = names.iter().filter_map(|name| name.strip_prefix("time_")
        .and_then(|name| name.strip_suffix(".npy").or(Some(name))))
        .filter(|name| *name != "t").map(String::from).collect();
    if names.iter().any(|n| n.trim_end_matches(".npy") == "channel_order_utf8") {
        let order: Array1<u8> = reader.by_name("channel_order_utf8.npy").map_err(format_error)?;
        let order: Vec<String> = serde_json::from_slice(order.as_slice().ok_or_else(|| format_error("Noncontiguous channel order"))?)?;
        let mut actual = channels.clone(); actual.sort();
        let mut expected = order.clone(); expected.sort();
        if actual != expected || expected.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(format_error("NPZ channel order disagrees with stored arrays"));
        }
        channels = order;
    } else { channels.sort(); }
    let metadata = if names.iter().any(|n| n.trim_end_matches(".npy") == "native_metadata_utf8") {
        let data: Array1<u8> = reader.by_name("native_metadata_utf8.npy").map_err(format_error)?;
        serde_json::from_slice(data.as_slice().ok_or_else(|| format_error("Noncontiguous metadata"))?)?
    } else { Default::default() };
    let mut values = vec![];
    for channel in &channels {
        let samples: Array1<f64> = reader.by_name(&format!("time_{channel}.npy")).map_err(format_error)?;
        values.push(samples.to_vec());
    }
    let dataset = Dataset {
        title: path.file_name().unwrap_or_default().to_string_lossy().into(),
        sample_rate: sample_rate.into_scalar(), channel_names: channels,
        values, units: vec![], metadata,
    };
    let n = dataset.values.first().map_or(0, Vec::len);
    dataset.frame(0, 0, n)?;
    Ok(dataset)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn npz_has_python_compatible_keys_and_round_trips() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("test.npz");
        let frame = Frame { sample_rate: 4096.0, channel_names: vec!["ai2".into(), "ai0".into()],
            volts: vec![vec![0.1, -0.2, 0.3], vec![1.0, 2.0, 3.0]], frame_index: 0,
            start_unix_ns: 0, metadata: [("source".into(), serde_json::json!("simulated"))].into_iter().collect() };
        write_npz(&path, &frame, None).unwrap();
        let dataset = read_npz(&path).unwrap();
        assert_eq!(dataset.values, frame.volts);
        assert_eq!(dataset.channel_names, frame.channel_names);
        assert_eq!(dataset.metadata, frame.metadata);
        assert_eq!(dataset.sample_rate, frame.sample_rate);
    }
}
