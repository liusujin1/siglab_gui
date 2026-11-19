use crate::{filter::DcRemoval, ChannelConfig, Error, Frame, Result};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const STARTUP_ZERO_POLICY: &str = "usb2404_all_adc_zero_v1";

struct ChannelFilter {
    filter: DcRemoval,
    cutoff: f64,
    baseline: Option<f64>,
}

enum Startup {
    Live,
    Fixed(u64),
    Detect,
    Done,
}

pub struct DcStream {
    filters: BTreeMap<String, ChannelFilter>,
    startup: Option<Startup>,
    prefix_samples: u64,
    warning: Option<&'static str>,
    startup_channels: Vec<String>,
}

impl DcStream {
    pub fn open(channels: &[ChannelConfig], first: &Frame,
        live: Option<&BTreeMap<String, f64>>) -> Result<Self> {
        let mut filters = BTreeMap::new();
        let recorded = &first.metadata;
        let already_processed = recorded.get("dc_removed").and_then(Value::as_bool) == Some(true);
        if !already_processed {
            for channel in channels.iter().filter(|channel| channel.enabled && channel.dc_removal_enabled) {
                let baseline = match live {
                    Some(baselines) => baselines.get(&channel.name).copied(),
                    None => recorded.get("dc_removal").map(|value| &value["channels"][&channel.name])
                        .filter(|entry| entry["initialization"] == "cached_baseline_steady_state")
                        .and_then(|entry| entry["initial_baseline_v"].as_f64()),
                };
                let cutoff = channel.dc_removal_cutoff_hz;
                let filter = DcRemoval::new(first.sample_rate, cutoff, baseline).map_err(|_| {
                    Error::Invalid(format!("{} 自动去直流截止频率必须大于 0 且小于 {:.6} Hz",
                        channel.name, first.sample_rate / 2.0))
                })?;
                filters.insert(channel.name.clone(), ChannelFilter { filter, cutoff, baseline });
            }
        }
        let mut warning = None;
        let startup_channels = recorded.get("startup_zero_prefix").and_then(|info| info["channels"].as_array())
            .map(|names| names.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_else(|| first.channel_names.clone());
        let startup = recorded.get("startup_zero_prefix")
            .filter(|info| !filters.is_empty() && info["policy"] == STARTUP_ZERO_POLICY)
            .and_then(|info| {
                if live.is_some() { return Some(Startup::Live); }
                let origin = recorded.get("recording_source_sample_start").and_then(Value::as_u64).unwrap_or(0);
                if let Some(count) = info["samples"].as_u64().filter(|_| info["complete"] == true) {
                    return Some(Startup::Fixed(count.saturating_sub(origin)));
                }
                if origin == 0 && info["channels"].as_array().is_some_and(|names| {
                    names.len() == first.channel_names.len()
                        && first.channel_names.iter().all(|name| names.iter().any(|value| value.as_str() == Some(name)))
                }) {
                    return Some(Startup::Detect);
                }
                warning = Some("启动零段信息不完整，请连同 manifest.json 打开原始记录目录");
                None
            });
        Ok(Self { filters, startup, prefix_samples: 0, warning, startup_channels })
    }

    pub fn apply(&mut self, source: &Frame) -> Result<Option<Frame>> {
        if self.filters.is_empty() { return Ok(None); }
        let count = source.volts[0].len();
        let prefix = match self.startup {
            Some(Startup::Live) => crate::dc_baselines::packet_zero_prefix(source),
            Some(Startup::Fixed(remaining)) => remaining.min(count as u64) as usize,
            Some(Startup::Detect) => (0..count)
                .take_while(|&index| source.volts.iter().all(|row| row[index] == 0.0)).count(),
            _ => 0,
        };
        if prefix > 0 && source.volts.iter().any(|row| row[..prefix].iter().any(|value| *value != 0.0)) {
            return Err(Error::Invalid("记录标记的启动零段含有非零样本".into()));
        }
        self.startup = match self.startup {
            Some(Startup::Live) => Some(Startup::Live),
            Some(Startup::Fixed(remaining)) if remaining > prefix as u64 => Some(Startup::Fixed(remaining - prefix as u64)),
            Some(Startup::Detect) if prefix == count => Some(Startup::Detect),
            Some(_) => Some(Startup::Done),
            None => None,
        };
        self.prefix_samples += prefix as u64;
        let mut frame = source.clone();
        for (name, row) in frame.channel_names.iter().zip(&mut frame.volts) {
            if let Some(channel) = self.filters.get_mut(name) {
                channel.filter.process_in_place(&mut row[prefix..])?;
            }
        }
        let settings: BTreeMap<_, _> = self.filters.iter().map(|(name, channel)| {
            let mut entry = json!({
                "cutoff_hz": channel.cutoff,
                "initialization": if channel.baseline.is_some() {
                    "cached_baseline_steady_state"
                } else { "first_sample_steady_state" },
            });
            if let Some(baseline) = channel.baseline { entry["initial_baseline_v"] = json!(baseline); }
            (name, entry)
        }).collect();
        frame.metadata.insert("dc_removal".into(), json!({
            "method": "butterworth_highpass", "order": 1,
            "initialization": if self.filters.values().any(|channel| channel.baseline.is_some()) {
                "per_channel_steady_state"
            } else { "first_sample_steady_state" },
            "channels": settings,
        }));
        frame.metadata.insert("dc_removed".into(), json!(true));
        frame.metadata.insert("raw_voltage_available".into(), json!(true));
        if let Some(startup) = &self.startup {
            let complete = if matches!(startup, Startup::Live) {
                source.metadata.get("startup_zero_prefix").is_some_and(|info| info["complete"] == true)
            } else { matches!(startup, Startup::Done) };
            frame.metadata.insert("startup_zero_prefix".into(), json!({
                "policy": STARTUP_ZERO_POLICY, "samples": self.prefix_samples,
                "channels": self.startup_channels, "complete": complete,
            }));
        }
        if let Some(warning) = self.warning {
            let combined = frame.metadata.get("replay_warning").and_then(Value::as_str)
                .map_or_else(|| warning.to_owned(), |prior| format!("{prior}；{warning}"));
            frame.metadata.insert("replay_warning".into(), json!(combined));
        }
        Ok(Some(frame))
    }
}
