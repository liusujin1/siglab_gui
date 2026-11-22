use super::PlotGrid;
use crate::ground::RealCurve;
use crate::numpy_pcg64::Pcg64;
use num_complex::Complex64;
use rustfft::FftPlanner;
use sha2::{Digest, Sha256};
use std::{f64::consts::TAU, fmt::Write};

pub fn positive_points(x: &[f64], y: &[f64]) -> RealCurve {
    let (x, y) = x
        .iter()
        .copied()
        .zip(y.iter().copied())
        .filter(|(f, p)| f.is_finite() && *f > 0. && p.is_finite() && *p > 0.)
        .unzip();
    RealCurve { x, y }
}

pub fn synthesize(psd: &RealCurve, label: &str) -> Option<RealCurve> {
    let seed = seed_from_tuple(&format!(
        "('current_psd_plot_to_time', {})",
        python_string_repr(label)
    ));
    synthesize_preview(psd, seed, None)
}

pub fn synthesize_result(
    psd: &RealCurve,
    label: &str,
    source_label: &str,
    vc_level: Option<crate::vc::Level>,
) -> Option<RealCurve> {
    let seed = seed_from_tuple(&format!(
        "('result_psd_to_time', 'psd', {}, {})",
        python_string_repr(label),
        python_string_repr(source_label),
    ));
    synthesize_preview(psd, seed, vc_level)
}

fn synthesize_preview(psd: &RealCurve, seed: u64, vc_level: Option<crate::vc::Level>) -> Option<RealCurve> {
    psd.validate().ok()?;
    let (rate, count) = preview_grid(&psd.x)?;
    synthesize_grid(psd, rate, count, seed, vc_level)
}

pub(crate) fn preview_grid(frequencies: &[f64]) -> Option<(f64, usize)> {
    let df = median_spacing(frequencies)?;
    let rate = 2. * (frequencies.last()? + df);
    if !rate.is_finite() {
        return None;
    }
    let count = (rate / df).round_ties_even().clamp(32., 30_000.) as usize;
    Some((rate, count + count % 2))
}

pub fn interpolate(
    psd: &RealCurve,
    label: &str,
    grid: PlotGrid,
    vc_level: Option<crate::vc::Level>,
) -> Option<RealCurve> {
    grid.validate().ok()?;
    psd.validate().ok()?;
    let df = median_spacing(&psd.x)?;
    let (step, duration, points) = match grid {
        PlotGrid::TimeStep { step_s, duration_s } => (step_s, duration_s, None),
        PlotGrid::TimePoints { count, duration_s } => {
            (duration_s / (count - 1) as f64, duration_s, Some(count))
        }
        PlotGrid::Frequency { .. } => return None,
    };
    let rate = if let Some(count) = points {
        ((count - 1) as f64 / duration).max(1e-20)
    } else {
        step.recip().max(2. * (psd.x.last()? + df))
    };
    if !rate.is_finite() {
        return None;
    }
    let count =
        points.unwrap_or_else(|| ((rate * duration).floor() + 1.).clamp(2., 30_000.) as usize);
    let seed = seed_from_tuple(&format!(
        "('time_interpolate_from_psd', {}, {}, {}, {})",
        python_string_repr(label),
        python_float_repr(step),
        python_float_repr(duration),
        points.map_or_else(|| "None".to_owned(), |value| value.to_string()),
    ));
    synthesize_grid(psd, rate, count, seed, vc_level)
}

fn synthesize_grid(
    psd: &RealCurve,
    rate: f64,
    count: usize,
    seed: u64,
    vc_level: Option<crate::vc::Level>,
) -> Option<RealCurve> {
    let bin_width = rate / count as f64;
    let frequency_step = (count as f64 * rate.recip()).recip();
    let band_density = vc_level.map(|level| super::vc_bin_densities(psd, level, rate, count));
    let density = |bin| {
        band_density.as_ref().map_or_else(
            || sample_density(psd, bin as f64 * frequency_step),
            |density| density[bin],
        )
    };
    let mut phases = Pcg64::new(seed);
    let mut spectrum = vec![Complex64::default(); count];
    for bin in 1..count / 2 {
        let phase = TAU * phases.uniform();
        let value = Complex64::from_polar((density(bin) * bin_width / 2.).sqrt(), phase);
        spectrum[bin] = value;
        spectrum[count - bin] = value.conj();
    }
    if count % 2 == 0 {
        let nyquist = count / 2;
        let amplitude = (density(nyquist) * bin_width).sqrt();
        spectrum[nyquist].re = if phases.uniform() >= 0.5 {
            amplitude
        } else {
            -amplitude
        };
    }
    FftPlanner::new()
        .plan_fft_inverse(count)
        .process(&mut spectrum);

    let mean = spectrum.iter().map(|value| value.re).sum::<f64>() / count as f64;
    let mut y: Vec<_> = spectrum.into_iter().map(|value| value.re - mean).collect();
    let variance = y.iter().map(|value| value * value).sum::<f64>() / count as f64;
    let target = if let Some(density) = &band_density {
        density.iter().skip(1).sum::<f64>() * bin_width
    } else {
        psd.x
            .windows(2)
            .zip(psd.y.windows(2))
            .map(|(f, p)| (f[1] - f[0]) * (p[0] + p[1]) / 2.)
            .sum::<f64>()
    };
    if target.is_finite() && target > 0. && variance > 0. {
        let scale = target.sqrt() / variance.sqrt();
        y.iter_mut().for_each(|value| *value *= scale);
    }
    let result = RealCurve {
        x: (0..count).map(|i| i as f64 / rate).collect(),
        y,
    };
    result.validate().ok()?;
    Some(result)
}

fn median_spacing(axis: &[f64]) -> Option<f64> {
    if axis.len() < 2 {
        return None;
    }
    let df = crate::workspace::median_spacing(axis);
    (df.is_finite() && df > 0.).then_some(df)
}

fn sample_density(psd: &RealCurve, frequency: f64) -> f64 {
    if frequency < psd.x[0] || frequency > psd.x[psd.x.len() - 1] {
        return 0.;
    }
    crate::curves::interpolate(psd, frequency, false)
}

fn python_string_repr(label: &str) -> String {
    let quote = if label.contains('\'') && !label.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut input = String::with_capacity(label.len() + 2);
    input.push(quote);
    for ch in label.chars() {
        match ch {
            '\n' => input.push_str("\\n"),
            '\r' => input.push_str("\\r"),
            '\t' => input.push_str("\\t"),
            '\\' => input.push_str("\\\\"),
            ch if ch == quote => {
                input.push('\\');
                input.push(ch);
            }
            ch if ch != ' ' && (ch.is_control() || ch.is_whitespace() || format_control(ch)) => {
                let value = ch as u32;
                let _ = match value {
                    0..=0xff => write!(input, "\\x{value:02x}"),
                    0x100..=0xffff => write!(input, "\\u{value:04x}"),
                    _ => write!(input, "\\U{value:08x}"),
                };
            }
            ch => input.push(ch),
        }
    }
    input.push(quote);
    input
}

fn python_float_repr(value: f64) -> String {
    let text = format!("{value:?}");
    if let Some((mantissa, exponent)) = text.split_once('e') {
        if let Ok(exponent) = exponent.parse::<i32>() {
            return format!("{mantissa}e{exponent:+03}");
        }
    }
    text
}

fn seed_from_tuple(input: &str) -> u64 {
    let digest = Sha256::digest(input);
    u64::from_le_bytes(std::array::from_fn(|index| digest[index]))
}

fn format_control(ch: char) -> bool {
    matches!(ch as u32, 0xad | 0x61c | 0x180e | 0x200b..=0x200f | 0x202a..=0x202e
        | 0x2060..=0x206f | 0xfeff)
}
