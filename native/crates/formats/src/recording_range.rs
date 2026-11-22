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

pub(super) fn mixed_sample_range(
    total: u64,
    origin: u64,
    rate: f64,
    binary_spans: &[[u64; 2]],
    seconds: [Option<f64>; 2],
) -> std::ops::Range<u64> {
    let mut range = sample_range(total, origin, rate, false, seconds);
    let binary = sample_range(total, origin, rate, true, seconds);
    // Binary segments can add a bracketing sample at either edge of the text range.
    for &[start, end] in binary_spans {
        if start >= binary.end {
            break;
        }
        let first = start.max(binary.start);
        let last = end.min(binary.end);
        if first < last {
            if range.is_empty() {
                range = first..last;
            } else {
                range.start = range.start.min(first);
                range.end = range.end.max(last);
            }
        }
    }
    range
}

pub(super) fn text_manifest_sample_range(
    total: u64,
    rate: f64,
    seconds: [Option<f64>; 2],
) -> std::ops::Range<u64> {
    let [start, end] = seconds;
    // The Python text-only full-range cache uses the rounded indices to decide
    // whether to return the complete recording instead of filtering individual samples.
    let first = (start.unwrap_or(0.) * rate).floor();
    let end_index = end.map_or(total, |time| (time * rate).ceil() as u64);
    if first <= 0. && end_index >= total {
        0..total
    } else {
        sample_range(total, 0, rate, false, seconds)
    }
}
