// Decimal digit blocks in the Python 3.14 reference, including fullwidth channel numbers.
const DECIMAL_ZEROES: &[u32] = &[
    0x30, 0x660, 0x6f0, 0x7c0, 0x966, 0x9e6, 0xa66, 0xae6, 0xb66, 0xbe6, 0xc66, 0xce6, 0xd66,
    0xde6, 0xe50, 0xed0, 0xf20, 0x1040, 0x1090, 0x17e0, 0x1810, 0x1946, 0x19d0, 0x1a80, 0x1a90,
    0x1b50, 0x1bb0, 0x1c40, 0x1c50, 0xa620, 0xa8d0, 0xa900, 0xa9d0, 0xa9f0, 0xaa50, 0xabf0, 0xff10,
    0x104a0, 0x10d30, 0x10d40, 0x11066, 0x110f0, 0x11136, 0x111d0, 0x112f0, 0x11450, 0x114d0,
    0x11650, 0x116c0, 0x116d0, 0x116da, 0x11730, 0x118e0, 0x11950, 0x11bf0, 0x11c50, 0x11d50,
    0x11da0, 0x11f50, 0x16130, 0x16a60, 0x16ac0, 0x16b50, 0x16d70, 0x1ccf0, 0x1d7ce, 0x1d7d8,
    0x1d7e2, 0x1d7ec, 0x1d7f6, 0x1e140, 0x1e2f0, 0x1e4f0, 0x1e5f1, 0x1e950, 0x1fbf0,
];

pub(super) fn parse_channels(text: &str) -> Vec<usize> {
    let mut channels = Vec::new();
    for number in text.split([',', ';']).filter_map(channel_number) {
        if !channels.contains(&number) {
            channels.push(number);
        }
    }
    channels
}

fn channel_number(text: &str) -> Option<usize> {
    let text = text.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
    let digits = text.strip_prefix('+').unwrap_or(text);
    let mut value = 0_usize;
    for group in digits.split('_') {
        if group.is_empty() {
            return None;
        }
        for character in group.chars() {
            let digit = decimal_digit(character)?;
            value = value.checked_mul(10)?.checked_add(usize::from(digit))?;
        }
    }
    (value != 0).then_some(value)
}

pub(super) fn decimal_digit(character: char) -> Option<u8> {
    let code = u32::from(character);
    let index = DECIMAL_ZEROES.partition_point(|&zero| zero <= code);
    let digit = code.checked_sub(*DECIMAL_ZEROES.get(index.checked_sub(1)?)?)?;
    (digit <= 9).then_some(digit as u8)
}
