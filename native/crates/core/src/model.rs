use crate::{Error, Result};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ChannelConfig {
    pub name: String,
    pub physical_name: String,
    pub label: String,
    pub enabled: bool,
    pub coupling: String,
    pub offset: f64,
    pub iepe_enabled: bool,
    pub iepe_current_ma: f64,
    pub sensitivity: f64,
    pub engineering_unit: String,
    pub per_eu_mode: String,
    pub db_reference: f64,
    pub full_scale: f64,
    pub min_value: f64,
    pub max_value: f64,
    pub is_reference: bool,
    pub dc_removal_enabled: bool,
    pub dc_removal_cutoff_hz: f64,
    pub dc_removal_configured: bool,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            name: "ai0".into(), physical_name: "Dev1/ai0".into(), label: String::new(),
            enabled: true, coupling: "ac".into(), offset: 0.0, iepe_enabled: false,
            iepe_current_ma: 2.1, sensitivity: 1.0, engineering_unit: "V".into(),
            per_eu_mode: "/Volt".into(), db_reference: 1.0, full_scale: 10.0,
            min_value: -10.0, max_value: 10.0, is_reference: false,
            dc_removal_enabled: false, dc_removal_cutoff_hz: 0.7, dc_removal_configured: false,
        }
    }
}

impl ChannelConfig {
    pub fn threshold_full_scale(value: f64) -> Option<f64> {
        if value == -1.0 {
            Some(10.0)
        } else {
            (value.is_finite() && value > 0.0).then_some(value)
        }
    }

    pub fn display_name(&self) -> &str {
        let label = self.label.trim();
        if label.is_empty() { &self.name } else { label }
    }

    pub fn eu_per_volt(&self) -> f64 {
        let multiplier = match self.per_eu_mode.to_ascii_lowercase().as_str() {
            "" | "off" | "none" => return 1.0,
            "/mv" | "/millivolt" => 1000.0,
            "/uv" | "/microvolt" => 1e6,
            "/kv" | "/kilovolt" => 0.001,
            _ => 1.0,
        };
        self.sensitivity * multiplier
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct TriggerConfig {
    pub enabled: bool,
    pub mode: String,
    pub source: String,
    pub level: f64,
    pub level_percent: Option<f64>,
    pub slope: String,
    pub pretrigger_samples: i64,
    pub timeout_seconds: f64,
}
impl Default for TriggerConfig {
    fn default() -> Self {
        Self { enabled: false, mode: "Off (Free Run)".into(), source: "immediate".into(),
            level: 0.0, level_percent: None, slope: "rising".into(),
            pretrigger_samples: 0, timeout_seconds: 5.0 }
    }
}
impl TriggerConfig {
    pub fn delay_samples(&self, frame_size: usize) -> i64 {
        crate::trigger::round_even(self.pretrigger_samples as f64 * frame_size as f64 / 100.) as i64
    }
    pub fn pretrigger_count(&self, frame_size: usize) -> usize {
        self.delay_samples(frame_size).min(0).unsigned_abs() as usize
    }
    pub fn validate(&self, frame_size: usize) -> Result<()> {
        let mode=crate::trigger::Mode::parse(self)?;
        let delay=self.delay_samples(frame_size);
        if !self.level.is_finite() || !self.timeout_seconds.is_finite() || self.timeout_seconds<=0.
            || self.timeout_seconds>86400. || !(-99..=100).contains(&self.pretrigger_samples)
            || delay<=-(frame_size as i64) || delay>frame_size as i64
            || (mode!=crate::trigger::Mode::Free && self.level.abs()<=0.)
            || self.level_percent.map_or(false,|v|!v.is_finite() || v<=0. || v>100.) {
            return Err(Error::Invalid("软件触发要求正阈值、正超时及 (-100%, 100%] 的 Delay".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AveragingConfig {
    pub mode: String,
    pub count: usize,
    pub exponential_alpha: f64,
    pub peak_hold: bool,
}
impl Default for AveragingConfig {
    fn default() -> Self {
        Self { mode: "linear".into(), count: 20, exponential_alpha: 0.2, peak_hold: false }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModalConfig {
    pub enabled: bool,
    pub force_window_enabled: bool,
    pub force_window_fraction: f64,
    pub exponential_window_enabled: bool,
    pub exponential_decay_fraction: f64,
    pub reject_double_hit: bool,
    pub double_hit_threshold: f64,
    pub double_hit_delay_fraction: f64,
    pub reject_overload: bool,
    pub smart_hit_enabled: bool,
    pub smart_hit_auto_range_enabled: bool,
    pub smart_hit_initial_trigger_v: f64,
    pub smart_hit_tolerance: f64,
    pub smart_hit_min_hz: f64,
    pub smart_hit_max_hz: f64,
    pub smart_hit_response_channels: Option<Vec<String>>,
    pub smart_hit_force_limits: bool,
    pub smart_hit_force_min: f64,
    pub smart_hit_force_max: f64,
}
impl Default for ModalConfig {
    fn default() -> Self {
        Self { enabled: false, force_window_enabled: false, force_window_fraction: 0.2,
            exponential_window_enabled: false, exponential_decay_fraction: 0.1,
            reject_double_hit: false, double_hit_threshold: 0.5, double_hit_delay_fraction: 0.2,
            reject_overload: false, smart_hit_enabled: true, smart_hit_auto_range_enabled: true,
            smart_hit_initial_trigger_v: 0.01, smart_hit_tolerance: 0.25,
            smart_hit_min_hz: 0.0, smart_hit_max_hz: 0.0, smart_hit_response_channels: None,
            smart_hit_force_limits: false, smart_hit_force_min: 0.0, smart_hit_force_max: 1000.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ExcitationConfig {
    pub enabled: bool,
    pub mode: String,
    pub amplitude: f64,
    pub offset: f64,
    pub random_seed: u64,
    pub chirp_start_hz: f64,
    pub chirp_stop_hz: f64,
    pub tone_hz: f64,
}
impl Default for ExcitationConfig {
    fn default() -> Self {
        Self { enabled: false, mode: "external".into(), amplitude: 1.0, offset: 0.0,
            random_seed: 1234, chirp_start_hz: 10.0, chirp_stop_hz: 2000.0, tone_hz: 100.0 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AcquisitionConfig {
    pub sample_rate: f64,
    pub frame_size: usize,
    pub bandwidth_hz: f64,
    pub anti_alias_filters_enabled: bool,
    pub processing_window: String,
    pub zero_padding: bool,
    pub overlap_percent: u32,
    pub buffer_frames: usize,
    pub display_channels: usize,
    pub overlay_enabled: bool,
    pub reference_channel: String,
    pub response_channels: Vec<String>,
    pub trigger: TriggerConfig,
    pub averaging: AveragingConfig,
    pub excitation: ExcitationConfig,
    pub modal: ModalConfig,
    pub recording: RecordingConfig,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RecordingFormat {
    #[default]
    Binary,
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct RecordingConfig {
    pub format: RecordingFormat,
    pub segment_seconds: f64,
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self { format: RecordingFormat::Binary, segment_seconds: 600. }
    }
}

impl Default for AcquisitionConfig {
    fn default() -> Self {
        Self { sample_rate: 2560.0, frame_size: 4096, bandwidth_hz: 1000.0,
            anti_alias_filters_enabled: true, processing_window: "boxcar".into(), zero_padding: false,
            overlap_percent: 0, buffer_frames: 8, display_channels: 4, overlay_enabled: false,
            reference_channel: "ai0".into(), response_channels: vec!["ai1".into(), "ai2".into(), "ai3".into()],
            trigger: TriggerConfig::default(), averaging: AveragingConfig::default(),
            excitation: ExcitationConfig::default(), modal: ModalConfig::default(), recording: RecordingConfig::default() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SessionConfig {
    pub title: String,
    pub notes: String,
    pub ai_channels: Vec<ChannelConfig>,
    pub ao_channel: Option<String>,
    pub acquisition: AcquisitionConfig,
}
impl Default for SessionConfig {
    fn default() -> Self {
        Self { title: "Untitled Session".into(), notes: String::new(), ai_channels: (0..4)
            .map(|i| ChannelConfig { name: format!("ai{i}"), physical_name: format!("Dev1/ai{i}"),
                label: format!("CH {}", i + 1), is_reference: i == 0, ..ChannelConfig::default() }).collect(),
            ao_channel: None, acquisition: AcquisitionConfig::default() }
    }
}
impl SessionConfig {
    pub fn validate(&self) -> Result<()> {
        let acq = &self.acquisition;
        if !acq.sample_rate.is_finite() || acq.sample_rate <= 0.0 || acq.sample_rate > 1e7 {
            return Err(Error::Invalid("Invalid sample rate".into()));
        }
        if !(2..=1_048_576).contains(&acq.frame_size) || acq.overlap_percent > 100 {
            return Err(Error::Invalid("Invalid frame size or overlap".into()));
        }
        if crate::dsp::acquisition_window_index(&acq.processing_window).is_none() {
            return Err(Error::Invalid(format!("未知采集窗函数：{}", acq.processing_window)));
        }
        if !(0.1..=86400.).contains(&acq.recording.segment_seconds) {
            return Err(Error::Invalid("记录分段时长必须在 0.1 到 86400 秒之间".into()));
        }
        if self.ai_channels.is_empty() || self.ai_channels.len() > 256
            || !self.ai_channels.iter().any(|c| c.enabled)
            || self.ai_channels.iter().filter(|c|c.enabled).count().saturating_mul(acq.frame_size)>8_000_000 {
            return Err(Error::Invalid("No enabled channels, or channel count exceeds 256".into()));
        }
        let mut names = std::collections::HashSet::new();
        for channel in &self.ai_channels {
            if channel.name.is_empty() || !names.insert(&channel.name) {
                return Err(Error::Invalid("Channel names must be nonempty and unique".into()));
            }
            if !channel.sensitivity.is_finite() || !channel.offset.is_finite()
                || !channel.full_scale.is_finite() || !channel.eu_per_volt().is_finite() {
                return Err(Error::Invalid("Invalid channel calibration".into()));
            }
        }
        acq.trigger.validate(acq.frame_size)?;
        if crate::trigger::Mode::parse(&acq.trigger)?!=crate::trigger::Mode::Free {
            let source=acq.trigger.source.rsplit('/').next().unwrap_or("");
            if !self.ai_channels.iter().any(|c|c.enabled && c.name.rsplit('/').next()==Some(source)) {
                return Err(Error::Invalid("软件触发源必须是已启用的采集通道".into()));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Frame {
    pub sample_rate: f64,
    pub channel_names: Vec<String>,
    /// Channel-major volts. Host packets carry raw volts; a processed capture
    /// records any voltage-domain correction in metadata. DSP handles engineering units.
    pub volts: Vec<Vec<f64>>,
    pub frame_index: u64,
    pub start_unix_ns: u64,
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_json::Value>,
}
impl Frame {
    pub fn validate(&self) -> Result<usize> {
        let n = self.volts.first().map_or(0, Vec::len);
        if n == 0 || self.volts.len() != self.channel_names.len()
            || self.volts.len() > 256 || n > 1_048_576
            || n.checked_mul(self.volts.len()).map_or(true, |total|total > 8_000_000)
            || !self.sample_rate.is_finite() || self.sample_rate <= 0.0
            || self.volts.iter().any(|row| row.len() != n || row.iter().any(|v| !v.is_finite())) {
            return Err(Error::Invalid("Malformed/nonfinite acquisition frame".into()));
        }
        Ok(n)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Measurement {
    pub sample_rate: f64,
    pub channel_names: Vec<String>,
    pub time_data: Vec<Vec<f64>>,
    pub frequencies: Vec<f64>,
    pub fft: Vec<Vec<Complex64>>,
    pub autospectrum: Vec<Vec<f64>>,
    pub psd: Vec<Vec<f64>>,
    pub cross_spectrum: Vec<Vec<Complex64>>,
    pub frf: Vec<Vec<Complex64>>,
    pub coherence: Vec<Vec<f64>>,
    pub average_count: usize,
    pub frame_index: u64,
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dataset {
    pub title: String,
    pub sample_rate: f64,
    pub channel_names: Vec<String>,
    pub values: Vec<Vec<f64>>,
    #[serde(default)]
    pub units: Vec<String>,
    #[serde(default)]
    pub metadata: BTreeMap<String, serde_json::Value>,
}
impl Dataset {
    pub fn time_origin_seconds(&self) -> f64 {
        self.metadata.get("time_origin_seconds").and_then(serde_json::Value::as_f64)
            .unwrap_or_else(|| {
                self.metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64)
                    .map_or(0., |index| index as f64 / self.sample_rate)
            })
    }

    pub fn frame(&self, index: u64, start: usize, count: usize) -> Result<Frame> {
        if count<2{return Err(Error::Invalid("Analysis frames require at least two samples".into()));}
        self.packet(index,start,count)
    }
    pub fn packet(&self,index:u64,start:usize,count:usize)->Result<Frame>{
        let total=self.values.first().map_or(0,Vec::len);
        let end=start.checked_add(count).ok_or_else(||Error::Invalid("Dataset range overflow".into()))?;
        if count==0 || count>1_048_576 || count.saturating_mul(self.channel_names.len())>8_000_000
            || !self.sample_rate.is_finite() || self.sample_rate<=0.
            || self.values.is_empty() || self.values.len() != self.channel_names.len() || end>total
            || self.values.iter().any(|v|v.len()!=total) {
            return Err(Error::Invalid("Dataset does not contain the requested frame".into()));
        }
        let mut metadata=BTreeMap::new();
        for (key,value) in &self.metadata{
            if key=="sample_unix_ns"{
                let times=value.as_array().filter(|v|v.len()==total).ok_or_else(||Error::Invalid("Dataset timestamp count differs from raw samples".into()))?;
                metadata.insert(key.clone(),serde_json::json!(times[start..end]));
            }else{metadata.insert(key.clone(),value.clone());}
        }
        let mut start_unix_ns=if let Some(times)=metadata.get("sample_unix_ns").and_then(serde_json::Value::as_array){
            times[0].as_u64().unwrap_or(0)
        }else{
            let origin=self.metadata.get("frame_start_unix_ns").and_then(serde_json::Value::as_u64).unwrap_or(0);
            if origin==0{0}else{origin.saturating_add(crate::trigger::round_even(start as f64*1e9/self.sample_rate)as u64)}
        };
        if !self.sample_rate.is_finite()||self.sample_rate<=0.{start_unix_ns=0;}
        if start_unix_ns>0{metadata.insert("frame_start_unix_ns".into(),serde_json::json!(start_unix_ns));}
        else{metadata.remove("frame_start_unix_ns");}
        let sample_origin=self.metadata.get("sample_start_index").or_else(||self.metadata.get("recording_sample_start"))
            .and_then(serde_json::Value::as_u64);
        if let Some(origin)=sample_origin{
            let absolute=origin.checked_add(start as u64).ok_or_else(||Error::Invalid("Dataset sample index overflow".into()))?;
            metadata.insert("sample_start_index".into(),serde_json::json!(absolute));
        }
        if let Some(origin)=self.metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64){
            metadata.insert("recording_sample_start".into(),serde_json::json!(origin.checked_add(start as u64)
                .ok_or_else(||Error::Invalid("Recording sample index overflow".into()))?));
            metadata.insert("recording_sample_count".into(),serde_json::json!(count));
        }
        if let Some(origin)=self.metadata.get("time_origin_seconds").and_then(serde_json::Value::as_f64){
            metadata.insert("time_origin_seconds".into(),serde_json::json!(origin+start as f64/self.sample_rate));
        }
        let frame = Frame { sample_rate: self.sample_rate, channel_names: self.channel_names.clone(),
            volts: self.values.iter().map(|v| v[start..end].to_vec()).collect(),
            frame_index: index, start_unix_ns, metadata };
        frame.validate()?;
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_defaults_round_trip_and_preserve_units() {
        let mut s = SessionConfig::default();
        s.ai_channels[0].per_eu_mode = "/mV".into();
        s.ai_channels[0].sensitivity = 2.0;
        assert_eq!(s.ai_channels[0].eu_per_volt(), 2000.0);
        let decoded: SessionConfig = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s, decoded);
        decoded.validate().unwrap();
    }
    #[test]
    fn invalid_session_is_rejected_before_driver_access() {
        let mut s = SessionConfig::default();
        s.acquisition.sample_rate = f64::NAN;
        assert!(s.validate().is_err());
        s.acquisition.sample_rate = 1000.0;
        s.ai_channels[1].name = "ai0".into();
        assert!(s.validate().is_err());
    }
    #[test]
    fn dataset_packets_slice_timestamp_provenance_without_dropping_a_single_sample_tail(){
        let mut dataset=Dataset{title:"record".into(),sample_rate:1000.,channel_names:vec!["ai0".into()],
            values:vec![vec![0.,1.,2.,3.,4.]],units:vec!["V".into()],metadata:[
                ("sample_unix_ns".into(),serde_json::json!([100,200,null,400,500])),
                ("recording_sample_start".into(),serde_json::json!(1000)),("time_origin_seconds".into(),serde_json::json!(1.))
            ].into_iter().collect()};
        let packet=dataset.packet(0,4,1).unwrap();assert_eq!(packet.volts[0],vec![4.]);
        assert_eq!(packet.metadata["sample_unix_ns"],serde_json::json!([500]));assert_eq!(packet.start_unix_ns,500);
        assert_eq!(packet.metadata["sample_start_index"],1004);assert_eq!(packet.metadata["recording_sample_count"],1);
        assert_eq!(packet.metadata["time_origin_seconds"],1.004);
        let missing=dataset.packet(0,2,1).unwrap();assert_eq!(missing.start_unix_ns,0);
        assert!(!missing.metadata.contains_key("frame_start_unix_ns"));assert!(dataset.frame(0,4,1).is_err());
        dataset.values.push(vec![0.;6]);dataset.channel_names.push("ai1".into());
        assert!(dataset.frame(0,0,5).is_err());
    }
}
