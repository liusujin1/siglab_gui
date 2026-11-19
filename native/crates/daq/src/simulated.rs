use crate::Backend;
use std::{f64::consts::PI, path::Path, sync::atomic::{AtomicBool, Ordering}, time::{Duration, Instant}};
use vna_core::{ChannelConfig, Dataset, Error, Frame, Result, SessionConfig};
use vna_formats::recording::{unix_ns, RecordingReader};

pub struct Simulated {
    session: SessionConfig,
    sample: u64,
    frame_index: u64,
    started_ns: u64,
    next: Instant,
    running: bool,
    random: u32,
    excitation: Option<(Vec<f64>, usize)>,
}
impl Simulated {
    pub fn new() -> Self {
        Self { session: SessionConfig::default(), sample: 0, frame_index: 0, started_ns: 0,
            next: Instant::now(), running: false, random: 0x12345678, excitation: None }
    }
}
impl Default for Simulated { fn default() -> Self { Self::new() } }
impl Backend for Simulated {
    fn configure(&mut self, session: &SessionConfig, _: Option<&str>) -> Result<f64> {
        session.validate()?;
        let config = &session.acquisition;
        let excitation = if config.excitation.enabled {
            let waveform = vna_core::excitation::generate(&config.excitation, config.sample_rate, config.frame_size)?;
            let reference = session.ai_channels.iter().filter(|channel| channel.enabled)
                .position(|channel| channel.name == config.reference_channel)
                .ok_or_else(|| Error::Invalid("模拟激励需要一个已启用的参考通道".into()))?;
            Some((waveform, reference))
        } else { None };
        self.session = session.clone();
        self.excitation = excitation;
        Ok(config.sample_rate)
    }
    fn start(&mut self) -> Result<()> {
        self.sample = 0; self.frame_index = 0; self.started_ns = unix_ns();
        self.next = Instant::now(); self.running = true; Ok(())
    }
    fn read(&mut self, stop: &AtomicBool) -> Result<Option<Frame>> {
        if !self.running || stop.load(Ordering::Acquire) { return Ok(None); }
        while Instant::now() < self.next {
            if stop.load(Ordering::Acquire) { return Ok(None); }
            std::thread::sleep(Duration::from_millis(2));
        }
        let fs = self.session.acquisition.sample_rate;
        let count = ((fs * 0.025).round() as usize).clamp(1, self.session.acquisition.frame_size);
        let channels: Vec<_> = self.session.ai_channels.iter().filter(|c| c.enabled).collect();
        let mut volts = vec![vec![0.0; count]; channels.len()];
        for i in 0..count {
            let t = (self.sample + i as u64) as f64 / fs;
            for (channel, values) in volts.iter_mut().enumerate() {
                self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (self.random as f64 / u32::MAX as f64 - 0.5) * 0.025;
                let f = 48.0 * (1.0 + channel as f64 * 0.45);
                values[i] = if let Some((waveform, reference)) = &self.excitation {
                    let offset = (self.sample + i as u64) % waveform.len() as u64;
                    if channel == *reference {
                        waveform[offset as usize]
                    } else {
                        let distance = channel.abs_diff(*reference);
                        let delay = (distance * 8) % waveform.len();
                        let source = (offset as usize + waveform.len() - delay) % waveform.len();
                        (waveform[source] * 0.9f64.powi(distance as i32) + noise).clamp(-10., 10.)
                    }
                } else {
                    (1.0 - channel as f64 * 0.12) *
                        ((2.0 * PI * f * t + channel as f64 * 0.65).sin()
                            + 0.18 * (4.0 * PI * f * t).sin() + noise)
                };
            }
        }
        let mut frame = Frame { sample_rate: fs, channel_names: channels.iter().map(|c| c.name.clone()).collect(),
            volts, frame_index: self.frame_index,
            start_unix_ns: self.started_ns + (self.sample as f64 * 1e9 / fs) as u64,
            metadata: [("simulated".into(), serde_json::json!(true)),
                ("sample_start_index".into(),serde_json::json!(self.sample)),
                ("channel_full_scales".into(),serde_json::json!(channels.iter().map(|c|(c.name.clone(),c.full_scale))
                    .collect::<std::collections::BTreeMap<_,_>>())),
                ("channel_hardware_ranges".into(),serde_json::json!(channels.iter().map(|c|(c.name.clone(),[-10.,10.]))
                    .collect::<std::collections::BTreeMap<_,_>>())),
                ("stream_continuity_verified".into(), serde_json::json!(false))].into_iter().collect() };
        if self.excitation.is_some() {
            frame.metadata.insert("simulated_excitation".into(), serde_json::json!(self.session.acquisition.excitation));
        }
        self.sample += count as u64; self.frame_index += 1;
        self.next += Duration::from_secs_f64(count as f64 / fs);
        Ok(Some(frame))
    }
    fn stop(&mut self) -> Result<()> { self.running = false; Ok(()) }
}

pub struct Replay {
    dataset: Option<Dataset>,
    recording: Option<RecordingReader>,
    position: usize,
    next: Instant,
    running: bool,
    complete: bool,
}
impl Replay {
    pub fn open(path: &str) -> Result<Self> {
        let path = Path::new(path);
        let recording = vna_formats::recording::is_recording_source(path)?;
        Ok(Self { dataset: if recording { None } else { Some(vna_formats::load_dataset(path, 1000.0)?) },
            recording: if recording { Some(RecordingReader::open(path)?) } else { None },
            position: 0, next: Instant::now(), running: false,complete:false })
    }
}
impl Backend for Replay {
    fn configure(&mut self, session: &SessionConfig, _: Option<&str>) -> Result<f64> {
        session.validate()?;
        Ok(self.dataset.as_ref().map_or_else(|| self.recording.as_ref().unwrap().sample_rate, |d| d.sample_rate))
    }
    fn replay_channels(&self) -> Option<Vec<ChannelConfig>> {
        if let Some(recording) = &self.recording {
            return Some(recording.channels.iter().map(|name| {
                recording.session.ai_channels.iter().find(|channel| &channel.name == name).cloned()
                    .unwrap_or_else(|| ChannelConfig { name: name.clone(), physical_name: name.clone(), ..Default::default() })
            }).collect());
        }
        let dataset = self.dataset.as_ref()?;
        let calibrations = vna_core::analysis::AnalysisOptions::for_dataset(dataset).ok()
            .map(|options| options.calibrations).unwrap_or_default();
        let recorded: Vec<vna_formats::legacy_vna::RecordedChannelSettings> = dataset.metadata
            .get("legacy_recorded_channel_settings").and_then(|value| serde_json::from_value(value.clone()).ok())
            .unwrap_or_default();
        Some(dataset.channel_names.iter().enumerate().map(|(index, name)| {
            let calibration = calibrations.get(index);
            let mut channel = ChannelConfig {
                name: name.clone(), physical_name: name.clone(),
                engineering_unit: calibration.map(|value| value.unit.clone())
                    .or_else(|| dataset.units.get(index).cloned()).unwrap_or_else(|| "V".into()),
                sensitivity: calibration.map_or(1., |value| value.factor),
                ..Default::default()
            };
            if let Some(settings) = recorded.get(index) {
                channel.dc_removal_enabled = settings.dc_removal_enabled;
                channel.dc_removal_cutoff_hz = settings.dc_removal_cutoff_hz;
                channel.dc_removal_configured = settings.dc_removal_configured;
            }
            channel
        }).collect())
    }
    fn start(&mut self) -> Result<()> {
        self.position=0;self.complete=false;
        if let Some(recording)=&mut self.recording{recording.seek_sample(0)?;}
        self.running = true; self.next = Instant::now(); Ok(())
    }
    fn read(&mut self, stop: &AtomicBool) -> Result<Option<Frame>> {
        while Instant::now() < self.next {
            if stop.load(Ordering::Acquire) { return Ok(None); }
            std::thread::sleep(Duration::from_millis(2));
        }
        if !self.running || stop.load(Ordering::Acquire) { return Ok(None); }
        let frame = if let Some(recording) = &mut self.recording {
            let count = (recording.sample_rate * 0.025).round().clamp(1., 8192.) as usize;
            let mut frame = match recording.read_cancellable(count, stop) {
                // The host has already received a stop while this read was pending.
                Err(_) if stop.load(Ordering::Acquire) => return Ok(None),
                result => result?,
            };
            if let Some(frame)=&mut frame{
                if let Some(start)=frame.metadata.get("recording_sample_start").cloned(){frame.metadata.insert("sample_start_index".into(),start);}
            }
            frame
        } else if let Some(dataset) = &self.dataset {
            let n = dataset.values.first().ok_or_else(|| Error::Invalid("Empty replay dataset".into()))?.len();
            if self.position >= n { self.complete=true;return Ok(None); }
            let count = ((dataset.sample_rate * 0.025).round().max(2.0) as usize).min(n - self.position);
            let mut frame=dataset.packet(self.position as u64,self.position,count)?;
            frame.metadata.entry("sample_start_index".into()).or_insert_with(||serde_json::json!(self.position));
            self.position += count; Some(frame)
        } else { None };
        if let Some(frame) = &frame { self.next += Duration::from_secs_f64(frame.volts[0].len() as f64 / frame.sample_rate); }
        else{self.complete=true;}
        Ok(frame)
    }
    fn stop(&mut self) -> Result<()> { self.running = false; Ok(()) }
    fn is_complete(&self)->bool{self.complete}
}
