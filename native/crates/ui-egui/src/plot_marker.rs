pub(super) fn snap_by_x(x: &[f64], y: &[f64], target: f64) -> Option<[f64; 2]> {
    let last = x.len().min(y.len()).checked_sub(1)?;
    // The Python marker uses searchsorted(side="left"), including on stored XY traces.
    let (mut start, mut end) = (0, last + 1);
    while start < end {
        let middle = start + (end - start) / 2;
        let value = x[middle];
        if value < target || (target.is_nan() && !value.is_nan()) {
            start = middle + 1;
        } else {
            end = middle;
        }
    }
    let right = start.min(last);
    let index = if right > 0 && (x[right - 1] - target).abs() <= (x[right] - target).abs() {
        right - 1
    } else {
        right
    };
    Some([x[index], y[index]])
}
