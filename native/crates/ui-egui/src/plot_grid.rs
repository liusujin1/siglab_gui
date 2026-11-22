const MAX_LEVEL_TICKS: usize = 16_384;

pub(super) struct TickLevel {
    pub spacing: Option<f64>,
    pub values: Vec<f64>,
}

pub(super) fn allows_more_labels(length: f64, extent: f64, drawn_labels: usize) -> bool {
    let limit = match drawn_labels {
        0..=1 => 0.8,
        2..=3 => 0.6,
        4..=5 => 0.4,
        _ => 0.2,
    };
    extent / length < limit
}

pub(super) fn tick_levels(lo: f64, hi: f64, pixels: f64, logarithmic: bool) -> Vec<TickLevel> {
    if !lo.is_finite() || !hi.is_finite() || !pixels.is_finite() || pixels <= 0. {
        return Vec::new();
    }
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    let mut levels = Vec::with_capacity(3);
    for spacing in linear_spacings(hi - lo, pixels) {
        if logarithmic && spacing < 1. {
            continue;
        }
        let start = (lo / spacing).ceil() * spacing;
        let count = (((hi - start) / spacing).trunc() + 1.) as usize;
        let values = (0..count.min(MAX_LEVEL_TICKS))
            .map(|index| start + index as f64 * spacing)
            .filter(|value| {
                value.is_finite()
                    && !levels.iter().any(|level: &TickLevel| {
                        let tolerance = spacing * 0.01;
                        let position = level.values.partition_point(|v| *v < value - tolerance);
                        level
                            .values
                            .get(position)
                            .is_some_and(|v| (v - value).abs() <= tolerance)
                    })
            })
            .collect();
        levels.push(TickLevel {
            spacing: Some(spacing),
            values,
        });
    }
    if logarithmic && levels.len() < 3 {
        let start = lo.floor();
        let decades = ((hi.ceil() - start) as usize).min(MAX_LEVEL_TICKS / 9);
        let offsets = [1., 2., 3., 4., 5., 6., 7., 8., 9.].map(f64::log10);
        let values = (0..decades)
            .flat_map(|index| offsets.map(|offset| start + index as f64 + offset))
            .filter(|value| *value > lo && *value < hi)
            .collect();
        levels.push(TickLevel {
            spacing: None,
            values,
        });
    }
    levels
}

fn linear_spacings(span: f64, pixels: f64) -> Vec<f64> {
    let intervals = (2.25 * (pixels / 300.).sqrt()).max(2.25);
    let limit = span / intervals;
    if !limit.is_finite() || limit <= 0. {
        return Vec::new();
    }

    // The original estimates the decimal unit from frexp's binary exponent.
    let exponent_bits = ((limit.to_bits() >> 52) & 0x7ff) as i32;
    let binary_exponent = if exponent_bits == 0 {
        limit.log2().floor()
    } else {
        f64::from(exponent_bits - 1023)
    };
    let mut unit = 10_f64.powf((binary_exponent * std::f64::consts::LOG10_2).floor() - 1.);
    if unit <= 0. {
        return Vec::new();
    }
    let major = if 100. * unit <= limit {
        unit *= 10.;
        10
    } else {
        [50, 20, 10]
            .into_iter()
            .find(|&scale| f64::from(scale) * unit <= limit)
            .unwrap_or(10)
    };
    let min_minor = 2. * span / pixels;
    let minor_trials: &[f64] = if major == 10 {
        &[5., 10.]
    } else {
        &[10., 20., 50.]
    };
    let minor = minor_trials
        .iter()
        .map(|scale| scale * unit)
        .find(|&spacing| spacing >= min_minor)
        .unwrap_or_else(|| minor_trials[minor_trials.len() - 1] * unit);
    let mut spacings = vec![f64::from(major) * unit, minor];
    let extra_trials: &[f64] = match major {
        10 => &[1., 2., 5., 10.],
        20 => &[2., 5., 10., 20.],
        _ => &[5., 10., 50.],
    };
    if let Some(extra) = extra_trials
        .iter()
        .map(|scale| scale * unit)
        .find(|&spacing| spacing >= min_minor || spacing == minor)
        .filter(|&spacing| spacing < minor)
    {
        spacings.push(extra);
    }
    spacings
}
