use super::{psd_projection, Matrix, MatrixSpectrum};
use crate::dsp;
use crate::numpy_pcg64::Pcg64;
use crate::resample::visible_psd_time::preview_grid;
use crate::{Error, Result};
use nalgebra::{linalg::SymmetricEigen, DVector};
use num_complex::Complex64;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct JointPreview {
    pub sample_rate: f64,
    pub channels: Vec<Vec<f64>>,
}

pub fn synthesize_joint_preview(
    spectrum: &MatrixSpectrum,
    seed: u64,
    cancel: &AtomicBool,
) -> Result<Option<JointPreview>> {
    let (channels, columns) = spectrum.dimensions()?;
    if channels != columns || channels > 3 {
        return Err(Error::Invalid("矩阵维度不适合三轴时程预览".into()));
    }
    let frequencies = &spectrum.frequencies;
    let mut matrices = Vec::with_capacity(frequencies.len());
    let mut first_axis = Vec::new();
    for (index, &frequency) in frequencies.iter().enumerate() {
        check_cancel(cancel)?;
        let matrix = psd_projection(spectrum.matrix(index))?;
        if matrix[(0, 0)].re > 0. {
            first_axis.push(frequency);
        }
        matrices.push(matrix);
    }
    let Some((sample_rate, count)) = preview_grid(&first_axis) else {
        return Ok(None);
    };
    let bins = count / 2 + 1;
    let frequency_step = (count as f64 * sample_rate.recip()).recip();
    let coefficient_scale = (sample_rate / count as f64 * (count as f64).powi(2)).sqrt();
    let mut rng = Pcg64::new(seed);
    let mut fft = vec![vec![Complex64::default(); bins]; channels];
    for bin in 1..bins {
        check_cancel(cancel)?;
        let nyquist = bin == bins - 1;
        // NumPy consumes draws at every bin, including those outside the source band.
        let mut noise = DVector::from_fn(channels, |_, _| Complex64::from(rng.standard_normal()));
        if !nyquist {
            for value in noise.iter_mut() {
                value.im = rng.standard_normal();
            }
            noise /= Complex64::from(std::f64::consts::SQRT_2);
        }
        let frequency = bin as f64 * frequency_step;
        let Some(matrix) = matrix_at(frequencies, &matrices, frequency) else {
            continue;
        };
        let matrix = if nyquist {
            matrix.map(|value| Complex64::from(value.re))
        } else {
            matrix
        };
        let factor = spectral_factor(matrix, nyquist)?;
        let scale = if nyquist {
            coefficient_scale
        } else {
            coefficient_scale / std::f64::consts::SQRT_2
        };
        let values = factor * noise * Complex64::from(scale);
        for (channel, sample) in fft.iter_mut().zip(values.iter()) {
            channel[bin] = if nyquist {
                Complex64::from(sample.re)
            } else {
                *sample
            };
        }
    }
    let channels = fft
        .iter()
        .map(|spectrum| {
            let mut time = dsp::inverse_real(spectrum, count)?;
            let mean = time.iter().sum::<f64>() / count as f64;
            time.iter_mut().for_each(|value| *value -= mean);
            if time.iter().any(|value| !value.is_finite()) {
                return Err(Error::Invalid("合成时程超出数值范围".into()));
            }
            Ok(time)
        })
        .collect::<Result<_>>()?;
    Ok(Some(JointPreview {
        sample_rate,
        channels,
    }))
}

fn matrix_at(frequencies: &[f64], matrices: &[Matrix], frequency: f64) -> Option<Matrix> {
    let right = frequencies.partition_point(|&value| value < frequency);
    let upper = *frequencies.get(right)?;
    if frequency == upper {
        return Some(matrices[right].clone());
    }
    let left = right.checked_sub(1)?;
    let span = upper - frequencies[left];
    let delta = frequency - frequencies[left];
    Some(
        (&matrices[right] - &matrices[left]) / Complex64::from(span) * Complex64::from(delta)
            + &matrices[left],
    )
}

fn spectral_factor(matrix: Matrix, nyquist: bool) -> Result<Matrix> {
    if !nyquist {
        if let Some(factor) = matrix.clone().cholesky() {
            return Ok(factor.l());
        }
    }
    let result = SymmetricEigen::try_new(matrix, f64::EPSILON, 10_000)
        .ok_or_else(|| Error::Invalid("互谱矩阵分解未收敛".into()))?;
    let mut order: Vec<_> = (0..result.eigenvalues.len()).collect();
    order.sort_by(|&a, &b| result.eigenvalues[a].total_cmp(&result.eigenvalues[b]));
    Ok(Matrix::from_fn(order.len(), order.len(), |row, index| {
        let column = order[index];
        result.eigenvectors[(row, column)] * result.eigenvalues[column].max(0.).sqrt()
    }))
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("已取消耦合时程合成".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_uses_first_axis_grid_when_other_axes_extend_higher() {
        let frequencies = vec![2., 3., 8., 16., 32., 51.];
        let values = frequencies
            .iter()
            .map(|&frequency| {
                let first_axis = (frequency <= 16.) as u8 as f64;
                let cross = Complex64::new(0., first_axis);
                vec![
                    vec![
                        Complex64::from(first_axis),
                        cross.conj(),
                        Complex64::default(),
                    ],
                    vec![cross, Complex64::from(2.), Complex64::default()],
                    vec![
                        Complex64::default(),
                        Complex64::default(),
                        Complex64::from(3.),
                    ],
                ]
            })
            .collect();
        let spectrum = MatrixSpectrum {
            frequencies,
            values,
        };
        let cancel = AtomicBool::new(false);
        let preview = synthesize_joint_preview(&spectrum, 42, &cancel)
            .unwrap()
            .unwrap();
        assert_eq!(preview.sample_rate, 42.);
        assert_eq!(preview.channels.len(), 3);
        for row in preview.channels {
            assert_eq!(row.len(), 32);
            assert!(row.iter().all(|x| x.is_finite()));
            assert!(row.iter().any(|x| x.abs() > 1e-6));
            assert!(row.iter().sum::<f64>().abs() < 1e-12);
        }
        cancel.store(true, Ordering::Relaxed);
        assert!(synthesize_joint_preview(&spectrum, 42, &cancel).is_err());
    }
}
