use vna_core::units::format_significant;

pub(super) fn x_tick(value: f64, spacing: f64) -> String {
    if !(0.001..10000.).contains(&value.abs()) {
        return format_significant(value, 6);
    }
    let places = (-spacing.log10()).ceil().clamp(0., 324.) as usize;
    format!("{value:.places$}")
}

pub(crate) fn y_tick(value: f64) -> String {
    if !value.is_finite() {
        return String::new();
    }
    if value == 0. {
        return String::from("0");
    }
    if (0.001..10000.).contains(&value.abs()) {
        return format_significant(value, 6);
    }
    let mut text = format!("{value:.3e}");
    let exponent = text
        .find('e')
        .filter(|&index| !text[index + 1..].starts_with('-'));
    if let Some(index) = exponent {
        text.insert(index + 1, '+');
    }
    text
}

pub(crate) fn log_tick(coordinate: f64) -> String {
    let value = 10_f64.powf(coordinate);
    let exponent = value.log10();
    if !exponent.is_finite() || (exponent - exponent.round()).abs() >= 1e-6 {
        return String::new();
    }
    if value >= 1e6 {
        format!("{}M", format_significant(value / 1e6, 6))
    } else if value >= 1e3 {
        format!("{}k", format_significant(value / 1e3, 6))
    } else {
        format_significant(value, if value >= 1. { 6 } else { 3 })
    }
}

pub(crate) fn log_y_tick(coordinate: f64) -> String {
    let value = 10_f64.powf(coordinate);
    let exponent = value.log10();
    if !exponent.is_finite() || (exponent - exponent.round()).abs() >= 1e-6 {
        return String::new();
    }
    let exp = exponent.round() as i32;
    if !(-3..=3).contains(&exp) {
        return format!("10{}", superscript_i32(exp));
    }
    format_significant(value, if value >= 1. { 6 } else { 3 })
}

fn superscript_i32(value: i32) -> String {
    value
        .to_string()
        .chars()
        .map(|ch| match ch {
            '-' => '⁻',
            '0' => '⁰',
            '1' => '¹',
            '2' => '²',
            '3' => '³',
            '4' => '⁴',
            '5' => '⁵',
            '6' => '⁶',
            '7' => '⁷',
            '8' => '⁸',
            '9' => '⁹',
            other => other,
        })
        .collect()
}
