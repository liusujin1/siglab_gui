pub(super) fn density_parameters(
    density: bool,
    rbw: Option<f64>,
    inferred_rbw: f64,
    window: Option<f64>,
    apply_window: bool,
) -> (f64, f64) {
    if density {
        return (1., 1.);
    }
    let rbw = rbw
        .filter(|value| *value > 0.)
        .unwrap_or(inferred_rbw)
        .max(1e-20);
    let correction = window
        .filter(|value| apply_window && *value > 0.)
        .unwrap_or(1.);
    (rbw, correction)
}
