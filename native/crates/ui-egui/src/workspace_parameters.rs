use super::foundation_channels::decimal_digit;
pub(super) use vna_core::curves::DerivationScalar as Scalar;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NumberError {
    Invalid,
    Nonfinite,
}

pub(super) fn optional_number(text: &str) -> Result<Option<f64>, NumberError> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
    if text.is_empty() {
        return Ok(None);
    }
    let normalized: String = text
        .chars()
        .map(|c| decimal_digit(c).map_or(c, |digit| char::from(b'0' + digit)))
        .collect();
    let bytes = normalized.as_bytes();
    let mut numeric = String::with_capacity(bytes.len());
    for (index, &byte) in bytes.iter().enumerate() {
        match byte {
            b'_' if index > 0
                && bytes[index - 1].is_ascii_digit()
                && bytes.get(index + 1).is_some_and(u8::is_ascii_digit) => {}
            b'0'..=b'9' | b'+' | b'-' | b'.' | b'a'..=b'z' | b'A'..=b'Z' => {
                numeric.push(char::from(byte));
            }
            _ => return Err(NumberError::Invalid),
        }
    }
    let value = numeric.parse::<f64>().map_err(|_| NumberError::Invalid)?;
    if value.is_finite() {
        Ok(Some(value))
    } else {
        Err(NumberError::Nonfinite)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FrequencyError {
    Lower(NumberError),
    Upper(NumberError),
    Reversed,
    NegativeLower,
    NonpositiveUpper,
}

impl FrequencyError {
    pub(super) fn is_upper(self) -> bool {
        matches!(self, Self::Upper(_) | Self::NonpositiveUpper)
    }

    pub(super) fn message(self) -> &'static str {
        match self {
            Self::Lower(NumberError::Invalid) | Self::Upper(NumberError::Invalid) => {
                "请输入有效数字。"
            }
            Self::Lower(NumberError::Nonfinite) | Self::Upper(NumberError::Nonfinite) => {
                "数值必须为有限值。"
            }
            Self::Reversed => "频率下限必须小于频率上限。",
            Self::NegativeLower => "频率下限不能小于 0 Hz。",
            Self::NonpositiveUpper => "频率上限必须大于 0 Hz。",
        }
    }
}

pub(super) fn frequency_limits(
    lower: &str,
    upper: &str,
) -> Result<[Option<f64>; 2], FrequencyError> {
    let lower = optional_number(lower).map_err(FrequencyError::Lower)?;
    let upper = optional_number(upper).map_err(FrequencyError::Upper)?;
    if matches!((lower, upper), (Some(lower), Some(upper)) if lower >= upper) {
        return Err(FrequencyError::Reversed);
    }
    if lower.is_some_and(|value| value < 0.0) {
        return Err(FrequencyError::NegativeLower);
    }
    if upper.is_some_and(|value| value <= 0.0) {
        return Err(FrequencyError::NonpositiveUpper);
    }
    Ok([lower, upper])
}
