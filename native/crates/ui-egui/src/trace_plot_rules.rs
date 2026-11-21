pub(crate) fn frequency_in_range(x: f64, range: [f64; 2]) -> bool {
    let [start, end] = range;
    let (low, high) = if start > end {
        (end, start)
    } else {
        (start, end)
    };
    let bounded = high > low;
    x.is_finite() && x > 0. && (!bounded || (x >= low && x <= high))
}

pub(crate) fn psd_bins(frequency: Vec<f64>, power: Vec<f64>) -> (Vec<f64>, Vec<f64>) {
    let (mut frequency, mut power): (Vec<_>, Vec<_>) = frequency
        .into_iter()
        .zip(power)
        .filter(|(x, y)| x.is_finite() && y.is_finite() && *x > 0. && *y > 0.)
        .unzip();
    if frequency.len() > 2 {
        frequency.drain(..2);
        power.drain(..2);
    }
    (frequency, power)
}
