pub use rustfft::num_complex::Complex64;
use rustfft::{Fft, FftPlanner};
use std::{f64::consts::PI, sync::Arc};
use vna_core::RawFrame;

#[derive(Clone, Copy, Debug)]
pub enum Window {
    Boxcar,
    HannPeriodic,
    HannSymmetric,
}

pub struct Spectrum {
    size: usize,
    rate: f64,
    fft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    buffer: Vec<Complex64>,
    scratch: Vec<Complex64>,
    coherent_gain: f64,
    density_scale: f64,
}

#[derive(Clone, Debug)]
pub struct ChannelSpectrum {
    pub rms_fft: Vec<Complex64>,
    pub psd: Vec<f64>,
}

impl Spectrum {
    pub fn new(size: usize, rate: f64, window: Window) -> Result<Self, String> {
        if !(2..=vna_core::MAX_FRAME_VALUES).contains(&size) || !rate.is_finite() || rate <= 0.0 {
            return Err("Invalid FFT size or sample rate".into());
        }
        let weights: Vec<_> = (0..size)
            .map(|i| match window {
                Window::Boxcar => 1.0,
                Window::HannPeriodic => 0.5 - 0.5 * (2.0 * PI * i as f64 / size as f64).cos(),
                Window::HannSymmetric => {
                    0.5 - 0.5 * (2.0 * PI * i as f64 / (size - 1) as f64).cos()
                }
            })
            .collect();
        let coherent_gain = weights.iter().sum::<f64>();
        let density_scale = rate * weights.iter().map(|v| v * v).sum::<f64>();
        if !coherent_gain.is_finite()
            || !density_scale.is_finite()
            || coherent_gain <= 0.0
            || density_scale <= 0.0
        {
            return Err("Window has zero energy".into());
        }
        let fft = FftPlanner::new().plan_fft_forward(size);
        Ok(Self {
            size,
            rate,
            scratch: vec![Complex64::default(); fft.get_inplace_scratch_len()],
            fft,
            window: weights,
            buffer: vec![Complex64::default(); size],
            coherent_gain,
            density_scale,
        })
    }

    pub fn frequencies(&self) -> Vec<f64> {
        (0..=self.size / 2)
            .map(|i| i as f64 * self.rate / self.size as f64)
            .collect()
    }

    pub fn calculate(&mut self, values: &[f64], detrend: bool) -> Result<ChannelSpectrum, String> {
        if values.len() != self.size || values.iter().any(|v| !v.is_finite()) {
            return Err("FFT samples must be finite and match configured size".into());
        }
        let mean = if detrend {
            values.iter().map(|v| v / self.size as f64).sum::<f64>()
        } else {
            0.0
        };
        for (i, value) in values.iter().enumerate() {
            self.buffer[i] = Complex64::new((value - mean) * self.window[i], 0.0);
        }
        self.fft
            .process_with_scratch(&mut self.buffer, &mut self.scratch);
        let mut rms_fft = Vec::with_capacity(self.size / 2 + 1);
        let mut psd = Vec::with_capacity(rms_fft.capacity());
        for i in 0..=self.size / 2 {
            let sides: f64 = if i == 0 || (self.size % 2 == 0 && i == self.size / 2) {
                1.0
            } else {
                2.0
            };
            rms_fft.push(self.buffer[i] * (sides.sqrt() / self.coherent_gain));
            psd.push(self.buffer[i].norm_sqr() * sides / self.density_scale);
        }
        if rms_fft
            .iter()
            .any(|v| !v.re.is_finite() || !v.im.is_finite())
            || psd.iter().any(|v| !v.is_finite())
        {
            return Err("Spectrum exceeded floating point range".into());
        }
        Ok(ChannelSpectrum { rms_fft, psd })
    }
}

#[derive(Clone, Debug)]
pub struct Measurement {
    pub frequencies: Vec<f64>,
    pub psd: Vec<Vec<f64>>,
    pub cross: Vec<Vec<Complex64>>,
    pub frf: Vec<Vec<Complex64>>,
    pub coherence: Vec<Vec<f64>>,
    pub average_count: u64,
}

/// Accumulate auto/cross spectra first; derive FRF and coherence afterwards.
pub struct Processor {
    fft: Spectrum,
    channels: Vec<String>,
    result: Measurement,
}

impl Processor {
    pub fn new(frame: &RawFrame, window: Window) -> Result<Self, String> {
        frame.validate()?;
        let fft = Spectrum::new(frame.volts[0].len(), frame.actual_sample_rate, window)?;
        Ok(Self {
            channels: frame.channel_names.clone(),
            result: Measurement {
                frequencies: fft.frequencies(),
                psd: vec![],
                cross: vec![],
                frf: vec![],
                coherence: vec![],
                average_count: 0,
            },
            fft,
        })
    }

    pub fn process(&mut self, frame: &RawFrame, average: bool) -> Result<Measurement, String> {
        frame.validate()?;
        if frame.actual_sample_rate != self.fft.rate || frame.channel_names != self.channels {
            return Err("Rate or channel order changed during measurement".into());
        }
        let spectra: Vec<_> = frame
            .volts
            .iter()
            .map(|row| self.fft.calculate(row, true))
            .collect::<Result<_, _>>()?;
        let count = if average {
            self.result
                .average_count
                .checked_add(1)
                .ok_or("Average count overflow")?
        } else {
            1
        };
        if self.result.psd.is_empty() {
            self.result.psd = spectra.iter().map(|s| vec![0.0; s.psd.len()]).collect();
            self.result.cross = spectra
                .iter()
                .map(|s| vec![Complex64::default(); s.psd.len()])
                .collect();
        }
        for (channel, spectrum) in spectra.iter().enumerate() {
            for bin in 0..spectrum.psd.len() {
                let reference = spectra[0].rms_fft[bin];
                let response = spectrum.rms_fft[bin];
                // PSD scaling must also apply to the complex cross spectrum.
                let cross = if reference.norm_sqr() > 0.0 {
                    reference.conj() * response * (spectra[0].psd[bin] / reference.norm_sqr())
                } else {
                    Complex64::default()
                };
                self.result.psd[channel][bin] +=
                    (spectrum.psd[bin] - self.result.psd[channel][bin]) / count as f64;
                let target = &mut self.result.cross[channel][bin];
                *target += (cross - *target) / count as f64;
            }
        }
        self.result.frf = spectra
            .iter()
            .enumerate()
            .map(|(ch, s)| {
                (0..s.psd.len())
                    .map(|bin| {
                        let denominator = self.result.psd[0][bin];
                        if denominator > 0.0 {
                            self.result.cross[ch][bin] / denominator
                        } else {
                            Complex64::default()
                        }
                    })
                    .collect()
            })
            .collect();
        self.result.coherence = spectra
            .iter()
            .enumerate()
            .map(|(ch, s)| {
                (0..s.psd.len())
                    .map(|bin| {
                        let denominator = self.result.psd[0][bin] * self.result.psd[ch][bin];
                        if denominator > 0.0 {
                            self.result.cross[ch][bin].norm_sqr() / denominator
                        } else {
                            0.0
                        }
                    })
                    .collect()
            })
            .collect();
        self.result.average_count = count;
        Ok(self.result.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn odd_and_even_fft_have_correct_rms_and_power() {
        for n in [1023, 1024] {
            let data: Vec<_> = (0..n)
                .map(|i| (2.0 * PI * 32.0 * i as f64 / n as f64).sin())
                .collect();
            let mut fft = Spectrum::new(n, n as f64, Window::Boxcar).unwrap();
            let output = fft.calculate(&data, false).unwrap();
            assert!((output.psd.iter().sum::<f64>() - 0.5).abs() < 1e-12);
            assert!((output.rms_fft[32].norm() - 0.5_f64.sqrt()).abs() < 1e-12);
        }
    }

    #[test]
    fn invalid_shapes_and_zero_energy_windows_fail_cleanly() {
        assert!(Spectrum::new(1, 100.0, Window::Boxcar).is_err());
        assert!(Spectrum::new(2, 100.0, Window::HannSymmetric).is_err());
        let mut fft = Spectrum::new(4, 100.0, Window::Boxcar).unwrap();
        assert!(fft.calculate(&[0.0; 3], true).is_err());
        assert!(fft.calculate(&[f64::NAN; 4], true).is_err());
        assert!(fft.calculate(&[f64::MAX; 4], false).is_err());
    }
}
