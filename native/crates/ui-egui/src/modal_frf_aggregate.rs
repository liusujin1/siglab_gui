pub(super) fn aggregate(curves: impl IntoIterator<Item = Vec<[f64; 2]>>) -> Vec<[f64; 2]> {
    let valid = |mut points: Vec<[f64; 2]>| {
        points.retain(|[x, y]| x.is_finite() && *x > 0. && y.is_finite() && *y > 0.);
        (points.len() >= 8).then_some(points)
    };
    let mut curves = curves.into_iter().filter_map(valid);
    let Some(first) = curves.next() else {
        return Vec::new();
    };
    let mut samples: Vec<_> = first.into_iter().map(|[x, y]| (x, y, 1u32)).collect();
    for curve in curves {
        let Some(&[start, _]) = curve.first() else {
            continue;
        };
        let Some(&[stop, _]) = curve.last() else {
            continue;
        };
        let mut upper = 1;
        for (x, sum, count) in &mut samples {
            if *x < start || *x > stop {
                continue;
            }
            while upper < curve.len() - 1 && curve[upper][0] <= *x {
                upper += 1;
            }
            let [x0, y0] = curve[upper - 1];
            let [x1, y1] = curve[upper];
            let y = if *x == x1 || x1 == x0 {
                y1
            } else {
                y0 + (y1 - y0) * (*x - x0) / (x1 - x0)
            };
            *sum += y;
            *count += 1;
        }
    }
    samples
        .into_iter()
        .filter_map(|(x, sum, count)| {
            let mean = sum / f64::from(count);
            (mean.is_finite() && mean > 0.).then(|| [x, 20. * mean.max(1e-300).log10()])
        })
        .collect()
}

pub(super) fn smooth(magnitude: &[f64]) -> Vec<f64> {
    if magnitude.len() < 3 {
        return magnitude.to_vec();
    }
    let width = magnitude.len().min(5);
    (0..magnitude.len())
        .map(|index| {
            let center = index + (width - 1) / 2;
            let start = center.saturating_sub(width - 1);
            let end = (center + 1).min(magnitude.len());
            // NumPy's "same" convolution treats points outside the range as zero.
            magnitude[start..end].iter().sum::<f64>() / width as f64
        })
        .collect()
}
