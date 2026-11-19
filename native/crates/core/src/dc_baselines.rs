use crate::{trigger::round_even, ChannelConfig, Frame, SessionConfig};
use serde_json::Value;
use std::collections::{BTreeMap, VecDeque};

#[derive(Default)]
pub struct Memory {
    channels: BTreeMap<String, Remembered>,
}

struct Remembered {
    identity: Value,
    baseline: Option<f64>,
    window: Window,
}

#[derive(Default)]
struct Window {
    means: VecDeque<Option<f64>>,
    count: usize,
    sum: f64,
    invalid: bool,
}

impl Memory {
    pub fn clear(&mut self) { self.channels.clear(); }

    pub fn begin(&mut self, first: &Frame) -> BTreeMap<String, f64> {
        let mut baselines = BTreeMap::new();
        let Some(identities) = first.metadata.get("usb_dc_identities") else { return baselines; };
        for name in &first.channel_names {
            let Some(identity) = identities.get(name) else { continue; };
            let entry = self.channels.entry(name.clone()).or_insert_with(|| Remembered {
                identity: identity.clone(), baseline: None, window: Window::default(),
            });
            if entry.identity != *identity {
                entry.identity = identity.clone();
                entry.baseline = None;
            }
            entry.window = Window::default();
            if let Some(value) = entry.baseline { baselines.insert(name.clone(), value); }
        }
        baselines
    }

    pub fn observe(&mut self, packet: &Frame, skip: usize) {
        let Some(identities) = packet.metadata.get("usb_dc_identities") else { return; };
        let block_size = round_even(packet.sample_rate * 0.1).max(1.0) as usize;
        let history = round_even(2.0 * packet.sample_rate / block_size as f64).max(1.0) as usize;
        let minimum = (packet.sample_rate / block_size as f64).ceil() as usize;
        let Some(rails) = packet.metadata.get("usb_adc_rails") else { return; };
        for (name, samples) in packet.channel_names.iter().zip(&packet.volts) {
            let Some(entry) = self.channels.get_mut(name).filter(|entry| identities.get(name) == Some(&entry.identity))
                else { continue; };
            let range = &rails[name];
            let (Some(low), Some(high)) = (range[0].as_f64(), range[1].as_f64()) else { continue; };
            if low >= high { continue; }
            if let Some(baseline) = entry.window.add(&samples[skip.min(samples.len())..], low, high, block_size, history, minimum) {
                entry.baseline = Some(baseline);
            }
        }
    }
}

impl Window {
    fn add(&mut self, mut values: &[f64], low: f64, high: f64, size: usize, history: usize,
        minimum: usize) -> Option<f64> {
        let mut completed = false;
        while !values.is_empty() {
            let count = values.len().min(size - self.count);
            let (block, rest) = values.split_at(count);
            for &value in block {
                if value.is_finite() && value > low && value < high { self.sum += value; }
                else { self.invalid = true; }
            }
            self.count += count;
            values = rest;
            if self.count == size {
                if self.means.len() == history { self.means.pop_front(); }
                self.means.push_back((!self.invalid && self.sum.is_finite()).then_some(self.sum / size as f64));
                self.count = 0;
                self.sum = 0.0;
                self.invalid = false;
                completed = true;
            }
        }
        if !completed { return None; }
        let mut means: Vec<_> = self.means.iter().copied().flatten().collect();
        if means.len() < minimum { return None; }
        means.sort_unstable_by(f64::total_cmp);
        Some(means[(means.len() - 1) / 2] * 0.5 + means[means.len() / 2] * 0.5)
    }
}

/// The live USB host measures this prefix across all ADC inputs, including disabled channels.
pub fn packet_zero_prefix(packet: &Frame) -> usize {
    let Some(start) = packet.metadata.get("sample_start_index").and_then(Value::as_u64) else { return 0; };
    let Some(info) = packet.metadata.get("startup_zero_prefix")
        .filter(|info| info["policy"] == crate::dc_stream::STARTUP_ZERO_POLICY) else { return 0; };
    info["samples"].as_u64().unwrap_or(0).saturating_sub(start).min(packet.volts[0].len() as u64) as usize
}

pub fn apply_usb_defaults(session: &mut SessionConfig) {
    let default_cutoff = ChannelConfig::default().dc_removal_cutoff_hz;
    for channel in &mut session.ai_channels {
        if !channel.dc_removal_configured && channel.dc_removal_cutoff_hz == default_cutoff {
            channel.dc_removal_enabled = channel.coupling == "bias";
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn packet(start: u64, volts: Vec<Vec<f64>>, mode: &str) -> Frame {
        Frame {
            sample_rate: 1000.0, channel_names: vec!["ai0".into(), "ai1".into()], volts,
            frame_index: 0, start_unix_ns: 0, metadata: [
                ("usb_dc_identities".into(), json!({"ai0": ["unit1", mode], "ai1": ["unit1", "dc"]})),
                ("usb_adc_rails".into(), json!({"ai0": [-10.0, 10.0], "ai1": [-10.0, 10.0]})),
                ("sample_start_index".into(), json!(start)),
                ("startup_zero_prefix".into(), json!({
                    "policy": crate::dc_stream::STARTUP_ZERO_POLICY, "samples": 101, "complete": start > 0
                })),
            ].into(),
        }
    }

    #[test]
    fn startup_rails_and_invalid_blocks_are_excluded_and_changes_invalidate_only_their_channel() {
        let mut memory = Memory::default();
        let initial = packet(0, vec![vec![0.0; 100], vec![0.0; 100]], "bias");
        assert!(memory.begin(&initial).is_empty());
        memory.observe(&initial, packet_zero_prefix(&initial));
        let mut first = packet(100, vec![vec![3.0; 901], vec![4.0; 901]], "bias");
        first.volts[0][0] = 0.0;
        first.volts[1][0] = 0.0;
        first.volts[0][1] = 10.0;
        first.volts[0][101] = f64::NAN;
        assert_eq!(packet_zero_prefix(&first), 1);
        memory.observe(&first, 1);
        assert!(memory.channels.values().all(|entry| entry.baseline.is_none()));
        let second = packet(1001, vec![vec![3.0; 301], vec![4.0; 301]], "bias");
        memory.observe(&second, 0);
        assert_eq!(memory.channels["ai0"].baseline, Some(3.0));
        assert_eq!(memory.channels["ai1"].baseline, Some(4.0));
        let tail = packet(1302, vec![vec![2.0; 20_000]; 2], "bias");
        memory.observe(&tail, 0);
        assert!(memory.channels.values().all(|entry| entry.window.means.len() == 20));
        assert_eq!(memory.begin(&initial), [("ai0".into(), 2.0), ("ai1".into(), 2.0)].into());
        let new_mode = packet(0, vec![vec![0.0]; 2], "dc");
        assert_eq!(memory.begin(&new_mode), [("ai1".into(), 2.0)].into());
        memory.clear();
        assert!(memory.begin(&new_mode).is_empty());
    }

    #[test]
    fn usb_defaults_enable_bias_and_keep_explicit_cutoffs_and_opt_out() {
        let mut session = SessionConfig::default();
        session.ai_channels[0].coupling = "bias".into();
        session.ai_channels[1].coupling = "dc".into();
        session.ai_channels[1].dc_removal_enabled = true;
        session.ai_channels[2].coupling = "bias".into();
        session.ai_channels[2].dc_removal_configured = true;
        session.ai_channels[3].coupling = "dc".into();
        session.ai_channels[3].dc_removal_enabled = true;
        session.ai_channels[3].dc_removal_cutoff_hz = 2.0;
        apply_usb_defaults(&mut session);
        assert_eq!(session.ai_channels.iter().map(|channel| channel.dc_removal_enabled).collect::<Vec<_>>(),
            [true, false, false, true]);
    }
}
