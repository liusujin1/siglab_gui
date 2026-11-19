use std::{cell::Cell, sync::OnceLock};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{InvalidateRect, MonitorFromWindow, GetMonitorInfoW, MONITORINFO, MONITOR_DEFAULTTONEAREST, ScreenToClient},
    UI::{
        Controls::{SetScrollInfo, SetScrollPos},
        Input::KeyboardAndMouse::GetFocus,
        WindowsAndMessaging::*,
    },
};

struct Scroll {
    origin: [Cell<i32>; 2],
    original: WNDPROC,
}

const AXES: [i32; 2] = [SB_HORZ, SB_VERT];

fn scroll_property() -> *const u16 {
    static PROPERTY: OnceLock<Vec<u16>> = OnceLock::new();
    PROPERTY.get_or_init(|| crate::controls::wide("PythonVNANativeDialogScroll")).as_ptr()
}

pub unsafe fn fit(hwnd: HWND, owner: HWND) {
    let mut monitor: MONITORINFO = std::mem::zeroed();
    monitor.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST), &mut monitor) == 0 {
        return;
    }
    fit_work_area(hwnd, monitor.rcWork);
}

unsafe fn fit_work_area(hwnd: HWND, work: RECT) {
    let mut window = std::mem::zeroed();
    let mut client = std::mem::zeroed();
    if GetWindowRect(hwnd, &mut window) == 0 || GetClientRect(hwnd, &mut client) == 0 { return; }
    let max_width = work.right - work.left;
    let max_height = work.bottom - work.top;
    if max_width <= 0 || max_height <= 0 { return; }
    let width = window.right - window.left;
    let height = window.bottom - window.top;
    let horizontal = width > max_width || (height > max_height && width + GetSystemMetrics(SM_CXVSCROLL) > max_width);
    let vertical = height > max_height || (horizontal && height + GetSystemMetrics(SM_CYHSCROLL) > max_height);
    let width = max_width.min(width + i32::from(vertical) * GetSystemMetrics(SM_CXVSCROLL));
    let height = max_height.min(height + i32::from(horizontal) * GetSystemMetrics(SM_CYHSCROLL));
    let left = window.left.clamp(work.left, work.right - width);
    let top = window.top.clamp(work.top, work.bottom - height);
    if horizontal || vertical {
        let original = GetWindowLongPtrW(hwnd, GWLP_WNDPROC);
        if original == 0 { return; }
        let original = std::mem::transmute::<isize, WNDPROC>(original);
        let data = Box::new(Scroll { origin: [Cell::new(0), Cell::new(0)], original });
        let data = Box::into_raw(data);
        let property = scroll_property();
        if SetPropW(hwnd, property, data as HANDLE) == 0 {
            drop(Box::from_raw(data));
            return;
        }
        if SetWindowLongPtrW(hwnd, GWLP_WNDPROC, scroll_procedure as usize as isize) == 0 {
            RemovePropW(hwnd, property);
            drop(Box::from_raw(data));
            return;
        }
        let flags = (if horizontal { WS_HSCROLL } else { 0 }) | (if vertical { WS_VSCROLL } else { 0 });
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 | flags;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);
    }
    SetWindowPos(hwnd, 0, left, top, width, height, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
    if horizontal || vertical {
        let mut visible = std::mem::zeroed();
        GetClientRect(hwnd, &mut visible);
        for (axis, active, extent, page) in [
            (SB_HORZ, horizontal, client.right, visible.right),
            (SB_VERT, vertical, client.bottom, visible.bottom),
        ] {
            if active {
                let mut bar = info(SIF_RANGE | SIF_PAGE | SIF_POS);
                bar.nMax = extent - 1;
                bar.nPage = page.max(1) as u32;
                SetScrollInfo(hwnd, axis, &bar, 1);
            }
        }
    }
}

#[cfg(test)]
#[test]
fn fixed_dialog_preserves_access_to_controls_outside_the_initial_viewport() {
    use crate::controls::wide;
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let hwnd = CreateWindowExW(0, wide("STATIC").as_ptr(), wide("Layout test").as_ptr(), WS_OVERLAPPEDWINDOW,
            0, 0, 900, 720, 0, 0, instance, std::ptr::null());
        assert_ne!(hwnd, 0);
        let button = CreateWindowExW(0, wide("BUTTON").as_ptr(), wide("OK").as_ptr(), WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            725, 590, 110, 30, hwnd, 1, instance, std::ptr::null());
        assert_ne!(button, 0);
        let work = RECT { left: 40, top: 50, right: 540, bottom: 450 };
        fit_work_area(hwnd, work);
        let mut window = std::mem::zeroed();
        GetWindowRect(hwnd, &mut window);
        assert!(window.left >= work.left && window.right <= work.right && window.top >= work.top && window.bottom <= work.bottom);
        let before = |control| {
            let mut bounds = std::mem::zeroed();
            GetWindowRect(control, &mut bounds);
            bounds
        };
        let initial = before(button);
        reveal_focus(hwnd, button);
        let focused = before(button);
        assert!(focused.right <= window.right && focused.bottom <= window.bottom);
        assert!(focused.left < initial.left && focused.top < initial.top);
        SendMessageW(hwnd, WM_HSCROLL, SB_TOP as usize, 0);
        SendMessageW(hwnd, WM_VSCROLL, SB_TOP as usize, 0);
        let reset = before(button);
        assert_eq!((reset.left, reset.top), (initial.left, initial.top));
        DestroyWindow(hwnd);
    }
}

fn info(flags: u32) -> SCROLLINFO {
    SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: flags,
        nMin: 0, nMax: 0, nPage: 0, nPos: 0, nTrackPos: 0 }
}

unsafe fn move_children(hwnd: HWND, scroll: &Scroll, axis: usize, position: i32) {
    SetScrollPos(hwnd, AXES[axis], position, 1);
    let mut bar = info(SIF_POS);
    if GetScrollInfo(hwnd, AXES[axis], &mut bar) == 0 { return; }
    let delta = scroll.origin[axis].replace(bar.nPos) - bar.nPos;
    if delta == 0 { return; }
    let mut child = GetWindow(hwnd, GW_CHILD);
    while child != 0 {
        let next = GetWindow(child, GW_HWNDNEXT);
        let mut rect = std::mem::zeroed();
        GetWindowRect(child, &mut rect);
        let mut point = POINT { x: rect.left, y: rect.top };
        ScreenToClient(hwnd, &mut point);
        if axis == 0 { point.x += delta; } else { point.y += delta; }
        SetWindowPos(child, 0, point.x, point.y, 0, 0, SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE);
        child = next;
    }
    InvalidateRect(hwnd, std::ptr::null(), 1);
}

unsafe extern "system" fn scroll_procedure(
    hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM,
) -> LRESULT {
    let property = scroll_property();
    let data = GetPropW(hwnd, property) as *mut Scroll;
    let Some(scroll) = data.as_ref() else { return DefWindowProcW(hwnd, message, wp, lp) };
    let original = scroll.original;
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, std::mem::transmute::<WNDPROC, isize>(original));
        RemovePropW(hwnd, property);
        drop(Box::from_raw(data));
    } else if (matches!(message, WM_VSCROLL | WM_HSCROLL) && lp == 0) || message == WM_MOUSEWHEEL {
        let axis = usize::from(message != WM_HSCROLL);
        let mut bar = info(SIF_ALL);
        if GetScrollInfo(hwnd, AXES[axis], &mut bar) != 0 && bar.nPage > 0 {
            let change = if message == WM_MOUSEWHEEL {
                -((wp >> 16) as i16 as i32) * 54 / 120
            } else {
                match (wp & 0xffff) as i32 {
                    SB_LINEUP => -30,
                    SB_LINEDOWN => 30,
                    SB_PAGEUP => -(bar.nPage as i32),
                    SB_PAGEDOWN => bar.nPage as i32,
                    SB_THUMBTRACK | SB_THUMBPOSITION => bar.nTrackPos - bar.nPos,
                    SB_TOP => -bar.nPos,
                    SB_BOTTOM => bar.nMax - bar.nPos,
                    _ => 0,
                }
            };
            let end = (bar.nMax + 1 - bar.nPage as i32).max(0);
            move_children(hwnd, scroll, axis, (bar.nPos + change).clamp(0, end));
            return 0;
        }
    }
    CallWindowProcW(original, hwnd, message, wp, lp)
}

pub unsafe fn dispatch(hwnd: HWND, message: &MSG) {
    let focus_before = GetFocus();
    if IsDialogMessageW(hwnd, message) == 0 {
        TranslateMessage(message);
        DispatchMessageW(message);
    } else if message.message == WM_KEYDOWN && GetFocus() != focus_before {
        reveal_focus(hwnd, GetFocus());
    }
}

unsafe fn reveal_focus(hwnd: HWND, focus: HWND) {
    if focus == 0 || IsChild(hwnd, focus) == 0 { return; }
    let Some(scroll) = (GetPropW(hwnd, scroll_property()) as *const Scroll).as_ref() else { return; };
    for axis in 0..2 {
        let mut bar = info(SIF_RANGE | SIF_PAGE | SIF_POS);
        if GetScrollInfo(hwnd, AXES[axis], &mut bar) == 0 || bar.nPage == 0 { continue; }
        let mut rect = std::mem::zeroed();
        GetWindowRect(focus, &mut rect);
        let mut start = POINT { x: rect.left, y: rect.top };
        let mut end = POINT { x: rect.right, y: rect.bottom };
        ScreenToClient(hwnd, &mut start);
        ScreenToClient(hwnd, &mut end);
        let (start, end) = if axis == 0 { (start.x, end.x) } else { (start.y, end.y) };
        let page = bar.nPage as i32;
        let delta = if start < 0 || end - start > page { start } else { (end - page).max(0) };
        let position = (bar.nPos + delta).clamp(0, (bar.nMax + 1 - page).max(0));
        move_children(hwnd, scroll, axis, position);
    }
}
