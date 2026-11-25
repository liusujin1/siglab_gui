use vna_core::peak_envelope;
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*};

pub const BACKGROUND: u32 = rgb(245, 247, 249);
pub const INK: u32 = rgb(35, 45, 53);
pub const MUTED: u32 = rgb(97, 111, 123);
pub const GRID: u32 = rgb(222, 229, 234);
pub const COLORS: [u32; 4] = [
    rgb(0, 131, 119),
    rgb(201, 55, 101),
    rgb(197, 129, 12),
    rgb(56, 100, 199),
];
pub const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

pub unsafe fn text(dc: HDC, x: i32, y: i32, value: &str, color: u32) {
    let utf16: Vec<_> = value.encode_utf16().collect();
    SetTextColor(dc, color);
    TextOutW(dc, x, y, utf16.as_ptr(), utf16.len() as i32);
}

pub unsafe fn fill(dc: HDC, rect: RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, &rect, brush);
    DeleteObject(brush);
}

pub unsafe fn line(dc: HDC, a: (i32, i32), b: (i32, i32), color: u32) {
    let pen = CreatePen(PS_SOLID, 0, color);
    let previous = SelectObject(dc, pen);
    MoveToEx(dc, a.0, a.1, std::ptr::null_mut());
    LineTo(dc, b.0, b.1);
    SelectObject(dc, previous);
    DeleteObject(pen);
}

pub unsafe fn axes(dc: HDC, bounds: RECT, x_min: f64, x_max: f64, y_min: f64, y_max: f64) {
    fill(dc, bounds, rgb(255, 255, 255));
    for index in 0..=4 {
        let y = bounds.top + (bounds.bottom - bounds.top) * index / 4;
        line(dc, (bounds.left, y), (bounds.right, y), GRID);
        text(
            dc,
            bounds.left - 72,
            y - 9,
            &format!("{:.2}", y_max - (y_max - y_min) * index as f64 / 4.0),
            MUTED,
        );
    }
    for index in 0..=4 {
        let x = bounds.left + (bounds.right - bounds.left) * index / 4;
        line(dc, (x, bounds.top), (x, bounds.bottom), GRID);
        let label = format!("{:.2}", x_min + (x_max - x_min) * index as f64 / 4.0);
        let utf16: Vec<_> = label.encode_utf16().collect();
        let mut extent = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, utf16.as_ptr(), utf16.len() as i32, &mut extent);
        let label_x =
            (x - extent.cx / 2).clamp(bounds.left, (bounds.right - extent.cx).max(bounds.left));
        text(dc, label_x, bounds.bottom + 7, &label, MUTED);
    }
}

pub unsafe fn curve(
    dc: HDC,
    bounds: RECT,
    values: &[f64],
    y_min: f64,
    y_max: f64,
    color: u32,
    db: bool,
) {
    if values.len() < 2 || bounds.right <= bounds.left {
        return;
    }
    let reduced = peak_envelope(values, (bounds.right - bounds.left) as usize);
    let points: Vec<_> = reduced
        .iter()
        .map(|(index, value)| {
            let value = if db {
                10.0 * value.max(1e-30).log10()
            } else {
                *value
            };
            let fraction = ((y_max - value) / (y_max - y_min)).clamp(0.0, 1.0);
            POINT {
                x: bounds.left
                    + ((bounds.right - bounds.left) as f64 * *index as f64
                        / (values.len() - 1) as f64)
                        .round() as i32,
                y: bounds.top + ((bounds.bottom - bounds.top) as f64 * fraction).round() as i32,
            }
        })
        .collect();
    let pen = CreatePen(PS_SOLID, 0, color);
    let previous = SelectObject(dc, pen);
    Polyline(dc, points.as_ptr(), points.len() as i32);
    OffsetViewportOrgEx(dc, 1, 0, std::ptr::null_mut());
    Polyline(dc, points.as_ptr(), points.len() as i32);
    OffsetViewportOrgEx(dc, -1, 0, std::ptr::null_mut());
    SelectObject(dc, previous);
    DeleteObject(pen);
}
