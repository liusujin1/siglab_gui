use crate::{ground::RealCurve, workspace::CurveData, Error, Result};
use num_complex::Complex64;
use rustfft::FftPlanner;
use std::f64::consts::TAU;

pub const MAX_POINTS: usize = 262_144;

#[derive(Clone, Copy, Debug, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlotGrid {
    Frequency { step_hz: f64 },
    TimeStep { step_s: f64, duration_s: f64 },
    TimePoints { count: usize, duration_s: f64 },
}

impl PlotGrid {
    pub fn validate(self) -> Result<()> {
        let positive = |value: f64| value.is_finite() && value > 0.;
        let valid = match self {
            Self::Frequency { step_hz } => positive(step_hz),
            Self::TimeStep { step_s, duration_s } => positive(step_s) && positive(duration_s),
            Self::TimePoints { count, duration_s } => (2..=MAX_POINTS).contains(&count) && positive(duration_s),
        };
        if valid { Ok(()) } else { Err(Error::Invalid("插值要求正步长、正时长及有效点数".into())) }
    }
}

pub fn uniform_rate(axis: &[f64]) -> Result<f64> {
    if axis.len() >= 2 {
        let step = (axis[axis.len() - 1] - axis[0]) / (axis.len() - 1) as f64;
        let rate = step.recip();
        if step > 0. && rate.is_finite()
            && axis.windows(2).all(|pair| ((pair[1] - pair[0]) - step).abs() <= step * 1e-6) {
            return Ok(rate);
        }
    }
    Err(Error::Invalid("时域派生需要至少两点的均匀时间轴".into()))
}

fn bracket(axis: &[f64], value: f64) -> (usize, usize) {
    let right = axis.partition_point(|&x| x < value);
    if right == 0 || axis[right] == value {
        (right, right)
    } else {
        (right - 1, right)
    }
}

pub fn interpolate(data: &CurveData, step: f64, frequency: bool, power: bool) -> Result<CurveData> {
    interpolate_grid(data, step, frequency, power, None)
}

pub fn interpolate_plot(data: &CurveData, grid: PlotGrid, log_y: bool) -> Result<CurveData> {
    grid.validate()?;
    match grid {
        PlotGrid::Frequency { step_hz } => interpolate_grid(data, step_hz, true, log_y, None),
        PlotGrid::TimeStep { step_s, duration_s } => interpolate_grid(data, step_s, false, false, Some((duration_s, None))),
        PlotGrid::TimePoints { count, duration_s } =>
            interpolate_grid(data, duration_s / (count - 1) as f64, false, false, Some((duration_s, Some(count)))),
    }
}

fn interpolate_grid(data: &CurveData, step: f64, frequency: bool, power: bool,
    time_extent: Option<(f64, Option<usize>)>) -> Result<CurveData> {
    data.validate()?;
    let source = data.axis();
    let first = if frequency { source.partition_point(|&x| x <= 0.) } else { 0 };
    let axis = &source[first..];
    if axis.len() < 2 || !step.is_finite() || step <= 0. {
        return Err(Error::Invalid("插值需要两个有效横轴点和正步长".into()));
    }
    let bounds = [axis[0], axis[axis.len() - 1]];
    let snap = |value: f64| {
        let rounded = value.round();
        if (rounded - value).abs() <= 4. * f64::EPSILON * value.abs().max(1.) { rounded } else { value }
    };
    let end = time_extent.map_or(bounds[1], |(duration, _)| bounds[0] + duration);
    let x: Vec<_> = if let Some((_, Some(count))) = time_extent {
        (0..count).map(|index| if index + 1 == count { end } else { bounds[0] + index as f64 * step }).collect()
    } else {
        let start = snap(bounds[0] / step).ceil();
        let stop = snap(end / step).floor();
        let count = stop - start + 1.;
        if !(2. ..=MAX_POINTS as f64).contains(&count) || start.abs().max(stop.abs()) >= (1u64 << 53) as f64 {
            return Err(Error::Invalid("插值点数超限或不足，请调整步长".into()));
        }
        (0..count as usize).map(|index| ((start + index as f64) * step).clamp(bounds[0], end)).collect()
    };
    if x.iter().any(|value| !value.is_finite()) || x.windows(2).any(|pair| pair[1] <= pair[0]) {
        return Err(Error::Invalid("插值横轴超出可表示范围，请调整步长或时长".into()));
    }
    let axis_value = |x: f64| if frequency { x.ln() } else { x };
    let weights: Vec<_> = x.iter().map(|&value| {
        let value = value.min(bounds[1]);
        let (left, right) = bracket(axis, value);
        let weight = if left == right { 0. } else {
            (axis_value(value) - axis_value(axis[left])) / (axis_value(axis[right]) - axis_value(axis[left]))
        };
        (left + first, right + first, weight)
    }).collect();
    let result = match data {
        CurveData::Real { y, .. } => {
            let log_power = power && y[first..].iter().flatten().all(|&value| value > 0.);
            let y = weights.into_iter().map(|(a, b, fraction)| {
                if a == b { return y[a]; }
                let (left, right) = (y[a]?, y[b]?);
                Some(if log_power { (left.ln() * (1. - fraction) + right.ln() * fraction).exp() }
                    else { left * (1. - fraction) + right * fraction })
            }).collect();
            CurveData::Real { x, y }
        }
        CurveData::Complex { y, .. } => {
            let y = weights.into_iter().map(|(a, b, fraction)| {
                if a == b { return y[a]; }
                Some(y[a]? * (1. - fraction) + y[b]? * fraction)
            }).collect();
            CurveData::Complex { x, y }
        }
    };
    let present = match &result {
        CurveData::Real { y, .. } => y.iter().flatten().count(),
        CurveData::Complex { y, .. } => y.iter().flatten().count(),
    };
    if present < 2 {
        return Err(Error::Invalid("插值后有效点不足，请检查步长和数据缺口".into()));
    }
    result.validate()?;
    Ok(result)
}

pub fn synthesize(psd: &RealCurve, sample_rate: f64, count: usize, seed: u64) -> Result<RealCurve> {
    synthesize_psd(psd, sample_rate, count, seed, false)
}

pub fn resynthesize_time_plot(psd: &RealCurve, sample_rate: f64, count: usize, seed: u64) -> Result<RealCurve> {
    synthesize_psd(psd, sample_rate, count, seed, true)
}

fn synthesize_psd(psd: &RealCurve, sample_rate: f64, count: usize, seed: u64, time_plot: bool) -> Result<RealCurve> {
    psd.validate()?;
    if psd.x.len() < 2 {
        return Err(Error::Invalid("PSD 至少需要两个频点".into()));
    }
    let band = [psd.x[0], psd.x[psd.x.len() - 1]];
    if band[0] < 0. || !sample_rate.is_finite() || sample_rate <= 0.
        || (!time_plot && sample_rate / 2. < band[1])
        || !(2..=MAX_POINTS).contains(&count) || psd.y.iter().any(|&value| value < 0.) {
        return Err(Error::Invalid("请检查 PSD、点数及采样率，最高频率必须在奈奎斯特频率内".into()));
    }
    let variance: f64 = psd.x.windows(2).zip(psd.y.windows(2))
        .map(|(f, p)| (f[1] - f[0]) * (0.5 * p[0] + 0.5 * p[1])).sum();
    if !variance.is_finite() {
        return Err(Error::Invalid("PSD 积分超出数值范围".into()));
    }
    let mut spectrum = vec![Complex64::default(); count];
    let bin_width = sample_rate / count as f64;
    let mut state = seed;
    let mut fft_variance = 0.;
    // The Python plot synthesizer leaves the last positive-frequency bin empty for odd lengths.
    let last_bin = count / 2 - usize::from(time_plot && count % 2 != 0);
    for bin in 1..=last_bin {
        let frequency = bin as f64 * bin_width;
        if !(band[0]..=band[1]).contains(&frequency) { continue; }
        let (left, right) = bracket(&psd.x, frequency);
        let power = if left == right { psd.y[left] } else {
            let fraction = (frequency - psd.x[left]) / (psd.x[right] - psd.x[left]);
            psd.y[left] * (1. - fraction) + psd.y[right] * fraction
        } * bin_width;
        let random = crate::excitation::uniform(&mut state);
        fft_variance += power;
        if count % 2 == 0 && bin == count / 2 {
            spectrum[bin].re = power.sqrt() * if random < 0.5 { -1. } else { 1. };
        } else {
            let amplitude = (0.5 * power).sqrt();
            spectrum[bin] = Complex64::from_polar(amplitude, TAU * random);
            spectrum[count - bin] = spectrum[bin].conj();
        }
    }
    if !fft_variance.is_finite() || (!time_plot && variance > 0. && fft_variance <= 0.) {
        return Err(Error::Invalid("合成频点不足或积分溢出，请检查 PSD 或增加采样点数".into()));
    }
    let scale = if variance == 0. || fft_variance == 0. { 0. } else { variance.sqrt() / fft_variance.sqrt() };
    FftPlanner::new().plan_fft_inverse(count).process(&mut spectrum);
    let result = RealCurve { x: (0..count).map(|i| i as f64 / sample_rate).collect(),
        y: spectrum.into_iter().map(|v| v.re * scale).collect() };
    result.validate()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{periodogram, Window};

    #[test]
    fn resampling_preserves_gaps_exact_points_and_cartesian_phase() {
        let data = CurveData::Real { x: vec![1., 2., 4., 8.], y: vec![Some(1.), Some(4.), None, Some(64.)] };
        let CurveData::Real { x, y } = interpolate(&data, 0.5, true, true).unwrap() else { panic!() };
        assert_eq!(&x[..3], &[1., 1.5, 2.]);
        assert!((y[1].unwrap() - 2.25).abs() < 1e-12);
        assert!(y[3..y.len() - 1].iter().all(Option::is_none));
        let data = CurveData::Complex { x: vec![2., 8.],
            y: vec![Some(Complex64::new(2., 0.)), Some(Complex64::new(0., 2.))] };
        let CurveData::Complex { y, .. } = interpolate(&data, 2., true, false).unwrap() else { panic!() };
        assert!((y[1].unwrap() - Complex64::new(1., 1.)).norm() < 1e-12);
        assert!(interpolate(&data, 1e-9, true, false).is_err());
        let decimal = CurveData::Real { x: vec![0., 0.3], y: vec![Some(0.), Some(3.)] };
        let result = interpolate(&decimal, 0.1, false, false).unwrap();
        assert_eq!(result.axis(), &[0., 0.1, 0.2, 0.3]);
    }

    #[test]
    fn plot_time_interpolation_keeps_origin_and_caps_new_grids() {
        let data = CurveData::Real {
            x: vec![0.15, 0.35, 0.55], y: vec![Some(1.), Some(3.), Some(5.)],
        };
        let step = PlotGrid::TimeStep { step_s: 0.1, duration_s: 0.5 };
        let CurveData::Real { x, y } = interpolate_plot(&data, step, false).unwrap() else { panic!() };
        assert_eq!(x.len(), 5);
        assert!((x[0] - 0.2).abs() < 1e-12);
        assert!((y[0].unwrap() - 1.5).abs() < 1e-12);
        assert_eq!(y[4], Some(5.));

        let points = PlotGrid::TimePoints { count: 3, duration_s: 0.5 };
        let CurveData::Real { x, y } = interpolate_plot(&data, points, false).unwrap() else { panic!() };
        assert_eq!(x, vec![0.15, 0.4, 0.65]);
        assert!((y[1].unwrap() - 3.5).abs() < 1e-12);
        assert_eq!(y[2], Some(5.));
        let oversized = PlotGrid::TimeStep { step_s: 1e-9, duration_s: 1. };
        assert!(interpolate_plot(&data, oversized, false).is_err());
    }

    #[test]
    fn synthesized_psd_has_integrated_variance_and_expected_odd_even_spectrum() {
        let source = RealCurve { x: vec![0., 4., 8.], y: vec![2.; 3] };
        for count in [63, 64] {
            let curve = synthesize(&source, 16., count, 17).unwrap();
            let repeated = synthesize(&source, 16., count, 17).unwrap();
            assert_eq!(curve.y, repeated.y);
            assert_eq!(curve.x[1], 1. / 16.);
            let mean = curve.y.iter().sum::<f64>() / count as f64;
            let variance = curve.y.iter().map(|value| value.powi(2)).sum::<f64>() / count as f64;
            assert!(mean.abs() < 1e-12);
            assert!((variance - 16.).abs() < 1e-12);
            let (_, powers) = periodogram(&curve.y, 16., Window::Boxcar, false).unwrap();
            assert!(powers[0] < 1e-20);
            assert!(powers[1..].iter().all(|power| (*power - powers[1]).abs() < 1e-11));
        }
        assert!(synthesize(&source, 15., 64, 17).is_err());
    }

    #[test]
    fn rate_preserves_nonzero_time_origin_and_rejects_gaps() {
        let axis: Vec<_> = (0..1024).map(|i| 31. + f64::from(i) / 48_000.).collect();
        assert!((uniform_rate(&axis).unwrap() - 48_000.).abs() < 1e-6);
        assert!(uniform_rate(&[0., 0.1, 0.3]).is_err());
    }
}
