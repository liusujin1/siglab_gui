//! Align two sampled signals on their common time range at the lower effective rate.

#[derive(Debug, PartialEq)]
pub struct AlignedPair {
    pub reference: Vec<f64>,
    pub response: Vec<f64>,
    pub rate: f64,
}

pub fn align(
    reference: (&[f64], &[f64], f64),
    response: (&[f64], &[f64], f64),
) -> Option<AlignedPair> {
    let ref_points = prepare(reference.0, reference.1);
    let resp_points = prepare(response.0, response.1);
    let start = ref_points.first()?.0.max(resp_points.first()?.0);
    let end = ref_points.last()?.0.min(resp_points.last()?.0);
    if end <= start || ref_points.len() < 2 || resp_points.len() < 2 {
        return None;
    }
    let rate =
        effective_rate(&ref_points, reference.2).min(effective_rate(&resp_points, response.2));
    let count = ((end - start) * rate + 1e-9).floor() as usize;
    let count = count.saturating_add(1);
    let available = |points: &[(f64, f64)]| {
        points.partition_point(|&(time, _)| time <= end)
            - points.partition_point(|&(time, _)| time < start)
    };
    let available_count = available(&ref_points).min(available(&resp_points));
    if count < 2 || available_count < 2 || count > available_count.saturating_mul(4) {
        return None;
    }
    let limit = end + 1e-12_f64.max(1e-9 / rate);
    let times = (0..count)
        .map(|index| start + index as f64 / rate)
        .take_while(|&time| time <= limit);
    let reference = interpolate(&ref_points, times.clone());
    let response = interpolate(&resp_points, times);
    (reference.len() >= 2).then_some(AlignedPair {
        reference,
        response,
        rate,
    })
}

fn prepare(times: &[f64], values: &[f64]) -> Vec<(f64, f64)> {
    let mut points = times
        .iter()
        .copied()
        .zip(values.iter().copied())
        .filter(|(time, value)| time.is_finite() && value.is_finite())
        .collect::<Vec<_>>();
    if points.windows(2).any(|pair| pair[0].0 > pair[1].0) {
        points.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    }
    points.dedup_by(|a, b| a.0 == b.0);
    points
}

fn effective_rate(points: &[(f64, f64)], fallback: f64) -> f64 {
    let mut steps = points
        .windows(2)
        .map(|pair| pair[1].0 - pair[0].0)
        .filter(|step| step.is_finite() && *step > 0.)
        .collect::<Vec<_>>();
    if !steps.is_empty() {
        let mid = steps.len() / 2;
        let even = steps.len() % 2 == 0;
        let (lower, middle, _) = steps.select_nth_unstable_by(mid, f64::total_cmp);
        let median = if even {
            (lower.iter().copied().fold(0., f64::max) + *middle) / 2.
        } else {
            *middle
        };
        let rate = 1. / median;
        if rate.is_finite() && rate > 0. {
            return rate;
        }
    }
    if fallback.is_finite() && fallback > 0. {
        fallback
    } else {
        1.
    }
}

fn interpolate(points: &[(f64, f64)], times: impl Iterator<Item = f64>) -> Vec<f64> {
    let mut right = 1;
    times
        .map(|t| {
            while right + 1 < points.len() && points[right].0 < t {
                right += 1;
            }
            let (left_time, left_value) = points[right - 1];
            let (right_time, right_value) = points[right];
            if t <= left_time {
                left_value
            } else if t >= right_time {
                right_value
            } else {
                left_value + (right_value - left_value) / (right_time - left_time) * (t - left_time)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overlap_uses_lower_rate_and_keeps_first_duplicate_after_sorting() {
        let reference = (
            [2., 0., 1., 1., 3., 4.],
            [2., 0., 1., 9., 3., f64::NAN],
            10.,
        );
        let response = ([0.5, 1., 1.5, 2., 2.5, 3.], [1., 2., 3., 4., 5., 6.], 20.);
        let found = align(
            (&reference.0, &reference.1, reference.2),
            (&response.0, &response.1, response.2),
        )
        .unwrap();
        assert_eq!(
            found,
            AlignedPair {
                reference: vec![0.5, 1.5, 2.5],
                response: vec![1., 3., 5.],
                rate: 1.
            }
        );
        assert!(align((&[0., 1.], &[2., 3.], 1.), (&[1., 2.], &[3., 4.], 1.)).is_none());
    }
}
