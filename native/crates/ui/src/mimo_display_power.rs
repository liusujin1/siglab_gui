pub(super) fn display_power(
    frequency: f64,
    power: f64,
    derivative: i32,
    gain: f64,
    highpass: Option<f64>,
) -> Option<f64> {
    if !frequency.is_finite()
        || frequency <= 0.
        || !power.is_finite()
        || power <= 0.
        || (derivative < 0
            && highpass.is_some_and(|cutoff| cutoff.is_finite() && frequency < cutoff))
    {
        return None;
    }
    let omega = std::f64::consts::TAU * frequency;
    let converted = if derivative < 0 {
        power / omega.powi(-derivative * 2)
    } else {
        power * omega.powi(derivative * 2)
    };
    let value = converted * gain;
    (value.is_finite() && value > 0.).then_some(value)
}
