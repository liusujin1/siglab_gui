pub(crate) use vna_core::units::format_significant as significant;

pub(crate) fn choices() -> impl Iterator<Item = f64> {
    (0..10).map(|step| 10. * 0.5_f64.powi(step)).chain([-1.])
}

pub(crate) fn label(volts: f64) -> String {
    if volts < 0. {
        "Auto".into()
    } else if volts >= 1. {
        format!("{} V", significant(volts, 3))
    } else if volts >= 0.001 {
        format!("{} mV", significant(volts * 1000., 3))
    } else {
        format!("{} V", significant(volts, 6))
    }
}
