use crate::{controls::{self, wide}, plot_data};
use std::{cell::{Cell, RefCell}, ffi::c_void};
use vna_core::{
    curves::{db_profile, sample_db_points},
    ground::RealCurve,
    traces::TraceKind,
    workspace::{CurveData, WorkspaceCurve},
    Error, Result,
};
use vna_formats::curve_points;
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::EM_SETLIMITTEXT, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const RESET: usize = 10;
const READOUT: usize = 11;
const IMPORT: usize = 12;
const EXPORT: usize = 13;
const NUMERIC: usize = 14;
const POINT_TEXT: usize = 15;
const MIN_SPACING: f64 = 1e-9;

#[derive(Clone, Copy)]
struct Axes {
    rect: RECT,
    frequency: [f64; 2],
    decibels: [f64; 2],
}

impl Axes {
    fn pixel(self, log_frequency: f64, decibels: f64) -> POINT {
        let fraction = |value, range: [f64; 2]| (value - range[0]) / (range[1] - range[0]);
        POINT {
            x: self.rect.left.saturating_add((fraction(log_frequency, self.frequency)
                * (self.rect.right - self.rect.left) as f64).round() as i32),
            y: self.rect.bottom.saturating_sub((fraction(decibels, self.decibels)
                * (self.rect.bottom - self.rect.top) as f64).round() as i32),
        }
    }

    fn data(self, position: POINT) -> [f64; 2] {
        let horizontal = (position.x - self.rect.left) as f64 / (self.rect.right - self.rect.left) as f64;
        let vertical = (self.rect.bottom - position.y) as f64 / (self.rect.bottom - self.rect.top) as f64;
        [self.frequency[0] + horizontal.clamp(0., 1.) * (self.frequency[1] - self.frequency[0]),
            self.decibels[0] + vertical.clamp(0., 1.) * (self.decibels[1] - self.decibels[0])]
    }
}

struct Editor {
    hwnd: HWND,
    font: HFONT,
    dpi: i32,
    source: RealCurve,
    points: RealCurve,
    initial: RealCurve,
    frequency: [f64; 2],
    decibels: [f64; 2],
    selected: Option<usize>,
    dragging: bool,
    numeric: bool,
    result: Option<RealCurve>,
}

struct Context {
    state: RefCell<Editor>,
    closed: Cell<bool>,
}

fn magnitude(curve: &WorkspaceCurve) -> Result<(RealCurve, bool)> {
    match &curve.data {
        CurveData::Real { .. } if matches!(curve.trace, TraceKind::Psd | TraceKind::Autospectrum) =>
            Ok((curve.data.as_real()?, true)),
        CurveData::Complex { .. } if curve.trace == TraceKind::Frf => {
            let data = curve.data.as_transfer()?;
            Ok((RealCurve { x: data.x, y: data.y.into_iter().map(|sample| sample.norm()).collect() }, false))
        }
        _ => Err(Error::Invalid("请选中一条 PSD、幅值谱或复数 FRF 曲线".into())),
    }
}

fn selection(points: &RealCurve, axes: Axes, target: POINT, radius: i32) -> Option<usize> {
    points.x.iter().zip(&points.y).enumerate().filter_map(|(index, (frequency, decibels))| {
        let pixel = axes.pixel(frequency.log10(), *decibels);
        let dx = i64::from(pixel.x) - i64::from(target.x);
        let dy = i64::from(pixel.y) - i64::from(target.y);
        if dx.abs() > i64::from(radius) || dy.abs() > i64::from(radius) { return None; }
        let distance = dx * dx + dy * dy;
        (distance <= i64::from(radius).pow(2)).then_some((distance, index))
    }).min().map(|(_, index)| index)
}

fn move_point(points: &mut RealCurve, index: usize, log_frequency: f64, decibels: f64) {
    if index > 0 && index + 1 < points.x.len() {
        let minimum = points.x[index - 1].log10() + MIN_SPACING;
        let maximum = points.x[index + 1].log10() - MIN_SPACING;
        if minimum < maximum {
            points.x[index] = 10f64.powf(log_frequency.clamp(minimum, maximum));
        }
    }
    points.y[index] = decibels;
}

fn add_point(points: &mut RealCurve, log_frequency: f64, decibels: f64) -> Option<usize> {
    if points.x.len() >= curve_points::MAX_POINTS { return None; }
    let frequency = 10f64.powf(log_frequency);
    let index = points.x.partition_point(|value| *value < frequency);
    if index == 0 || index == points.x.len()
        || (log_frequency - points.x[index - 1].log10()) <= MIN_SPACING
        || (points.x[index].log10() - log_frequency) <= MIN_SPACING {
        return None;
    }
    points.x.insert(index, frequency);
    points.y.insert(index, decibels);
    Some(index)
}

fn remove_point(points: &mut RealCurve, index: usize) -> bool {
    if index == 0 || index + 1 >= points.x.len() { return false; }
    points.x.remove(index);
    points.y.remove(index);
    true
}

fn color(red: u32, green: u32, blue: u32) -> u32 { red | green << 8 | blue << 16 }

unsafe fn paint_text(dc: HDC, x: i32, y: i32, value: &str, ink: u32) {
    SetTextColor(dc, ink);
    let value = wide(value);
    TextOutW(dc, x, y, value.as_ptr(), (value.len() - 1) as i32);
}

impl Editor {
    fn scale(&self, value: i32) -> i32 { value * self.dpi / 96 }

    unsafe fn edit(&self) -> HWND { GetDlgItem(self.hwnd, POINT_TEXT as i32) }

    unsafe fn read_points(&self) -> Result<RealCurve> {
        if self.numeric { curve_points::parse(&controls::content(self.edit())) }
        else { Ok(self.points.clone()) }
    }

    unsafe fn replace_points(&mut self, points: RealCurve) -> Result<()> {
        let frequency = [points.x[0].log10(), points.x.last().unwrap().log10()];
        if frequency[1] - frequency[0] <= MIN_SPACING {
            return Err(Error::Invalid("曲线的有效频率范围过窄".into()));
        }
        let [low, high] = points.y.iter().chain(&self.source.y).filter(|value| value.is_finite())
            .fold([f64::INFINITY, f64::NEG_INFINITY], |[low, high], value| [low.min(*value), high.max(*value)]);
        let padding = ((high - low) * 0.12).max(12.);
        if !((high + padding) - (low - padding)).is_finite() {
            return Err(Error::Invalid("控制点的 dB 范围过大".into()));
        }
        if self.numeric {
            SetWindowTextW(self.edit(), wide(&curve_points::text(&points)?).as_ptr());
        }
        self.frequency = frequency;
        self.decibels = [low - padding, high + padding];
        self.points = points;
        self.selected = None;
        self.repaint();
        Ok(())
    }

    unsafe fn command(&mut self, id: usize) -> Result<()> {
        match id {
            RESET => self.replace_points(self.initial.clone())?,
            IMPORT => {
                if let Some(path) = controls::choose_file(self.hwnd, false, "导入曲线控制点",
                    "控制点 CSV / TXT\0*.csv;*.txt\0\0", "", "csv")? {
                    self.replace_points(curve_points::load(&path)?)?;
                }
            }
            EXPORT => {
                let points = self.read_points()?;
                if let Some(path) = controls::choose_file(self.hwnd, true, "导出曲线控制点",
                    "控制点 CSV\0*.csv\0\0", "curve_points.csv", "csv")? {
                    curve_points::save(&path, &points)?;
                }
            }
            NUMERIC => {
                let points = self.read_points()?;
                self.replace_points(points)?;
                self.numeric = !self.numeric;
                if self.numeric {
                    SetWindowTextW(self.edit(), wide(&curve_points::text(&self.points)?).as_ptr());
                }
                ShowWindow(self.edit(), if self.numeric { SW_SHOW } else { SW_HIDE });
                if self.numeric { SetFocus(self.edit()); }
                SetWindowTextW(GetDlgItem(self.hwnd, NUMERIC as i32),
                    wide(if self.numeric { "返回图形" } else { "数值编辑" }).as_ptr());
            }
            id if id == IDOK as usize => {
                let points = self.read_points()?;
                self.replace_points(points)?;
                if self.points.x != self.initial.x || self.points.y != self.initial.y {
                    self.result = Some(self.points.clone());
                }
                DestroyWindow(self.hwnd);
            }
            id if id == IDCANCEL as usize => { DestroyWindow(self.hwnd); }
            _ => {}
        }
        Ok(())
    }

    unsafe fn axes(&self) -> Option<Axes> {
        let mut client = std::mem::zeroed();
        GetClientRect(self.hwnd, &mut client);
        let rect = RECT { left: self.scale(76), top: self.scale(32),
            right: client.right - self.scale(22), bottom: client.bottom - self.scale(112) };
        (rect.right > rect.left && rect.bottom > rect.top).then_some(Axes {
            rect, frequency: self.frequency, decibels: self.decibels,
        })
    }

    unsafe fn repaint(&self) {
        let text = self.selected.map_or(String::new(), |index|
            format!("{:.6} Hz    {:.3} dB", self.points.x[index], self.points.y[index]));
        SetWindowTextW(GetDlgItem(self.hwnd, READOUT as i32), wide(&text).as_ptr());
        InvalidateRect(self.hwnd, std::ptr::null(), 0);
    }

    unsafe fn paint(&self) {
        let mut paint = std::mem::zeroed();
        let destination = BeginPaint(self.hwnd, &mut paint);
        let mut client = std::mem::zeroed();
        GetClientRect(self.hwnd, &mut client);
        let dc = CreateCompatibleDC(destination);
        let bitmap = CreateCompatibleBitmap(destination, client.right.max(1), client.bottom.max(1));
        if dc != 0 && bitmap != 0 {
            let original_bitmap = SelectObject(dc, bitmap);
            let original_font = SelectObject(dc, self.font);
            FillRect(dc, &client, (COLOR_BTNFACE + 1) as _);
            SetBkMode(dc, TRANSPARENT as i32);
            if !self.numeric {
                if let Some(axes) = self.axes() { self.draw(dc, axes); }
            }
            BitBlt(destination, 0, 0, client.right, client.bottom, dc, 0, 0, SRCCOPY);
            SelectObject(dc, original_font);
            SelectObject(dc, original_bitmap);
        }
        if bitmap != 0 { DeleteObject(bitmap); }
        if dc != 0 { DeleteDC(dc); }
        EndPaint(self.hwnd, &paint);
    }

    unsafe fn draw(&self, dc: HDC, axes: Axes) {
        let area = axes.rect;
        FillRect(dc, &area, GetStockObject(WHITE_BRUSH) as _);
        let grid = CreatePen(PS_SOLID, 1, color(223, 229, 235));
        let original_pen = SelectObject(dc, grid);
        let muted = color(73, 85, 98);
        for tick in 0..=4 {
            let fraction = tick as f64 / 4.;
            let y = area.bottom - ((area.bottom - area.top) as f64 * fraction).round() as i32;
            MoveToEx(dc, area.left, y, std::ptr::null_mut());
            LineTo(dc, area.right, y);
            let value = self.decibels[0] + (self.decibels[1] - self.decibels[0]) * fraction;
            paint_text(dc, self.scale(8), y - self.scale(9), &format!("{value:.1}"), muted);
            let x = area.left + ((area.right - area.left) as f64 * fraction).round() as i32;
            MoveToEx(dc, x, area.top, std::ptr::null_mut());
            LineTo(dc, x, area.bottom);
            let frequency = 10f64.powf(self.frequency[0] + (self.frequency[1] - self.frequency[0]) * fraction);
            let label = format!("{frequency:.3e}");
            let words = wide(&label);
            let mut size = std::mem::zeroed();
            GetTextExtentPoint32W(dc, words.as_ptr(), (words.len() - 1) as i32, &mut size);
            let left = (x - size.cx / 2).clamp(area.left, (area.right - size.cx).max(area.left));
            paint_text(dc, left, area.bottom + self.scale(5), &label, muted);
        }
        paint_text(dc, area.left, self.scale(8), "dB", muted);
        paint_text(dc, area.right - self.scale(30), self.scale(8), "Hz", muted);
        let saved = SaveDC(dc);
        IntersectClipRect(dc, area.left - 1, area.top - 1, area.right + 2, area.bottom + 2);
        let source_pen = CreatePen(PS_SOLID, 1, color(89, 111, 132));
        SelectObject(dc, source_pen);
        for range in plot_data::finite_runs(&self.source) {
            let width = (area.right - area.left) as usize;
            for (step, (index, value)) in vna_core::dsp::min_max_envelope(&self.source.y[range.clone()], width).into_iter().enumerate() {
                let pixel = axes.pixel(self.source.x[range.start + index].log10(), value);
                if step == 0 { MoveToEx(dc, pixel.x, pixel.y, std::ptr::null_mut()); }
                else { LineTo(dc, pixel.x, pixel.y); }
            }
        }
        let profile_pen = CreatePen(PS_SOLID, self.scale(2).max(1), color(0, 120, 110));
        SelectObject(dc, profile_pen);
        let sample_grid: Vec<_> = (0..=480).map(|index| 10f64.powf(self.frequency[0]
            + (self.frequency[1] - self.frequency[0]) * index as f64 / 480.)).collect();
        if let Ok(profile) = db_profile(&self.points, &sample_grid) {
            for (index, (frequency, value)) in profile.x.iter().zip(profile.y).enumerate() {
                let pixel = axes.pixel(frequency.log10(), value);
                if index == 0 { MoveToEx(dc, pixel.x, pixel.y, std::ptr::null_mut()); }
                else { LineTo(dc, pixel.x, pixel.y); }
            }
        }
        let brush = CreateSolidBrush(color(0, 120, 110));
        let selected = CreateSolidBrush(color(205, 62, 97));
        for (index, (frequency, value)) in self.points.x.iter().zip(&self.points.y).enumerate() {
            if frequency.log10() < axes.frequency[0] || frequency.log10() > axes.frequency[1]
                || *value < axes.decibels[0] || *value > axes.decibels[1] { continue; }
            let pixel = axes.pixel(frequency.log10(), *value);
            let radius = self.scale(4).max(3);
            SelectObject(dc, if self.selected == Some(index) { selected } else { brush });
            Ellipse(dc, pixel.x - radius, pixel.y - radius, pixel.x + radius + 1, pixel.y + radius + 1);
        }
        RestoreDC(dc, saved);
        SelectObject(dc, original_pen);
        DeleteObject(brush);
        DeleteObject(selected);
        DeleteObject(profile_pen);
        DeleteObject(source_pen);
        DeleteObject(grid);
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let Some(context) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Context).as_ref()
        else { return DefWindowProcW(hwnd, message, wp, lp) };
    if message == WM_DESTROY { context.closed.set(true); return 0; }
    let Ok(mut state) = context.state.try_borrow_mut() else { return DefWindowProcW(hwnd, message, wp, lp) };
    let cursor = || POINT { x: i32::from(lp as i16), y: i32::from((lp >> 16) as i16) };
    match message {
        WM_CREATE => {
            state.hwnd = hwnd;
            0
        }
        WM_SIZE => {
            let mut bounds = std::mem::zeroed();
            GetClientRect(hwnd, &mut bounds);
            let y = bounds.bottom - state.scale(40);
            for (id, x) in [(RESET, state.scale(12)), (NUMERIC, state.scale(111)), (IMPORT, state.scale(210)),
                (EXPORT, state.scale(309)), (IDOK as usize, bounds.right - state.scale(206)),
                (IDCANCEL as usize, bounds.right - state.scale(100))] {
                SetWindowPos(GetDlgItem(hwnd, id as i32), 0, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
            }
            MoveWindow(GetDlgItem(hwnd, READOUT as i32), state.scale(12), y - state.scale(29),
                (bounds.right - state.scale(24)).max(0), state.scale(24), 1);
            MoveWindow(state.edit(), state.scale(12), state.scale(12), (bounds.right - state.scale(24)).max(0),
                (y - state.scale(50)).max(0), 1);
            state.repaint();
            0
        }
        WM_PAINT => { state.paint(); 0 }
        WM_ERASEBKGND => 1,
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONUP if !state.numeric => {
            if let Some(axes) = state.axes() {
                let cursor = cursor();
                if cursor.x >= axes.rect.left - state.scale(9) && cursor.x <= axes.rect.right + state.scale(9)
                    && cursor.y >= axes.rect.top - state.scale(9) && cursor.y <= axes.rect.bottom + state.scale(9) {
                    let selected = selection(&state.points, axes, cursor, state.scale(9));
                    state.selected = match message {
                        WM_RBUTTONUP => {
                            selected.filter(|&index| !remove_point(&mut state.points, index))
                        }
                        WM_LBUTTONDBLCLK if selected.is_none() => {
                            let [frequency, value] = axes.data(cursor);
                            add_point(&mut state.points, frequency, value)
                        }
                        _ => selected,
                    };
                    state.dragging = message != WM_RBUTTONUP && state.selected.is_some();
                    if state.dragging { SetCapture(hwnd); }
                    state.repaint();
                }
            }
            0
        }
        WM_MOUSEMOVE if state.dragging => {
            if let (Some(index), Some(axes)) = (state.selected, state.axes()) {
                let [frequency, value] = axes.data(cursor());
                move_point(&mut state.points, index, frequency, value);
                state.repaint();
            }
            0
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            state.dragging = false;
            if message == WM_LBUTTONUP && GetCapture() == hwnd { ReleaseCapture(); }
            0
        }
        WM_COMMAND => {
            if let Err(error) = state.command(wp & 0xffff) {
                MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("dB 控制点").as_ptr(), MB_OK | MB_ICONERROR);
            }
            0
        }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub unsafe fn show(owner: HWND, font: HFONT, dpi: i32, curve: &WorkspaceCurve) -> Result<Option<RealCurve>> {
    let (magnitude, power) = magnitude(curve)?;
    let initial = match curve.db_control_points() {
        Some(points) if curve_points::validate(&points).is_ok() => points,
        _ => sample_db_points(&magnitude, 8, power, None, None)?,
    };
    let frequency = [initial.x[0].log10(), initial.x.last().unwrap().log10()];
    if (frequency[1] - frequency[0]) <= MIN_SPACING {
        return Err(Error::Invalid("曲线的有效频率范围过窄".into()));
    }
    let multiplier = if power { 10. } else { 20. };
    let source = vna_core::curves::sorted_points(&magnitude.x, &magnitude.y, false);
    let source = RealCurve { x: source.x, y: source.y.into_iter().map(|value| {
        if value > 0. { multiplier * value.max(1e-300).log10() } else { f64::NAN }
    }).collect() };
    let [low, high] = source.y.iter().chain(&initial.y).filter(|value| value.is_finite()).fold(
        [f64::INFINITY, f64::NEG_INFINITY], |[low, high], value| [low.min(*value), high.max(*value)]);
    let padding = ((high - low) * 0.12).max(12.);
    if !((high + padding) - (low - padding)).is_finite() {
        return Err(Error::Invalid("控制点的 dB 范围过大".into()));
    }
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeCurveEditor");
    let window_class = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(procedure), hInstance: instance,
        hCursor: LoadCursorW(0, IDC_CROSS), lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&window_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let context = Box::new(Context { state: RefCell::new(Editor { hwnd: 0, font, dpi, source,
        points: initial.clone(), initial, frequency, decibels: [low - padding, high + padding],
        selected: None, dragging: false, numeric: false, result: None }), closed: Cell::new(false) });
    let mut bounds = std::mem::zeroed();
    GetWindowRect(owner, &mut bounds);
    let width = 820 * dpi / 96;
    let height = 510 * dpi / 96;
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        wide(&format!("dB 控制点 · {}", curve.name)).as_ptr(), WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
        ((bounds.left + bounds.right - width) / 2).max(0), ((bounds.top + bounds.bottom - height) / 2).max(0),
        width, height, owner, 0, instance, context.as_ref() as *const Context as *const c_void);
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    let mut client = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    let logical_width = client.right * 96 / dpi;
    let y = client.bottom * 96 / dpi - 40;
    for (id, text, x, style) in [(RESET, "重置控制点", 12, BS_PUSHBUTTON), (NUMERIC, "数值编辑", 111, BS_PUSHBUTTON),
        (IMPORT, "导入控制点", 210, BS_PUSHBUTTON), (EXPORT, "导出控制点", 309, BS_PUSHBUTTON),
        (IDOK as usize, "应用", logical_width - 206, BS_DEFPUSHBUTTON),
        (IDCANCEL as usize, "取消", logical_width - 100, BS_PUSHBUTTON)] {
        controls::add(hwnd, font, dpi, "BUTTON", text, id, WS_TABSTOP | style as u32, x, y, 92, 28);
    }
    controls::add(hwnd, font, dpi, "STATIC", "", READOUT, 0, 12, y - 29, logical_width - 24, 24);
    let edit = controls::add(hwnd, font, dpi, "EDIT", "", POINT_TEXT,
        WS_TABSTOP | WS_VSCROLL | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | ES_WANTRETURN as u32,
        12, 12, logical_width - 24, y - 50);
    SendMessageW(edit, EM_SETLIMITTEXT, 1024 * 1024, 0);
    ShowWindow(edit, SW_HIDE);
    EnableWindow(owner, 0);
    ShowWindow(hwnd, SW_SHOW);
    let mut message = std::mem::zeroed();
    while !context.closed.get() {
        let status = GetMessageW(&mut message, 0, 0, 0);
        if status <= 0 {
            DestroyWindow(hwnd);
            EnableWindow(owner, 1);
            if status < 0 { return Err(std::io::Error::last_os_error().into()); }
            PostQuitMessage(message.wParam as i32);
            break;
        }
        if IsDialogMessageW(hwnd, &message) == 0 {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    EnableWindow(owner, 1);
    SetForegroundWindow(owner);
    let result = context.state.borrow_mut().result.take();
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_keeps_order_and_preserves_the_two_frequency_endpoints() {
        let mut points = RealCurve { x: vec![1., 10., 100.], y: vec![0., 1., 2.] };
        move_point(&mut points, 1, 9., 12.);
        assert!(points.x[1] < 100.);
        assert_eq!(points.y[1], 12.);
        assert_eq!(add_point(&mut points, 1., 5.), Some(1));
        assert!(!remove_point(&mut points, 0));
        assert!(remove_point(&mut points, 1));
        move_point(&mut points, 2, 1., 15.);
        assert_eq!(points.x[2], 100.);
        assert_eq!(points.y[2], 15.);
        points.validate().unwrap();
    }
}
