use crate::{Error, Frame, Result, TriggerConfig};
use serde::{Deserialize, Serialize};
use std::{collections::VecDeque, time::{Duration, Instant}};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode { Free, Every, First, Manual, FirstManual }
impl Mode {
    pub fn parse(config: &TriggerConfig) -> Result<Self> {
        if !config.enabled || config.mode.trim().to_lowercase().starts_with("off") { return Ok(Self::Free); }
        match config.mode.trim().to_lowercase().as_str() {
            "every frame" => Ok(Self::Every), "first frame" | "1st frame" => Ok(Self::First),
            "manual arm" => Ok(Self::Manual), "1st-manual arm" => Ok(Self::FirstManual),
            _ => Err(Error::Invalid("不支持的软件触发模式".into())),
        }
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub state: String,
    pub source: String,
    pub level_v: f64,
    pub delay_samples: i64,
    pub frames: u64,
    pub timeouts: u64,
    pub can_arm: bool,
}
struct Capture { begin: u64, event: Option<u64>, delay: i64 }

/// Streaming absolute-window trigger, with optional raw prehistory for overload checks.
pub struct TriggerBuffer {
    config: TriggerConfig,
    mode: Mode,
    channels: usize,
    frame_size: usize,
    reference: usize,
    data: Vec<VecDeque<f64>>,
    raw: Option<Vec<VecDeque<f64>>>,
    times:VecDeque<Option<u64>>,
    explicit_times:bool,
    names: Option<Vec<String>>,
    start: u64,
    received: u64,
    scan: u64,
    previous_inside: bool,
    previous_value: Option<f64>,
    capture: Option<Capture>,
    next_index: u64,
    rate: Option<f64>,
    delay: i64,
    pretrigger: usize,
    hop: usize,
    armed: bool,
    wait_started: Instant,
    timeouts: u64,
    origin: u64,
}
impl TriggerBuffer {
    pub fn new(config: TriggerConfig, channels: usize, frame_size: usize, reference: usize) -> Result<Self> {
        config.validate(frame_size)?;
        let mode = Mode::parse(&config)?;
        let delay = config.delay_samples(frame_size);
        let pretrigger = delay.min(0).unsigned_abs() as usize;
        if channels == 0 || channels > 256 || reference >= channels || !(2..=1_048_576).contains(&frame_size) {
            return Err(Error::Invalid("Invalid trigger buffer configuration".into()));
        }
        let armed = !matches!(mode, Mode::Manual | Mode::FirstManual);
        Ok(Self { config, mode, channels, frame_size, reference, data: vec![VecDeque::new(); channels],raw:None,times:VecDeque::new(),explicit_times:false,
            names: None, start: 0, received: 0, scan: 0, previous_inside: false, previous_value:None,capture: None,
            next_index: 0, rate: None, delay, pretrigger, hop: frame_size, armed,
            wait_started: Instant::now(), timeouts: 0, origin: 0 })
    }
    pub fn set_overlap(&mut self, percent: u32) -> Result<()> {
        if percent > 100 {
            return Err(Error::Invalid("重叠比例必须在 0～100% 之间".into()));
        }
        self.hop = if percent == 100 {
            // The SigLab Max Overlap setting advances by one eighth of a frame.
            (self.frame_size / 8).max(1)
        } else {
            (round_even(self.frame_size as f64 * f64::from(100 - percent) / 100.) as usize).max(1)
        };
        Ok(())
    }
    pub fn set_level(&mut self, level: f64) -> Result<()> {
        if !level.is_finite() || level.abs() <= 0. { return Err(Error::Invalid("触发绝对阈值必须大于 0 V".into())); }
        self.config.level = level.abs();
        self.previous_inside=self.previous_value.map_or(false,|v|v.abs()<self.config.level);
        self.wait_started = Instant::now();
        Ok(())
    }
    pub fn arm(&mut self) -> Result<()> {
        if !matches!(self.mode, Mode::Manual | Mode::FirstManual) || self.capture.is_some()
            || (self.mode == Mode::FirstManual && self.next_index > 0) {
            return Err(Error::Invalid("当前触发模式或状态不需要手动 Arm".into()));
        }
        self.armed = true;
        self.wait_started = Instant::now();
        Ok(())
    }
    fn free(&self) -> bool {
        self.mode == Mode::Free || (matches!(self.mode, Mode::First | Mode::FirstManual) && self.next_index > 0)
    }
    pub fn poll_timeout(&mut self, now: Instant) -> bool {
        if self.armed && !self.free() && self.capture.is_none()
            && now.saturating_duration_since(self.wait_started) >= Duration::from_secs_f64(self.config.timeout_seconds) {
            self.timeouts += 1;
            self.wait_started = now;
            return true;
        }
        false
    }
    pub fn report(&self) -> Report {
        Report { state: if self.free() { "free_run" } else if !self.armed { "disarmed" }
            else if self.capture.is_some() { "capturing" } else { "waiting" }.into(),
            source: self.names.as_ref().and_then(|v| v.get(self.reference)).cloned().unwrap_or_else(|| self.config.source.clone()),
            level_v: self.config.level.abs(), delay_samples: self.delay, frames: self.next_index, timeouts: self.timeouts,
            can_arm: matches!(self.mode, Mode::Manual | Mode::FirstManual) && !self.armed && self.capture.is_none()
                && !(self.mode == Mode::FirstManual && self.next_index > 0) }
    }
    fn discard_before(&mut self, before: u64) {
        let count = before.saturating_sub(self.start).min(self.data[0].len() as u64) as usize;
        for row in &mut self.data { row.drain(..count); }
        if let Some(raw) = &mut self.raw {
            for row in raw { row.drain(..count); }
        }
        self.times.drain(..count);
        self.start += count as u64;
    }
    pub fn feed(&mut self, input: &Frame) -> Result<Vec<Frame>> {
        let mut result=vec![];
        self.feed_with(input,|frame,_|{result.push(frame);Ok(())})?;
        Ok(result)
    }
    pub fn feed_with(&mut self,input:&Frame,mut on_frame:impl FnMut(Frame,&mut Self)->Result<()>)->Result<()>{
        self.feed_with_raw(input, None, |frame, _, trigger| on_frame(frame, trigger))
    }
    pub fn feed_with_raw(&mut self, input: &Frame, raw: Option<&[Vec<f64>]>,
        mut on_frame: impl FnMut(Frame, Option<Vec<Vec<f64>>>, &mut Self) -> Result<()>) -> Result<()> {
        self.feed_until(input, raw, |frame, raw, trigger| {
            on_frame(frame, raw, trigger)?;
            Ok(std::ops::ControlFlow::Continue(()))
        })
    }

    pub fn feed_until(&mut self, input: &Frame, raw: Option<&[Vec<f64>]>,
        mut on_frame: impl FnMut(Frame, Option<Vec<Vec<f64>>>, &mut Self) -> Result<std::ops::ControlFlow<()>>) -> Result<()> {
        let n = input.validate()?;
        if input.volts.len() != self.channels || self.rate.map_or(false, |rate| rate != input.sample_rate)
            || self.names.as_ref().map_or(false, |names| *names != input.channel_names)
            || (self.received != 0 && raw.is_some() != self.raw.is_some())
            || raw.is_some_and(|rows| rows.len() != self.channels || rows.iter().any(|row| row.len() != n)) {
            return Err(Error::Invalid("Trigger stream changed channel order/shape/rate".into()));
        }
        if raw.is_some() && self.raw.is_none() { self.raw = Some(vec![VecDeque::new(); self.channels]); }
        let packet_start = self.received;
        let explicit_times=match input.metadata.get("sample_unix_ns"){
            Some(value)=>{
                let values=value.as_array().filter(|v|v.len()==n).ok_or_else(||Error::Invalid("触发数据包的逐样本时间戳长度无效".into()))?;
                if values.iter().any(|v|!v.is_null()&&v.as_u64().is_none()){return Err(Error::Invalid("触发时间戳必须为纳秒整数或空值".into()));}
                self.explicit_times=true;Some(values)
            }
            None=>None,
        };
        if let Some(index) = input.metadata.get("sample_start_index").and_then(serde_json::Value::as_u64) {
            if self.names.is_none() { self.origin = index; }
            if self.origin.checked_add(packet_start) != Some(index) {
                return Err(Error::Invalid("触发输入的已知样本索引不连续".into()));
            }
        }
        self.names.get_or_insert_with(|| input.channel_names.clone());
        self.rate = Some(input.sample_rate);
        for sample in 0..n {
            let absolute = self.received;
            let inside = input.volts[self.reference][sample].abs() < self.config.level.abs();
            for channel in 0..self.channels { self.data[channel].push_back(input.volts[channel][sample]); }
            if let Some((history, rows)) = self.raw.as_mut().zip(raw) {
                for (history, row) in history.iter_mut().zip(rows) { history.push_back(row[sample]); }
            }
            self.times.push_back(match explicit_times{
                Some(values)=>values[sample].as_u64(),
                None=>if input.start_unix_ns==0{None}else{Some(input.start_unix_ns.saturating_add(round_even(sample as f64*1e9/input.sample_rate)as u64))},
            });
            self.received += 1;
            if self.capture.is_none() {
                if self.free() {
                    self.capture = Some(Capture { begin: self.start, event: None, delay: 0 });
                } else if self.armed && absolute >= self.scan && self.previous_inside && !inside
                    && absolute >= self.pretrigger as u64 {
                    let begin = (absolute as i128 + self.delay as i128) as u64;
                    self.capture = Some(Capture { begin, event: Some(absolute), delay: self.delay });
                }
            }
            self.previous_inside = inside;
            self.previous_value=Some(input.volts[self.reference][sample]);
            if let Some(capture) = &self.capture {
                let end = capture.begin + self.frame_size as u64;
                if self.received >= end {
                    let capture = self.capture.take().unwrap();
                    let offset = capture.begin.saturating_sub(self.start) as usize;
                    if capture.begin < self.start || offset + self.frame_size > self.data[0].len() {
                        return Err(Error::Invalid("Trigger prehistory was lost".into()));
                    }
                    let mut frame = input.clone();
                    frame.volts = self.data.iter().map(|row| row.iter().skip(offset).take(self.frame_size).copied().collect()).collect();
                    let raw_frame = self.raw.as_ref().map(|raw| raw.iter()
                        .map(|row| row.iter().skip(offset).take(self.frame_size).copied().collect()).collect());
                    frame.frame_index = self.next_index;
                    frame.start_unix_ns = if self.explicit_times{
                        self.times.get(offset).copied().flatten().unwrap_or(0)
                    }else if input.start_unix_ns == 0 { 0 } else {
                        let delta = round_even((capture.begin as f64 - packet_start as f64) * 1e9 / input.sample_rate);
                        (input.start_unix_ns as i128 + delta as i128).clamp(0, u64::MAX as i128) as u64
                    };
                    let absolute_start=self.origin.checked_add(capture.begin).ok_or_else(||Error::Invalid("Trigger sample index overflow".into()))?;
                    let absolute_event=capture.event.map(|i|self.origin.checked_add(i).ok_or_else(||Error::Invalid("Trigger event index overflow".into()))).transpose()?;
                    frame.metadata.insert("sample_start_index".into(), serde_json::json!(absolute_start));
                    frame.metadata.insert("trigger_sample_index".into(), serde_json::json!(absolute_event));
                    frame.metadata.insert("trigger_delay_samples".into(), serde_json::json!(capture.delay));
                    frame.metadata.insert("software_trigger".into(), serde_json::json!(capture.event.is_some()));
                    frame.metadata.insert("trigger_source".into(), serde_json::json!(input.channel_names[self.reference]));
                    if self.explicit_times{
                        frame.metadata.insert("sample_unix_ns".into(),serde_json::json!(self.times.iter().skip(offset).take(self.frame_size).collect::<Vec<_>>()));
                    }
                    if let Some(origin)=input.metadata.get("time_origin_seconds").and_then(serde_json::Value::as_f64){
                        frame.metadata.insert("time_origin_seconds".into(),serde_json::json!(origin+(capture.begin as f64-packet_start as f64)/input.sample_rate));
                    }
                    if input.metadata.contains_key("recording_sample_start"){
                        frame.metadata.insert("recording_sample_start".into(),serde_json::json!(absolute_start));
                        frame.metadata.insert("recording_sample_count".into(),serde_json::json!(self.frame_size));
                    }
                    if frame.start_unix_ns > 0 {
                        frame.metadata.insert("frame_start_unix_ns".into(), serde_json::json!(frame.start_unix_ns));
                    } else { frame.metadata.remove("frame_start_unix_ns"); }
                    self.next_index += 1;
                    self.scan = end;
                    self.wait_started = Instant::now();
                    let keep = if capture.event.is_none() && self.hop < self.frame_size {
                        capture.begin + self.hop as u64
                    } else if matches!(self.mode, Mode::Every | Mode::Manual) {
                        end.saturating_sub(self.pretrigger as u64)
                    } else { end };
                    self.discard_before(keep);
                    if self.mode == Mode::Manual { self.armed = false; }
                    if on_frame(frame, raw_frame, self)?.is_break() {
                        break;
                    }
                }
            } else {
                self.scan = self.received;
                self.discard_before(self.received.saturating_sub(self.pretrigger as u64));
            }
        }
        Ok(())
    }
}
pub(crate) fn round_even(value: f64) -> f64 {
    let lower = value.floor();
    if value - lower > 0.5 || (value - lower == 0.5 && lower as i64 % 2 != 0) { lower + 1. } else { lower }
}
pub fn first_hit_range(values: &[f64]) -> Result<(f64, f64)> {
    if values.is_empty() || values.iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("Invalid first-hit reference".into()));
    }
    let baseline = median(values);
    let peak = values.iter().map(|v| v.abs()).fold(0., f64::max);
    let mad = median(&values.iter().map(|v| (v - baseline).abs()).collect::<Vec<_>>());
    if peak <= 0. || baseline.abs() + 6. * 1.4826 * mad >= peak * 0.35 {
        return Err(Error::Invalid("首锤基线或背景噪声过大，请调整耦合或重新敲击".into()));
    }
    let requested = (peak * 1.2).min(10.);
    let range = (0..10).map(|i| 10. / 2f64.powi(i)).filter(|v| *v >= requested)
        .min_by(f64::total_cmp).unwrap_or(10.);
    Ok((range, peak * 0.35))
}
pub(crate) fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec(); sorted.sort_by(f64::total_cmp);
    let n = sorted.len();
    if n == 0 { 0. } else if n % 2 == 0 { (sorted[n/2-1] + sorted[n/2]) / 2. } else { sorted[n/2] }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn config(mode: &str, delay: i64) -> TriggerConfig {
        TriggerConfig { enabled: true, mode: mode.into(), source: "ai0".into(), level: 1.,
            pretrigger_samples: delay, ..Default::default() }
    }
    fn packets(values: &[f64], size: usize) -> Vec<Frame> {
        values.chunks(size).enumerate().map(|(i, chunk)| Frame { sample_rate: 8.,
            channel_names: vec!["ai0".into()], volts: vec![chunk.to_vec()], frame_index: i as u64,
            start_unix_ns: 1_000_000_000 + i as u64 * size as u64 * 125_000_000,
            metadata: [("sample_start_index".into(), serde_json::json!(i*size))].into_iter().collect() }).collect()
    }
    #[test]
    fn both_polarities_and_signed_percent_delay_survive_arbitrary_packet_boundaries() {
        for sign in [-1., 1.] { for delay in [-50, 0, 50, 100] { for packet in [1, 3, 8, 19] {
            let mut signal = vec![0.; 64]; signal[8] = 2.*sign; signal[9] = 2.*sign;
            let mut trigger = TriggerBuffer::new(config("Every Frame", delay), 1, 8, 0).unwrap();
            let frames: Vec<_> = packets(&signal, packet).iter().flat_map(|f| trigger.feed(f).unwrap()).collect();
            assert_eq!(frames.len(), 1);
            let start = (8 + round_even(8.*delay as f64/100.) as i64) as usize;
            assert_eq!(frames[0].volts[0], signal[start..start+8]);
            assert_eq!(frames[0].start_unix_ns, 1_000_000_000 + start as u64 * 125_000_000);
            assert_eq!(frames[0].metadata["trigger_sample_index"], 8);
        } } }
    }
    #[test]
    fn corrected_trigger_keeps_raw_overload_samples_in_the_same_cross_packet_capture() {
        let mut corrected = vec![0.0; 20];
        corrected[8] = 2.0;
        let mut raw = vec![2.0; 20];
        raw[6] = 10.0;
        let mut session = crate::SessionConfig::default();
        session.ai_channels.truncate(1);
        session.acquisition.sample_rate = 8.0;
        session.acquisition.frame_size = 8;
        session.acquisition.modal.reject_overload = true;
        session.acquisition.modal.smart_hit_enabled = false;
        let mut processor = crate::impact::AcquisitionProcessor::new(session, true).unwrap();
        let mut trigger = TriggerBuffer::new(config("Every Frame", -50), 1, 8, 0).unwrap();
        let mut captured = 0;
        for (mut processed, raw) in packets(&corrected, 3).into_iter().zip(packets(&raw, 3)) {
            processed.metadata.insert("channel_hardware_ranges".into(), serde_json::json!({"ai0": [-10.0, 10.0]}));
            trigger.feed_with_raw(&processed, Some(&raw.volts), |frame, source, _| {
                assert_eq!(frame.metadata["trigger_sample_index"], 8);
                assert_eq!(source.as_ref().unwrap()[0][2], 10.0);
                assert_eq!(frame.volts[0][2], 0.0);
                let result = processor.process_with_raw(std::sync::Arc::new(frame), source.as_deref())?;
                assert!(result.flags.overload_rejected);
                assert!(result.flags.overload_details.iter().any(|item| item.kind == "hardware"));
                assert_eq!(result.measurement.average_count, 0);
                captured += 1;
                Ok(())
            }).unwrap();
        }
        assert_eq!(captured, 1);
    }
    #[test]
    fn adjacent_events_reuse_prehistory_and_sustained_high_is_not_a_second_hit() {
        let mut signal = vec![0.; 48]; signal[10] = 2.; signal[16] = -3.;
        let mut trigger = TriggerBuffer::new(config("Every Frame", -50), 1, 8, 0).unwrap();
        let frames: Vec<_> = packets(&signal, 3).iter().flat_map(|f| trigger.feed(f).unwrap()).collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].volts[0], signal[6..14]);
        assert_eq!(frames[1].volts[0], signal[12..20]);
        let mut signal = vec![0.; 48]; signal[4..15].fill(2.); signal[18] = -2.;
        let mut trigger = TriggerBuffer::new(config("Every Frame", 0), 1, 8, 0).unwrap();
        let frames: Vec<_> = packets(&signal, 5).iter().flat_map(|f| trigger.feed(f).unwrap()).collect();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[1].metadata["trigger_sample_index"], 18);
    }
    #[test]
    fn first_capture_frees_remaining_samples_and_manual_arm_never_replays_old_events() {
        let signal: Vec<_> = (0..40).map(|i| i as f64 / 10.).collect();
        let mut trigger = TriggerBuffer::new(config("First Frame", 0), 1, 8, 0).unwrap();
        let frames: Vec<_> = packets(&signal, 13).iter().flat_map(|f| trigger.feed(f).unwrap()).collect();
        assert_eq!(frames[0].metadata["trigger_sample_index"], 10);
        assert_eq!(frames[1].volts[0], signal[18..26]);
        assert_eq!(frames[1].metadata["software_trigger"], false);
        let mut trigger = TriggerBuffer::new(config("Manual Arm", -50), 1, 8, 0).unwrap();
        let mut signal = vec![0.; 40]; signal[4] = 2.; signal[12] = 3.; signal[28] = 4.;
        let chunks = packets(&signal, 8);
        assert!(trigger.feed(&chunks[0]).unwrap().is_empty());
        trigger.arm().unwrap();
        let mut frames = trigger.feed(&chunks[1]).unwrap();
        frames.extend(trigger.feed(&chunks[2]).unwrap());
        assert_eq!(frames[0].metadata["trigger_sample_index"], 12);
        assert!(trigger.report().can_arm);
        trigger.arm().unwrap();
        frames.extend(trigger.feed(&chunks[3]).unwrap());
        frames.extend(trigger.feed(&chunks[4]).unwrap());
        assert_eq!(frames[1].metadata["trigger_sample_index"], 28);
    }
    #[test]
    fn timeout_keeps_prehistory_and_free_run_overlap_keeps_all_raw_samples() {
        let mut trigger = TriggerBuffer::new(config("Every Frame", -50), 1, 8, 0).unwrap();
        let signal = [0.,0.,0.,0.,0.,0.,0.,0.,0.,0.,-2.,0.,0.,0.,0.,0.];
        let chunks = packets(&signal, 8);
        assert!(trigger.feed(&chunks[0]).unwrap().is_empty());
        assert!(trigger.poll_timeout(Instant::now()+Duration::from_secs(6)));
        let frames = trigger.feed(&chunks[1]).unwrap();
        assert_eq!(frames[0].volts[0], signal[6..14]);
        let mut trigger = TriggerBuffer::new(TriggerConfig::default(), 1, 8, 0).unwrap();
        trigger.set_overlap(50).unwrap();
        let signal: Vec<_> = (0..20).map(|i| i as f64).collect();
        let frames: Vec<_> = packets(&signal, 3).iter().flat_map(|f| trigger.feed(f).unwrap()).collect();
        assert_eq!(frames.len(), 4);
        for (i, frame) in frames.iter().enumerate() { assert_eq!(frame.volts[0], signal[i*4..i*4+8]); }
    }
    #[test]
    fn idle_buffer_is_bounded_and_known_sample_gaps_or_channel_changes_fail() {
        let mut trigger = TriggerBuffer::new(config("Every Frame", -25), 1, 8, 0).unwrap();
        for frame in packets(&vec![0.; 20_000], 256) { assert!(trigger.feed(&frame).unwrap().is_empty()); }
        assert!(trigger.data[0].len() <= 2);
        let mut input = packets(&[0.; 8], 8).remove(0);
        assert!(trigger.feed(&input).is_err());
        input.metadata.clear(); input.channel_names[0] = "ai1".into();
        assert!(trigger.feed(&input).is_err());
    }

    #[test]
    fn legacy_overlap_uses_one_eighth_hop_and_rounds_the_hop_for_odd_frames() {
        let signal: Vec<_> = (0..49).map(f64::from).collect();
        for (frame_size, percent, hop) in [(17, 100, 2), (3, 100, 1), (7, 50, 4), (9, 50, 4)] {
            let mut trigger = TriggerBuffer::new(TriggerConfig::default(), 1, frame_size, 0).unwrap();
            assert!(trigger.set_overlap(101).is_err());
            trigger.set_overlap(percent).unwrap();
            let frames: Vec<_> = packets(&signal, 5).iter().flat_map(|packet| trigger.feed(packet).unwrap()).collect();
            let expected: Vec<_> = (0..=signal.len() - frame_size).step_by(hop).collect();
            assert_eq!(frames.len(), expected.len());
            for (frame, start) in frames.iter().zip(expected) {
                assert_eq!(frame.volts[0], signal[start..start + frame_size]);
                assert_eq!(frame.metadata["sample_start_index"], start);
            }
        }
    }
    #[test]
    fn first_hit_uses_peak_not_range_for_trigger() {
        let (range, trigger) = first_hit_range(&[0.,0.,1.,0.,0.]).unwrap();
        assert_eq!(range,1.25); assert_eq!(trigger,0.35);
    }
    #[test]
    fn triggered_windows_keep_exact_optional_timestamps_and_recording_offsets(){
        let mut signal=vec![0.;24];signal[10]=2.;
        let times:Vec<_>=(0..24).map(|i|if i==6||i==8{None}else{Some(1_000_000_000+i as u64*125_000_000)}).collect();
        let mut input=packets(&signal,3);
        for (i,packet) in input.iter_mut().enumerate(){
            packet.metadata.insert("sample_start_index".into(),serde_json::json!(100+i*3));
            packet.metadata.insert("recording_sample_start".into(),serde_json::json!(100+i*3));
            packet.metadata.insert("time_origin_seconds".into(),serde_json::json!((100+i*3)as f64/8.));
            packet.metadata.insert("sample_unix_ns".into(),serde_json::json!(times[i*3..i*3+3]));
        }
        let mut trigger=TriggerBuffer::new(config("Every Frame",-50),1,8,0).unwrap();
        let frames:Vec<_>=input.iter().flat_map(|p|trigger.feed(p).unwrap()).collect();
        assert_eq!(frames[0].metadata["sample_unix_ns"],serde_json::json!(times[6..14]));
        assert_eq!(frames[0].metadata["sample_start_index"],106);assert_eq!(frames[0].metadata["recording_sample_start"],106);
        assert_eq!(frames[0].metadata["time_origin_seconds"],13.25);assert_eq!(frames[0].start_unix_ns,0);
        assert!(!frames[0].metadata.contains_key("frame_start_unix_ns"));
    }
    #[test]
    fn first_hit_level_changes_take_effect_before_the_rest_of_the_same_packet_is_scanned(){
        let mut signal=vec![0.;16];signal[1]=0.2;signal[6]=0.2;signal[10]=1.5;
        let mut settings=config("Every Frame",0);settings.level=0.1;
        let mut trigger=TriggerBuffer::new(settings,1,4,0).unwrap();let mut events=vec![];
        trigger.feed_with(&packets(&signal,16)[0],|frame,trigger|{
            events.push(frame.metadata["trigger_sample_index"].as_u64().unwrap());trigger.set_level(1.)?;Ok(())
        }).unwrap();
        assert_eq!(events,vec![1,10]);
    }
}
