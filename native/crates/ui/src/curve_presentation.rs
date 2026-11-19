use crate::{
    controls::{self, wide},
    plot_interactions::{curve_label, curve_visible, rename_legend, set_curve_visibility, Presentation},
};
use std::cell::{Cell, RefCell};
use vna_core::Result;
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::{COLOR_BTNFACE, HFONT}, System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Input::KeyboardAndMouse::{EnableWindow, SetActiveWindow}, WindowsAndMessaging::*},
};

const LIST: i32 = 10;
const LABEL: i32 = 11;
const RENAME: i32 = 12;
const HIDE: i32 = 13;
const SHOW: i32 = 14;

struct Dialog<'a> {
    names: &'a [String],
    draft: RefCell<Presentation>,
    font: HFONT,
    dpi: i32,
    accepted: Cell<bool>,
    closed: Cell<bool>,
}

unsafe fn selected(hwnd: HWND, count: usize) -> Vec<usize> {
    let list = GetDlgItem(hwnd, LIST);
    (0..count).filter(|&index| SendMessageW(list, LB_GETSEL, index, 0) > 0).collect()
}

impl Dialog<'_> {
    unsafe fn sync_buttons(&self, hwnd: HWND, selection: &[usize]) {
        let edit = GetDlgItem(hwnd, LABEL);
        let draft = self.draft.borrow();
        let name = if let [index] = selection { curve_label(&draft, &self.names[*index]) } else { "" };
        SetWindowTextW(edit, wide(name).as_ptr());
        EnableWindow(edit, i32::from(selection.len() == 1));
        EnableWindow(GetDlgItem(hwnd, RENAME), i32::from(selection.len() == 1));
        EnableWindow(GetDlgItem(hwnd, HIDE),
            i32::from(selection.iter().any(|&index| curve_visible(&draft, &self.names[index]))));
        EnableWindow(GetDlgItem(hwnd, SHOW),
            i32::from(selection.iter().any(|&index| !curve_visible(&draft, &self.names[index]))));
    }

    unsafe fn reload(&self, hwnd: HWND, selection: &[usize]) {
        let list = GetDlgItem(hwnd, LIST);
        let top = SendMessageW(list, LB_GETTOPINDEX, 0, 0);
        SendMessageW(list, WM_SETREDRAW, 0, 0);
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        {
            let draft = self.draft.borrow();
            for name in self.names {
                let status = if curve_visible(&draft, name) { "显示" } else { "隐藏" };
                let label = curve_label(&draft, name);
                let row = if label == name { format!("{status}  |  {name}") }
                    else { format!("{status}  |  {label}  ({name})") };
                SendMessageW(list, LB_ADDSTRING, 0, wide(&row).as_ptr() as isize);
            }
        }
        for &index in selection { SendMessageW(list, LB_SETSEL, 1, index as isize); }
        SendMessageW(list, LB_SETTOPINDEX, top.max(0) as usize, 0);
        SendMessageW(list, WM_SETREDRAW, 1, 0);
        windows_sys::Win32::Graphics::Gdi::InvalidateRect(list, std::ptr::null(), 1);
        self.sync_buttons(hwnd, selection);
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
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dialog<'_>).as_ref() else {
        return DefWindowProcW(hwnd, message, wp, lp);
    };
    match message {
        WM_CREATE => {
            let add = |class: &str, label: &str, id: i32, style, x, y, width, height| {
                controls::add(hwnd, state.font, state.dpi, class, label, id as usize, style, x, y, width, height)
            };
            add("LISTBOX", "", LIST, WS_TABSTOP | WS_VSCROLL | WS_BORDER |
                (LBS_NOTIFY | LBS_EXTENDEDSEL | LBS_NOINTEGRALHEIGHT) as u32, 14, 14, 508, 186);
            add("STATIC", "图例", 0, 0, 14, 216, 50, 23);
            let edit = add("EDIT", "", LABEL, WS_TABSTOP | ES_AUTOHSCROLL as u32, 66, 211, 347, 28);
            SendMessageW(edit, EM_SETLIMITTEXT, 2048, 0);
            for (id, label, x, y) in [
                (RENAME, "重命名", 426, 211), (HIDE, "隐藏选中", 14, 255), (SHOW, "显示选中", 122, 255),
                (IDOK, "确定", 318, 255), (IDCANCEL, "取消", 426, 255),
            ] {
                let style = if id == IDOK { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
                add("BUTTON", label, id, WS_TABSTOP | style as u32, x, y, 96, 29);
            }
            state.reload(hwnd, if state.names.is_empty() { &[] } else { &[0] });
            0
        }
        WM_COMMAND => {
            let id = (wp & 0xffff) as i32;
            if id == IDOK {
                state.accepted.set(true);
                DestroyWindow(hwnd);
            } else if id == IDCANCEL {
                DestroyWindow(hwnd);
            } else if id == LIST && ((wp >> 16) & 0xffff) == LBN_SELCHANGE as usize {
                state.sync_buttons(hwnd, &selected(hwnd, state.names.len()));
            } else if matches!(id, RENAME | HIDE | SHOW) {
                let selection = selected(hwnd, state.names.len());
                let result = if id == RENAME {
                    let [index] = selection.as_slice() else { return 0; };
                    let label = controls::content(GetDlgItem(hwnd, LABEL));
                    rename_legend(&mut state.draft.borrow_mut(), state.names, &state.names[*index], &label)
                } else {
                    set_curve_visibility(&mut state.draft.borrow_mut(), state.names, &selection, id == SHOW)
                };
                if let Err(error) = result {
                    MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("当前图窗曲线").as_ptr(), MB_OK | MB_ICONWARNING);
                } else {
                    state.reload(hwnd, &selection);
                }
            }
            0
        }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        WM_DESTROY => { state.closed.set(true); 0 }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub(crate) unsafe fn show(owner: HWND, font: HFONT, dpi: i32,
    names: &[String], presentation: &mut Presentation) -> Result<()> {
    if names.is_empty() { return Ok(()); }
    let state = Dialog { names, draft: RefCell::new(presentation.clone()), font, dpi,
        accepted: Cell::new(false), closed: Cell::new(false) };
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativePlotCurves");
    let wc = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, hCursor: LoadCursorW(0, IDC_ARROW),
        hbrBackground: (COLOR_BTNFACE + 1) as _, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut bounds = std::mem::zeroed();
    GetWindowRect(owner, &mut bounds);
    let (width, height) = (552 * dpi / 96, 332 * dpi / 96);
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        wide("当前图窗曲线").as_ptr(), WS_CAPTION | WS_SYSMENU, (bounds.left + bounds.right - width) / 2,
        (bounds.top + bounds.bottom - height) / 2, width, height, owner, 0, instance, (&state as *const Dialog<'_>).cast());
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
    if state.accepted.get() { *presentation = state.draft.into_inner(); }
    result
}
