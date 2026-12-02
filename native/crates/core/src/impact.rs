use crate::{dsp::{self, Processor}, trigger::{median, round_even}, AcquisitionConfig, ChannelConfig,
    Error, Frame, Measurement, ModalConfig, Result, SessionConfig};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, VecDeque}, sync::Arc};

pub fn smart_active(config: &AcquisitionConfig, average: bool) -> bool {
    average && config.modal.smart_hit_enabled && config.averaging.mode == "linear"
        && config.averaging.count >= 3 && config.trigger.enabled
        && config.trigger.mode.trim().eq_ignore_ascii_case("every frame")
}

pub fn judgment_channels(session: &SessionConfig) -> impl Iterator<Item = &ChannelConfig> {
    let reference = session.acquisition.reference_channel.rsplit('/').next();
    session.ai_channels.iter().skip(1).take(3).filter(move |channel| {
        channel.enabled && channel.name.rsplit('/').next() != reference
    })
}
pub fn percentage_trigger_level(channels: &[ChannelConfig], source: &str, percent: f64) -> Result<f64> {
    let source = source.rsplit('/').next().unwrap_or("");
    let range = channels.iter().find(|channel| {
        channel.enabled && channel.name.rsplit('/').next() == Some(source)
    }).and_then(|channel| ChannelConfig::threshold_full_scale(channel.full_scale))
        .ok_or_else(|| Error::Invalid("百分比触发需要有效通道量程".into()))?;
    Ok(range * percent / 100.)
}

pub fn refresh_percentage_trigger(session: &mut SessionConfig) -> Result<()> {
    let trigger=&mut session.acquisition.trigger;
    if let Some(percent)=trigger.level_percent{
        if trigger.enabled{
            trigger.level = percentage_trigger_level(&session.ai_channels, &trigger.source, percent)?;
        }
    }
    Ok(())
}

pub fn prepare_session(mut session:SessionConfig,average:bool)->Result<SessionConfig>{
    refresh_percentage_trigger(&mut session)?;
    if smart_active(&session.acquisition,average)&&session.acquisition.modal.smart_hit_auto_range_enabled{
        session.acquisition.trigger.level=session.acquisition.modal.smart_hit_initial_trigger_v;
    }
    session.validate()?;validate(&session,average)?;Ok(session)
}
pub fn validate(session: &SessionConfig, average: bool) -> Result<()> {
    let config = &session.acquisition;
    let modal = &config.modal;
    if [modal.force_window_fraction, modal.exponential_decay_fraction, modal.double_hit_threshold,
        modal.double_hit_delay_fraction].iter().any(|v| !v.is_finite()) {
        return Err(Error::Invalid("模态窗或双击参数必须是有限数值".into()));
    }
    if !smart_active(config, average) { return Ok(()); }
    let upper = config.bandwidth_hz.min(config.sample_rate / 2.);
    let upper = if modal.smart_hit_max_hz > 0. { upper.min(modal.smart_hit_max_hz) } else { upper };
    if !modal.smart_hit_tolerance.is_finite() || modal.smart_hit_tolerance <= 0. {
        return Err(Error::Invalid("智能选锤一致性容差必须大于零".into()));
    }
    if config.overlap_percent != 0 { return Err(Error::Invalid("智能选锤需要独立敲击，请关闭重叠".into())); }
    if !modal.smart_hit_min_hz.is_finite() || !modal.smart_hit_max_hz.is_finite()
        || !upper.is_finite() || modal.smart_hit_min_hz < 0. || upper <= modal.smart_hit_min_hz {
        return Err(Error::Invalid("智能选锤判定频带无效".into()));
    }
    let response_count = judgment_channels(session).count();
    if response_count == 0 {
        return Err(Error::Invalid("智能选锤需要在第 2–4 路中启用至少一个响应通道".into()));
    }
    let reference = config.reference_channel.rsplit('/').next().unwrap_or("");
    if !session.ai_channels.iter().any(|c| c.enabled && c.name.rsplit('/').next() == Some(reference)) {
        return Err(Error::Invalid("力锤参考通道必须启用".into()));
    }
    if modal.smart_hit_auto_range_enabled {
        if !modal.smart_hit_initial_trigger_v.is_finite() || !(0. ..10.).contains(&modal.smart_hit_initial_trigger_v)
            || modal.smart_hit_initial_trigger_v == 0. {
            return Err(Error::Invalid("首锤捕获阈值必须大于 0 V 且小于 10 V".into()));
        }
        if config.trigger.source.rsplit('/').next() != Some(reference) {
            return Err(Error::Invalid("首锤自动量程需要以力锤参考通道触发".into()));
        }
    }
    if modal.smart_hit_force_limits && (!modal.smart_hit_force_min.is_finite()
        || !modal.smart_hit_force_max.is_finite() || modal.smart_hit_force_min < 0.
        || modal.smart_hit_force_max <= modal.smart_hit_force_min) {
        return Err(Error::Invalid("力峰值范围必须满足 0 ≤ 下限 < 上限".into()));
    }
    let rows = response_count + 1;
    if config.averaging.count.saturating_mul(config.frame_size / 2 + 1).saturating_mul(rows) > 8_000_000 {
        return Err(Error::Invalid("选锤参考谱超过内存上限，请减少平均次数或帧长".into()));
    }
    Ok(())
}
pub fn windowed(frame: &Frame, config: &AcquisitionConfig) -> Vec<Vec<f64>> {
    let mut values = frame.volts.clone();
    if !config.modal.enabled { return values; }
    let reference = reference(frame, config);
    let n = frame.volts[0].len();
    if config.modal.force_window_enabled {
        let cutoff = ((n as f64 * config.modal.force_window_fraction.clamp(0.01, 1.)) as usize).max(1);
        values[reference][cutoff..].fill(0.);
    }
    if config.modal.exponential_window_enabled {
        let decay = config.modal.exponential_decay_fraction.clamp(0.001, 1.).ln();
        for (_, row) in values.iter_mut().enumerate().filter(|(i, _)| *i != reference) {
            for (i, value) in row.iter_mut().enumerate() { *value *= (decay * i as f64 / n.saturating_sub(1).max(1) as f64).exp(); }
        }
    }
    values
}
pub fn spectrum(frame: &Frame, config: &AcquisitionConfig) -> Result<Vec<Vec<Complex64>>> {
    dsp::acquisition_fft(&windowed(frame, config), config)
}
fn reference(frame: &Frame, config: &AcquisitionConfig) -> usize {
    let name = config.reference_channel.rsplit('/').next().unwrap_or("");
    frame.channel_names.iter().position(|v| v.rsplit('/').next() == Some(name)).unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoubleHit {
    pub rejected: bool,
    pub peak_count: usize,
    pub threshold_level: f64,
    pub first_peak_index: Option<usize>,
    pub second_peak_index: Option<usize>,
    pub first_peak_value: f64,
    pub second_peak_value: f64,
    pub min_spacing_samples: usize,
    pub min_spacing_seconds: f64,
}
pub fn double_hit(values: &[f64], modal: &ModalConfig, rate: f64) -> Result<DoubleHit> {
    if values.is_empty() || values.iter().any(|v| !v.is_finite()) || !rate.is_finite() || rate <= 0. {
        return Err(Error::Invalid("双击检测输入无效".into()));
    }
    let baseline = median(values);
    let centered: Vec<_> = values.iter().map(|v| v - baseline).collect();
    let max_index = centered.iter().enumerate().max_by(|(a,x),(b,y)| x.abs().total_cmp(&y.abs()).then_with(|| b.cmp(a))).unwrap().0;
    let polarity = if centered[max_index] >= 0. { 1. } else { -1. };
    let force: Vec<_> = centered.iter().map(|v| (v * polarity).max(0.)).collect();
    let peak = force.iter().copied().fold(0., f64::max);
    let fraction = modal.double_hit_delay_fraction.clamp(0., 1.);
    let legacy = (values.len() as f64 * fraction) as usize;
    let practical = round_even(rate * fraction * 0.1) as usize;
    let spacing = legacy.max(1).min(practical.max(1)).max(1);
    let threshold = if modal.double_hit_threshold > 1. { modal.double_hit_threshold / 100. } else { modal.double_hit_threshold }.clamp(0., 1.);
    let level = peak * threshold;
    let mut report = DoubleHit { rejected: false, peak_count: 0, threshold_level: level,
        first_peak_index: None, second_peak_index: None, first_peak_value: 0., second_peak_value: 0.,
        min_spacing_samples: spacing, min_spacing_seconds: spacing as f64 / rate };
    if peak <= 0. { return Ok(report); }
    // The library finds plateaus/prominence; SciPy applies distance suppression
    // before prominence. Keep that ordering and its rightmost equal-height tie.
    let mut finder = find_peaks::PeakFinder::new(&force);
    finder.with_min_height(level).with_min_prominence(0.);
    let mut peaks: Vec<_> = finder.find_peaks().into_iter().map(|p| ((p.position.start+p.position.end-1)/2,
        p.height.unwrap_or(0.), p.prominence.unwrap_or(0.))).collect();
    peaks.sort_by(|a,b| b.1.total_cmp(&a.1).then_with(|| b.0.cmp(&a.0)));
    let distance = (spacing/4).max(1);
    let mut selected: Vec<(usize,f64,f64)> = vec![];
    for peak in peaks {
        if selected.iter().all(|p| p.0.abs_diff(peak.0) >= distance) { selected.push(peak); }
    }
    selected.retain(|p| p.2 >= (peak*0.03).max(f64::EPSILON));
    selected.sort_by_key(|p| p.0);
    report.peak_count = selected.len();
    if let Some(first) = selected.first() {
        report.first_peak_index = Some(first.0); report.first_peak_value = first.1;
        for second in &selected[1..] {
            let apart = second.0-first.0;
            let valley = force[first.0..=second.0].iter().copied().fold(peak, f64::min);
            if apart >= spacing || (apart >= (spacing/2).max(1) && valley/first.1.min(second.1).max(f64::EPSILON) <= 0.2) {
                report.rejected = true; report.second_peak_index = Some(second.0); report.second_peak_value = second.1; break;
            }
        }
    }
    Ok(report)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Overload {
    pub kind: String, pub channel: String,
    #[serde(skip_serializing_if="Option::is_none")] pub peak_v: Option<f64>,
    #[serde(skip_serializing_if="Option::is_none")] pub limit_v: Option<f64>,
}
fn overloads(frame: &Frame, raw: &[Vec<f64>], session: &SessionConfig, skip_reference: bool, first_range: Option<f64>) -> Vec<Overload> {
    let mut result = vec![];
    let mut hardware = |channel: &str| result.push(Overload { kind: "hardware".into(), channel: channel.into(), peak_v: None, limit_v: None });
    if let Some(channels) = frame.metadata.get("overload_channels").and_then(serde_json::Value::as_array) {
        for channel in channels.iter().filter_map(serde_json::Value::as_str).filter(|v| !v.is_empty()) { hardware(channel); }
    }
    if frame.metadata.get("overload").and_then(serde_json::Value::as_bool) == Some(true) && result.is_empty() {
        result.push(Overload { kind: "hardware".into(), channel: "设备".into(), peak_v: None, limit_v: None });
    }
    for (index,name) in frame.channel_names.iter().enumerate() {
        let clipped_adc = frame.metadata.get("usb_adc_rails").and_then(|value| value.get(name)).is_some_and(|range| {
            match (range[0].as_f64(), range[1].as_f64()) {
                (Some(low), Some(high)) if low < high => raw[index].iter().any(|value| *value <= low || *value >= high),
                _ => false,
            }
        });
        if clipped_adc {
            result.push(Overload { kind: "hardware".into(), channel: name.clone(), peak_v: None, limit_v: None });
        } else if let Some(range) = frame.metadata.get("channel_hardware_ranges").and_then(|v| v.get(name)).and_then(serde_json::Value::as_array) {
            if range.len() == 2 {
                if let (Some(low),Some(high)) = (range[0].as_f64(),range[1].as_f64()) {
                    let margin = (high-low)*(1.-0.999)/2.;
                    if low.is_finite() && high.is_finite() && high>low
                        && raw[index].iter().any(|v| *v<=low+margin || *v>=high-margin) {
                        result.push(Overload { kind: "hardware".into(), channel: name.clone(), peak_v: None, limit_v: None });
                    }
                }
            }
        }
        if index==reference(frame,&session.acquisition) && skip_reference { continue; }
        let source = frame.metadata.get("channel_full_scales");
        let limit = if index==reference(frame,&session.acquisition) { first_range } else { None }
            .or_else(|| source.and_then(|v|v.get(name)).and_then(serde_json::Value::as_f64))
            .or_else(|| source.and_then(|v|v.get(index)).and_then(serde_json::Value::as_f64))
            .or_else(|| session.ai_channels.iter().find(|c| c.name==*name).map(|c|c.full_scale))
            .and_then(ChannelConfig::threshold_full_scale).unwrap_or(0.);
        let peak = raw[index].iter().map(|v|v.abs()).fold(0.,f64::max);
        if limit>0. && peak>=0.999*limit {
            result.push(Overload { kind: "software".into(), channel: name.clone(), peak_v: Some(peak), limit_v: Some(limit) });
        }
    }
    result
}
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Flags {
    pub double_hit_rejected: bool,
    pub overload_rejected: bool,
    pub overload_details: Vec<Overload>,
    pub rejected: bool,
    pub double_hit: Option<DoubleHit>,
}
fn check(frame: &Frame, raw: &[Vec<f64>], session: &SessionConfig, average: bool, smart: bool, first: Option<&FirstHit>) -> Result<Flags> {
    let config = &session.acquisition;
    let mut flags = Flags::default();
    if average && (smart || config.modal.reject_double_hit) {
        let result = double_hit(&frame.volts[reference(frame,config)], &config.modal, frame.sample_rate)?;
        flags.double_hit_rejected = result.rejected;
        flags.double_hit = Some(result);
    }
    if average && (smart || config.modal.reject_overload) {
        flags.overload_details = overloads(frame, raw, session, smart && config.modal.smart_hit_auto_range_enabled && first.is_none(), first.map(|v|v.full_scale_v));
        flags.overload_rejected = !flags.overload_details.is_empty();
    }
    flags.rejected = flags.double_hit_rejected || flags.overload_rejected;
    Ok(flags)
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirstHit {
    pub state: String, pub channel: String, pub peak_v: f64, pub full_scale_v: f64, pub trigger_level_v: f64,
    pub hardware_reconfigured: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct History {
    pub number: usize, pub frame_index: u64, pub state: String, pub reason: String, pub force_peak: f64,
    pub deviation: Option<f64>, pub channel: String, pub warnings: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub active: bool, pub attempted: usize, pub accepted: usize, pub complete: bool,
    pub force_unit:String,
    pub consecutive_rejections: usize, pub reasons: BTreeMap<String,usize>, pub history: VecDeque<History>,
}
impl Report {
    pub fn latest(&self) -> Option<&History> { self.history.back() }
}
struct Candidate { number: usize, frame: Option<Arc<Frame>>, spectrum: Vec<Vec<Complex64>> }
struct Selector {
    config: AcquisitionConfig, pending: Vec<Candidate>, accepted: Vec<Candidate>, report: Report,
}
impl Selector {
    fn new(config: AcquisitionConfig,force_unit:String) -> Self {
        Self { config, pending: vec![], accepted: vec![], report: Report { active: true, attempted: 0, accepted: 0,
            complete: false, force_unit,consecutive_rejections: 0, reasons: BTreeMap::new(), history: VecDeque::new() } }
    }
    fn begin(&mut self, frame: &Frame, peak: f64) {
        self.report.attempted += 1;
        self.report.history.push_back(History { number: self.report.attempted, frame_index: frame.frame_index,
            state: "pending".into(), reason: "建立参考组".into(), force_peak: peak, deviation: None, channel: String::new(), warnings: vec![] });
        while self.report.history.len()>200 { self.report.history.pop_front(); }
    }
    fn resolve(&mut self, number: usize, state: &str, reason: &str) {
        if let Some(item)=self.report.history.iter_mut().find(|v|v.number==number) { item.state=state.into(); item.reason=reason.into(); }
        if state=="rejected" {
            *self.report.reasons.entry(reason.into()).or_default()+=1;
            self.report.consecutive_rejections+=1;
        } else if state=="accepted" { self.report.consecutive_rejections=0; }
    }
    fn reject(&mut self, reason: &str) { self.resolve(self.report.attempted,"rejected",reason); }
    fn distances(left: &Candidate, right: &Candidate) -> [Option<f64>; 3] {
        let mut distances = [None; 3];
        let left_reference = &left.spectrum[0];
        let right_reference = &right.spectrum[0];
        let threshold = |values: &[Complex64], fraction: f64| {
            values.iter().map(|value| value.norm()).fold(0., f64::max) * fraction
        };
        let strong = |value: Complex64, threshold: f64| {
            let magnitude = value.norm();
            magnitude >= threshold && magnitude > f64::MIN_POSITIVE
        };
        let left_limit = threshold(left_reference, 0.01);
        let right_limit = threshold(right_reference, 0.01);
        let mask: Vec<_> = (0..left_reference.len()).filter(|&index| {
            strong(left_reference[index], left_limit) && strong(right_reference[index], right_limit)
        }).collect();
        if mask.len() < 8.max(left_reference.len().div_ceil(5)) {
            return distances;
        }
        for (distance, (left_response, right_response)) in distances.iter_mut()
            .zip(left.spectrum[1..].iter().zip(&right.spectrum[1..]))
        {
            let left_limit = threshold(left_response, 0.001);
            let right_limit = threshold(right_response, 0.001);
            let mut count = 0;
            let mut difference = 0.;
            let mut normalization = 0.;
            for &index in &mask {
                if strong(left_response[index], left_limit) && strong(right_response[index], right_limit) {
                    let left_frf = left_response[index] / left_reference[index];
                    let right_frf = right_response[index] / right_reference[index];
                    difference += (left_frf - right_frf).norm_sqr();
                    normalization += (left_frf.norm_sqr() + right_frf.norm_sqr()) / 2.;
                    count += 1;
                }
            }
            let deviation = (difference / normalization).sqrt();
            if count >= 8 && normalization.is_finite() && deviation.is_finite() {
                *distance = Some(deviation);
            }
        }
        distances
    }
    fn best_distance(distances: &[Option<f64>; 3]) -> Option<(usize, f64)> {
        distances.iter().enumerate().filter_map(|(index, value)| value.map(|value| (index, value)))
            .min_by(|left, right| left.1.total_cmp(&right.1))
    }
    fn offer(&mut self,frame:Arc<Frame>,spectrum:Vec<Vec<Complex64>>,names:&[String],warnings:Vec<String>)->Vec<Arc<Frame>>{
        if let Some(last) = self.report.history.back_mut() {
            last.warnings = warnings;
        }
        let mut candidate=Candidate{number:self.report.attempted,frame:Some(frame),spectrum};
        let mut distances = Self::distances(&candidate, &candidate);
        if Self::best_distance(&distances).is_none() {
            self.reject("有效频点不足，无法判定");return vec![];
        }
        let tolerance=self.config.modal.smart_hit_tolerance;
        if !self.accepted.is_empty(){
            for previous in &self.accepted {
                for (worst, distance) in distances.iter_mut().zip(Self::distances(&candidate, previous)) {
                    *worst = worst.zip(distance).map(|(worst, distance)| worst.max(distance));
                }
            }
            let Some((channel, value)) = Self::best_distance(&distances) else {
                self.reject("有效频点不足，无法判定");
                return vec![];
            };
            if let Some(last) = self.report.history.back_mut() {
                last.deviation = Some(value);
                last.channel.clone_from(&names[channel + 1]);
            }
            if value > tolerance {self.reject("FRF 不一致");return vec![];}
            let Some(output)=candidate.frame.take() else { return vec![]; };
            self.resolve(candidate.number,"accepted","合格");self.accepted.push(candidate);
            self.report.accepted=self.accepted.len();self.report.complete=self.accepted.len()>=self.config.averaging.count;
            return vec![output];
        }
        if let Some((channel, value)) = self.pending.iter()
            .filter_map(|previous| Self::best_distance(&Self::distances(&candidate, previous)))
            .min_by(|left, right| left.1.total_cmp(&right.1))
        {
            if let Some(last) = self.report.history.back_mut() {
                last.deviation = Some(value);
                last.channel.clone_from(&names[channel + 1]);
            }
        }
        self.pending.push(candidate);
        let mut pairs=vec![];
        let mut has_comparable_pair = false;
        for a in 0..self.pending.len(){for b in a+1..self.pending.len(){
            if let Some((channel, value)) = Self::best_distance(&Self::distances(&self.pending[a], &self.pending[b])) {
                has_comparable_pair = true;
                if value<=tolerance{pairs.push((value,self.pending[a].number,a,b,channel));}
            }
        }}
        if let Some((value,_,a,b,channel))=pairs.into_iter().min_by(|a,b|a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))){
            let mut output=vec![];
            for (index,mut candidate) in std::mem::take(&mut self.pending).into_iter().enumerate(){
                if index==a||index==b{
                    if let Some(item) = self.report.history.iter_mut().find(|item| item.number == candidate.number) {
                        item.deviation = Some(value);
                        item.channel.clone_from(&names[channel + 1]);
                    }
                    if let Some(frame) = candidate.frame.take() {
                        output.push(frame);
                    }
                    self.resolve(candidate.number,"accepted","合格");self.accepted.push(candidate);
                }else{self.resolve(candidate.number,"rejected","FRF 不一致");}
            }
            self.report.accepted=self.accepted.len();return output;
        }
        if self.pending.len()>=3{
            let oldest=self.pending.remove(0);
            let reason=if has_comparable_pair{"FRF 不一致"}else{"有效频点不足，无法判定"};
            self.resolve(oldest.number,"rejected",reason);
            if let Some(last) = self.report.history.back_mut() {
                last.reason=format!("{reason}；继续建立参考组");
            }
        }
        vec![]
    }
}

pub struct AcquisitionProcessor {
    session: SessionConfig, average: bool, processor: Processor, selector: Option<Selector>,
    first: Option<FirstHit>, last_valid: Option<Measurement>,
}
#[derive(Serialize)]
pub struct Output {
    pub measurement: Measurement,
    pub flags: Flags,
    pub report: Option<Report>,
    pub first_hit: Option<FirstHit>,
}
impl AcquisitionProcessor {
    pub fn new(session:SessionConfig,average:bool)->Result<Self>{
        session.validate()?;validate(&session,average)?;
        let configured_reference = session.acquisition.reference_channel.rsplit('/').next();
        let selector=smart_active(&session.acquisition,average).then(||Selector::new(session.acquisition.clone(),
            session.ai_channels.iter().find(|c|c.enabled && c.name.rsplit('/').next() == configured_reference)
                .map_or_else(||"V".into(),|c|c.engineering_unit.clone())));
        Ok(Self{processor:Processor::new(session.clone(),average)?,session,average,selector,first:None,last_valid:None})
    }
    pub fn process(&mut self,frame:Arc<Frame>)->Result<Output>{
        self.process_with_raw(frame, None)
    }
    pub fn process_with_raw(&mut self, frame: Arc<Frame>, raw: Option<&[Vec<f64>]>) -> Result<Output> {
        let n=frame.validate()?;
        if frame.sample_rate!=self.session.acquisition.sample_rate||n!=self.session.acquisition.frame_size
            || raw.is_some_and(|rows| rows.len() != frame.volts.len() || rows.iter().any(|row| row.len() != n))
            ||frame.channel_names!=self.session.ai_channels.iter().filter(|c|c.enabled).map(|c|c.name.clone()).collect::<Vec<_>>(){
            return Err(Error::Invalid("采集处理帧的通道顺序、采样率或帧长改变".into()));
        }
        let reference=reference(&frame,&self.session.acquisition);
        let config=&self.session.acquisition;
        let smart=self.selector.is_some();
        let flags=check(&frame,raw.unwrap_or(&frame.volts),&self.session,self.average,smart,self.first.as_ref())?;
        let mut accepted=vec![];
        if let Some(selector)=&mut self.selector{
            if !selector.report.complete{
                let baseline=median(&frame.volts[reference]);
                let factor=self.session.ai_channels.iter().find(|c|c.name==frame.channel_names[reference]).map_or(1.,|c|c.eu_per_volt()).abs();
                let peak=frame.volts[reference].iter().map(|v|(v-baseline).abs()).fold(0.,f64::max)*factor;
                selector.begin(&frame,peak);
                let in_range=!config.modal.smart_hit_force_limits||(peak>=config.modal.smart_hit_force_min&&peak<=config.modal.smart_hit_force_max);
                let hardware=flags.overload_details.iter().any(|v|v.kind=="hardware");
                let mut first_error=None;
                if config.modal.smart_hit_auto_range_enabled&&self.first.is_none()&&!hardware&&!flags.double_hit_rejected&&in_range{
                    match crate::trigger::first_hit_range(&frame.volts[reference]){
                        Ok((range,level))=>self.first=Some(FirstHit{state:"applied_software".into(),channel:frame.channel_names[reference].clone(),
                            peak_v:frame.volts[reference].iter().map(|v|v.abs()).fold(0.,f64::max),full_scale_v:range,trigger_level_v:level,hardware_reconfigured:false}),
                        Err(error)=>first_error=Some(error.to_string()),
                    }
                }
                if let Some(error)=first_error{selector.reject(&error);}
                else if flags.rejected{
                    if let Some(last) = selector.report.history.back_mut() {
                        last.channel=flags.overload_details.iter().map(|v|v.channel.clone()).collect::<Vec<_>>().join(", ");
                    }
                    selector.reject(if flags.overload_rejected{"过载"}else{"双击"});
                }else if !in_range{selector.reject("力峰值超限");}
                else{
                    let mut names = vec![frame.channel_names[reference].clone()];
                    names.extend(judgment_channels(&self.session).map(|channel| channel.name.clone()));
                    let fft = spectrum(&frame, config)?;
                    let frequencies = dsp::frequencies(n, frame.sample_rate);
                    let upper = if config.modal.smart_hit_max_hz > 0. {
                        config.bandwidth_hz.min(config.modal.smart_hit_max_hz)
                    } else {
                        config.bandwidth_hz
                    };
                    let band: Vec<_> = frequencies.iter().enumerate()
                        .filter(|(_, frequency)| **frequency > config.modal.smart_hit_min_hz && **frequency <= upper)
                        .map(|(index, _)| index).collect();
                    let selected = names.iter().map(|name| {
                        let row = frame.channel_names.iter().position(|channel| channel == name)
                            .ok_or_else(|| Error::Invalid(format!("未找到通道 {name}")))?;
                        Ok(band.iter().map(|index| fft[row][*index]).collect())
                    }).collect::<Result<Vec<_>>>()?;
                    let warnings = warnings(&frame, reference, &names[1..], &fft, config);
                    accepted = selector.offer(frame.clone(), selected, &names, warnings);
                }
            }
        }else if !flags.rejected{accepted.push(frame.clone());}
        for frame in accepted{self.last_valid=Some(self.processor.process(&frame)?);}
        let mut measurement=self.last_valid.clone().unwrap_or_else(||Measurement{
            sample_rate:frame.sample_rate,channel_names:frame.channel_names.clone(),time_data:frame.volts.clone(),frequencies:vec![],
            fft:vec![],autospectrum:vec![],psd:vec![],cross_spectrum:vec![],frf:vec![],coherence:vec![],average_count:0,
            frame_index:frame.frame_index,metadata:frame.metadata.clone(),
        });
        if self.selector.is_some()||flags.rejected{measurement.time_data=frame.volts.clone();}
        measurement.frame_index=frame.frame_index;
        for (key,value) in frame.metadata.clone(){
            if !matches!(key.as_str(), "processing_window" | "window_power_correction"
                | "zero_padding" | "correlation_bin_factor") {
                measurement.metadata.insert(key,value);
            }
        }
        measurement.metadata.insert("rejected".into(),serde_json::json!(flags.rejected));
        measurement.metadata.insert("double_hit_rejected".into(),serde_json::json!(flags.double_hit_rejected));
        measurement.metadata.insert("overload_rejected".into(),serde_json::json!(flags.overload_rejected));
        measurement.metadata.insert("overload_details".into(),serde_json::to_value(&flags.overload_details)?);
        measurement.metadata.insert("average_count".into(),serde_json::json!(measurement.average_count));
        measurement.metadata.insert("processing_window".into(),serde_json::json!(config.processing_window));
        measurement.metadata.insert("impact_flags".into(),serde_json::to_value(&flags)?);
        let report=self.selector.as_ref().map(|v|v.report.clone());
        if let Some(report)=&report{
            if let Some(last)=report.latest(){
                for (key,value) in [
                    ("smart_hit_active",serde_json::json!(true)),("smart_hit_state",serde_json::json!(last.state)),
                    ("smart_hit_reason",serde_json::json!(last.reason)),("smart_hit_force_peak",serde_json::json!(last.force_peak)),
                    ("smart_hit_deviation",serde_json::json!(last.deviation)),("smart_hit_channel",serde_json::json!(last.channel)),
                    ("smart_hit_warnings",serde_json::json!(last.warnings)),("smart_hit_attempted",serde_json::json!(report.attempted)),
                    ("smart_hit_accepted",serde_json::json!(report.accepted)),("smart_hit_complete",serde_json::json!(report.complete)),
                    ("smart_hit_incomplete",serde_json::json!(!report.complete)),
                    ("smart_hit_force_unit",serde_json::json!(report.force_unit)),
                    ("smart_hit_consecutive_rejections",serde_json::json!(report.consecutive_rejections)),
                    ("smart_hit_reasons",serde_json::json!(report.reasons)),("smart_hit_history",serde_json::json!(report.history)),
                    ("rejected",serde_json::json!(last.state!="accepted")),
                ]{measurement.metadata.insert(key.into(),value);}
            }
        }
        if let Some(first)=&self.first{measurement.metadata.insert("smart_hit_auto_range".into(),serde_json::to_value(first)?);}
        Ok(Output{measurement,flags,report,first_hit:self.first.clone()})
    }
}
fn warnings(frame:&Frame,reference:usize,responses:&[String],fft:&[Vec<Complex64>],config:&AcquisitionConfig)->Vec<String>{
    let mut warnings=vec![];
    let baseline=median(&frame.volts[reference]);
    let peak=frame.volts[reference].iter().enumerate().max_by(|(a,x),(b,y)|(*x-baseline).abs().total_cmp(&(*y-baseline).abs()).then_with(||b.cmp(a))).unwrap().0;
    let n=frame.volts[0].len();
    if peak<3||peak>=n.saturating_sub(3){warnings.push("力脉冲靠近记录边界，检查预触发及延迟".into());}
    for name in responses{
        let row=&frame.volts[frame.channel_names.iter().position(|v|v==name).unwrap()];
        let baseline=median(row);
        let rms=(row.iter().map(|v|(v-baseline).powi(2)).sum::<f64>()/n as f64).sqrt();
        let tail=&row[n-(n/10).max(1)..];
        let tail_rms=(tail.iter().map(|v|(v-baseline).powi(2)).sum::<f64>()/tail.len()as f64).sqrt();
        if rms>0.&&tail_rms>rms*0.05{warnings.push(format!("{name} 末尾衰减不足，检查记录长度"));}
    }
    let band:Vec<_>=dsp::frequencies(n,frame.sample_rate).iter().enumerate()
        .filter(|(_,f)|**f>0.&&**f<=config.bandwidth_hz).map(|(i,_)|fft[reference][i].norm()).collect();
    let peak=band.iter().copied().fold(0.,f64::max);
    if !band.is_empty()&&(band.iter().filter(|v|**v>=peak*0.01).count()as f64/band.len()as f64)<0.8{
        warnings.push("激励频带不足，检查锤头及判定频带".into());
    }
    warnings
}

#[cfg(test)]
mod tests{
    use super::*;
    fn session()->SessionConfig{
        let mut session=SessionConfig::default();session.ai_channels.truncate(3);
        let config=&mut session.acquisition;
        config.sample_rate=1024.;config.frame_size=512;config.bandwidth_hz=400.;
        config.reference_channel="ai0".into();config.response_channels=vec!["ai1".into(),"ai2".into()];
        config.trigger.enabled=true;config.trigger.mode="Every Frame".into();config.trigger.source="ai0".into();config.trigger.level=0.5;
        config.modal.smart_hit_auto_range_enabled=false;config.averaging.count=3;session
    }
    fn frame(index:u64,amplitude:f64,gain:f64,delay:usize)->Arc<Frame>{
        let mut data=vec![vec![0.;512];3];
        data[0][32]=amplitude;data[1][(32+delay)%512]=amplitude*gain;data[2][37]=amplitude*3.;
        Arc::new(Frame{sample_rate:1024.,channel_names:vec!["ai0".into(),"ai1".into(),"ai2".into()],
            volts:data,frame_index:index,start_unix_ns:0,metadata:[("channel_full_scales".into(),
                serde_json::json!({"ai0":100.,"ai1":100.,"ai2":100.}))].into_iter().collect()})
    }
    #[test]
    fn consistent_pair_and_third_hit_match_raw_spectral_average_without_calibrating_twice(){
        let session=session();let mut selected=AcquisitionProcessor::new(session.clone(),true).unwrap();
        let mut baseline=Processor::new(session,true).unwrap();
        for (index,amplitude) in [0.8,1.1,0.9].into_iter().enumerate(){
            let frame=frame(index as u64,amplitude,2.,3);
            let actual=selected.process(frame.clone()).unwrap();let expected=baseline.process(&frame).unwrap();
            assert_eq!(actual.measurement.average_count,[0,2,3][index]);
            if index>0{
                assert_eq!(actual.measurement.autospectrum,expected.autospectrum);
                assert_eq!(actual.measurement.frf,expected.frf);assert_eq!(actual.measurement.coherence,expected.coherence);
            }
        }
        let selector=selected.selector.unwrap();
        assert!(selector.pending.is_empty()&&selector.accepted.iter().all(|c|c.frame.is_none()));
        assert!(selector.report.complete);
    }
    #[test]
    fn bad_first_hit_is_replaced_and_amplitude_or_phase_outliers_keep_last_valid_spectra(){
        let mut selected=AcquisitionProcessor::new(session(),true).unwrap();
        let hit = |index, gain, delay| {
            let mut input = frame(index, 1., gain, delay);
            let response = &mut Arc::make_mut(&mut input).volts[2];
            response[37] = 0.;
            response[34 + delay] = gain * 1.5;
            input
        };
        for (index,gain) in [10.,2.,2.].into_iter().enumerate(){
            let actual=selected.process(hit(index as u64,gain,3)).unwrap();
            assert_eq!(actual.measurement.average_count,[0,0,2][index]);
            if index == 1 {
                let report = actual.report.as_ref().unwrap();
                let pending = report.latest().unwrap();
                assert_eq!(pending.state, "pending");
                assert!(pending.deviation.unwrap() > session().acquisition.modal.smart_hit_tolerance);
                assert!(!pending.channel.is_empty());
            }
        }
        let old=selected.last_valid.clone().unwrap();
        let changed=selected.process(hit(3,8.,3)).unwrap();
        assert_eq!(changed.measurement.average_count,2);
        assert_eq!(changed.measurement.autospectrum,old.autospectrum);
        assert_eq!(changed.measurement.time_data[1][35],8.);
        assert_eq!(changed.report.unwrap().latest().unwrap().reason,"FRF 不一致");
        let changed=selected.process(hit(4,2.,20)).unwrap();
        assert_eq!(changed.measurement.average_count,2);
        assert_eq!(changed.report.unwrap().latest().unwrap().reason,"FRF 不一致");
        let good=selected.process(hit(5,2.,3)).unwrap();
        assert!(good.report.unwrap().complete);assert_eq!(good.measurement.average_count,3);
    }
    #[test]
    fn first_range_calibrates_reference_despite_response_software_overload_but_not_hardware_clipping(){
        let mut config=session();config.acquisition.modal.smart_hit_auto_range_enabled=true;
        let mut selected=AcquisitionProcessor::new(config.clone(),true).unwrap();
        let mut bad=frame(0,1.,2.,3).as_ref().clone();
        bad.metadata.insert("channel_full_scales".into(),serde_json::json!({"ai0":0.1,"ai1":0.1,"ai2":100.}));
        let result=selected.process(Arc::new(bad.clone())).unwrap();
        assert_eq!(result.measurement.average_count,0);assert!(result.flags.overload_rejected);
        let first=result.first_hit.unwrap();assert_eq!(first.full_scale_v,1.25);assert_eq!(first.trigger_level_v,0.35);
        assert!(!first.hardware_reconfigured);
        let mut selected=AcquisitionProcessor::new(config,true).unwrap();
        bad.metadata.insert("overload".into(),serde_json::json!(true));
        assert!(selected.process(Arc::new(bad)).unwrap().first_hit.is_none());
    }
    #[test]
    fn engineering_force_limits_and_bounded_rejection_history_are_enforced(){
        let mut config=session();config.ai_channels[0].sensitivity=0.8;config.ai_channels[0].per_eu_mode="/mV".into();
        config.ai_channels[0].engineering_unit="N".into();config.acquisition.modal.smart_hit_force_limits=true;
        config.acquisition.modal.smart_hit_force_min=500.;config.acquisition.modal.smart_hit_force_max=1000.;
        let mut selected=AcquisitionProcessor::new(config,true).unwrap();
        assert_eq!(selected.process(frame(0,1.,2.,3)).unwrap().report.unwrap().latest().unwrap().force_peak,800.);
        assert_eq!(selected.process(frame(1,0.1,2.,3)).unwrap().report.unwrap().latest().unwrap().reason,"力峰值超限");
        let mut selected=AcquisitionProcessor::new(session(),true).unwrap();
        for index in 0..220{
            let mut input=frame(index,1.,2.,3).as_ref().clone();input.metadata.insert("overload".into(),serde_json::json!(true));
            let result=selected.process(Arc::new(input)).unwrap();
            if index==219{
                let report=result.report.unwrap();assert_eq!(report.history.len(),200);
                assert_eq!(report.history.front().unwrap().number,21);assert_eq!(report.reasons["过载"],220);
            }
        }
    }
    #[test]
    fn fourth_channel_can_pass_when_other_responses_are_weak_or_inconsistent() {
        let mut config = session();
        config.ai_channels.push(SessionConfig::default().ai_channels[3].clone());
        config.acquisition.response_channels = vec!["ai1".into()];
        let mut old_document = serde_json::to_value(config).unwrap();
        old_document["acquisition"]["modal"]["smart_hit_response_channels"] = serde_json::json!(["ai1"]);
        let config = serde_json::from_value(old_document).unwrap();
        let mut processor = AcquisitionProcessor::new(config, true).unwrap();
        for (index, gain) in [1., 3., 6.].into_iter().enumerate() {
            let mut input = frame(index as u64, 1., gain, 3);
            let frame = Arc::make_mut(&mut input);
            frame.channel_names.push("ai3".into());
            frame.volts[2].fill(0.);
            let mut fourth = vec![0.; 512];
            fourth[40] = 4.;
            frame.volts.push(fourth);
            let result = processor.process(input).unwrap();
            assert_eq!(result.measurement.average_count, [0, 2, 3][index]);
            if index > 0 {
                assert_eq!(result.report.unwrap().latest().unwrap().channel, "ai3");
            }
        }
    }

    #[test]
    fn third_hit_needs_one_response_matching_the_entire_reference_group() {
        let mut processor = AcquisitionProcessor::new(session(), true).unwrap();
        for (index, [first, second]) in [[1., 1.], [3., 1.], [1., 3.], [6., 1.]].into_iter().enumerate() {
            let mut input = frame(index as u64, 1., first, 3);
            Arc::make_mut(&mut input).volts[2][37] = second;
            let result = processor.process(input).unwrap();
            assert_eq!(result.measurement.average_count, [0, 2, 2, 3][index]);
            if index == 2 {
                assert_eq!(result.report.unwrap().latest().unwrap().reason, "FRF 不一致");
            }
        }
    }
    #[test]
    fn modal_windows_affect_spectra_but_not_original_capture_and_double_hit_detector_rejects_second_pulse(){
        let mut config=session();config.acquisition.modal.enabled=true;
        config.acquisition.modal.force_window_enabled=true;config.acquisition.modal.force_window_fraction=0.05;
        config.acquisition.modal.exponential_window_enabled=true;config.acquisition.modal.exponential_decay_fraction=0.1;
        let input=frame(0,1.,2.,3);let original=input.volts.clone();
        let values=windowed(&input,&config.acquisition);
        assert_eq!(values[0][32],0.);assert!(values[1][35]>0.&&values[1][35]<2.);
        let result=Processor::new(config.clone(),true).unwrap().process(&input).unwrap();
        assert!(result.autospectrum[0].iter().all(|v|*v==0.));assert_eq!(input.volts,original);
        let mut signal=vec![0.;512];signal[32]=1.;signal[200]=0.8;
        let result=double_hit(&signal,&config.acquisition.modal,1024.).unwrap();
        assert!(result.rejected);assert_eq!(result.first_peak_index,Some(32));assert_eq!(result.second_peak_index,Some(200));
    }
    #[test]
    fn peak_hold_uses_magnitude_from_the_first_frame_and_does_not_keep_its_phase(){
        let mut config=session();config.acquisition.averaging.mode="peak".into();
        let input=frame(0,1.,2.,3);
        let raw=spectrum(&input,&config.acquisition).unwrap();
        let result=Processor::new(config,true).unwrap().process(&input).unwrap();
        for (actual,expected) in result.fft.iter().flatten().zip(raw.iter().flatten()){
            assert_eq!(actual.im,0.);assert!((actual.re-expected.norm()).abs()<1e-12);
        }
        assert!(result.cross_spectrum.iter().flatten().all(|v|v.im==0.));
    }
}
