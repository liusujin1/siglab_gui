use super::{append_x_unit_menu, fill, mouse_point, paint_plot, show_error, theme_background, Plot, PlotPaint, X_UNIT_BASE};
use crate::{
    controls::{choose_file, wide},
    plot_interactions::{self, Bounds, View},
};
use std::{cell::{Cell, RefCell}, ffi::c_void, rc::Rc};
use vna_core::{ground::RealCurve, traces::{self, ValueMode, XAxisUnit}, Error, Result};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

thread_local! { static WINDOWS: Cell<usize> = const { Cell::new(0) }; }

#[derive(Clone, Copy)]
struct Drag {
    start: [i32; 2],
    end: [i32; 2],
    bounds: Bounds,
    pan: bool,
}

struct Window {
    hwnd: HWND,
    dpi: i32,
    font: HFONT,
    heading: HFONT,
    title: String,
    curves: Vec<(String, usize, RealCurve)>,
    primary_count: usize,
    dark: bool,
    kind: Plot,
    value_mode: ValueMode,
    view: View,
    x_choices: &'static [(XAxisUnit, &'static str)],
    fixed_linear: bool,
    bounds: Option<Bounds>,
    drag: Option<Drag>,
    buffer: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    size: (i32, i32),
    counted: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        if self.counted { WINDOWS.with(|count| count.set(count.get() - 1)); }
        unsafe {
            if self.buffer != 0 {
                if self.original != 0 { SelectObject(self.buffer, self.original); }
                DeleteDC(self.buffer);
            }
            for object in [self.bitmap, self.font, self.heading] {
                if object != 0 { DeleteObject(object); }
            }
        }
    }
}

impl Window {
    fn planar(&self) -> bool { self.fixed_linear || traces::is_xy_plane(self.kind.kind(), self.value_mode) }

    fn log_axes(&self) -> [bool; 2] {
        if self.fixed_linear { [false; 2] } else { self.view.log_axes }
    }

    unsafe fn area(&self) -> [i32; 4] {
        let mut rect: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd, &mut rect);
        [84, 64, (rect.right * 96 / self.dpi - 24).max(85), (rect.bottom * 96 / self.dpi - 36).max(65)]
    }

    unsafe fn paint(&mut self) {
        let mut paint: PAINTSTRUCT = std::mem::zeroed();
        let target = BeginPaint(self.hwnd, &mut paint);
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(self.hwnd, &mut client);
        if client.right > 0 && client.bottom > 0 {
            if self.buffer == 0 { self.buffer = CreateCompatibleDC(target); }
            if self.buffer != 0 && self.size != (client.right, client.bottom) {
                let bitmap = CreateCompatibleBitmap(target, client.right, client.bottom);
                if bitmap != 0 {
                    let previous = SelectObject(self.buffer, bitmap);
                    if self.bitmap == 0 { self.original = previous; }
                    else { DeleteObject(self.bitmap); }
                    self.bitmap = bitmap;
                    self.size = (client.right, client.bottom);
                }
            }
            let dc = if self.size == (client.right, client.bottom) { self.buffer } else { target };
            let old = SaveDC(dc);
            SetMapMode(dc, MM_ANISOTROPIC);
            SetWindowExtEx(dc, 96, 96, std::ptr::null_mut());
            SetViewportExtEx(dc, self.dpi, self.dpi, std::ptr::null_mut());
            SetBkMode(dc, TRANSPARENT as i32);
            fill(dc, &RECT { left: 0, top: 0, right: client.right * 96 / self.dpi,
                bottom: client.bottom * 96 / self.dpi }, theme_background(self.dark));
            let [left, top, right, bottom] = self.area();
            self.bounds = Some(paint_plot(dc, RECT { left, top, right, bottom }, &self.curves, PlotPaint {
                title: &self.title, dark: self.dark, kind: self.kind, value_mode: self.value_mode,
                font: self.font, heading: self.heading, view: &self.view, zoom: 1., primary_count: self.primary_count,
                drag: self.drag.filter(|drag| !drag.pan).map(|drag| (drag.start, drag.end)), cursor_time: None,
                stored_vna: false,
                x_unit: self.view.x_unit.effective(self.x_choices),
                fixed_linear: self.fixed_linear,
            }));
            RestoreDC(dc, old);
            if dc == self.buffer { BitBlt(target, 0, 0, client.right, client.bottom, dc, 0, 0, SRCCOPY); }
        }
        EndPaint(self.hwnd, &paint);
    }

    unsafe fn repaint(&self) { InvalidateRect(self.hwnd, std::ptr::null(), 0); }

    unsafe fn menu(&mut self, at: LPARAM) -> Result<()> {
        let mut point = POINT { x: at as i16 as i32, y: (at >> 16) as i16 as i32 };
        if at == -1 { GetCursorPos(&mut point); }
        let menu = CreatePopupMenu();
        if menu == 0 { return Err(std::io::Error::last_os_error().into()); }
        let previous = if self.view.has_previous_view() { MF_ENABLED } else { MF_GRAYED };
        let x_unit = self.view.x_unit.effective(self.x_choices);
        append_x_unit_menu(menu, self.x_choices, x_unit);
        AppendMenuW(menu, MF_STRING | previous, 10, wide("返回上一视图").as_ptr());
        let next = if self.view.history.next.is_empty() { MF_GRAYED } else { MF_ENABLED };
        AppendMenuW(menu, MF_STRING | next, 13, wide("前往下一视图").as_ptr());
        for (id, label) in [
            (1, "自动范围"), (2, "横轴对数"), (3, "纵轴对数"),
            (4, "显示游标"), (5, "导出曲线 CSV…"), (6, "导出绘图 BMP…"),
            (7, "设置标记 A"), (8, "设置标记 B"), (9, "清除 A/B 标记"), (11, "设置坐标轴范围…"),
            (12, "管理当前图窗曲线…"),
        ] {
            let checked = match id { 2 => self.view.log_axes[0], 3 => self.view.log_axes[1], 4 => self.view.tracking, _ => false };
            let flags = if (matches!(id, 2 | 3) && self.fixed_linear)
                || (id == 11 && self.bounds.is_none()) { MF_GRAYED }
                else if checked { MF_CHECKED } else { MF_UNCHECKED };
            AppendMenuW(menu, MF_STRING | flags, id, wide(label).as_ptr());
        }
        let command = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, point.x, point.y, 0, self.hwnd, std::ptr::null());
        DestroyMenu(menu);
        match command {
            1 => self.view.reset_view(),
            2 | 3 if !self.fixed_linear => self.view.set_log(command as usize - 2),
            4 => { self.view.tracking = !self.view.tracking; self.view.cursor = None; }
            5 => {
                if let Some(path) = choose_file(self.hwnd, true, "导出曲线", "曲线 CSV\0*.csv\0\0", "plot.csv", "csv")? {
                    plot_interactions::export(&path, &self.curves, &self.view.presentation, x_unit)?;
                }
            }
            6 if self.bitmap != 0 => {
                if let Some(path) = choose_file(self.hwnd, true, "导出绘图", "位图\0*.bmp\0\0", "plot.bmp", "bmp")? {
                    crate::image_export::save_region(self.buffer, RECT {
                        left: 0, top: 0, right: self.size.0, bottom: self.size.1,
                    }, &path)?;
                }
            }
            7 | 8 => {
                if let Some(bounds) = self.bounds {
                    ScreenToClient(self.hwnd, &mut point);
                    let location = bounds.coordinate(self.area(), [point.x * 96 / self.dpi, point.y * 96 / self.dpi]);
                    let log_axes = self.log_axes();
                    let mut curves: Vec<_> = self.curves.iter()
                        .filter(|(name, _, _)| plot_interactions::curve_visible(&self.view.presentation, name)).cloned().collect();
                    if let Some(marker) = plot_interactions::pick_point(&mut curves, location, bounds, log_axes, self.planar()) {
                        self.view.markers[command as usize - 7] = Some(marker);
                    }
                }
            }
            9 => self.view.markers = [None, None],
            10 => self.view.restore_view(),
            11 => {
                if let Some(bounds) = self.bounds {
                    let log_axes = self.log_axes();
                    crate::plot_range::show(self.hwnd, self.font, self.dpi, bounds, &mut self.view, log_axes, x_unit)?;
                }
            }
            12 => {
                let names: Vec<_> = self.curves.iter().map(|(name, _, _)| name.clone()).collect();
                crate::curve_presentation::show(self.hwnd, self.font, self.dpi, &names, &mut self.view.presentation)?;
            }
            13 => self.view.restore_next_view(),
            id if (X_UNIT_BASE..X_UNIT_BASE + self.x_choices.len()).contains(&(id as usize)) => {
                self.view.x_unit = self.x_choices[id as usize - X_UNIT_BASE].0;
            }
            _ => {}
        }
        self.repaint();
        Ok(())
    }
}

struct Owner {
    state: RefCell<Window>,
    retained: Cell<bool>,
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let pointer = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Owner;
    if pointer.is_null() { return DefWindowProcW(hwnd, message, wp, lp); }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if (*pointer).retained.replace(false) { drop(Rc::from_raw(pointer)); }
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    Rc::increment_strong_count(pointer);
    let owner = Rc::from_raw(pointer);
    let Ok(mut state) = owner.state.try_borrow_mut() else { return DefWindowProcW(hwnd, message, wp, lp); };
    let inside = |point: [i32; 2], area: [i32; 4]| {
        (area[0]..=area[2]).contains(&point[0]) && (area[1]..=area[3]).contains(&point[1])
    };
    match message {
        WM_CREATE => { state.hwnd = hwnd; 0 }
        WM_GETMINMAXINFO => {
            let info = &mut *(lp as *mut MINMAXINFO);
            info.ptMinTrackSize.x = 360 * state.dpi / 96;
            info.ptMinTrackSize.y = 240 * state.dpi / 96;
            0
        }
        WM_PAINT => { state.paint(); 0 }
        WM_ERASEBKGND => 1,
        WM_SIZE => { state.repaint(); 0 }
        WM_MOUSEWHEEL => {
            let mut point = POINT { x: lp as i16 as i32, y: (lp >> 16) as i16 as i32 };
            ScreenToClient(hwnd, &mut point);
            let point = [point.x * 96 / state.dpi, point.y * 96 / state.dpi];
            let area = state.area();
            if let Some(bounds) = state.bounds.filter(|_| inside(point, area)) {
                state.view.zoom(bounds, bounds.coordinate(area, point), if ((wp >> 16) as i16) > 0 { 0.8 } else { 1.25 });
                state.repaint();
            }
            0
        }
        WM_LBUTTONDBLCLK => { state.view.reset_view(); state.repaint(); 0 }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
            let point = mouse_point(lp, state.dpi);
            let area = state.area();
            if let Some(bounds) = state.bounds.filter(|_| inside(point, area)) {
                let pan = message == WM_MBUTTONDOWN;
                if pan { state.view.begin_pan(); }
                state.drag = Some(Drag { start: point, end: point, bounds, pan });
                SetCapture(hwnd);
            }
            0
        }
        WM_MOUSEMOVE => {
            let point = mouse_point(lp, state.dpi);
            let area = state.area();
            if let Some(mut drag) = state.drag {
                if drag.pan { state.view.pan(drag.bounds, area, drag.start, point); }
                drag.end = point;
                state.drag = Some(drag);
                state.repaint();
            } else if state.view.tracking {
                if let Some(bounds) = state.bounds.filter(|_| inside(point, area)) {
                    let log_axes = state.log_axes();
                    state.view.track(bounds.coordinate(area, point), log_axes);
                    state.repaint();
                }
            }
            0
        }
        WM_LBUTTONUP | WM_MBUTTONUP => {
            if let Some(drag) = state.drag.take() {
                let point = mouse_point(lp, state.dpi);
                let area = state.area();
                if drag.pan {
                    state.view.pan(drag.bounds, area, drag.start, point);
                    state.view.finish_pan();
                } else {
                    state.view.select(drag.bounds, area, drag.start, point);
                }
                ReleaseCapture();
                state.repaint();
            }
            0
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            if state.drag.take().is_some_and(|drag| drag.pan) { state.view.finish_pan(); }
            state.repaint();
            0
        }
        WM_CONTEXTMENU | WM_RBUTTONUP => {
            if let Err(error) = state.menu(if message == WM_CONTEXTMENU { lp } else { -1 }) {
                show_error(hwnd, &error.to_string());
            }
            0
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub(super) unsafe fn show(
    owner: HWND, dpi: i32, font: HFONT, heading: HFONT, title: String,
    curves: Vec<(String, usize, RealCurve)>, primary_count: usize, view: View,
    dark: bool, kind: Plot, value_mode: ValueMode, x_choices: &'static [(XAxisUnit, &'static str)], fixed_linear: bool,
) -> Result<HWND> {
    let samples = curves.iter().map(|(_, _, curve)| curve.x.len()).sum::<usize>();
    if samples == 0 { return Err(Error::Invalid("当前图窗没有可分离的曲线".into())); }
    if samples > 8_000_000 || WINDOWS.with(|count| count.get()) >= 4 {
        return Err(Error::Invalid("独立绘图窗口数量或数据点数已达上限".into()));
    }
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeDetachedPlot");
    let window_class = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: Some(procedure), hInstance: instance,
        hCursor: LoadCursorW(0, IDC_CROSS), lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&window_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let copy_font = |font| {
        let mut data: LOGFONTW = std::mem::zeroed();
        if GetObjectW(font, std::mem::size_of::<LOGFONTW>() as i32, (&mut data as *mut LOGFONTW).cast()) == 0 {
            0
        } else { CreateFontIndirectW(&data) }
    };
    let caption = wide(&title);
    let context = Rc::new(Owner { state: RefCell::new(Window {
        hwnd: 0, dpi, font: copy_font(font), heading: copy_font(heading), title, curves, primary_count,
        dark, kind, value_mode, view, x_choices, fixed_linear, bounds: None, drag: None, buffer: 0, bitmap: 0, original: 0,
        size: (0, 0), counted: false,
    }), retained: Cell::new(false) });
    let hwnd = CreateWindowExW(WS_EX_APPWINDOW, class.as_ptr(), caption.as_ptr(), WS_OVERLAPPEDWINDOW,
        CW_USEDEFAULT, CW_USEDEFAULT, 900 * dpi / 96, 560 * dpi / 96, owner, 0, instance,
        Rc::as_ptr(&context) as *const c_void);
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    context.retained.set(true);
    let _ = Rc::into_raw(context.clone());
    context.state.borrow_mut().counted = true;
    WINDOWS.with(|count| count.set(count.get() + 1));
    ShowWindow(hwnd, SW_SHOW);
    UpdateWindow(hwnd);
    Ok(hwnd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_plot_paints_and_closes_with_its_own_view() {
        unsafe {
            let font = GetStockObject(DEFAULT_GUI_FONT);
            let mut view = View { log_axes: [true, true], x_unit: XAxisUnit::Rpm, ..View::default() };
            view.presentation.insert("Hidden".into(), vna_formats::project::CurvePresentation { hidden: true, label: None });
            let hwnd = show(0, 96, font, font, "Detached spectrum".into(), vec![
                ("Response".into(), 0, RealCurve { x: vec![1., 10., 100.], y: vec![1., 100., 2.] }),
                ("Hidden".into(), 1, RealCurve { x: vec![1., 10., 1000.], y: vec![1., 1e9, 2.] }),
            ], 2, view, false, Plot::Psd, ValueMode::Linear, XAxisUnit::choices(Plot::Psd.kind()), false).unwrap();
            let window = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Owner;
            let owner = &*window;
            {
                let state = owner.state.borrow();
                let bounds = state.bounds.unwrap();
                assert_eq!(bounds.x, [0., 2.]);
                assert!(bounds.y[1] < 3.);
                assert_eq!(state.curves[0].2.x, [1., 10., 100.]);
                assert_eq!(state.curves[1].2.y[1], 1e9);
                let area = state.area();
                let peak = [(area[0] + area[2]) / 2, area[1] +
                    ((bounds.y[1] - 2.) / (bounds.y[1] - bounds.y[0]) * f64::from(area[3] - area[1])).round() as i32];
                let color = super::super::COLORS[0];
                assert!((-4..=4).any(|x| (-4..=4).any(|y| {
                    GetPixel(state.buffer, peak[0] + x, peak[1] + y) == color
                })));
            }
            SendMessageW(hwnd, WM_CLOSE, 0, 0);
            assert_eq!(IsWindow(hwnd), 0);
            assert_eq!(WINDOWS.with(Cell::get), 0);
        }
    }
}
