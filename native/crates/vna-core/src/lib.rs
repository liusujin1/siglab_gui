use std::collections::BTreeMap;

pub const BASELINE_VERSION: &str = "3.2.41";
pub const PREVIEW_VERSION: &str = "0.1.0";
pub const MAX_CHANNELS: usize = 64;
pub const MAX_FRAME_VALUES: usize = 4_194_304;

#[derive(Clone, Debug, PartialEq)]
pub struct ChannelConfig {
    pub name: String,
    pub engineering_unit: String,
    pub units_per_volt: f64,
    pub offset: f64,
}

impl ChannelConfig {
    pub fn voltage(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            engineering_unit: "V".into(),
            units_per_volt: 1.0,
            offset: 0.0,
        }
    }
}

/// Raw volts remain immutable; derived engineering values are a separate type.
#[derive(Clone, Debug, PartialEq)]
pub struct RawFrame {
    pub actual_sample_rate: f64,
    pub sequence: u64,
    pub first_sample: u64,
    pub channel_names: Vec<String>,
    pub volts: Vec<Vec<f64>>,
    pub metadata: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub struct EngineeringFrame {
    pub actual_sample_rate: f64,
    pub sequence: u64,
    pub channel_names: Vec<String>,
    pub units: Vec<String>,
    pub values: Vec<Vec<f64>>,
}

impl RawFrame {
    pub fn validate(&self) -> Result<(), String> {
        if !self.actual_sample_rate.is_finite() || self.actual_sample_rate <= 0.0 {
            return Err("Actual sample rate must be finite and positive".into());
        }
        if self.channel_names.is_empty()
            || self.channel_names.len() > MAX_CHANNELS
            || self.channel_names.len() != self.volts.len()
        {
            return Err("Invalid channel count or channel order".into());
        }
        let samples = self.volts[0].len();
        if samples < 2 || samples > MAX_FRAME_VALUES / self.volts.len() {
            return Err("Frame sample count is outside the supported bounds".into());
        }
        for (index, name) in self.channel_names.iter().enumerate() {
            if name.is_empty() || self.channel_names[..index].contains(name) {
                return Err("Channel names must be nonempty and unique".into());
            }
        }
        if self
            .volts
            .iter()
            .any(|row| row.len() != samples || row.iter().any(|value| !value.is_finite()))
        {
            return Err("Frame contains mismatched channels or nonfinite samples".into());
        }
        self.first_sample
            .checked_add(samples as u64)
            .ok_or("Frame sample index overflow")?;
        Ok(())
    }

    pub fn engineering(&self, channels: &[ChannelConfig]) -> Result<EngineeringFrame, String> {
        self.validate()?;
        if channels.len() != self.channel_names.len() {
            return Err("Calibration channel count does not match frame".into());
        }
        let mut values = Vec::with_capacity(channels.len());
        for ((name, samples), config) in self.channel_names.iter().zip(&self.volts).zip(channels) {
            if *name != config.name
                || !config.units_per_volt.is_finite()
                || config.units_per_volt <= 0.0
                || !config.offset.is_finite()
            {
                return Err("Invalid calibration or reordered channels".into());
            }
            let row: Vec<_> = samples
                .iter()
                .map(|volts| volts * config.units_per_volt + config.offset)
                .collect();
            if row.iter().any(|v| !v.is_finite()) {
                return Err("Engineering conversion overflow".into());
            }
            values.push(row);
        }
        Ok(EngineeringFrame {
            actual_sample_rate: self.actual_sample_rate,
            sequence: self.sequence,
            channel_names: self.channel_names.clone(),
            units: channels
                .iter()
                .map(|c| c.engineering_unit.clone())
                .collect(),
            values,
        })
    }
}

/// Display-only min/max reduction. Each bucket keeps both extremes in time order.
pub fn peak_envelope(values: &[f64], columns: usize) -> Vec<(usize, f64)> {
    if columns == 0 || values.is_empty() {
        return Vec::new();
    }
    if values.len() <= columns.saturating_mul(2) {
        return values.iter().copied().enumerate().collect();
    }
    let mut output = Vec::with_capacity(columns * 2);
    for bucket in 0..columns {
        let start = bucket * values.len() / columns;
        let end = (bucket + 1) * values.len() / columns;
        let mut low = start;
        let mut high = start;
        for index in start..end {
            if values[index] < values[low] {
                low = index;
            }
            if values[index] > values[high] {
                high = index;
            }
        }
        if low <= high {
            output.push((low, values[low]));
            if low != high {
                output.push((high, values[high]));
            }
        } else {
            output.push((high, values[high]));
            output.push((low, values[low]));
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn frame() -> RawFrame {
        RawFrame {
            actual_sample_rate: 2048.0,
            sequence: 7,
            first_sample: 128,
            channel_names: vec!["ai1".into()],
            volts: vec![vec![1.0, -2.0]],
            metadata: BTreeMap::new(),
        }
    }

    #[test]
    fn engineering_conversion_preserves_raw_data_and_channel_order() {
        let raw = frame();
        let mut config = ChannelConfig::voltage("ai1");
        config.units_per_volt = 10.0;
        config.offset = 1.0;
        let result = raw.engineering(&[config]).unwrap();
        assert_eq!(result.values[0], [11.0, -19.0]);
        assert_eq!(raw.volts[0], [1.0, -2.0]);
        assert_eq!(result.actual_sample_rate, raw.actual_sample_rate);
        assert!(raw.engineering(&[ChannelConfig::voltage("ai0")]).is_err());
    }

    #[test]
    fn bad_rates_shapes_values_and_duplicate_channels_are_rejected() {
        let mut raw = frame();
        raw.actual_sample_rate = f64::NAN;
        assert!(raw.validate().is_err());
        raw.actual_sample_rate = 2048.0;
        raw.volts[0][0] = f64::INFINITY;
        assert!(raw.validate().is_err());
        raw.volts[0][0] = 0.0;
        raw.channel_names.push("ai1".into());
        raw.volts.push(vec![0.0, 0.0]);
        assert!(raw.validate().is_err());
    }

    #[test]
    fn envelope_preserves_single_sample_hits_without_changing_source() {
        let mut signal = vec![0.0; 100_000];
        signal[50001] = 200.0;
        signal[50002] = -100.0;
        let reduced = peak_envelope(&signal, 600);
        assert!(reduced.len() <= 1200);
        assert!(reduced.contains(&(50001, 200.0)));
        assert!(reduced.contains(&(50002, -100.0)));
        assert!(reduced.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(signal.len(), 100_000);
    }
}
