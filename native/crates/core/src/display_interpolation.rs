use super::{InterpolationDefaults, PlotGrid, MAX_POINTS};
use crate::{Error, Result};

pub fn suggest_display_grid<'a>(
    curves: impl IntoIterator<Item = (&'a [f64], &'a [f64])>,
    time: bool,
    defaults: InterpolationDefaults,
    canonical_x: impl Fn(f64) -> f64,
) -> PlotGrid {
    let (mut deltas, mut duration) = (Vec::new(), 0.0_f64);
    for (x, y) in curves {
        let mut x: Vec<_> = x.iter().zip(y)
            .filter(|(_, y)| y.is_finite())
            .map(|(x, _)| canonical_x(*x))
            .filter(|x| x.is_finite())
            .collect();
        x.sort_unstable_by(f64::total_cmp);
        if let Some((first, last)) = x.first().zip(x.last()) {
            let span = last - first;
            if span.is_finite() {
                duration = duration.max(span);
            }
        }
        let start = if time { 0 } else { x.partition_point(|&value| value <= 0.) };
        deltas.extend(x[start..].windows(2).map(|pair| pair[1] - pair[0])
            .filter(|delta| delta.is_finite() && *delta > 0.));
    }
    let mut step = defaults.step(time);
    if !deltas.is_empty() {
        let mid = deltas.len() / 2;
        let odd = deltas.len() % 2 != 0;
        let (lower, upper, _) = deltas.select_nth_unstable_by(mid, f64::total_cmp);
        let median = if odd { *upper } else {
            (lower.iter().copied().fold(0., f64::max) + *upper) / 2.
        };
        if median.is_finite() && median > 0. {
            step = median;
        }
    }
    step = step.clamp(1e-12, 1e12);
    if time {
        let duration = if duration > 0. { duration } else { 1. };
        PlotGrid::TimeStep { step_s: step, duration_s: duration.max(step).min(1e12) }
    } else {
        PlotGrid::Frequency { step_hz: step }
    }
}

pub fn interpolate_display(
    x: &[f64],
    y: &[f64],
    grid: PlotGrid,
    log_y: bool,
) -> Result<(Vec<f64>, Vec<f64>)> {
    grid.validate()?;
    let frequency = matches!(grid, PlotGrid::Frequency { .. });
    let mut source: Vec<_> = x
        .iter()
        .copied()
        .zip(y.iter().copied())
        .filter(|(x, y)| x.is_finite() && y.is_finite() && (!frequency || *x > 0.))
        .map(|(x, y)| (x + 0., y))
        .collect();
    source.sort_by(|a, b| a.0.total_cmp(&b.0));
    source.dedup_by(|a, b| a.0 == b.0);
    if source.len() < 2 {
        return Err(Error::Invalid("插值需要至少两个有效横轴点".into()));
    }
    let start = source[0].0;
    let source_end = source[source.len() - 1].0;
    let mut x = match grid {
        PlotGrid::Frequency { step_hz } => step_axis(start, source_end, step_hz, true)?,
        PlotGrid::TimeStep { step_s, duration_s } => {
            step_axis(start, start + duration_s, step_s, false)?
        }
        PlotGrid::TimePoints { count, duration_s } => {
            let end = start + duration_s;
            let step = (end - start) / (count - 1) as f64;
            (0..count)
                .map(|index| {
                    if index + 1 == count {
                        end
                    } else {
                        start + index as f64 * step
                    }
                })
                .map(round_axis)
                .collect()
        }
    };
    let log_y = frequency && log_y && source.iter().all(|&(_, y)| y > 0.);
    for (x, y) in &mut source {
        if frequency {
            *x = x.log10();
        }
        if log_y {
            *y = y.log10();
        }
    }
    let mut y = Vec::with_capacity(x.len());
    x.retain(|&value| {
        if !value.is_finite() {
            return false;
        }
        let input = if frequency { value.log10() } else { value };
        let result = value_at(&source, input);
        let result = if log_y { 10_f64.powf(result) } else { result };
        if result.is_finite() {
            y.push(result);
            true
        } else {
            false
        }
    });
    if x.len() < 2 {
        return Err(Error::Invalid("插值后有效点不足，请调整步长".into()));
    }
    Ok((x, y))
}

fn step_axis(start: f64, end: f64, step: f64, frequency: bool) -> Result<Vec<f64>> {
    let tolerance = step.max(1.) * 1e-10;
    let first = ((start - tolerance) / step).ceil();
    let first = if frequency { first.max(1.) } else { first };
    let last = ((end + tolerance) / step).floor();
    let count = last - first + 1.;
    if !(2. ..=MAX_POINTS as f64).contains(&count)
        || first.abs().max(last.abs()) >= (1u64 << 53) as f64
    {
        return Err(Error::Invalid("插值点数超限或不足，请调整步长".into()));
    }
    let mut x: Vec<_> = (0..count as usize)
        .map(|index| round_axis((first + index as f64) * step))
        .filter(|&value| value >= start - tolerance && value <= end + tolerance)
        .collect();
    x.dedup();
    Ok(x)
}

fn round_axis(value: f64) -> f64 {
    (value * 1e12).round_ties_even() / 1e12
}

fn value_at(source: &[(f64, f64)], input: f64) -> f64 {
    let right = source.partition_point(|&(x, _)| x < input);
    if right == 0 {
        return source[0].1;
    }
    let (x0, y0) = source[right - 1];
    let Some(&(x1, y1)) = source.get(right) else {
        return y0;
    };
    if x1 == input {
        return y1;
    }
    let slope = (y1 - y0) / (x1 - x0);
    let value = y0 + slope * (input - x0);
    if value.is_nan() {
        y1 + slope * (input - x1)
    } else {
        value
    }
}
