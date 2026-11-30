use std::path::Path;
use vna_formats::text::decimal_digit;

pub(crate) fn suggested_vna_filename(source: Option<&Path>) -> String {
    let Some(stem) = source.and_then(Path::file_stem).and_then(|stem| stem.to_str()) else {
        return "session.vna".into();
    };
    let mut prefix_end = stem.len();
    let mut reversed_digits = Vec::new();
    let mut carry = 1;
    for (offset, ch) in stem.char_indices().rev() {
        let Some(digit) = decimal_digit(ch) else { break };
        let sum = digit + carry;
        reversed_digits.push(char::from(b'0' + sum % 10));
        carry = sum / 10;
        prefix_end = offset;
    }
    if !reversed_digits.is_empty() && carry != 0 {
        reversed_digits.push('1');
    }
    let number: String = reversed_digits.into_iter().rev().collect();
    format!("{}{number}.vna", &stem[..prefix_end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered_suggestions_keep_the_prefix_and_padding() {
        assert_eq!(suggested_vna_filename(None), "session.vna");
        for (source, expected) in [
            ("测点009.vna", "测点010.vna"),
            ("capture099.json", "capture100.vna"),
            ("99.vna", "100.vna"),
            ("run.vna", "run.vna"),
            ("shift.2.dat", "shift.3.vna"),
            ("测点\u{ff10}\u{ff10}\u{ff19}.vna", "测点010.vna"),
            ("run\u{660}\u{669}\u{669}.vna", "run100.vna"),
            ("run0\u{ff19}.vna", "run10.vna"),
            ("run\u{1d7f5}\u{1d7ff}.vna", "run100.vna"),
            ("run\u{b2}.vna", "run\u{b2}.vna"),
        ] {
            assert_eq!(suggested_vna_filename(Some(Path::new(source))), expected);
        }
    }
}
