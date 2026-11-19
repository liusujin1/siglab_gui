use crate::{Error, ExcitationConfig, Result};
use std::f64::consts::TAU;

pub const MODES: [&str; 4] = ["external", "tone", "chirp", "random"];

pub(crate) fn uniform(state: &mut u64) -> f64 {
    *state = state.wrapping_add(0x9e3779b97f4a7c15);
    let mut mixed = *state;
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d049bb133111eb);
    (((mixed ^ (mixed >> 31)) >> 12) as f64 + 0.5) / (1u64 << 52) as f64
}

pub fn validate(config: &ExcitationConfig, sample_rate: f64, count: usize) -> Result<()> {
    if !sample_rate.is_finite() || sample_rate <= 0. || !(2..=1_048_576).contains(&count) {
        return Err(Error::Invalid("激励采样率或帧长无效".into()));
    }
    if !MODES.contains(&config.mode.as_str())
        || !(0. ..=10.).contains(&config.amplitude)
        || !(-10. ..=10.).contains(&config.offset)
    {
        return Err(Error::Invalid("激励模式、幅值或偏置无效".into()));
    }
    let valid_frequency = |frequency: f64| frequency > 0. && frequency < sample_rate / 2.;
    let valid = match config.mode.as_str() {
        "tone" => valid_frequency(config.tone_hz),
        "chirp" => valid_frequency(config.chirp_start_hz) && valid_frequency(config.chirp_stop_hz),
        _ => true,
    };
    if !valid {
        return Err(Error::Invalid("激励频率必须大于零且低于当前采样率的一半".into()));
    }
    Ok(())
}

pub fn generate(config: &ExcitationConfig, sample_rate: f64, count: usize) -> Result<Vec<f64>> {
    validate(config, sample_rate, count)?;
    let clip = |value: f64| (config.amplitude * value + config.offset).clamp(-10., 10.);
    match config.mode.as_str() {
        "tone" => {
            let phase_step = TAU * (config.tone_hz / sample_rate);
            Ok((0..count).map(|index| clip((phase_step * index as f64).sin())).collect())
        }
        "chirp" => {
            let start_step = TAU * (config.chirp_start_hz / sample_rate);
            let log_ratio = config.chirp_stop_hz.ln() - config.chirp_start_hz.ln();
            let duration_samples = (count - 1) as f64;
            Ok((0..count).map(|index| {
                let sample = index as f64;
                let argument = log_ratio * (sample / duration_samples);
                let phase = if argument == 0. {
                    start_step * sample
                } else if argument > 1. {
                    let frequency = (config.chirp_start_hz.ln() + argument).exp();
                    TAU * (frequency / sample_rate) * sample * (-(-argument).exp_m1() / argument)
                } else {
                    start_step * sample * (argument.exp_m1() / argument)
                };
                clip(phase.cos())
            }).collect())
        }
        "random" => {
            let mut state = config.random_seed;
            let mut values = Vec::with_capacity(count);
            while values.len() < count {
                let radius = (-2. * uniform(&mut state).ln()).sqrt();
                let (sine, cosine) = (TAU * uniform(&mut state)).sin_cos();
                values.push(clip(radius * cosine));
                if values.len() < count { values.push(clip(radius * sine)); }
            }
            Ok(values)
        }
        _ => Ok(vec![config.offset; count]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_chirp_and_gaussian_modes_validate_and_clip() {
        let mut config = ExcitationConfig { mode: "tone".into(), tone_hz: 1.,
            amplitude: 4., offset: 8., ..Default::default() };
        for (actual, expected) in generate(&config, 4., 5).unwrap().iter().zip([8., 10., 8., 4., 8.]) {
            assert!((actual - expected).abs() < 1e-12);
        }
        config.tone_hz = 2.;
        assert!(generate(&config, 4., 5).is_err());
        config.mode = "chirp".into();
        config.chirp_start_hz = 1.;
        config.chirp_stop_hz = 1.;
        config.amplitude = 1.;
        config.offset = 0.;
        let expected = [1., 0., -1., 0., 1.];
        for (actual, expected) in generate(&config, 4., 5).unwrap().iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-12);
        }
        config.mode = "random".into();
        let values = generate(&config, 10_000., 10_001).unwrap();
        assert_eq!(values, generate(&config, 10_000., 10_001).unwrap());
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let mean_square = values.iter().map(|v| v * v).sum::<f64>() / values.len() as f64;
        assert!(mean.abs() < 0.04 && (mean_square - 1.).abs() < 0.05);
        config.random_seed = u64::MAX;
        assert_ne!(values, generate(&config, 10_000., 10_001).unwrap());
    }
}
