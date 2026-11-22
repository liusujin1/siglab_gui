pub(super) fn upper_height(available: f32, requested: f32, minimum: f32) -> f32 {
    let minimum = minimum.min(available * 0.5);
    requested.clamp(minimum, available - minimum)
}
