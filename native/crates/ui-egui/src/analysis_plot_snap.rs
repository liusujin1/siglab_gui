pub(super) struct Search {
    pub target: [f64; 2],
    pub spans: [f64; 2],
    pub log_axes: [bool; 2],
}

impl Search {
    fn accepts(&self, x: f64, y: f64) -> bool {
        x.is_finite() && y.is_finite()
            && (!self.log_axes[0] || x > 0.) && (!self.log_axes[1] || y > 0.)
    }

    fn coordinate(value: f64, logarithmic: bool) -> f64 {
        if logarithmic {
            value.log10()
        } else {
            value
        }
    }

    fn projected_target(&self) -> [f64; 2] {
        std::array::from_fn(|axis| {
            let value = self.target[axis];
            let logarithmic = self.log_axes[axis];
            let value = if logarithmic { value.clamp(f64::from_bits(1), f64::MAX) } else { value };
            Self::coordinate(value, logarithmic)
        })
    }

    fn distance(&self, point: [f64; 2], target: [f64; 2], spans: [f64; 2]) -> f64 {
        let [x, y] = std::array::from_fn(|axis| {
            (Self::coordinate(point[axis], self.log_axes[axis]) - target[axis]) / spans[axis]
        });
        x * x + y * y
    }

    pub fn trace_score(&self, x: &[f64], y: &[f64]) -> Option<f64> {
        let count = x.len().min(y.len());
        let (x, y) = (&x[..count], &y[..count]);
        if x.iter()
            .zip(y)
            .any(|(&x, &y)| !self.accepts(x, y))
        {
            let (x, y): (Vec<_>, Vec<_>) = x
                .iter()
                .copied()
                .zip(y.iter().copied())
                .filter(|&(x, y)| self.accepts(x, y))
                .unzip();
            return self.finite_trace_score(&x, &y);
        }
        self.finite_trace_score(x, y)
    }

    pub fn finite_trace_score(&self, x: &[f64], y: &[f64]) -> Option<f64> {
        let count = x.len().min(y.len());
        if count == 0 {
            return None;
        }
        // Match numpy.searchsorted even for nonmonotonic XY traces.
        let mut low = 0;
        let mut high = count;
        while low < high {
            let middle = low + (high - low) / 2;
            if x[middle] < self.target[0] {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        let index = low.min(count - 1);
        let index = if index > 0
            && (x[index - 1] - self.target[0]).abs() <= (x[index] - self.target[0]).abs()
        {
            index - 1
        } else {
            index
        };
        Some(self.distance(
            [x[index], y[index]],
            self.projected_target(),
            self.spans.map(|span| span.abs().max(1e-9)),
        ))
    }

    pub fn ordered_trace_score(&self, x: &[f64], y: &[f64]) -> Option<f64> {
        let count = x.len().min(y.len());
        let split = x[..count].partition_point(|&sample| sample < self.target[0]);
        let valid = |&index: &usize| self.accepts(x[index], y[index]);
        let left = (0..split).rev().find(valid);
        let right = (split..count).find(valid);
        let index = left.into_iter().chain(right).min_by(|&a, &b| {
            (x[a] - self.target[0]).abs().total_cmp(&(x[b] - self.target[0]).abs())
        })?;
        Some(self.distance(
            [x[index], y[index]], self.projected_target(), self.spans.map(|span| span.abs().max(1e-9)),
        ))
    }

    pub fn point(&self, x: &[f64], y: &[f64]) -> Option<(usize, [f64; 2])> {
        let target = self.projected_target();
        let spans = self.spans.map(|span| span.abs().max(1e-9));
        x.iter()
            .copied()
            .zip(y.iter().copied())
            .enumerate()
            .filter(|&(_, (x, y))| self.accepts(x, y))
            .map(|(index, (x, y))| (self.distance([x, y], target, spans), index, [x, y]))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, index, point)| (index, point))
    }

    pub fn ordered_finite_point(&self, x: &[f64], y: &[f64]) -> Option<(usize, [f64; 2])> {
        let count = x.len().min(y.len());
        let target = self.projected_target();
        let spans = self.spans.map(|span| span.abs().max(1e-9));
        let split = x[..count].partition_point(|&sample| sample < self.target[0]);
        let mut best = (f64::INFINITY, count);
        let mut consider = |index: usize| {
            if !self.accepts(x[index], y[index]) {
                return true;
            }
            let dx = (Self::coordinate(x[index], self.log_axes[0]) - target[0]) / spans[0];
            // On either side of the split, X alone bounds the remaining scores.
            if dx * dx > best.0 {
                return false;
            }
            let score = self.distance([x[index], y[index]], target, spans);
            if score.total_cmp(&best.0).then_with(|| index.cmp(&best.1)).is_lt() {
                best = (score, index);
            }
            true
        };
        for index in (0..split).rev() {
            if !consider(index) { break; }
        }
        for index in split..count {
            if !consider(index) { break; }
        }
        (best.1 != count).then(|| (best.1, [x[best.1], y[best.1]]))
    }
}

#[cfg(test)]
mod tests {
    use super::Search;

    #[test]
    fn logarithmic_picking_excludes_samples_that_cannot_be_drawn() {
        let search = Search { target: [2., 1.], spans: [2., 2.], log_axes: [true; 2] };
        let x = [0., 1., 2., 3., 4.];
        let y = [1., 0., -1., 1., f64::NAN];
        assert_eq!(search.point(&x, &y), Some((3, [3., 1.])));
        assert_eq!(search.ordered_finite_point(&x, &y), Some((3, [3., 1.])));
        assert_eq!(search.ordered_trace_score(&x, &y), search.trace_score(&x, &y));
        assert!(search.trace_score(&x[..3], &y[..3]).is_none());
    }

    #[test]
    fn ordered_log_picking_matches_full_resolution_search() {
        let x: Vec<_> = (1..=10000).filter(|i| i % 7 != 0).map(f64::from).collect();
        let y: Vec<_> = x.iter().map(|&x| 2. + (x / 23.).sin()).collect();
        for log_axes in [[false, false], [true, false], [false, true], [true, true]] {
            for target_x in [0.25, 1., 50.5, 555., 1200.8, 9999., 12000.] {
                for target_y in [0.1, 1.5, 2.5, 3.7] {
                    let search = Search { target: [target_x, target_y], spans: [500., 2.], log_axes };
                    assert_eq!(search.ordered_finite_point(&x, &y), search.point(&x, &y));
                    assert_eq!(search.ordered_trace_score(&x, &y), search.trace_score(&x, &y));
                }
            }
        }
        let search = Search { target: [2., 0.], spans: [1., 1.], log_axes: [false; 2] };
        assert_eq!(search.ordered_finite_point(&[1., 3.], &[0., 0.]), Some((0, [1., 0.])));
        assert_eq!(search.ordered_finite_point(&[], &[]), None);
    }

    #[test]
    fn ordered_log_picking_preserves_full_resolution_on_a_million_samples() {
        let x: Vec<_> = (1..=1_000_000).map(f64::from).collect();
        let y: Vec<_> = x.iter().map(|&x| (x / 97.).sin()).collect();
        let searches: Vec<_> = (1..=16).map(|step| {
            let center = (step as usize) * 50_000;
            Search { target: [x[center] + 0.125, y[center] + 0.0001], spans: [400., 2.], log_axes: [false; 2] }
        }).collect();
        let start = std::time::Instant::now();
        let expected: Vec<_> = searches.iter().map(|search| search.point(&x, &y)).collect();
        let full = start.elapsed();
        let start = std::time::Instant::now();
        let hits: Vec<_> = searches.iter().map(|search| search.ordered_finite_point(&x, &y)).collect();
        let ordered = start.elapsed();
        assert_eq!(hits, expected);
        println!("16 zoomed log picks over 1,000,000 samples: full {full:?}, ordered {ordered:?}");
    }
}
