use crate::format_error;
use crate::legacy_vna::LegacyDisplay;
use serde_json::{json, Value};
use std::{fs::{File, OpenOptions}, io::Read, path::{Path, PathBuf}, sync::atomic::{AtomicBool, Ordering}};
use vna_core::{Dataset, Error, Frame, Measurement, Result, SessionConfig};

#[path = "session_spectra.rs"]
mod spectra;
pub use spectra::write_spectral_session;

pub fn atomic_write(path: &Path, operation: impl FnOnce(&mut File) -> Result<()>) -> Result<()> {
    write_before_replace(path, None, operation)
}

pub(crate) fn atomic_write_cancellable(
    path: &Path, cancel: &AtomicBool, operation: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    write_before_replace(path, Some(cancel), operation)
}

fn write_before_replace(
    path: &Path, cancel: Option<&AtomicBool>, operation: impl FnOnce(&mut File) -> Result<()>,
) -> Result<()> {
    let check_cancel = || {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            Err(Error::Invalid("已取消写入".into()))
        } else {
            Ok(())
        }
    };
    check_cancel()?;
    let (temporary, mut file) = reserve_temporary(path)?;
    let result = operation(&mut file).and_then(|_| {
        check_cancel()?;
        file.sync_all()?;
        Ok(())
    });
    drop(file);
    let result = result.and_then(|_| check_cancel());
    if result.is_err() { let _ = std::fs::remove_file(&temporary); return result; }
    let replacement = replace_file(&temporary, path);
    if replacement.is_err() { let _ = std::fs::remove_file(&temporary); }
    replacement
}

pub fn write_acquisition_quality(path: &Path, report: &vna_core::quality::Report) -> Result<()> {
    atomic_write(path, |file| {
        use std::io::Write;
        file.write_all(b"\xEF\xBB\xBF")?;
        serde_json::to_writer_pretty(file, report)?;
        Ok(())
    })
}

pub fn atomic_path_write(path: &Path, operation: impl FnOnce(&Path) -> Result<()>) -> Result<()> {
    let (temporary, file) = reserve_temporary(path)?;
    drop(file);
    let result = operation(&temporary).and_then(|_| {
        OpenOptions::new().read(true).write(true).open(&temporary)?.sync_all()?; Ok(())
    });
    if result.is_err() { let _ = std::fs::remove_file(&temporary); return result; }
    let result = replace_file(&temporary,path);
    if result.is_err() { let _ = std::fs::remove_file(&temporary); }
    result
}

fn reserve_temporary(path: &Path) -> Result<(PathBuf, File)> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().ok_or_else(|| Error::Invalid("Missing output filename".into()))?;
    let mut temporary = PathBuf::new();
    let mut handle = None;
    for attempt in 0..100 {
        temporary = parent.join(format!(".{}.{}.{}.tmp", name.to_string_lossy(), std::process::id(), attempt));
        match OpenOptions::new().create_new(true).write(true).open(&temporary) {
            Ok(file) => { handle = Some(file); break; }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let file = handle.ok_or_else(|| Error::Invalid("Cannot reserve a temporary output file".into()))?;
    Ok((temporary, file))
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH};
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> Result<()> { std::fs::rename(source, target)?; Ok(()) }

pub fn write_session(path: &Path, session: &SessionConfig, frame: Option<&Frame>,
    measurement: Option<&Measurement>) -> Result<()> {
    write_session_with_display(path, session, frame, measurement, None)
}

pub fn write_session_with_display(path: &Path, session: &SessionConfig, frame: Option<&Frame>,
    measurement: Option<&Measurement>, display: Option<&LegacyDisplay>) -> Result<()> {
    session.validate()?;
    let converted = match (frame, measurement) {
        (Some(frame), Some(measurement)) => {
            let n = frame.validate()?;
            let time_channels: serde_json::Map<String, Value> = frame.channel_names.iter().cloned()
                .zip(frame.volts.iter().map(|v| json!(v))).collect();
            let complex = |values: &[num_complex::Complex64]| json!({
                "real": values.iter().map(|v|v.re).collect::<Vec<_>>(),
                "imag": values.iter().map(|v|v.im).collect::<Vec<_>>(),
            });
            let fft: serde_json::Map<String, Value> = measurement.channel_names.iter().cloned()
                .zip(measurement.fft.iter().map(|v|complex(v))).collect();
            let autospectrum: serde_json::Map<String, Value> = measurement.channel_names.iter().cloned()
                .zip(measurement.autospectrum.iter().map(|v| json!(v))).collect();
            let reference = &session.acquisition.reference_channel;
            let pairs = |values: &[Vec<num_complex::Complex64>]| -> serde_json::Map<String,Value> {
                measurement.channel_names.iter().zip(values).map(|(name, data)|
                    (format!("{reference}->{name}"), complex(data))).collect()
            };
            let coherence: serde_json::Map<String,Value> = measurement.channel_names.iter()
                .zip(&measurement.coherence).map(|(name, values)| (format!("{reference}->{name}"), json!(values))).collect();
            let origin = frame.metadata.get("time_origin_seconds").and_then(Value::as_f64).unwrap_or(0.);
            let mut metadata = measurement.metadata.clone();
            if let Some(display) = display {
                metadata.remove("legacy_display");
                metadata.insert("rust_vna_display".into(), serde_json::to_value(display)?);
                metadata.insert("notes".into(), json!(session.notes));
                let channel_id = |name: &str| {
                    session.ai_channels.iter()
                        .find(|channel| channel.name == name || channel.label == name)
                        .map(|channel| channel.name.clone())
                };
                metadata.insert("legacy_display_state".into(),
                    spectra::python_display(display, channel_id, reference));
            }
            if frame.metadata.get("dc_removed").and_then(Value::as_bool) == Some(true) {
                metadata.insert("daq_provenance".into(), json!({
                    "dc_removed": true, "dc_removal": frame.metadata.get("dc_removal"),
                    "raw_voltage_available": false,
                }));
            }
            json!({"sample_rate": frame.sample_rate,
                "time_data": {"t": (0..n).map(|i| origin + i as f64 / frame.sample_rate).collect::<Vec<_>>(), "channels": time_channels},
                "spectra": {"f": measurement.frequencies, "fft": fft, "autospectrum": autospectrum},
                "frf": pairs(&measurement.frf), "coherence": coherence,
                "cross_spectra": pairs(&measurement.cross_spectrum), "correlations": {}, "impulse_responses": {},
                "metadata": metadata})
        }
        _ => Value::Null,
    };
    let mut document = json!({"config": session, "measurement": converted});
    if document["measurement"].is_null() {
        if let Some(display) = display {
            document["rust_vna_display"] = serde_json::to_value(display)?;
        }
    }
    atomic_write(path, |file| { serde_json::to_writer_pretty(file, &document)?; Ok(()) })
}

pub fn read_session(path: &Path) -> Result<SessionConfig> {
    let document: Value = serde_json::from_reader(File::open(path)?)?;
    let session: SessionConfig = serde_json::from_value(document.get("config").unwrap_or(&document).clone())?;
    session.validate()?;
    Ok(session)
}

pub fn read_configuration_only(path: &Path) -> Result<Option<(SessionConfig, Option<LegacyDisplay>)>> {
    let document = read_session_document(path)?;
    let Some(config) = document.get("config").filter(|_| document.get("measurement").is_some_and(Value::is_null)) else {
        return Ok(None);
    };
    let session: SessionConfig = serde_json::from_value(config.clone())?;
    session.validate()?;
    let display = document.get("rust_vna_display")
        .map(|value| serde_json::from_value(value.clone())).transpose()?;
    Ok(Some((session, display)))
}
pub fn read_dataset(path: &Path) -> Result<Dataset> {
    let document = read_session_document(path)?;
    dataset_from_document(document)
}

pub fn read_for_analysis(path: &Path, cancel: &AtomicBool) -> Result<crate::mat::AnalysisSource> {
    let document = read_session_document(path)?;
    let measurement = &document["measurement"];
    if measurement.is_object() && measurement["time_data"]["channels"].as_object().is_some_and(|values| values.is_empty()) {
        return spectra::read(path, &document, cancel);
    }
    dataset_from_document(document).map(crate::mat::AnalysisSource::Dataset)
}

fn read_session_document(path: &Path) -> Result<Value> {
    let bytes = std::fs::read(path)?;
    match serde_json::from_slice(&bytes) {
        Ok(document) => Ok(document),
        Err(error) if error.is_syntax() => {
            // Python's json.dumps emits nonfinite literals for unmeasured bins.
            let mut normalized = Vec::new();
            let mut copied = 0;
            let mut quoted = false;
            let mut cursor = 0;
            while cursor < bytes.len() {
                if bytes[cursor] == b'"' { quoted = !quoted; }
                else if quoted && bytes[cursor] == b'\\' { cursor += 1; }
                else if !quoted && (cursor == 0 || matches!(bytes[cursor - 1], b'[' | b':' | b',')
                    || bytes[cursor - 1].is_ascii_whitespace()) {
                    let token = [b"NaN".as_slice(), b"-Infinity", b"Infinity"].into_iter()
                        .find(|token| bytes[cursor..].starts_with(token)
                            && bytes.get(cursor + token.len()).map_or(true, |next|
                                matches!(*next, b']' | b'}' | b',') || next.is_ascii_whitespace()));
                    if let Some(token) = token {
                        normalized.extend_from_slice(&bytes[copied..cursor]);
                        normalized.extend_from_slice(b"null");
                        cursor += token.len();
                        copied = cursor;
                        continue;
                    }
                }
                cursor += 1;
            }
            if copied == 0 { return Err(error.into()); }
            normalized.extend_from_slice(&bytes[copied..]);
            Ok(serde_json::from_slice(&normalized)?)
        }
        Err(error) => Err(error.into()),
    }
}

fn dataset_from_document(document: Value) -> Result<Dataset> {
    if document.get("values").is_some() { return Ok(serde_json::from_value(document)?); }
    let session: SessionConfig = serde_json::from_value(document["config"].clone())?;
    let measurement = &document["measurement"];
    let time_data = &measurement["time_data"];
    let channels = time_data["channels"].as_object()
        .ok_or_else(|| Error::Invalid("Session has no time-domain data".into()))?;
    let mut keys = Vec::new();
    let mut calibrations = Vec::new();
    let legacy = &measurement["metadata"]["legacy_channels"];
    for (index, channel) in session.ai_channels.iter().enumerate() {
        let aliases = [channel.label.clone(), channel.name.clone(), format!("ai{index}"),
            format!("Ch {}", index + 1), format!("Channel {}", index + 1)];
        let Some(key) = aliases.into_iter().find(|key| !key.is_empty() && channels.contains_key(key) && !keys.contains(key)) else {
            continue;
        };
        let legacy_channel = legacy.get(&channel.name).or_else(|| legacy.get(&key));
        let factor = legacy_channel.and_then(|value| value["euscale_fac"].as_f64())
            .filter(|value| value.is_finite() && *value != 0.).unwrap_or_else(|| channel.eu_per_volt());
        let unit = legacy_channel.and_then(|value| value["eu_string"].as_str()).filter(|value| !value.is_empty())
            .unwrap_or(&channel.engineering_unit);
        calibrations.push(vna_core::analysis::Calibration { factor, unit: unit.into() });
        keys.push(key);
    }
    for key in channels.keys() {
        if !keys.contains(key) {
            keys.push(key.clone());
            calibrations.push(vna_core::analysis::Calibration { factor: 1., unit: "V".into() });
        }
    }
    let mut metadata = std::collections::BTreeMap::new();
    let recorded = &measurement["metadata"];
    if let Some(display) = recorded.get("rust_vna_display").or_else(|| recorded.get("legacy_display")) {
        metadata.insert("legacy_display".into(), display.clone());
    } else if recorded["legacy_display_state"].is_object() {
        let resolve = |name: &str| keys.iter().position(|key| key == name).or_else(|| {
            session.ai_channels.iter()
                .find(|channel| channel.name == name || channel.label == name)
                .and_then(|channel| keys.iter().position(|key| key == &channel.name || key == &channel.label))
        });
        let display = spectra::read_python_display(&recorded["legacy_display_state"], &resolve, &keys);
        metadata.insert("legacy_display".into(), serde_json::to_value(display)?);
    }
    for key in ["frame_start_unix_ns", "sample_unix_ns", "sample_start_index", "dc_removed", "dc_removal"] {
        if let Some(value) = recorded.get(key).or_else(|| recorded["daq_provenance"].get(key)) {
            metadata.insert(key.into(), value.clone());
        }
    }
    let notes = recorded["notes"].as_str().unwrap_or(&session.notes);
    metadata.insert("notes".into(), json!(notes));
    metadata.insert("channel_calibrations".into(), serde_json::to_value(&calibrations)?);
    let sample_rate = measurement["sample_rate"].as_f64().unwrap_or(session.acquisition.sample_rate);
    if !sample_rate.is_finite() || sample_rate <= 0. {
        return Err(Error::Invalid("JSON 会话采样率无效".into()));
    }
    let values = keys.iter().map(|key| serde_json::from_value::<Vec<f64>>(channels[key].clone()))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if let Some(axis) = time_data["t"].as_array().filter(|axis| !axis.is_empty()) {
        let samples = values.first().map_or(0, Vec::len);
        let origin = axis[0].as_f64().ok_or_else(|| Error::Invalid("JSON 会话时间轴含无效起点".into()))?;
        let step = 1. / sample_rate;
        let uniform = axis.len() == samples && axis.iter().enumerate().all(|(index, value)| {
            let expected = origin + index as f64 * step;
            let tolerance = (step * 0.001).max(expected.abs() * f64::EPSILON * 4.);
            value.as_f64().is_some_and(|value| (value - expected).abs() <= tolerance)
        });
        if !uniform || axis.windows(2).any(|pair| pair[0].as_f64() >= pair[1].as_f64()) {
            return Err(Error::Invalid("JSON 会话时间轴与记录采样率不一致或包含缺口".into()));
        }
        metadata.insert("time_origin_seconds".into(), json!(origin));
    }
    let dataset = Dataset {
        title: session.title, sample_rate, values, channel_names: keys,
        units: calibrations.iter().map(|channel| channel.unit.clone()).collect(), metadata,
    };
    dataset.frame(0, 0, dataset.values.first().map_or(0, Vec::len))?;
    Ok(dataset)
}

pub fn read_modal_document(path: &Path) -> Result<(Value, Vec<(String, Vec<u8>)>)> {
    let mut archive = zip::ZipArchive::new(File::open(path)?).map_err(format_error)?;
    let total = (0..archive.len()).try_fold(0u64, |sum, i| -> Result<u64> {
        let entry = archive.by_index(i).map_err(format_error)?;
        sum.checked_add(entry.size()).ok_or_else(|| Error::Invalid("Modal archive size overflow".into()))
    })?;
    if total > 2 * 1024 * 1024 * 1024 { return Err(Error::Invalid("Modal session exceeds 2 GiB".into())); }
    let document: Value = serde_json::from_reader(archive.by_name("session.json").map_err(format_error)?)?;
    if document["format"] != "vianalysis-modal" || document["version"] != 1 {
        return Err(Error::Invalid("Unsupported modal session".into()));
    }
    let mut arrays = vec![];
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(format_error)?;
        if entry.name().starts_with("arrays/") && entry.name().ends_with(".npy") {
            if entry.enclosed_name().is_none() { return Err(Error::Invalid("Unsafe modal array path".into())); }
            let mut data = vec![]; entry.read_to_end(&mut data)?;
            arrays.push((entry.name().to_string(), data));
        }
    }
    Ok((document, arrays))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn failed_save_preserves_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("session.json");
        std::fs::write(&target, b"original").unwrap();
        let result = atomic_write(&target, |file| {
            file.write_all(b"partial")?;
            Err(Error::Invalid("injected failure".into()))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
        atomic_write(&target, |file| { file.write_all(b"replacement")?; Ok(()) }).unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"replacement");
    }
    #[test]
    fn saved_measurement_keeps_frf_cross_coherence_and_python_complex_layout() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("measurement.json");
        let mut session = SessionConfig::default();
        session.acquisition.frame_size = 128;
        let frame = Frame { sample_rate: 2560.0,
            channel_names: session.ai_channels.iter().map(|c|c.name.clone()).collect(),
            volts: (0..4).map(|channel|(0..128).map(|i|
                (i as f64 * 0.3 + channel as f64).sin()).collect()).collect(),
            frame_index: 0, start_unix_ns: 0, metadata: Default::default() };
        let measurement = vna_core::dsp::Processor::new(session.clone(),true).unwrap().process(&frame).unwrap();
        write_session(&path,&session,Some(&frame),Some(&measurement)).unwrap();
        let document: Value = serde_json::from_reader(File::open(path).unwrap()).unwrap();
        assert_eq!(document["measurement"]["frf"].as_object().unwrap().len(),4);
        assert_eq!(document["measurement"]["coherence"].as_object().unwrap().len(),4);
        assert_eq!(document["measurement"]["cross_spectra"].as_object().unwrap().len(),4);
        let fft = &document["measurement"]["spectra"]["fft"]["ai0"];
        assert_eq!(fft["real"].as_array().unwrap().len(),65);
        assert_eq!(fft["imag"].as_array().unwrap().len(),65);
    }
    #[test]
    fn saved_json_restores_only_recorded_channels_and_applies_their_calibration_once() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("measurement.json");
        let mut session = SessionConfig::default();
        session.notes = "四通道复测".into();
        session.acquisition.sample_rate = 128.;
        session.acquisition.frame_size = 128;
        session.acquisition.reference_channel = "ai1".into();
        session.ai_channels[0].enabled = false;
        session.ai_channels[1].engineering_unit = "N".into();
        session.ai_channels[1].sensitivity = 2.;
        session.ai_channels[2].enabled = false;
        session.ai_channels[3].engineering_unit = "m/s^2".into();
        session.ai_channels[3].per_eu_mode = "/mV".into();
        session.ai_channels[3].sensitivity = 0.003;
        let frame = Frame {
            sample_rate: 128., channel_names: vec!["ai1".into(), "ai3".into()],
            volts: vec![vec![2.; 128], vec![4.; 128]], frame_index: 0, start_unix_ns: 0,
            metadata: [("time_origin_seconds".into(), json!(5.))].into(),
        };
        let measurement = vna_core::dsp::Processor::new(session.clone(), true).unwrap().process(&frame).unwrap();
        write_session(&path, &session, Some(&frame), Some(&measurement)).unwrap();
        let dataset = read_dataset(&path).unwrap();
        assert_eq!(dataset.channel_names, frame.channel_names);
        assert_eq!(dataset.values, frame.volts);
        assert_eq!(dataset.units, ["N", "m/s^2"]);
        assert_eq!(dataset.metadata["notes"], session.notes);
        let options = vna_core::analysis::AnalysisOptions::for_dataset(&dataset).unwrap();
        let result = vna_core::analysis::analyze(&dataset, &options).unwrap();
        assert_eq!(result.time_axis[0], 5.);
        assert_eq!(result.channels[0].time[0], 4.);
        assert_eq!(result.channels[1].time[0], 12.);
    }

    #[test]
    fn historical_json_resolves_named_channels_and_does_not_hide_time_gaps() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("legacy.json");
        let mut config = SessionConfig::default();
        config.ai_channels[1].label = "激励锤".into();
        let mut input = json!({"config": config, "measurement": {
            "sample_rate": 100., "time_data": { "t": [0., 0.01, 0.02], "channels": { "激励锤": [1., 2., 3.], "自定义": [4., 5., 6.] }},
            "metadata": { "legacy_channels": { "ai1": { "euscale_fac": 2.5, "eu_string": "N" }} }
        }});
        std::fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
        let result = read_dataset(&path).unwrap();
        assert_eq!(result.channel_names, ["激励锤", "自定义"]);
        assert_eq!(result.units, ["N", "V"]);
        assert_eq!(result.metadata["channel_calibrations"][0]["factor"], 2.5);
        input["measurement"]["time_data"]["t"][1] = json!(0.015);
        std::fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
        assert!(read_dataset(&path).is_err());
    }
    #[test]
    fn failed_external_writer_does_not_replace_existing_data() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("existing.mat");
        std::fs::write(&path,b"original").unwrap();
        let result = atomic_path_write(&path,|temporary| {
            std::fs::write(temporary,b"partial")?;
            Err(Error::Invalid("external writer failure".into()))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(),b"original");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(),1);
    }
}

