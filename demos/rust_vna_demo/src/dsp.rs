use rustfft::{num_complex::Complex, Fft, FftPlanner};
use std::f64::consts::PI;
use std::sync::Arc;

pub const CHANNELS: usize = 4;
pub const SAMPLES: usize = 2048;
pub const SAMPLE_RATE: f64 = 4096.0;

pub struct Spectrum {
    fft: Arc<dyn Fft<f64>>,
    buffer: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
    window: Vec<f64>,
    scale: f64,
}

impl Spectrum {
    pub fn new() -> Self {
        let fft = FftPlanner::new().plan_fft_forward(SAMPLES);
        let window: Vec<_> = (0..SAMPLES)
            .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f64 / SAMPLES as f64).cos())
            .collect();
        let scale = SAMPLE_RATE * window.iter().map(|w| w * w).sum::<f64>();
        Self {
            scratch: vec![Complex::default(); fft.get_inplace_scratch_len()],
            fft,
            buffer: vec![Complex::default(); SAMPLES],
            window,
            scale,
        }
    }

    pub fn calculate(&mut self, samples: &[f64], output: &mut [f64]) {
        assert_eq!(samples.len(), SAMPLES);
        assert_eq!(output.len(), SAMPLES / 2 + 1);
        let mean = samples.iter().sum::<f64>() / SAMPLES as f64;
        for (i, sample) in samples.iter().enumerate() {
            self.buffer[i] = Complex::new((sample - mean) * self.window[i], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
        for (i, value) in output.iter_mut().enumerate() {
            let sided = if i == 0 || i == SAMPLES / 2 { 1.0 } else { 2.0 };
            *value = self.buffer[i].norm_sqr() * sided / self.scale;
        }
    }
}

pub struct Simulation {
    pub signals: [Vec<f64>; CHANNELS],
    pub psd: [Vec<f64>; CHANNELS],
    pub average: bool,
    pub average_count: u64,
    pub frequency: f64,
    pub amplitude: f64,
    pub samples_generated: u64,
    spectrum: Spectrum,
    current_psd: Vec<f64>,
    noise: u32,
}

impl Simulation {
    pub fn new() -> Self {
        let mut result = Self {
            signals: std::array::from_fn(|_| vec![0.0; SAMPLES]),
            psd: std::array::from_fn(|_| vec![0.0; SAMPLES / 2 + 1]),
            average: false,
            average_count: 0,
            frequency: 48.0,
            amplitude: 1.0,
            samples_generated: 0,
            spectrum: Spectrum::new(),
            current_psd: vec![0.0; SAMPLES / 2 + 1],
            noise: 0x1234_5678,
        };
        result.advance(SAMPLES);
        result
    }

    pub fn reset_average(&mut self) {
        self.average_count = 0;
    }

    pub fn advance(&mut self, count: usize) {
        let count = count.min(SAMPLES);
        for signal in &mut self.signals {
            signal.copy_within(count.., 0);
        }
        for i in 0..count {
            let t = self.samples_generated as f64 / SAMPLE_RATE;
            for channel in 0..CHANNELS {
                self.noise = self.noise.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (self.noise as f64 / u32::MAX as f64 - 0.5) * 0.055;
                let frequency = self.frequency * (1.0 + channel as f64 * 0.45);
                let phase = channel as f64 * 0.65;
                let gain = self.amplitude * (1.0 - channel as f64 * 0.12);
                self.signals[channel][SAMPLES - count + i] = gain
                    * ((2.0 * PI * frequency * t + phase).sin()
                        + 0.18 * (2.0 * PI * frequency * 2.0 * t + phase).sin()
                        + noise);
            }
            self.samples_generated += 1;
        }
        let next_count = if self.average { self.average_count + 1 } else { 1 };
        for channel in 0..CHANNELS {
            self.spectrum
                .calculate(&self.signals[channel], &mut self.current_psd);
            for (target, value) in self.psd[channel].iter_mut().zip(&self.current_psd) {
                *target += (*value - *target) / next_count as f64;
            }
        }
        self.average_count = next_count;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sine_psd_has_correct_peak_and_integrated_power() {
        let samples: Vec<_> = (0..SAMPLES)
            .map(|i| (2.0 * PI * 128.0 * i as f64 / SAMPLE_RATE).sin())
            .collect();
        let mut psd = vec![0.0; SAMPLES / 2 + 1];
        Spectrum::new().calculate(&samples, &mut psd);
        let peak = psd.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
        assert_eq!(peak, 64);
        let power = psd.iter().sum::<f64>() * SAMPLE_RATE / SAMPLES as f64;
        assert!((power - 0.5).abs() < 1e-10, "integrated PSD: {power}");
    }

    #[test]
    fn psd_removes_dc_and_never_produces_negative_power() {
        let mut psd = vec![1.0; SAMPLES / 2 + 1];
        Spectrum::new().calculate(&vec![12.0; SAMPLES], &mut psd);
        assert!(psd.iter().all(|v| v.is_finite() && v.abs() < 1e-20));
    }

    #[test]
    fn averaging_changes_psd_without_freezing_time_signals() {
        let mut simulation = Simulation::new();
        simulation.average = true;
        simulation.reset_average();
        simulation.advance(128);
        let before_signal = simulation.signals[0].clone();
        let before_psd = simulation.psd[0].clone();
        simulation.advance(128);
        assert_eq!(simulation.average_count, 2);
        assert_ne!(simulation.signals[0], before_signal);
        assert_ne!(simulation.psd[0], before_psd);
        assert!(simulation.psd.iter().flatten().all(|v| v.is_finite() && *v >= 0.0));
        simulation.reset_average();
        simulation.advance(128);
        assert_eq!(simulation.average_count, 1);
    }

    #[test]
    fn generated_channels_have_separate_fundamental_peaks() {
        let simulation = Simulation::new();
        for channel in 0..CHANNELS {
            let peak = simulation.psd[channel].iter().enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
            let measured = peak as f64 * SAMPLE_RATE / SAMPLES as f64;
            let expected = simulation.frequency * (1.0 + channel as f64 * 0.45);
            assert!((measured - expected).abs() <= SAMPLE_RATE / SAMPLES as f64);
        }
    }
}
