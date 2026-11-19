use crate::{ChannelConfig, Frame};
use serde::Serialize;
use std::collections::BTreeMap;

const REPORT_NOTE: &str = "主统计按宿主交付的原始电压计算，processed_voltage 为去直流后的电压。\
    触发等待和绘图降采样不会改变计数。\
    接近量程只反映电压与参考范围的关系。报告未验证设备侧采样连续性，也未执行标定。";

#[derive(Debug, Serialize)]
pub struct Report {
    pub format: &'static str,
    pub backend: String,
    pub frames: u64,
    pub elapsed_seconds: f64,
    pub bytes_read: u64,
    pub bytes_per_second: f64,
    pub channels: BTreeMap<String, ChannelReport>,
    pub note: &'static str,
}

#[derive(Debug, Serialize)]
pub struct ChannelReport {
    pub samples: u64,
    pub invalid_samples: u64,
    pub mean_v: Option<f64>,
    pub minimum_v: Option<f64>,
    pub maximum_v: Option<f64>,
    pub rms_v: Option<f64>,
    pub ac_rms_v: Option<f64>,
    pub peak_to_peak_v: Option<f64>,
    pub rail_samples: u64,
    pub rail_fraction: Option<f64>,
    pub rail_limits_v: Option<[f64; 2]>,
    pub rail_basis: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processed_voltage: Option<ProcessedVoltage>,
}

#[derive(Debug, Serialize)]
pub struct ProcessedVoltage {
    pub samples: u64,
    pub mean_v: f64,
    pub rms_v: f64,
    pub last_frame_mean_v: f64,
    pub last_frame_rms_v: f64,
}

#[derive(Default)]
struct ProcessedStats {
    count: u64,
    sum: f64,
    sum_squares: f64,
    last_mean: f64,
    last_rms: f64,
}

impl ProcessedStats {
    fn add(&mut self, values: &[f64]) {
        let count = values.len() as f64;
        let sum: f64 = values.iter().sum();
        let squares: f64 = values.iter().map(|value| value * value).sum();
        self.count += values.len() as u64;
        self.sum += sum;
        self.sum_squares += squares;
        self.last_mean = sum / count;
        self.last_rms = (squares / count).sqrt();
    }

    fn report(&self) -> Option<ProcessedVoltage> {
        (self.count > 0).then(|| ProcessedVoltage {
            samples: self.count,
            mean_v: self.sum / self.count as f64,
            rms_v: (self.sum_squares / self.count as f64).sqrt(),
            last_frame_mean_v: self.last_mean,
            last_frame_rms_v: self.last_rms,
        })
    }
}

#[derive(Default)]
struct ChannelStats {
    samples: u64,
    invalid_samples: u64,
    mean: f64,
    squared_deviation: f64,
    extrema: Option<[f64; 2]>,
    rail_samples: u64,
    limits: Option<[f64; 2]>,
    reported_limits: bool,
    processed: ProcessedStats,
}

impl ChannelStats {
    fn add(&mut self, samples: &[f64], reported: Option<[f64; 2]>) {
        if let Some(limits) = reported {
            self.limits = Some(limits);
            self.reported_limits = true;
        }
        let near_rails = self.limits.map(|[low, high]| {
            let margin = (high - low) * 0.001;
            [low + margin, high - margin]
        });
        for &value in samples {
            if !value.is_finite() {
                self.invalid_samples += 1;
                continue;
            }
            let [low, high] = self.extrema.get_or_insert([value, value]);
            *low = low.min(value);
            *high = high.max(value);
            self.samples += 1;
            let delta = value - self.mean;
            self.mean += delta / self.samples as f64;
            self.squared_deviation += delta * (value - self.mean);
            if near_rails.is_some_and(|[low, high]| value <= low || value >= high) {
                self.rail_samples += 1;
            }
        }
    }

    fn report(&self) -> ChannelReport {
        let mean = (self.samples > 0).then_some(self.mean);
        let ac_rms = mean.map(|_| (self.squared_deviation / self.samples as f64).max(0.0).sqrt());
        ChannelReport {
            samples: self.samples,
            invalid_samples: self.invalid_samples,
            mean_v: mean,
            minimum_v: self.extrema.map(|limits| limits[0]),
            maximum_v: self.extrema.map(|limits| limits[1]),
            rms_v: mean.zip(ac_rms).map(|(mean, ac_rms)| mean.hypot(ac_rms)),
            ac_rms_v: ac_rms,
            peak_to_peak_v: self.extrema.map(|[low, high]| high - low),
            rail_samples: self.rail_samples,
            rail_fraction: mean.and(self.limits).map(|_| self.rail_samples as f64 / self.samples as f64),
            rail_limits_v: self.limits,
            rail_basis: if self.reported_limits {
                "reported_hardware_limits"
            } else if self.limits.is_some() {
                "configured_input_limits"
            } else {
                "unavailable"
            },
            processed_voltage: self.processed.report(),
        }
    }
}

pub struct Statistics {
    backend: String,
    frames: u64,
    bytes_read: u64,
    channels: BTreeMap<String, ChannelStats>,
    raw_voltage_available: bool,
}

impl Statistics {
    pub fn new(backend: String, channels: &[ChannelConfig]) -> Self {
        let channels = channels.iter().filter(|channel| channel.enabled).map(|channel| {
            let limits = checked_limits(channel.min_value, channel.max_value);
            (channel.name.clone(), ChannelStats { limits, ..Default::default() })
        }).collect();
        Self { backend, frames: 0, bytes_read: 0, channels, raw_voltage_available: true }
    }

    pub fn backend(&self) -> &str { &self.backend }

    /// Count the host packet once, before trigger segmentation, DSP or display.
    pub fn add(&mut self, frame: &Frame) {
        self.frames += 1;
        self.raw_voltage_available &= frame.metadata.get("dc_removed").and_then(serde_json::Value::as_bool) != Some(true);
        let ranges = frame.metadata.get("channel_hardware_ranges");
        for (name, samples) in frame.channel_names.iter().zip(&frame.volts) {
            self.bytes_read += (samples.len() * std::mem::size_of::<f64>()) as u64;
            let reported = ranges.and_then(|ranges| ranges.get(name))
                .and_then(serde_json::Value::as_array)
                .filter(|range| range.len() == 2)
                .and_then(|range| checked_limits(range[0].as_f64()?, range[1].as_f64()?));
            self.channels.entry(name.clone()).or_default().add(samples, reported);
        }
    }

    pub fn add_processed(&mut self, frame: &Frame) {
        for (name, row) in frame.channel_names.iter().zip(&frame.volts) {
            self.channels.entry(name.clone()).or_default().processed.add(row);
        }
    }

    pub fn report(&self, elapsed_seconds: f64) -> Option<Report> {
        if self.frames == 0 { return None; }
        let elapsed_seconds = elapsed_seconds.max(1e-9);
        Some(Report {
            format: "python_vna_acquisition_quality",
            backend: self.backend.clone(),
            frames: self.frames,
            elapsed_seconds,
            bytes_read: self.bytes_read,
            bytes_per_second: self.bytes_read as f64 / elapsed_seconds,
            channels: self.channels.iter().filter(|(_, stats)| stats.samples > 0 || stats.invalid_samples > 0)
                .map(|(name, stats)| (name.clone(), stats.report())).collect(),
            note: if self.raw_voltage_available { REPORT_NOTE } else {
                "来源只包含已去直流电压，统计使用文件保存的电压。设备侧采样连续性未验证。"
            },
        })
    }
}

fn checked_limits(low: f64, high: f64) -> Option<[f64; 2]> {
    let span = high - low;
    (span.is_finite() && span > 0.0).then_some([low, high])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_statistics_follow_raw_values_and_reported_hardware_rails() {
        let mut measure = Statistics::new("replay".into(), &[ChannelConfig::default()]);
        assert!(measure.report(0.0).is_none());
        let mut frame = Frame { sample_rate: 1000.0, channel_names: vec!["ai0".into(), "unmapped".into()],
            volts: vec![vec![1.0, 2.0], vec![0.0, f64::NAN]], frame_index: 0, start_unix_ns: 0,
            metadata: [("channel_hardware_ranges".into(), serde_json::json!({"ai0": [1.0, 4.0]}))].into() };
        measure.add(&frame);
        frame.volts = vec![vec![3.0, 4.0], vec![0.0, 0.0]];
        frame.metadata.clear();
        measure.add(&frame);
        let report = measure.report(2.0).unwrap();
        assert_eq!(report.frames, 2);
        assert_eq!(report.bytes_read, 64);
        assert_eq!(report.bytes_per_second, 32.0);
        let channel = &report.channels["ai0"];
        assert_eq!(channel.samples, 4);
        assert_eq!(channel.mean_v, Some(2.5));
        assert_eq!(channel.minimum_v, Some(1.0));
        assert_eq!(channel.maximum_v, Some(4.0));
        assert!((channel.rms_v.unwrap() - 7.5_f64.sqrt()).abs() < 1e-12);
        assert!((channel.ac_rms_v.unwrap() - 1.25_f64.sqrt()).abs() < 1e-12);
        assert_eq!(channel.peak_to_peak_v, Some(3.0));
        assert_eq!(channel.rail_fraction, Some(0.5));
        assert_eq!(channel.rail_limits_v, Some([1.0, 4.0]));
        assert_eq!(channel.rail_basis, "reported_hardware_limits");
        assert_eq!(report.channels["unmapped"].invalid_samples, 1);
        assert_eq!(report.channels["unmapped"].rail_fraction, None);
    }
}
