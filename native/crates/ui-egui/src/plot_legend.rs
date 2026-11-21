const SAMPLE_LIMIT: usize = 1200;

pub(super) fn samples(x: &[f64], y: &[f64], logarithmic: [bool; 2]) -> Vec<[f64; 2]> {
    let valid = || x.iter().copied().zip(y.iter().copied()).filter(|&(x, y)| {
        x.is_finite() && y.is_finite()
            && (!logarithmic[0] || x > 0.) && (!logarithmic[1] || y > 0.)
    });
    let count = valid().count();
    let step = (count.saturating_sub(1) as f64 / (SAMPLE_LIMIT - 1) as f64).max(1.);
    let mut selected = 0;
    valid().enumerate().filter_map(|(index, (x, y))| {
        let target = if selected + 1 == SAMPLE_LIMIT && count > SAMPLE_LIMIT {
            count - 1
        } else {
            (selected as f64 * step) as usize
        };
        if index != target { return None; }
        selected += 1;
        Some([
            if logarithmic[0] { x.log10() } else { x },
            if logarithmic[1] { y.log10() } else { y },
        ])
    }).collect()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

pub(super) fn least_occupied(
    points: impl Iterator<Item = [f64; 2]>,
    min: [f64; 2],
    max: [f64; 2],
    label_lengths: impl Iterator<Item = usize>,
) -> Corner {
    let (rows, longest) = label_lengths.fold((0, 0), |(count, max), len| (count + 1, max.max(len)));
    let width = (0.16 + 0.006 * longest as f64).clamp(0.24, 0.44);
    let height = (0.08 + 0.055 * rows as f64).clamp(0.16, 0.46);
    let span = [0, 1].map(|axis| (max[axis] - min[axis]).abs().max(1e-12));
    let mut occupancy = [0; 4];
    for [x, y] in points {
        let x = (x - min[0]) / span[0];
        let y = (y - min[1]) / span[1];
        if !(0. ..=1.).contains(&x) || !(0. ..=1.).contains(&y) { continue; }
        let horizontal = [x <= width, x >= 1. - width];
        let vertical = [y >= 1. - height, y <= height];
        for (row, &row_occupied) in vertical.iter().enumerate() {
            for (col, &column_occupied) in horizontal.iter().enumerate() {
                occupancy[2 * row + col] += usize::from(row_occupied && column_occupied);
            }
        }
    }
    [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight]
        .into_iter().zip(occupancy).min_by_key(|&(_, count)| count)
        .map_or(Corner::TopLeft, |(corner, _)| corner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reference_corner_order_excludes_invalid_outside_and_nonpositive_log_samples() {
        // Expected corners captured from Python's place_legend_away_from_curves.
        let point = [[1., 9.], [9., 9.], [1., 1.], [9., 1.]];
        for (count, expected) in [
            (0, Corner::TopLeft),
            (1, Corner::TopRight),
            (2, Corner::BottomLeft),
            (3, Corner::BottomRight),
            (4, Corner::TopLeft),
        ] {
            let plotted = point[..count].iter().copied().chain([[f64::NAN, 5.], [-2., 3.]]);
            assert_eq!(least_occupied(plotted, [0., 0.], [10., 10.], [5].into_iter()), expected);
        }
        let logarithmic = samples(&[0., 2., 90., 2., 0.1], &[90., 90., 90., 2., 90.], [true, true]);
        assert_eq!(least_occupied(logarithmic.into_iter(), [0., 0.], [2., 2.], [5].into_iter()), Corner::BottomRight);
    }

    #[test]
    fn curve_sampling_includes_both_endpoints_after_discarding_gaps() {
        let x: Vec<_> = (0..2401).map(f64::from).collect();
        let mut y = vec![1.; x.len()];
        y[0] = f64::NAN;
        y[10] = f64::NAN;
        let samples = samples(&x, &y, [false; 2]);
        assert_eq!(samples.len(), SAMPLE_LIMIT);
        assert_eq!(samples[0], [1., 1.]);
        assert_eq!(samples[1], [3., 1.]);
        assert_eq!(samples[SAMPLE_LIMIT - 1], [2400., 1.]);
        assert!(samples.iter().all(|point| point[0] != 10.));
    }
}
