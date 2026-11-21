pub(super) fn sample_range(
    total: u64,
    origin: u64,
    rate: f64,
    binary: bool,
    [start, end]: [Option<f64>; 2],
) -> std::ops::Range<u64> {
    let index = |time: f64, after: bool| {
        if binary {
            // The Python binary reader includes the samples bracketing the requested interval.
            let sample = time * rate;
            let sample = if after {
                (sample.ceil() + 1.) as u64
            } else {
                sample.floor() as u64
            };
            return sample.saturating_sub(origin).min(total);
        }
        let (mut lo, mut hi) = (0, total);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let seconds = origin.saturating_add(mid) as f64 / rate;
            if seconds < time || (after && seconds == time) {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        lo
    };
    let first = start.map_or(0, |time| index(time, false));
    let last = end.map_or(total, |time| index(time, true));
    first..last.max(first)
}
