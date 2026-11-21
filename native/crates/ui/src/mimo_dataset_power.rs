pub(super) fn series_factor(factor: f64) -> f64 {
    if factor == 0. { 1. } else { factor }
}

pub(super) fn positive_psd(
    frequency: f64,
    power: f64,
    amplitude_gain: f64,
    density_gain: f64,
) -> Option<f64> {
    let value = power * (amplitude_gain * amplitude_gain) * density_gain;
    (frequency.is_finite() && frequency > 0. && value.is_finite() && value > 0.).then_some(value)
}
