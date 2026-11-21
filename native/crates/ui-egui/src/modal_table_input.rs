use super::foundation_channels::decimal_digit;

fn python_space(character: char) -> bool {
    character.is_whitespace() || ('\x1c'..='\x1f').contains(&character)
}

pub(super) fn normalize_endpoint(text: &str, points: &[&str]) -> String {
    let text = text.trim_matches(python_space);
    let find = |value: &str| {
        let key = value.to_uppercase();
        points
            .iter()
            .copied()
            .find(|point| point.to_uppercase() == key)
    };
    if let Some(point) = find(text) {
        return point.to_owned();
    }

    let number = text
        .strip_prefix(['P', 'p'])
        .unwrap_or(text)
        .trim_start_matches(python_space);
    let digits = match number.split_once('.') {
        Some((digits, decimals))
            if !decimals.is_empty() && decimals.bytes().all(|digit| digit == b'0') =>
        {
            digits
        }
        Some(_) => return text.to_owned(),
        None => number,
    };
    let Some(digits) = digits
        .chars()
        .map(|character| decimal_digit(character).map(|digit| char::from(b'0' + digit)))
        .collect::<Option<String>>()
    else {
        return text.to_owned();
    };
    if digits.is_empty() {
        return text.to_owned();
    }
    let digits = digits.trim_start_matches('0');
    let candidate = format!("P{}", if digits.is_empty() { "0" } else { digits });
    find(&candidate).unwrap_or(&candidate).to_owned()
}

pub(super) fn row_number(text: &str, count: usize) -> Option<usize> {
    let ascii: String = text
        .trim_matches(python_space)
        .chars()
        .map(|character| {
            decimal_digit(character).map_or(character, |digit| char::from(b'0' + digit))
        })
        .collect();
    let bytes = ascii.as_bytes();
    for (index, &character) in bytes.iter().enumerate() {
        if character == b'_'
            && (index == 0
                || !bytes[index - 1].is_ascii_digit()
                || !bytes.get(index + 1).is_some_and(u8::is_ascii_digit))
        {
            return None;
        }
    }
    let row = ascii.replace('_', "").parse::<f64>().ok()?.trunc();
    if !row.is_finite() || row < 1.0 || row as u128 > count as u128 {
        return None;
    }
    Some(row as usize - 1)
}
