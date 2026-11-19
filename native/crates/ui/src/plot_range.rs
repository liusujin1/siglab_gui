use crate::{
    controls::{self, wide},
    plot_interactions::{from_axis, to_axis, Bounds, View},
};
use std::cell::Cell;
use vna_core::{traces::XAxisUnit, Error, Result};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::{COLOR_BTNFACE, HFONT},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Input::KeyboardAndMouse::{EnableWindow, SetActiveWindow}, WindowsAndMessaging::*},
};

type Ranges = [Option<[f64; 2]>; 2];
const AXES: [&str; 2] = ["横轴", "纵轴"];

struct State {
    font: HFONT,
    dpi: i32,
    displayed: Bounds,
    ranges: Ranges,
    logarithmic: [bool; 2],
    x_unit: XAxisUnit,
    result: Cell<Option<Ranges>>,
    closed: Cell<bool>,
}

fn parse_range(axis: &str, automatic: bool, logarithmic: bool, unit: XAxisUnit, limits: [&str; 2]) -> Result<Option<[f64; 2]>> {
    if automatic {
        return Ok(None);
    }
    let parse = |text: &str| text.trim().parse::<f64>().ok().filter(|value| value.is_finite())
        .ok_or_else(|| Error::Invalid(format!("{axis}的上下限必须是有限数值")));
    let [low, high] = [unit.canonical(parse(limits[0])?), unit.canonical(parse(limits[1])?)];
    if logarithmic && low <= 0. {
        return Err(Error::Invalid(format!("{axis}使用对数刻度时，下限必须大于零")));
    }
    let range = [low, high].map(|value| to_axis(value, logarithmic));
    if low >= high || range[0] >= range[1] || !(range[1] - range[0]).is_finite() {
        return Err(Error::Invalid(format!("{axis}的上限必须大于下限，且跨度须为有限值")));
    }
    Ok(Some(range))
}

fn auto_id(axis: usize) -> i32 { 10 + 3 * axis as i32 }

unsafe fn automatic(hwnd: HWND, axis: usize) -> bool {
    SendMessageW(GetDlgItem(hwnd, auto_id(axis)), BM_GETCHECK, 0, 0) == BST_CHECKED as isize
}

unsafe fn sync_edits(hwnd: HWND, axis: usize) {
    let enabled = i32::from(!automatic(hwnd, axis));
    for index in 1..=2 {
        EnableWindow(GetDlgItem(hwnd, auto_id(axis) + index), enabled);
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        let create = &*(lp as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    if message == WM_NCDESTROY {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref() else {
        return DefWindowProcW(hwnd, message, wp, lp);
    };
    match message {
        WM_CREATE => {
            let add = |class: &str, text: &str, id, style, x, y, width, height| {
                controls::add(hwnd, state.font, state.dpi, class, text, id, style, x, y, width, height)
            };
            add("STATIC", "下限", 0, 0, 180, 18, 132, 24);
            add("STATIC", "上限", 0, 0, 332, 18, 132, 24);
            for (axis, label) in AXES.into_iter().enumerate() {
                let y = 48 + axis as i32 * 44;
                let id = auto_id(axis) as usize;
                let unit = if axis == 0 { state.x_unit } else { XAxisUnit::Native };
                let label = unit.symbol().map_or_else(|| label.into(), |unit| format!("{label} ({unit})"));
                add("STATIC", &label, 0, 0, 16, y + 5, 94, 24);
                let checkbox = add("BUTTON", "自动", id, WS_TABSTOP | BS_AUTOCHECKBOX as u32, 112, y, 64, 28);
                if state.ranges[axis].is_none() {
                    SendMessageW(checkbox, BM_SETCHECK, BST_CHECKED as usize, 0);
                }
                let current = [state.displayed.x, state.displayed.y][axis];
                for (index, value) in current.into_iter().enumerate() {
                    let value = unit.display(from_axis(value, state.logarithmic[axis]));
                    add("EDIT", &value.to_string(), id + 1 + index,
                        WS_TABSTOP | ES_AUTOHSCROLL as u32, 180 + 152 * index as i32, y, 132, 28);
                }
                sync_edits(hwnd, axis);
            }
            add("BUTTON", "确定", IDOK as usize, WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 256, 145, 96, 30);
            add("BUTTON", "取消", IDCANCEL as usize, WS_TABSTOP | BS_PUSHBUTTON as u32, 364, 145, 96, 30);
            0
        }
        WM_COMMAND => {
            let id = (wp & 0xffff) as i32;
            if id == IDOK {
                let mut ranges = [None; 2];
                for (axis, range) in ranges.iter_mut().enumerate() {
                    let low = controls::content(GetDlgItem(hwnd, auto_id(axis) + 1));
                    let high = controls::content(GetDlgItem(hwnd, auto_id(axis) + 2));
                    let unit = if axis == 0 { state.x_unit } else { XAxisUnit::Native };
                    match parse_range(AXES[axis], automatic(hwnd, axis), state.logarithmic[axis], unit, [&low, &high]) {
                        Ok(value) => *range = value,
                        Err(error) => {
                            MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("坐标轴范围").as_ptr(), MB_OK | MB_ICONERROR);
                            return 0;
                        }
                    }
                }
                state.result.set(Some(ranges));
                DestroyWindow(hwnd);
            } else if id == IDCANCEL {
                DestroyWindow(hwnd);
            } else if let Some(axis) = (0..2).find(|&axis| auto_id(axis) == id) {
                sync_edits(hwnd, axis);
            }
            0
        }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        WM_DESTROY => { state.closed.set(true); 0 }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub unsafe fn show(owner: HWND, font: HFONT, dpi: i32, displayed: Bounds, view: &mut View,
    logarithmic: [bool; 2], x_unit: XAxisUnit) -> Result<()> {
    let state = State {
        font, dpi, displayed, ranges: [view.x, view.y], logarithmic, x_unit,
        result: Cell::new(None), closed: Cell::new(false),
    };
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativePlotRange");
    let window_class = WNDCLASSW {
        lpfnWndProc: Some(procedure), hInstance: instance, hCursor: LoadCursorW(0, IDC_ARROW),
        hbrBackground: (COLOR_BTNFACE + 1) as _, lpszClassName: class.as_ptr(), ..std::mem::zeroed()
    };
    if RegisterClassW(&window_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut owner_bounds = std::mem::zeroed();
    GetWindowRect(owner, &mut owner_bounds);
    let width = 496 * dpi / 96;
    let height = 234 * dpi / 96;
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        wide("坐标轴范围").as_ptr(), WS_CAPTION | WS_SYSMENU,
        (owner_bounds.left + owner_bounds.right - width) / 2,
        (owner_bounds.top + owner_bounds.bottom - height) / 2,
        width, height, owner, 0, instance, (&state as *const State).cast());
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner, 0);
    ShowWindow(hwnd, SW_SHOW);
    let mut message = std::mem::zeroed();
    let mut result = Ok(());
    while !state.closed.get() {
        match GetMessageW(&mut message, 0, 0, 0) {
            0 => { DestroyWindow(hwnd); PostQuitMessage(message.wParam as i32); break; }
            -1 => { result = Err(std::io::Error::last_os_error().into()); DestroyWindow(hwnd); break; }
            _ => crate::dialog_layout::dispatch(hwnd, &message),
        }
    }
    EnableWindow(owner, 1);
    SetActiveWindow(owner);
    if let Some(ranges) = state.result.get() { view.apply_axis_ranges(ranges); }
    result
}

#[cfg(test)]
#[test]
fn manual_bounds_reject_invalid_limits_and_convert_log_coordinates() {
    assert_eq!(parse_range("X", true, false, XAxisUnit::Native, ["invalid", "invalid"]).unwrap(), None);
    assert_eq!(parse_range("X", false, true, XAxisUnit::Native, ["1e-2", "100"]).unwrap(), Some([-2., 2.]));
    assert_eq!(parse_range("X", false, true, XAxisUnit::Kilohertz, [".01", "1"]).unwrap(), Some([1., 3.]));
    assert_eq!(parse_range("X", false, false, XAxisUnit::Milliseconds, ["-40", "20"]).unwrap(), Some([-0.04, 0.02]));
    for bounds in [["0", "1"], ["1", "1"], ["2", "1"], ["NaN", "1"], ["1", "inf"]] {
        assert!(parse_range("X", false, true, XAxisUnit::Native, bounds).is_err());
    }
    assert_eq!(parse_range("Y", false, false, XAxisUnit::Native, ["-1", "1"]).unwrap(), Some([-1., 1.]));
}
