pub(super) const MAX_FREQUENCY: f64 = 1e9;

pub(super) fn toggle_frequency_range(
    current: [f64; 2],
    saved: [f64; 2],
    limited: bool,
) -> ([f64; 2], [f64; 2]) {
    if limited {
        (saved.map(|value| value.clamp(0., MAX_FREQUENCY)), saved)
    } else {
        ([0.; 2], current)
    }
}
