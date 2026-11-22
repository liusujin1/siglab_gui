pub(super) struct Search {
    pub target: [f64; 2],
    pub spans: [f64; 2],
    pub log_axes: [bool; 2],
}

impl Search {
    pub fn coordinate(value: f64, logarithmic: bool) -> f64 {
        if logarithmic {
            value.max(1e-300).log10()
        } else {
            value
        }
    }

    fn projected_target(&self) -> [f64; 2] {
        std::array::from_fn(|axis| Self::coordinate(self.target[axis], self.log_axes[axis]))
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
        if count == 0 {
            return None;
        }
        if x.iter()
            .zip(y)
            .any(|(&x, &y)| !x.is_finite() || !y.is_finite())
        {
            let (x, y): (Vec<_>, Vec<_>) = x
                .iter()
                .copied()
                .zip(y.iter().copied())
                .filter(|(x, y)| x.is_finite() && y.is_finite())
                .unzip();
            return self.trace_score(&x, &y);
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

    pub fn point(&self, x: &[f64], y: &[f64]) -> Option<(usize, [f64; 2])> {
        let target = self.projected_target();
        let spans = self.spans.map(|span| span.abs().max(1e-9));
        x.iter()
            .copied()
            .zip(y.iter().copied())
            .enumerate()
            .filter(|(_, (x, y))| x.is_finite() && y.is_finite())
            .map(|(index, (x, y))| (self.distance([x, y], target, spans), index, [x, y]))
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, index, point)| (index, point))
    }
}
