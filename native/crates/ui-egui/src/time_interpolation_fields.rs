pub(super) fn count_for_step(step: f64, duration: f64, limit: usize) -> usize {
    ((duration / step).floor() as usize)
        .saturating_add(1)
        .clamp(2, limit)
}

pub(super) fn step_for_count(duration: f64, count: usize) -> f64 {
    let step = duration / count.saturating_sub(1).max(1) as f64;
    // The original spin box rounds the linked step to nine decimal places.
    ((step * 1e9).round() / 1e9).clamp(1e-12, 1e12)
}
