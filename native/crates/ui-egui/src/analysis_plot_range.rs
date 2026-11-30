pub(super) type Extent = Option<[f64; 2]>;

const MARGIN: [f64; 2] = [0.04, 0.08];

pub(super) fn extent(values: impl IntoIterator<Item = f64>, log: bool) -> Extent {
    values.into_iter().fold(None, |extent, value| {
        if value.is_finite() && (!log || value > 0.) {
            merge(extent, Some([value, value]))
        } else {
            extent
        }
    })
}

pub(super) fn merge(left: Extent, right: Extent) -> Extent {
    match (left, right) {
        (Some([lo, hi]), Some([other_lo, other_hi])) => Some([lo.min(other_lo), hi.max(other_hi)]),
        (left, right) => left.or(right),
    }
}

pub(super) fn plot_extent([lo, hi]: [f64; 2], log: bool, axis: usize) -> [f64; 2] {
    padded_extent([lo, hi], log, MARGIN[axis])
}

pub(super) fn padded_extent([lo, hi]: [f64; 2], log: bool, padding: f64) -> [f64; 2] {
    let [lo, hi] = if log {
        if lo == hi {
            let center = lo.max(1e-300);
            let factor = 10_f64.powf(0.05);
            [(center / factor).log10(), (center * factor).log10()]
        } else {
            [lo.log10(), hi.log10()]
        }
    } else if lo == hi {
        let span = lo.abs().max(1.) * 0.05;
        [lo - span, hi + span]
    } else {
        [lo, hi]
    };
    let margin = padding * (hi - lo);
    [lo - margin, hi + margin]
}
