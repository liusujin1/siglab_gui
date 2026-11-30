use super::foundation_channels::decimal_digit;

pub(super) const COLUMN_GAP: f32 = 6.;

pub(super) fn table_header(
    ui: &mut egui::Ui,
    columns: &[(&str, f32)],
    height: f32,
    p: super::theme::Palette,
) {
    let width = columns.iter().map(|(_, width)| width).sum::<f32>()
        + COLUMN_GAP * columns.len().saturating_sub(1) as f32;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
    ui.painter().rect_filled(rect, 2., p.cell_bg);
    ui.painter().hline(rect.x_range(), rect.bottom(), egui::Stroke::new(1.0, p.border));
    let font = egui::TextStyle::Body.resolve(ui.style());
    let mut left = rect.left();
    for (idx, &(title, col_w)) in columns.iter().enumerate() {
        if idx > 0 {
            let x = left - COLUMN_GAP * 0.5;
            ui.painter().vline(x, rect.y_range(), egui::Stroke::new(0.75, p.subtle_border));
        }
        ui.painter().text(
            egui::pos2(left + col_w / 2., rect.center().y),
            egui::Align2::CENTER_CENTER,
            title,
            font.clone(),
            p.text,
        );
        left += col_w + COLUMN_GAP;
    }
}

pub(super) fn paint_grid_dividers(
    ui: &egui::Ui,
    rect: egui::Rect,
    columns: &[(&str, f32)],
    row_height: f32,
    row_spacing: f32,
    row_count: usize,
    p: super::theme::Palette,
) {
    let stroke = egui::Stroke::new(0.75, p.subtle_border);
    let stride = row_height + row_spacing;
    for r in 0..row_count {
        let y = rect.top() + (r as f32 + 1.0) * stride - row_spacing * 0.5;
        if y <= rect.bottom() + 1.0 {
            ui.painter().hline(rect.x_range(), y, stroke);
        }
    }
    let mut left = rect.left();
    for (idx, &(_, col_w)) in columns.iter().enumerate() {
        if idx > 0 {
            let x = left - COLUMN_GAP * 0.5;
            ui.painter().vline(x, rect.y_range(), stroke);
        }
        left += col_w + COLUMN_GAP;
    }
}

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
