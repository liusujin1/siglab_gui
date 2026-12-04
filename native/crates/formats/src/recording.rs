use crate::session::{atomic_write, atomic_write_cancellable};
use serde_json::{json, Value};
use std::{collections::BTreeMap, fs::{File, OpenOptions}, io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf}, sync::atomic::{AtomicBool,Ordering}, time::{Duration, Instant}};
use vna_core::{Dataset, Error, Frame, RecordingFormat, Result, SessionConfig};

#[path = "recording_clock.rs"]
mod clock;
pub use clock::RecordingClock;

const MAX_SEGMENT_BYTES: u64 = 1_500_000_000;
const MANIFEST_INTERVAL: Duration = Duration::from_millis(250);
const MANIFEST_LOCK_GRACE: Duration = Duration::from_secs(5);
const MANIFEST_FINISH_GRACE: Duration = Duration::from_millis(750);

fn manifest_busy(error: &Error) -> bool {
    #[cfg(windows)]
    if let Error::Io(error) = error {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION};
        return error.raw_os_error().is_some_and(|code| matches!(code as u32,
            ERROR_ACCESS_DENIED | ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION));
    }
    let _ = error;
    false
}

fn file_error(operation: &str, path: &Path, error: impl std::fmt::Display) -> Error {
    Error::Invalid(format!("连续记录{operation}失败（{}）：{error}", path.display()))
}

pub(crate) fn recording_provenance<'a>(get: impl Fn(&str) -> Option<&'a Value>) -> BTreeMap<String, Value> {
    let mut keys = vec!["dc_removal", "dc_removed", "preview_dc_removed", "stored_data", "startup_zero_prefix", "startup_settle"];
    if get("sample_rate_basis").and_then(Value::as_str) == Some("file_declared_unverified")
        && get("dasp_conversion").is_some_and(Value::is_object) {
        keys.extend(["sample_rate_basis", "dasp_conversion", "dasp_channel_labels", "replay_warning"]);
    }
    keys.into_iter().filter_map(|name| get(name).map(|value| (name.into(), value.clone()))).collect()
}

pub fn unix_ns() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().as_nanos().min(u64::MAX as u128) as u64
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub enum RecordingTime {
    Measured(u64),
    Estimated(u64),
    Elapsed,
}

impl RecordingTime {
    pub fn label(self, elapsed: f64) -> String {
        let absolute = match self {
            Self::Measured(ns) => Some((ns, "记录时间")),
            Self::Estimated(ns) => Some((ns, "记录时间（估算）")),
            Self::Elapsed => None,
        };
        if let Some((ns, label)) = absolute {
            if let Some(time) = chrono::DateTime::from_timestamp((ns / 1_000_000_000) as i64,
                (ns % 1_000_000_000) as u32)
            {
                let local = time.with_timezone(&chrono::Local);
                return format!("{label} {}\nUTC{}", local.format("%Y-%m-%d %H:%M:%S%.6f"),
                    local.format("%:z"));
            }
        }
        let milliseconds = (elapsed.max(0.) * 1000.).round() as u64;
        let seconds = milliseconds / 1000;
        format!("记录时刻 {:02}:{:02}:{:02}.{:03}",
            seconds / 3600, seconds / 60 % 60, seconds % 60, milliseconds % 1000)
    }
}

pub fn sample_recording_time(metadata: &BTreeMap<String, Value>, rate: f64, index: usize) -> Option<RecordingTime> {
    metadata.get("recording_source")?;
    if let Some(ns) = metadata.get("sample_unix_ns").and_then(Value::as_array)
        .and_then(|times| times.get(index)).and_then(Value::as_u64).filter(|ns| *ns > 0)
    {
        return Some(RecordingTime::Measured(ns));
    }
    if let Some(start_ns) = metadata.get("recording_start_unix_ns").and_then(Value::as_u64)
        .filter(|ns| *ns > 0 && !metadata.contains_key("dasp_conversion") && rate.is_finite() && rate > 0.)
    {
        let start = metadata.get("recording_sample_start").and_then(Value::as_u64).unwrap_or(0);
        let sample = start.saturating_add(index as u64);
        let offset = (sample as f64 * 1e9 / rate).round() as u64;
        return Some(RecordingTime::Estimated(start_ns.saturating_add(offset)));
    }
    Some(RecordingTime::Elapsed)
}

struct RecordingEnd {
    unix_ns: u64,
    error: Option<String>,
}

pub struct RecordingWriter {
    directory: PathBuf,
    session: SessionConfig,
    channels: Vec<String>,
    file: Option<BufWriter<File>>,
    segments: Vec<Value>,
    active_samples: u64,
    active_frames: u64,
    active_bytes: u64,
    active_started_ns: u64,
    total_samples: u64,
    total_frames: u64,
    segment_limit_samples: u64,
    started_ns: u64,
    first_sample_ns: Option<u64>,
    last_checkpoint: Instant,
    checkpoint_blocked_since: Option<Instant>,
    end: Option<RecordingEnd>,
    closed: bool,
    provenance: BTreeMap<String, Value>,
}
impl RecordingWriter {
    pub fn create(directory: &Path, session: SessionConfig, channels: Vec<String>, segment_seconds: f64) -> Result<Self> {
        Self::create_with_provenance(directory, session, channels, segment_seconds, BTreeMap::new())
    }
    pub fn create_from_frame(directory: &Path, session: SessionConfig, frame: &Frame, preview: Option<&Frame>) -> Result<Self> {
        let seconds = session.acquisition.recording.segment_seconds;
        let source = preview.unwrap_or(frame);
        let mut provenance = recording_provenance(|key| source.metadata.get(key));
        if preview.is_some() {
            provenance.insert("dc_removed".into(), json!(false));
            provenance.insert("preview_dc_removed".into(), json!(true));
            provenance.insert("stored_data".into(), json!("raw_voltage"));
        } else if provenance.get("dc_removed") == Some(&json!(true)) {
            provenance.insert("stored_data".into(), json!("dc_removed_voltage"));
        } else if let Some(prefix) = provenance.get_mut("startup_zero_prefix") {
            let origin = frame.metadata.get("recording_source_sample_start").and_then(Value::as_u64).unwrap_or(0);
            if let Some(samples) = prefix["samples"].as_u64() { prefix["samples"] = json!(samples.saturating_sub(origin)); }
        }
        Self::create_with_provenance(directory, session, frame.channel_names.clone(), seconds, provenance)
    }
    pub fn update_dc_provenance(&mut self, preview: &Frame) {
        if let Some(prefix) = preview.metadata.get("startup_zero_prefix") {
            self.provenance.insert("startup_zero_prefix".into(), prefix.clone());
        }
    }
    fn create_with_provenance(directory: &Path, session: SessionConfig, channels: Vec<String>,
        segment_seconds: f64, mut provenance: BTreeMap<String, Value>) -> Result<Self> {
        session.validate()?;
        if channels.is_empty() || channels.len() > 256 || !segment_seconds.is_finite() || segment_seconds <= 0.0
            || (session.acquisition.recording.format == RecordingFormat::Text && channels.iter().any(|name| {
                name.contains(['\t', '\r', '\n']) || matches!(name.as_str(), "time_s" | "unix_ns" | "frame_index" | "sample_index")
            })) {
            return Err(Error::Invalid("Invalid recording channels/segment duration".into()));
        }
        std::fs::create_dir(directory)?;
        let limit = (segment_seconds * session.acquisition.sample_rate).max(1.0) as u64;
        let bytes_per_sample = if session.acquisition.recording.format == RecordingFormat::Binary {
            channels.len() as u64 * 8
        } else {
            144 + channels.len() as u64 * 32
        };
        let byte_limit = (MAX_SEGMENT_BYTES - 1_048_576) / bytes_per_sample;
        provenance.insert("stream_continuity_verified".into(), json!(false));
        provenance.insert("source".into(), json!("native_preview"));
        let mut writer = Self { directory: directory.into(), session, channels,
            file: None, segments: vec![], active_samples: 0, active_frames: 0, active_bytes: 0, active_started_ns: unix_ns(),
            total_samples: 0, total_frames: 0, segment_limit_samples: limit.min(byte_limit).max(1),
            started_ns: unix_ns(), first_sample_ns: None,
            last_checkpoint: Instant::now(), checkpoint_blocked_since: None,
            end: None, closed: false, provenance };
        writer.open_segment()?;
        writer.manifest().map_err(|error| writer.manifest_error(error))?;
        Ok(writer)
    }
    fn is_binary(&self) -> bool { self.session.acquisition.recording.format == RecordingFormat::Binary }
    fn format_label(&self) -> &'static str { if self.is_binary() { "binary" } else { "text" } }
    fn active_name(&self) -> String {
        format!("segment_{:04}.{}", self.segments.len() + 1, if self.is_binary() { "bin" } else { "dat" })
    }
    fn open_segment(&mut self) -> Result<()> {
        self.active_samples = 0; self.active_frames = 0; self.active_bytes = 0; self.active_started_ns = unix_ns();
        let path = self.directory.join(self.active_name());
        let mut file = BufWriter::with_capacity(1024 * 1024,
            OpenOptions::new().create_new(true).write(true).open(&path)
                .map_err(|error| file_error("创建分段", &path, error))?);
        if !self.is_binary() {
            let columns: Vec<_> = ["time_s", "unix_ns", "frame_index", "sample_index"].into_iter()
                .chain(self.channels.iter().map(String::as_str)).collect();
            let header = json!({
                "format": "python_vna_continuous_dat", "format_version": 1, "session": self.session,
                "channel_names": self.channels, "columns": columns, "sample_rate": self.session.acquisition.sample_rate,
                "segment_index": self.segments.len() + 1, "segment_start_sample": self.total_samples,
                "start_unix_ns": self.active_started_ns, "time_policy": "source_sample_unix_ns_or_estimated",
                "software_version": format!("rust-{}", vna_core::NATIVE_VERSION),
                "daq_provenance": self.provenance,
            });
            let text = format!("# Python VNA continuous DAT\n# header_json={header}\n{}\n", columns.join("\t"));
            file.write_all(text.as_bytes()).map_err(|error| file_error("写入分段文件头", &path, error))?;
            self.active_bytes = text.len() as u64;
        }
        self.file = Some(file);
        Ok(())
    }
    fn close_segment(&mut self) -> Result<()> {
        let name = self.active_name();
        if let Some(file) = self.file.as_mut() {
            file.flush().and_then(|()| file.get_ref().sync_all())
                .map_err(|error| file_error("保存分段", &self.directory.join(&name), error))?;
            drop(self.file.take());
            self.segments.push(json!({
                "index": self.segments.len() + 1, "path": name, "raw_path": name,
                "start_unix_ns": self.active_started_ns, "frames": self.active_frames,
                "samples": self.active_samples, "bytes": self.active_bytes,
                "raw_bytes": self.active_bytes, "segment_start_sample": self.total_samples - self.active_samples,
                "compressed": false, "compression": null, "compression_error": null,
                "storage_format": self.format_label(), "dtype": "float64", "layout": "sample_major",
            }));
        }
        Ok(())
    }
    pub fn write(&mut self, frame: &Frame) -> Result<()> {
        if self.end.is_some() {
            return Err(Error::Invalid("连续记录已结束，无法继续写入".into()));
        }
        let n = frame.validate()?;
        if frame.channel_names != self.channels {
            return Err(Error::Invalid(format!("连续记录的通道名称或顺序发生变化：预期 {:?}，收到 {:?}",
                self.channels, frame.channel_names)));
        }
        let rate = self.session.acquisition.sample_rate;
        if frame.sample_rate != rate {
            return Err(Error::Invalid(format!("连续记录的采样率发生变化：预期 {rate} Hz，收到 {} Hz",
                frame.sample_rate)));
        }
        let mut start = 0;
        let binary = self.is_binary();
        let mut buffer = Vec::new();
        let segment_count = self.segments.len();
        let exact_time = frame.metadata.get("sample_unix_ns").and_then(Value::as_array);
        if exact_time.is_some_and(|times| times.len() != n || times.iter().any(|time| !time.is_null() && !time.is_u64())) {
            return Err(Error::Invalid("逐样本时间戳与记录通道帧不一致".into()));
        }
        while start < n {
            if self.active_samples >= self.segment_limit_samples { self.close_segment()?; self.open_segment()?; }
            let count = (n - start).min((self.segment_limit_samples - self.active_samples) as usize);
            let file = self.file.as_mut().ok_or_else(|| Error::Invalid("No recording segment".into()))?;
            let initial_bytes = self.active_bytes;
            let written = (|| -> io::Result<u64> {
                let mut bytes = initial_bytes;
                for row in (start..start + count).step_by(4096) {
                    buffer.clear();
                    for index in row..(row + 4096).min(start + count) {
                        if binary {
                            for channel in &frame.volts { buffer.extend(channel[index].to_le_bytes()); }
                        } else {
                            let offset = index as f64 / frame.sample_rate;
                            let unix = exact_time.and_then(|values| values.get(index)).and_then(Value::as_u64)
                                .unwrap_or_else(|| if frame.start_unix_ns == 0 { 0 } else {
                                    frame.start_unix_ns.saturating_add((offset * 1e9).round() as u64)
                                });
                            let sample = self.total_samples + (index - start) as u64;
                            write!(buffer, "{:.17}\t{unix}\t{}\t{sample}", sample as f64 / frame.sample_rate, frame.frame_index)?;
                            for channel in &frame.volts { write!(buffer, "\t{:.17e}", channel[index])?; }
                            buffer.push(b'\n');
                        }
                    }
                    file.write_all(&buffer)?;
                    bytes += buffer.len() as u64;
                }
                file.flush()?;
                Ok(bytes)
            })();
            match written {
                Ok(bytes) => self.active_bytes = bytes,
                Err(error) => {
                    let (mut handle, _) = self.file.take().unwrap().into_parts();
                    let recovered = handle.set_len(initial_bytes).and_then(|()| handle.seek(SeekFrom::Start(initial_bytes)));
                    self.file = Some(BufWriter::with_capacity(1024 * 1024, handle));
                    let error = file_error("写入分段", &self.directory.join(self.active_name()), error);
                    if let Err(recovery) = recovered {
                        return Err(Error::Invalid(format!("{error}。无法截断未完成数据：{recovery}")));
                    }
                    return Err(error);
                }
            }
            if self.total_samples == 0 {
                self.first_sample_ns = exact_time.and_then(|times| times.first()).and_then(Value::as_u64)
                    .filter(|ns| *ns > 0).or_else(|| (frame.start_unix_ns > 0).then_some(frame.start_unix_ns));
            }
            self.active_samples += count as u64; self.total_samples += count as u64;
            self.active_frames += 1;
            start += count;
        }
        self.total_frames += 1;
        // Readers see only samples already flushed to disk.
        if self.total_frames == 1 || self.segments.len() != segment_count
            || self.last_checkpoint.elapsed() >= MANIFEST_INTERVAL {
            self.checkpoint()?;
        }
        Ok(())
    }
    fn manifest_error(&self, error: Error) -> Error {
        file_error("更新清单", &self.directory.join("manifest.json"), error)
    }
    fn checkpoint(&mut self) -> Result<()> {
        self.last_checkpoint = Instant::now();
        match self.manifest() {
            Ok(()) => self.checkpoint_blocked_since = None,
            Err(error) if manifest_busy(&error) => {
                // Leave the previous manifest readable. Retry on a later packet without blocking capture.
                if self.checkpoint_blocked_since.get_or_insert_with(Instant::now).elapsed() >= MANIFEST_LOCK_GRACE {
                    return Err(self.manifest_error(error));
                }
            }
            Err(error) => return Err(self.manifest_error(error)),
        }
        Ok(())
    }
    fn manifest(&self) -> Result<()> {
        let active = self.file.as_ref().map(|_| json!({
            "index": self.segments.len() + 1, "path": self.active_name(),
            "start_unix_ns": self.active_started_ns, "frames": self.active_frames,
            "samples": self.active_samples, "segment_start_sample": self.total_samples - self.active_samples,
            "storage_format": self.format_label(), "dtype": "float64", "layout": "sample_major",
        }));
        let payload = json!({
            "format": "python_vna_continuous_manifest", "format_version": 1,
            "software_version": format!("rust-{}", vna_core::NATIVE_VERSION), "device_name": null,
            "start_unix_ns": self.started_ns, "end_unix_ns": self.end.as_ref().map(|end| end.unix_ns),
            "completed": self.end.as_ref().is_some_and(|end| end.error.is_none()),
            "error": self.end.as_ref().and_then(|end| end.error.as_deref()), "sample_rate": self.session.acquisition.sample_rate,
            "frame_size": self.session.acquisition.frame_size, "channel_names": self.channels, "session": self.session,
            "total_frames": self.total_frames, "total_samples": self.total_samples,
            "segment_seconds": self.segment_limit_samples as f64 / self.session.acquisition.sample_rate,
            "max_segment_bytes": MAX_SEGMENT_BYTES, "segment_compression": null,
            "storage_format": self.format_label(),
            "segments": self.segments, "active_segment": active,
            "daq_provenance": self.provenance,
        });
        let mut payload = payload;
        if let Some(first_sample_ns) = self.first_sample_ns {
            payload["first_sample_unix_ns"] = json!(first_sample_ns);
        }
        if self.is_binary() {
            payload["binary_format"] = json!("python_vna_continuous_binary_float64");
            payload["binary_format_version"] = json!(1);
            payload["binary_dtype"] = json!("float64");
            payload["binary_layout"] = json!("sample_major");
        }
        atomic_write(&self.directory.join("manifest.json"), |file| {
            serde_json::to_writer_pretty(file, &payload)?; Ok(())
        })
    }
    pub fn finish(&mut self, error: Option<&str>) -> Result<()> {
        if self.closed { return Ok(()); }
        self.end.get_or_insert_with(|| RecordingEnd { unix_ns: unix_ns(), error: error.map(str::to_owned) });
        self.close_segment()?;
        let deadline = Instant::now() + MANIFEST_FINISH_GRACE;
        loop {
            match self.manifest() {
                Ok(()) => break,
                Err(error) if manifest_busy(&error) && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(error) => return Err(self.manifest_error(error)),
            }
        }
        self.closed = true;
        Ok(())
    }
    pub fn total_samples(&self) -> u64 { self.total_samples }
}
impl Drop for RecordingWriter {
    fn drop(&mut self) {
        if !self.closed { let _ = self.finish(Some("Recording was not finalized normally")); }
    }
}

enum SegmentReader { Binary(BufReader<File>), Text(crate::recording_text::TextReader) }
#[path = "recording_range.rs"]
mod range;

pub struct RecordingReader {
    pub session: SessionConfig,
    pub channels: Vec<String>,
    pub sample_rate: f64,
    pub total_samples: u64,
    segments: Vec<(PathBuf, u64, bool)>,
    segment_index: usize,
    reader: Option<SegmentReader>,
    remaining: u64,
    frame_index: u64,
    position: u64,
    started_ns: u64,
    completed: bool,
    manifest: PathBuf,
    manifest_recording: bool,
    sample_origin: u64,
    dasp: Option<crate::dasp::Recording>,
    provenance: BTreeMap<String, Value>,
}

pub fn is_recording_source(path: &Path) -> Result<bool> {
    if path.is_dir() || path.file_name().is_some_and(|name| name == "manifest.json")
        || is_binary_segment(path) || crate::dasp::is_raw_file(path) {
        return Ok(true);
    }
    is_standalone(path)
}

fn is_binary_segment(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("bin"))
}

fn absolute_recording_path(path: &Path) -> Result<PathBuf> {
    // Retain the opened path. SMB can allow reading a file while denying path normalization.
    if path.is_absolute() {
        return Ok(path.to_owned());
    }
    Ok(std::env::current_dir()?.join(path))
}

pub fn is_standalone(path: &Path) -> Result<bool> {
    let extension = path.extension().and_then(|extension| extension.to_str()).unwrap_or("");
    if !path.is_file() || !["dat", "zip", "gz"].iter().any(|value| extension.eq_ignore_ascii_case(value)) {
        return Ok(false);
    }
    crate::recording_text::is_recording(path)
}

impl RecordingReader {
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_cancellable(path, &AtomicBool::new(false))
    }

    pub fn open_cancellable(path: &Path, cancel: &AtomicBool) -> Result<Self> {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消记录读取".into()));
        }
        if crate::dasp::is_raw_file(path) || (path.is_dir() && !path.join("manifest.json").is_file()) {
            let dasp = crate::dasp::Recording::open(path, cancel)?;
            let mut session = SessionConfig::default();
            session.acquisition.sample_rate = dasp.sample_rate;
            session.ai_channels = dasp.channel_configs();
            session.acquisition.reference_channel = session.ai_channels[0].name.clone();
            session.ai_channels[0].is_reference = true;
            let channels = session.ai_channels.iter().map(|channel| channel.name.clone()).collect();
            let provenance = dasp.provenance();
            return Ok(Self {
                session, channels, sample_rate: dasp.sample_rate, total_samples: dasp.total_samples,
                segments: Vec::new(), segment_index: 0, reader: None, remaining: 0, frame_index: 0,
                position: 0, started_ns: 0, completed: true, manifest: path.canonicalize()?,
                manifest_recording: false,
                sample_origin: 0, dasp: Some(dasp), provenance,
            });
        }
        if !path.is_dir() && path.extension().and_then(|extension| extension.to_str())
            .map_or(false, |extension| ["dat", "zip", "gz"].iter().any(|value| extension.eq_ignore_ascii_case(value))) {
            let segment = crate::recording_text::standalone(path, cancel)?;
            let path = path.canonicalize()?;
            return Ok(Self {
                session: segment.session, channels: segment.channels, sample_rate: segment.rate,
                total_samples: segment.samples, segments: vec![(path.clone(), segment.samples, false)],
                segment_index: 0, reader: None, remaining: 0, frame_index: 0, position: 0,
                started_ns: 0, completed: false, manifest: path, sample_origin: segment.origin,
                manifest_recording: false,
                dasp: None, provenance: segment.provenance,
            });
        }
        if !path.is_dir() && is_binary_segment(path) {
            return Self::open_manifest(&path.with_file_name("manifest.json"))?.select_binary_segment(path);
        }
        let manifest = if path.is_dir() { path.join("manifest.json") } else { path.into() };
        Self::open_manifest(&manifest)
    }

    fn open_manifest(manifest: &Path) -> Result<Self> {
        let base = manifest.parent().ok_or_else(|| Error::Invalid("Recording has no parent".into()))?;
        let file = File::open(manifest).map_err(|error| file_error("打开清单", manifest, error))?;
        let document: Value = serde_json::from_reader(BufReader::new(file))
            .map_err(|error| file_error("读取清单", manifest, error))?;
        if document["format"] != "python_vna_continuous_manifest" || document["format_version"] != 1 {
            return Err(Error::Invalid("Unsupported recording manifest".into()));
        }
        let binary = document["storage_format"].as_str().is_some_and(|format| {
            matches!(format.trim().to_ascii_lowercase().as_str(), "binary" | "bin")
        }) || document["binary_format"].as_str().is_some_and(|format| {
            format.to_ascii_lowercase().contains("binary")
        });
        let session: SessionConfig = serde_json::from_value(document["session"].clone())?;
        let channels: Vec<String> = serde_json::from_value(document["channel_names"].clone())?;
        let sample_rate = document["sample_rate"].as_f64().ok_or_else(|| Error::Invalid("Missing sample rate".into()))?;
        if channels.is_empty() || channels.len() > 256 || !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(Error::Invalid("Invalid recording channels/rate".into()));
        }
        let mut entries = document["segments"].as_array().cloned().unwrap_or_default();
        if document["active_segment"].is_object() { entries.push(document["active_segment"].clone()); }
        let mut segments = vec![]; let mut total = 0u64;
        for entry in entries {
            let relative = Path::new(entry["path"].as_str().ok_or_else(|| Error::Invalid("Missing segment path".into()))?);
            if relative.is_absolute() || relative.components().any(|c| !matches!(c, Component::Normal(_))) {
                return Err(Error::Invalid("Recording segment escapes its directory".into()));
            }
            let samples = entry["samples"].as_u64().ok_or_else(|| Error::Invalid("Missing segment sample count".into()))?;
            let mut path = base.join(relative);
            if !path.exists() {
                let raw=entry["raw_path"].as_str().map(Path::new);
                if let Some(raw)=raw {
                    if raw.is_absolute()||raw.components().any(|c|!matches!(c,Component::Normal(_))) {
                        return Err(Error::Invalid("Recording raw segment escapes its directory".into()));
                    }
                    if base.join(raw).is_file(){path=base.join(raw);}
                }
                if !path.exists()&&path.extension().map_or(false,|value|value=="dat") {
                    let zipped=path.with_extension("zip");
                    let gzipped=path.with_extension("dat.gz");
                    if zipped.is_file(){path=zipped;}else if gzipped.is_file(){path=gzipped;}
                }
            }
            let _bytes = samples.checked_mul(channels.len() as u64).and_then(|n| n.checked_mul(8))
                .ok_or_else(|| Error::Invalid("Segment sample count overflow".into()))?;
            if segments.iter().any(|(previous,_,_)|previous==&path) {
                return Err(Error::Invalid("Recording manifest repeats a segment".into()));
            }
            if entry["segment_start_sample"].as_u64().map_or(false,|start|start!=total) {
                return Err(Error::Invalid("Recording manifest contains a sample gap".into()));
            }
            total = total.checked_add(samples).ok_or_else(|| Error::Invalid("Recording total overflow".into()))?;
            let binary = is_binary_segment(&path)
                || entry["storage_format"].as_str().filter(|format| !format.is_empty())
                    .map_or(binary, |format| format.eq_ignore_ascii_case("binary"));
            segments.push((path, samples,binary));
        }
        if document["total_samples"].as_u64().map_or(false,|count|count!=total) {
            return Err(Error::Invalid("Recording manifest sample total does not match its segments".into()));
        }
        Ok(Self { session, channels, sample_rate, total_samples: total, segments,
            segment_index: 0, reader: None, remaining: 0, frame_index: 0,position:0,
            started_ns: document["first_sample_unix_ns"].as_u64().filter(|ns| *ns > 0)
                .or_else(|| document["start_unix_ns"].as_u64()).unwrap_or(0),
            completed:document["completed"].as_bool().unwrap_or(false),
            manifest:absolute_recording_path(manifest)?, sample_origin: 0, manifest_recording: true,
            dasp: None, provenance: recording_provenance(|key| document["daq_provenance"].get(key)) })
    }

    fn select_binary_segment(mut self, source: &Path) -> Result<Self> {
        let direct = self.segments.iter().position(|(path, _, binary)| *binary && path == source);
        let index = direct.or_else(|| {
            let resolved = source.canonicalize().ok()?;
            self.segments.iter().position(|(path, _, binary)| {
                *binary && path.canonicalize().is_ok_and(|path| path == resolved)
            })
        }).ok_or_else(|| Error::Invalid(format!(
            "记录清单中找不到二进制分段：{}", source.display()
        )))?;
        let start = self.segments[..index].iter().map(|segment| segment.1).sum::<u64>();
        let segment = self.segments.swap_remove(index);
        self.segments.clear();
        self.total_samples = segment.1;
        self.segments.push(segment);
        self.manifest = absolute_recording_path(source)?;
        self.sample_origin = start;
        if self.started_ns != 0 {
            self.started_ns = self.started_ns.saturating_add((start as f64 * 1e9 / self.sample_rate).round() as u64);
        }
        Ok(self)
    }
    fn open_segment(&mut self,index:usize,offset:u64,cancel:&AtomicBool)->Result<()> {
        let (path,samples,binary)=&self.segments[index];
        let start=self.segments[..index].iter().map(|(_,samples,_)|*samples).sum::<u64>();
        self.reader=Some(if *binary {
            let expected=samples.checked_mul(self.channels.len()as u64).and_then(|n|n.checked_mul(8))
                .ok_or_else(||Error::Invalid("Recording byte count overflow".into()))?;
            let mut file=File::open(path).map_err(|error| file_error("打开分段", path, error))?;
            let length = file.seek(SeekFrom::End(0)).map_err(|error| file_error("检查分段长度", path, error))?;
            if length < expected {
                return Err(file_error("检查分段", path, "文件长度小于清单记录的长度"));
            }
            file.seek(SeekFrom::Start(offset*self.channels.len()as u64*8))
                .map_err(|error| file_error("定位分段", path, error))?;
            SegmentReader::Binary(BufReader::with_capacity(1024*1024,file))
        }else {
            let start = start + self.sample_origin;
            let mut reader=crate::recording_text::TextReader::open(path,&self.channels,self.sample_rate,start)?;
            reader.skip(offset,self.sample_rate,cancel)?;
            SegmentReader::Text(reader)
        });
        self.remaining=samples-offset;self.segment_index=index+1;Ok(())
    }
    pub fn sample_origin(&self) -> u64 {
        self.sample_origin
    }

    pub fn seek_sample(&mut self,position:u64)->Result<()> {
        self.seek_sample_cancellable(position,&AtomicBool::new(false))
    }
    pub fn seek_sample_cancellable(&mut self,position:u64,cancel:&AtomicBool)->Result<()> {
        if position>self.total_samples{return Err(Error::Invalid("Recording seek exceeds sample count".into()));}
        if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消记录定位".into()));}
        let mut start=0;
        for index in 0..self.segments.len() {
            let end=start+self.segments[index].1;
            if position<end {
                self.open_segment(index,position-start,cancel)?;
                self.position=position;self.frame_index=0;
                return Ok(());
            }
            start=end;
        }
        self.reader=None;self.remaining=0;self.segment_index=self.segments.len();
        self.position=position;self.frame_index=0;Ok(())
    }
    fn metadata(&self,start:u64,count:u64)->BTreeMap<String,Value> {
        let calibrations:Vec<_>=self.channels.iter().map(|name|self.session.ai_channels.iter().find(|c|&c.name==name)
            .map_or_else(||json!({"factor":1.0,"unit":"V"}),|c|json!({"factor":c.eu_per_volt(),"unit":c.engineering_unit}))).collect();
        [
            ("recording_source".into(),json!(self.manifest.to_string_lossy())),
            ("recording_sample_start".into(),json!(start)),
            ("recording_sample_end".into(),json!(start+count)),
            ("recording_source_sample_start".into(),json!(self.sample_origin+start)),
            ("recording_binary".into(),json!(!self.segments.is_empty() && self.segments.iter().all(|segment| segment.2))),
            ("time_origin_seconds".into(),json!((self.sample_origin+start) as f64/self.sample_rate)),
            ("total_samples".into(),json!(self.total_samples)),
            ("partial_preview".into(),json!(start!=0||count!=self.total_samples)),
            ("recording_completed".into(),json!(self.completed)),
            ("recording_start_unix_ns".into(),json!(self.started_ns)),
            ("channel_calibrations".into(),json!(calibrations)),
            ("stream_continuity_verified".into(),json!(false)),
        ].into_iter().chain(self.provenance.clone()).collect()
    }
    pub fn read(&mut self, count: usize) -> Result<Option<Frame>> {
        self.read_cancellable(count,&AtomicBool::new(false))
    }
    pub fn read_cancellable(&mut self,count:usize,cancel:&AtomicBool)->Result<Option<Frame>> {
        if count == 0 || count > 1_048_576 { return Err(Error::Invalid("Invalid recording read size".into())); }
        if let Some(dasp) = &mut self.dasp {
            let start = self.position;
            let count = (self.total_samples - start).min(count as u64)
                .min((8_000_000 / self.channels.len()) as u64);
            if count == 0 { return Ok(None); }
            let volts = dasp.read(start, count as usize, cancel)?;
            let frame = Frame {
                sample_rate: self.sample_rate, channel_names: self.channels.clone(),
                volts, frame_index: self.frame_index, start_unix_ns: 0, metadata: self.metadata(start, count),
            };
            frame.validate()?;
            self.position += count;
            self.frame_index += 1;
            return Ok(Some(frame));
        }
        let mut rows = vec![Vec::with_capacity(count); self.channels.len()];
        let start=self.position;
        let mut bytes = Vec::new();
        let mut timestamps=vec![];
        let stride = rows.len() * std::mem::size_of::<f64>();
        let binary_batch = (128 * 1024 / stride).max(1);
        while rows[0].len() < count {
            if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消记录读取".into()));}
            if self.remaining == 0 {
                if self.segment_index >= self.segments.len() { break; }
                self.open_segment(self.segment_index,0,cancel)?;
                if self.remaining == 0 { continue; }
            }
            let mut n = (count - rows[0].len()).min(self.remaining as usize);
            let reader = self.reader.as_mut().unwrap();
            match reader {
                SegmentReader::Binary(reader)=>{
                    n = n.min(binary_batch);
                    bytes.resize(n * stride, 0);
                    let path = &self.segments[self.segment_index - 1].0;
                    reader.read_exact(&mut bytes).map_err(|error| file_error("读取分段", path, error))?;
                    for sample in bytes.chunks_exact(stride) {
                        for (value, row) in sample.chunks_exact(8).zip(&mut rows) {
                            row.push(f64::from_le_bytes(value.try_into().unwrap()));
                        }
                    }
                    if !timestamps.is_empty() {
                        timestamps.resize(rows[0].len(), None);
                    }
                }
                SegmentReader::Text(reader)=>{
                    for i in 0..n {
                        if i%1024==0&&cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消记录读取".into()));}
                        let (values,unix)=reader.read_row(self.sample_origin+self.position+i as u64,self.sample_rate)?;
                        for (row,value) in rows.iter_mut().zip(values){row.push(value);}
                        if unix.is_some() && timestamps.is_empty() {
                            timestamps.resize(rows[0].len() - 1, None);
                        }
                        if unix.is_some() || !timestamps.is_empty() {
                            timestamps.push(unix);
                        }
                    }
                }
            }
            self.remaining -= n as u64;
            self.position+=n as u64;
            if self.remaining==0 {
                if let Some(SegmentReader::Text(reader))=&mut self.reader{reader.finish()?;}
            }
        }
        if rows[0].is_empty() { return Ok(None); }
        let mut metadata=self.metadata(start,rows[0].len()as u64);
        let first_ns=timestamps.first().copied().flatten();
        if timestamps.iter().any(Option::is_some){metadata.insert("sample_unix_ns".into(),json!(timestamps));}
        let frame = Frame { sample_rate: self.sample_rate, channel_names: self.channels.clone(), volts: rows,
            frame_index: self.frame_index,
            start_unix_ns: first_ns.unwrap_or_else(|| if self.started_ns == 0 || self.provenance.contains_key("dasp_conversion") {
                0
            } else {
                self.started_ns.saturating_add((start as f64 * 1e9 / self.sample_rate).round() as u64)
            }),
            metadata };
        self.frame_index += 1; frame.validate()?;
        Ok(Some(frame))
    }
}

pub fn load_recording(path: &Path, max_samples: Option<usize>) -> Result<Dataset> {
    let reader = RecordingReader::open(path)?;
    let limit=max_samples.unwrap_or(1_000_000).min(1_048_576).min(8_000_000/reader.channels.len())as u64;
    load_range(reader,0,limit,&AtomicBool::new(false),&mut|_,_|{})
}
pub fn load_recording_preview(path:&Path,cancel:&AtomicBool,progress:&mut impl FnMut(u64,u64))->Result<Dataset> {
    let reader=RecordingReader::open_cancellable(path,cancel)?;
    let limit=1_000_000usize.min(8_000_000/reader.channels.len())as u64;
    load_range(reader,0,limit,cancel,progress)
}
pub fn load_recording_range(path:&Path,start:u64,end:u64,cancel:&AtomicBool,
    progress:&mut impl FnMut(u64,u64))->Result<Dataset> {
    let reader=RecordingReader::open_cancellable(path,cancel)?;
    if end>reader.total_samples{return Err(Error::Invalid("Range exceeds recording sample count".into()));}
    let mut dataset = load_range(reader,start,end,cancel,progress)?;
    dataset.metadata.insert("recording_explicit_range".into(), true.into());
    Ok(dataset)
}

pub fn sample_range_from_seconds(
    dataset: &Dataset, seconds: [Option<f64>; 2],
) -> Result<std::ops::Range<u64>> {
    let metadata = &dataset.metadata;
    let total = metadata.get("total_samples").and_then(Value::as_u64)
        .ok_or_else(|| Error::Invalid("连续记录缺少总样本数".into()))?;
    let start = metadata.get("recording_sample_start").and_then(Value::as_u64).unwrap_or(0);
    let absolute = metadata.get("recording_source_sample_start").and_then(Value::as_u64).unwrap_or(start);
    let binary = metadata.get("recording_binary").and_then(Value::as_bool).unwrap_or(false);
    if !dataset.sample_rate.is_finite() || dataset.sample_rate <= 0.
        || seconds.iter().flatten().any(|value| !value.is_finite())
        || matches!(seconds, [Some(start), Some(end)] if start > end)
    {
        return Err(Error::Invalid("记录时间区间无效".into()));
    }
    let origin = absolute.saturating_sub(start);
    if let Some(spans) = metadata.get("recording_binary_spans") {
        let spans: Vec<[u64; 2]> = serde_json::from_value(spans.clone())?;
        if spans.iter().any(|&[start, end]| start >= end || end > total)
            || spans.windows(2).any(|pair| pair[0][1] > pair[1][0])
        {
            return Err(Error::Invalid("连续记录分段区间无效".into()));
        }
        return Ok(range::mixed_sample_range(total, origin, dataset.sample_rate, &spans, seconds));
    }
    if metadata.get("recording_text_manifest").and_then(Value::as_bool) == Some(true) {
        return Ok(range::text_manifest_sample_range(total, dataset.sample_rate, seconds));
    }
    Ok(range::sample_range(total, origin, dataset.sample_rate, binary, seconds))
}

fn load_range(mut reader:RecordingReader,start:u64,end:u64,cancel:&AtomicBool,
    progress:&mut impl FnMut(u64,u64))->Result<Dataset> {
    let end=end.min(reader.total_samples);
    let count=end.checked_sub(start).filter(|count|*count>=2&&*count<=1_048_576
        &&count.checked_mul(reader.channels.len()as u64).map_or(false,|values|values<=8_000_000))
        .ok_or_else(||Error::Invalid("分析区间需包含 2 到 1,048,576 点，且不超过 800 万通道样本；全记录可直接流式导出".into()))?;
    reader.seek_sample_cancellable(start,cancel)?;
    let mut values=vec![Vec::with_capacity(count as usize);reader.channels.len()];
    let mut loaded=0;
    let mut timestamps=vec![];
    while loaded<count {
        if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消记录读取".into()));}
        let frame=reader.read_cancellable((count-loaded).min(8192)as usize,cancel)?
            .ok_or_else(||Error::Invalid("Recording ended before the requested range".into()))?;
        loaded+=frame.volts[0].len()as u64;
        if let Some(times)=frame.metadata.get("sample_unix_ns").and_then(Value::as_array){timestamps.extend(times.iter().cloned());}
        else{timestamps.extend(std::iter::repeat(Value::Null).take(frame.volts[0].len()));}
        for (row,chunk) in values.iter_mut().zip(frame.volts){row.extend(chunk);}
        progress(loaded,count);
    }
    if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消记录读取".into()));}
    let mut metadata=reader.metadata(start,count);
    if reader.segments.iter().any(|segment| segment.2)
        && reader.segments.iter().any(|segment| !segment.2)
    {
        let mut offset = 0;
        let mut spans: Vec<[u64; 2]> = Vec::new();
        for (_, samples, binary) in &reader.segments {
            let end = offset + samples;
            if *binary && offset < end {
                if let Some(previous) = spans.last_mut().filter(|previous| previous[1] == offset) {
                    previous[1] = end;
                } else {
                    spans.push([offset, end]);
                }
            }
            offset = end;
        }
        metadata.insert("recording_binary_spans".into(), json!(spans));
    } else if reader.manifest_recording && !reader.segments.iter().any(|segment| segment.2)
    {
        metadata.insert("recording_text_manifest".into(), json!(true));
    }
    if timestamps.iter().any(|v|!v.is_null()){metadata.insert("sample_unix_ns".into(),json!(timestamps));}
    let path=&reader.manifest;
    Ok(Dataset { title: path.file_name().unwrap_or_default().to_string_lossy().into(),
        sample_rate: reader.sample_rate, channel_names: reader.channels.clone(),values,
        units:vec!["V".into();reader.channels.len()],metadata })
}
pub fn export_recording_csv(source:&Path,target:&Path,cancel:&AtomicBool,
    progress:&mut impl FnMut(u64,u64))->Result<()> {
    export_recording_csv_range(source, target, None, cancel, progress)
}

pub fn export_recording_csv_range(source: &Path, target: &Path, range: Option<std::ops::Range<u64>>,
    cancel: &AtomicBool, progress: &mut impl FnMut(u64, u64)) -> Result<()> {
    let mut reader=RecordingReader::open_cancellable(source,cancel)?;
    let source_absolute = reader.manifest.canonicalize()
        .map_err(|error| file_error("核对导出源路径", &reader.manifest, error))?;
    let target_absolute=if target.exists(){target.canonicalize()?}else{target.parent()
        .filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?.join(
        target.file_name().ok_or_else(||Error::Invalid("Missing export filename".into()))?)};
    let parent_manifest = is_binary_segment(&source_absolute)
        .then(|| source_absolute.with_file_name("manifest.json").canonicalize().ok()).flatten();
    if target_absolute==source_absolute||reader.segments.iter().any(|(path,_,_)|path.canonicalize().ok().as_ref()==Some(&target_absolute))
        || parent_manifest.as_ref() == Some(&target_absolute)
        || reader.dasp.as_ref().is_some_and(|dasp| dasp.is_source_file(&target_absolute)) {
        return Err(Error::Invalid("导出不能覆盖源记录或清单".into()));
    }
    let range = range.unwrap_or(0..reader.total_samples);
    if range.is_empty() || range.end > reader.total_samples {
        return Err(Error::Invalid("记录导出区间无效".into()));
    }
    reader.seek_sample_cancellable(range.start, cancel)?;
    atomic_write_cancellable(target,cancel,|file|{
        let mut writer=csv::Writer::from_writer(file);
        writer.write_record(std::iter::once("time_seconds").chain(reader.channels.iter().map(String::as_str))).map_err(crate::format_error)?;
        let mut position=range.start;
        while position < range.end {
            let Some(frame) = reader.read_cancellable((range.end - position).min(8192) as usize, cancel)? else { break; };
            if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消全记录导出".into()));}
            for index in 0..frame.volts[0].len() {
                writer.write_record(std::iter::once(((reader.sample_origin+position+index as u64)as f64/reader.sample_rate).to_string())
                    .chain(frame.volts.iter().map(|row|row[index].to_string()))).map_err(crate::format_error)?;
            }
            position+=frame.volts[0].len()as u64;progress(position - range.start,range.end - range.start);
        }
        if position!=range.end{return Err(Error::Invalid("Recording export sample count mismatch".into()));}
        if cancel.load(Ordering::Relaxed){return Err(Error::Invalid("已取消全记录导出".into()));}
        writer.flush()?;Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annotation_time_uses_local_wall_clock_and_offset() {
        use chrono::TimeZone;

        let local = chrono::Local.with_ymd_and_hms(2026, 12, 2, 9, 23, 28).single().unwrap();
        let ns = local.timestamp_nanos_opt().unwrap() as u64 + 705_136_600;
        let offset = local.format("%:z");
        assert_eq!(RecordingTime::Measured(ns).label(0.),
            format!("记录时间 2026-12-02 09:23:28.705136\nUTC{offset}"));
        assert_eq!(RecordingTime::Estimated(ns).label(0.),
            format!("记录时间（估算） 2026-12-02 09:23:28.705136\nUTC{offset}"));
        assert_eq!(RecordingTime::Elapsed.label(3600.125), "记录时刻 01:00:00.125");
    }

    #[test]
    fn dasp_recording_checks_shape_codes_and_cancellation_before_advancing() {
        let directory = tempfile::tempdir().unwrap();
        let write_channel = |number: u8, rate: u16, samples: &[i32]| {
            let header = format!("[Setup]\nChannel no={number}\nAD Bit=24\nRange from=-8388608\n\
                Range to=8388607\nVoltage from=-10000\nVoltage to=10000\nSample rate={rate}\n");
            let path = directory.path().join(format!("CH {number}.par"));
            std::fs::write(&path, header).unwrap();
            std::fs::write(path.with_extension("sts"), samples.iter().flat_map(|n| n.to_le_bytes())
                .collect::<Vec<_>>()).unwrap();
            path
        };
        let parameters = write_channel(2, 1024, &[-8388608, 0, 8388607, 8388608]);
        let mut reader = RecordingReader::open(&parameters.with_extension("sts")).unwrap();
        assert_eq!(reader.channels, ["ai1"]);
        assert_eq!(reader.total_samples, 4);
        let cancel = AtomicBool::new(true);
        assert!(reader.read_cancellable(2, &cancel).is_err());
        cancel.store(false, Ordering::Release);
        let frame = reader.read_cancellable(3, &cancel).unwrap().unwrap();
        assert_eq!(frame.volts[0], [-10., 0., 10. - 10. / 8388608.]);
        assert_eq!(frame.metadata["recording_sample_start"], 0);
        assert_eq!(frame.start_unix_ns, 0);
        assert!(reader.read(1).unwrap_err().to_string().contains("ADC"));
        reader.seek_sample(1).unwrap();
        assert_eq!(reader.read(2).unwrap().unwrap().volts[0], [0., 10. - 10. / 8388608.]);
        assert!(export_recording_csv(directory.path(), &parameters, &cancel, &mut |_, _| {}).is_err());
        assert!(std::fs::read_to_string(parameters).unwrap().starts_with("[Setup]"));

        write_channel(3, 1024, &[0, 1, 2]);
        assert!(RecordingReader::open(directory.path()).is_err());
        write_channel(3, 2048, &[0, 1, 2, 3]);
        assert!(RecordingReader::open(directory.path()).is_err());
    }

    #[test]
    fn binary_recording_rolls_segments_without_losing_samples() {
        let first_sample_ns = 1_796_174_608_605_136_600_u64;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("连续记录");
        let mut session = SessionConfig::default(); session.acquisition.sample_rate = 1000.0;
        let mut writer = RecordingWriter::create(&path, session, vec!["ai0".into()], 0.005).unwrap();
        let frame = Frame { sample_rate: 1000.0, channel_names: vec!["ai0".into()],
            volts: vec![(0..13).map(|v| v as f64).collect()], frame_index: 0,
            start_unix_ns: first_sample_ns, metadata: Default::default() };
        writer.write(&frame).unwrap(); writer.finish(None).unwrap();
        let manifest: Value = serde_json::from_reader(File::open(path.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["segments"].as_array().unwrap().len(), 3);
        assert_eq!(manifest["total_samples"], 13);
        assert_eq!(manifest["completed"], true);
        assert_eq!(manifest["first_sample_unix_ns"], first_sample_ns);
        let dataset = load_recording(&path, None).unwrap();
        assert_eq!(dataset.values, frame.volts);
        let manifest_alias = path.join(".").join("manifest.json");
        let opened = load_recording(&manifest_alias, None).unwrap();
        assert_eq!(opened.metadata["recording_source"], json!(manifest_alias.to_string_lossy()));
        assert_eq!(opened.values, frame.volts);
        let bin = path.join("segment_0002.bin");
        let mut permissions = std::fs::metadata(&bin).unwrap().permissions();
        let original_permissions = permissions.clone();
        permissions.set_readonly(true);
        std::fs::set_permissions(&bin, permissions).unwrap();
        let segment = load_recording(&bin, None);
        std::fs::set_permissions(&bin, original_permissions).unwrap();
        let segment = segment.unwrap();
        assert_eq!(segment.values[0], frame.volts[0][5..10]);
        assert_eq!(segment.metadata["recording_source"], json!(bin.to_string_lossy()));
        assert_eq!(segment.metadata["recording_source_sample_start"], 5);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let locked = OpenOptions::new().read(true).share_mode(0).open(&bin).unwrap();
            let error = load_recording(&bin, None).unwrap_err().to_string();
            assert!(error.contains("打开分段") && error.contains("segment_0002.bin"), "{error}");
            drop(locked);
        }
        let middle=load_recording_range(&path,4,11,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert_eq!(middle.values[0],vec![4.,5.,6.,7.,8.,9.,10.]);
        assert_eq!(middle.metadata["recording_sample_start"],4);
        assert_eq!(sample_recording_time(&middle.metadata, middle.sample_rate, 1),
            Some(RecordingTime::Estimated(first_sample_ns + 5_000_000)));
        let mut reader=RecordingReader::open(&path).unwrap();
        reader.seek_sample(9).unwrap();
        let packet = reader.read(2).unwrap().unwrap();
        assert_eq!(packet.volts[0], vec![9.,10.]);
        assert_eq!(packet.start_unix_ns, first_sample_ns + 9_000_000);
        let cancelled = AtomicBool::new(true);
        assert!(reader.seek_sample_cancellable(1, &cancelled).is_err());
        assert_eq!(reader.read(2).unwrap().unwrap().volts[0],vec![11.,12.]);
        reader.seek_sample(2).unwrap();
        assert_eq!(reader.read(2).unwrap().unwrap().volts[0],vec![2.,3.]);
        reader.seek_sample(13).unwrap();
        assert!(reader.read(2).unwrap().is_none());
        assert!(reader.seek_sample(14).is_err());
        let target=root.path().join("whole.csv");
        export_recording_csv(&path,&target,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert_eq!(crate::text::read_numeric_table(&target,1.).unwrap().values,frame.volts);
        std::fs::write(&target,b"keep").unwrap();
        assert!(export_recording_csv(&path,&target,&AtomicBool::new(true),&mut|_,_|{}).is_err());
        assert_eq!(std::fs::read(&target).unwrap(),b"keep");
        let cancel = AtomicBool::new(false);
        assert!(export_recording_csv(&path, &target, &cancel, &mut |_, _| {
            cancel.store(true, Ordering::Relaxed);
        }).is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        cancel.store(false, Ordering::Relaxed);
        assert!(load_recording_range(&path, 4, 11, &cancel, &mut |_, _| {
            cancel.store(true, Ordering::Relaxed);
        }).is_err());

        let mut legacy_manifest = manifest;
        legacy_manifest.as_object_mut().unwrap().remove("first_sample_unix_ns");
        legacy_manifest["start_unix_ns"] = json!(first_sample_ns + 100_000_000);
        std::fs::write(path.join("manifest.json"), serde_json::to_vec(&legacy_manifest).unwrap()).unwrap();
        let legacy = load_recording(&path, None).unwrap();
        assert_eq!(legacy.values, frame.volts);
        assert_eq!(sample_recording_time(&legacy.metadata, legacy.sample_rate, 12),
            Some(RecordingTime::Estimated(first_sample_ns + 112_000_000)));
    }

    #[cfg(windows)]
    #[test]
    fn locked_recording_manifest_does_not_interrupt_writes_across_a_rollover() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("recording");
        let mut session = SessionConfig::default();
        session.acquisition.sample_rate = 1000.;
        let mut writer = RecordingWriter::create(&path, session, vec!["ai0".into()], 0.005).unwrap();
        let frame = |index, values| Frame { sample_rate: 1000., channel_names: vec!["ai0".into()],
            volts: vec![values], frame_index: index, start_unix_ns: 0, metadata: Default::default() };
        writer.write(&frame(0, vec![1., 2., 3.])).unwrap();
        let manifest_path = path.join("manifest.json");
        let lock = || OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&manifest_path).unwrap();
        let locked = lock();
        let error = writer.manifest().unwrap_err();
        assert!(manifest_busy(&error), "{error}");
        println!("Windows manifest replacement with a non-delete-sharing handle: {error}");

        writer.write(&frame(1, vec![4., 5., 6.])).unwrap();
        assert_eq!(writer.total_samples(), 6);
        assert!(writer.checkpoint_blocked_since.is_some());
        assert_eq!(RecordingReader::open(&path).unwrap().total_samples, 3);
        drop(locked);

        writer.last_checkpoint = Instant::now() - MANIFEST_INTERVAL;
        writer.write(&frame(2, vec![7., 8.])).unwrap();
        assert!(writer.checkpoint_blocked_since.is_none());
        assert_eq!(RecordingReader::open(&path).unwrap().total_samples, 8);

        let locked = lock();
        let unlock = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            drop(locked);
        });
        writer.finish(None).unwrap();
        unlock.join().unwrap();
        let manifest: Value = serde_json::from_reader(File::open(manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["completed"], true);
        assert_eq!(manifest["total_samples"], 8);
        assert_eq!(manifest["segments"][0]["samples"], 5);
        assert_eq!(manifest["segments"][1]["samples"], 3);
        assert_eq!(load_recording(&path, None).unwrap().values[0], [1., 2., 3., 4., 5., 6., 7., 8.]);
    }

    #[cfg(windows)]
    #[test]
    fn recording_finish_retries_after_a_locked_manifest() {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("recording");
        let mut session = SessionConfig::default();
        session.acquisition.sample_rate = 1000.0;
        let mut writer = RecordingWriter::create(&path, session, vec!["ai0".into()], 1.).unwrap();
        let frame = Frame { sample_rate: 1000., channel_names: vec!["ai0".into()],
            volts: vec![vec![1., 2., 3.]], frame_index: 0, start_unix_ns: 0, metadata: Default::default() };
        writer.write(&frame).unwrap();
        let manifest_path = path.join("manifest.json");
        let locked = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(&manifest_path).unwrap();

        let error = writer.finish(None).unwrap_err().to_string();
        assert!(error.contains("更新清单失败") && error.contains("manifest.json"), "{error}");
        assert!(writer.write(&frame).is_err());
        drop(locked);
        writer.finish(Some("retry after write failure")).unwrap();
        let manifest: Value = serde_json::from_reader(File::open(manifest_path).unwrap()).unwrap();
        assert_eq!(manifest["completed"], true);
        assert!(manifest["error"].is_null() && manifest["active_segment"].is_null());
        assert_eq!(manifest["segments"].as_array().unwrap().len(), 1);
        assert_eq!(load_recording(&path, None).unwrap().values, frame.volts);
    }

    #[test]
    fn recording_checkpoints_publish_first_frame_intervals_and_rollovers() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("recording");
        let mut session = SessionConfig::default();
        session.acquisition.sample_rate = 1000.;
        let mut writer = RecordingWriter::create(&path, session, vec!["ai0".into()], 0.01).unwrap();
        let frame = Frame { sample_rate: 1000., channel_names: vec!["ai0".into()],
            volts: vec![vec![1., 2., 3.]], frame_index: 0, start_unix_ns: 0, metadata: Default::default() };
        let published_samples = || RecordingReader::open(&path).unwrap().total_samples;

        writer.write(&frame).unwrap();
        assert_eq!(published_samples(), 3);
        writer.last_checkpoint = Instant::now() + MANIFEST_INTERVAL;
        writer.write(&frame).unwrap();
        assert_eq!(published_samples(), 3);
        writer.last_checkpoint = Instant::now() - MANIFEST_INTERVAL;
        writer.write(&frame).unwrap();
        assert_eq!(published_samples(), 9);
        writer.last_checkpoint = Instant::now() + MANIFEST_INTERVAL;
        writer.write(&frame).unwrap();
        assert_eq!(published_samples(), 12);
        writer.last_checkpoint = Instant::now() + MANIFEST_INTERVAL;
        writer.write(&frame).unwrap();
        assert_eq!(published_samples(), 12);
        writer.finish(None).unwrap();
        assert_eq!(published_samples(), 15);
        assert_eq!(load_recording(&path, None).unwrap().values[0], frame.volts[0].repeat(5));
    }
    #[test]
    fn range_beyond_million_is_seeked_without_loading_prefix_and_keeps_calibration() {
        let root=tempfile::tempdir().unwrap();let path=root.path().join("long");
        let mut session=SessionConfig::default();session.acquisition.sample_rate=1000.;
        session.ai_channels[0].sensitivity=2.;session.ai_channels[0].engineering_unit="m/s^2".into();
        let mut writer=RecordingWriter::create(&path,session,vec!["ai0".into()],2000.).unwrap();
        writer.write(&Frame{sample_rate:1000.,channel_names:vec!["ai0".into()],volts:vec![vec![0.,0.]],
            frame_index:0,start_unix_ns:0,metadata:Default::default()}).unwrap();
        writer.finish(None).unwrap();
        let manifest=path.join("manifest.json");
        let mut document:Value=serde_json::from_reader(File::open(&manifest).unwrap()).unwrap();
        let file_path=path.join(document["segments"][0]["path"].as_str().unwrap());
        let mut file=OpenOptions::new().write(true).open(file_path).unwrap();
        file.set_len(1_000_100*8).unwrap();
        file.seek(SeekFrom::Start(1_000_010*8)).unwrap();
        for value in [1f64,2.,3.,4.] {file.write_all(&value.to_le_bytes()).unwrap();}
        file.sync_all().unwrap();drop(file);
        document["total_samples"]=json!(1_000_100);document["segments"][0]["samples"]=json!(1_000_100);
        std::fs::write(&manifest,serde_json::to_vec(&document).unwrap()).unwrap();
        let dataset=load_recording_range(&path,1_000_010,1_000_014,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert_eq!(dataset.values[0],vec![1.,2.,3.,4.]);
        assert_eq!(dataset.units,vec!["V"]);
        let options=vna_core::analysis::AnalysisOptions::for_dataset(&dataset).unwrap();
        assert_eq!(options.calibrations[0].factor,2.);
        let analysis=vna_core::analysis::analyze(&dataset,&options).unwrap();
        assert_eq!(analysis.channels[0].time,vec![2.,4.,6.,8.]);
        assert!((analysis.time_axis[0]-1000.010).abs()<1e-10);
        assert!(load_recording_range(&path,0,1_000_101,&AtomicBool::new(false),&mut|_,_|{}).is_err());
        document["total_samples"]=json!(1_000_099);
        std::fs::write(&manifest,serde_json::to_vec(&document).unwrap()).unwrap();
        assert!(RecordingReader::open(&path).is_err());
    }
    #[test]
    fn dropping_writer_marks_recording_incomplete() {
        let root = tempfile::tempdir().unwrap(); let path = root.path().join("record");
        drop(RecordingWriter::create(&path, SessionConfig::default(), vec!["ai0".into()], 1.0).unwrap());
        let manifest: Value = serde_json::from_reader(File::open(path.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["completed"], false); assert!(manifest["error"].is_string());
    }
    #[test]
    fn text_recording_roundtrips_exact_timestamps_across_rolled_segments() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("record");
        let mut session = SessionConfig::default();
        session.acquisition.sample_rate = 1000.;
        session.acquisition.recording.format = RecordingFormat::Text;
        let mut writer = RecordingWriter::create(&path, session, vec!["ai0".into()], 0.003).unwrap();
        let timestamps: Vec<u64> = (0..7).map(|i| 1_700_000_000_000_000_012 + 1_000_001 * i).collect();
        let frame = Frame {
            sample_rate: 1000., channel_names: vec!["ai0".into()],
            volts: vec![vec![-1., 0.5, 1., 0., 1e100, 1e-100, 1.375]],
            frame_index: 2, start_unix_ns: 0,
            metadata: [("sample_unix_ns".into(), json!(timestamps))].into(),
        };
        writer.write(&frame).unwrap();
        writer.finish(None).unwrap();
        let manifest: Value = serde_json::from_reader(File::open(path.join("manifest.json")).unwrap()).unwrap();
        assert_eq!(manifest["storage_format"], "text");
        assert_eq!(manifest["first_sample_unix_ns"], timestamps[0]);
        assert!(manifest.get("binary_format").is_none());
        assert_eq!(manifest["segments"].as_array().unwrap().len(), 3);
        assert_eq!(manifest["segments"][2]["segment_start_sample"], 6);
        let data = load_recording(&path, None).unwrap();
        assert_eq!(data.values, frame.volts);
        assert_eq!(data.metadata["sample_unix_ns"], json!(timestamps));
        assert_eq!(sample_recording_time(&data.metadata, data.sample_rate, 6),
            Some(RecordingTime::Measured(timestamps[6])));
        let segment = load_recording(&path.join("segment_0002.dat"), None).unwrap();
        assert_eq!(segment.values[0], frame.volts[0][3..6]);
        assert_eq!(segment.metadata["recording_source_sample_start"], 3);
    }
    #[test]
    fn plain_zip_and_gzip_text_ranges_keep_channels_values_and_timestamps() {
        use flate2::{write::GzEncoder,Compression};
        let root=tempfile::tempdir().unwrap();let path=root.path().join("record");
        let mut session=SessionConfig::default();session.acquisition.sample_rate=1000.;
        let writer=RecordingWriter::create(&path,session.clone(),vec!["ai0".into(),"ai1".into()],1.).unwrap();
        drop(writer);
        let mut document:Value=serde_json::from_reader(File::open(path.join("manifest.json")).unwrap()).unwrap();
        document["storage_format"]=json!("text");document["total_samples"]=json!(9);
        document["segments"]=json!([]);document["active_segment"]=Value::Null;document["completed"]=json!(true);
        for segment in 0..3 {
            let start=segment*3;
            let header=json!({"sample_rate":1000.,"channel_names":["ai0","ai1"],"segment_start_sample":start});
            let mut content=format!("# Python VNA continuous DAT\n# header_json={header}\ntime_s\tlocal_time\tunix_ns\tframe_index\tsample_index\tai0\tai1\n");
            for i in start..start+3 {
                content.push_str(&format!("{:.6}\tlocal\t{}\t0\t{i}\t{}\t{}\n",i as f64/1000.,1000000000u64+i*1000000,i as f64,-(i as f64)));
            }
            let name=match segment {
                0=>{
                    std::fs::write(path.join("segment_1.dat"),content).unwrap();"segment_1.dat"
                }
                1=>{
                    let mut zip=zip::ZipWriter::new(File::create(path.join("segment_2.zip")).unwrap());
                    zip.start_file("segment_2.dat",zip::write::FileOptions::default().compression_method(zip::CompressionMethod::Deflated)).unwrap();
                    zip.write_all(content.as_bytes()).unwrap();zip.finish().unwrap();"segment_2.zip"
                }
                _=>{
                    let mut gzip=GzEncoder::new(File::create(path.join("segment_3.dat.gz")).unwrap(),Compression::default());
                    gzip.write_all(content.as_bytes()).unwrap();gzip.finish().unwrap();"segment_3.dat.gz"
                }
            };
            document["segments"].as_array_mut().unwrap().push(json!({"path":name,"samples":3,"storage_format":"text"}));
        }
        std::fs::write(path.join("manifest.json"),serde_json::to_vec(&document).unwrap()).unwrap();
        let dataset=load_recording_range(&path,2,8,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert_eq!(dataset.values[0],vec![2.,3.,4.,5.,6.,7.]);
        assert_eq!(dataset.values[1],vec![-2.,-3.,-4.,-5.,-6.,-7.]);
        assert_eq!(dataset.metadata["sample_unix_ns"][0],1002000000u64);
        assert_eq!(dataset.metadata["sample_unix_ns"][5],1007000000u64);
        let target=root.path().join("full.csv");
        export_recording_csv(&path,&target,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert_eq!(crate::text::read_numeric_table(&target,1.).unwrap().values[0],(0..9).map(|i|i as f64).collect::<Vec<_>>());
        // A checksum failure must preserve an existing destination.
        let corrupt=path.join("segment_2.zip");
        let mut file=OpenOptions::new().read(true).write(true).open(&corrupt).unwrap();
        let archive=zip::ZipArchive::new(file.try_clone().unwrap()).unwrap();
        let mut archive=archive;
        let offset=archive.by_index(0).unwrap().data_start();
        file.seek(SeekFrom::Start(offset+2)).unwrap();file.write_all(&[0xff;8]).unwrap();drop(file);
        std::fs::write(&target,b"previous").unwrap();
        assert!(export_recording_csv(&path,&target,&AtomicBool::new(false),&mut|_,_|{}).is_err());
        assert_eq!(std::fs::read(target).unwrap(),b"previous");
    }
}
