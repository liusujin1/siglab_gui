use std::ops::RangeInclusive;

pub(super) fn legend_step(points: u8, delta: f32, range: RangeInclusive<u8>) -> u8 {
    let next = if delta > 0. {
        points.saturating_add(1)
    } else {
        points.saturating_sub(1)
    };
    next.clamp(*range.start(), *range.end())
}

pub(super) fn span_scales(angle_delta: f64, axes: [bool; 2]) -> [f64; 2] {
    // Match pyqtgraph's ViewBox wheel scaling. One Windows wheel notch is 120.
    let scale = 1.02_f64.powf(-angle_delta / 8.);
    axes.map(|zoom| if zoom { scale } else { 1. })
}
