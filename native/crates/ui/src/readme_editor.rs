use crate::controls::{self, wide};
use std::{cell::{Cell, RefCell}, path::Path};
use vna_core::Result;
use vna_formats::text::{ConditionReadme, ReadmeEditor};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{COLOR_BTNFACE, HFONT},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::EM_SETLIMITTEXT, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const TEXT: i32 = 100;

struct State {
    editor: ReadmeEditor,
    font: HFONT,
    dpi: i32,
    saved: RefCell<Option<ConditionReadme>>,
    closed: Cell<bool>,
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref()
        else { return DefWindowProcW(hwnd, message, wp, lp); };
    match message {
        WM_CREATE => {
            let edit = controls::add(hwnd, state.font, state.dpi, "EDIT", "", TEXT as usize,
                WS_TABSTOP | WS_VSCROLL | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | ES_WANTRETURN as u32,
                12, 12, 580, 312);
            // Win32 uses CRLF in multiline edits. Allow for it before the UTF-8 file size check.
            SendMessageW(edit, EM_SETLIMITTEXT, 2 * 1024 * 1024, 0);
            let text = state.editor.text().replace("\r\n", "\n").replace('\n', "\r\n");
            SetWindowTextW(edit, wide(&text).as_ptr());
            controls::add(hwnd, state.font, state.dpi, "BUTTON", "保存", IDOK as usize,
                WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 380, 336, 100, 30);
            controls::add(hwnd, state.font, state.dpi, "BUTTON", "取消", IDCANCEL as usize,
                WS_TABSTOP | BS_PUSHBUTTON as u32, 492, 336, 100, 30);
            0
        }
        WM_COMMAND if wp & 0xffff == IDOK as usize => {
            match state.editor.save(&controls::content(GetDlgItem(hwnd, TEXT))) {
                Ok(readme) => {
                    *state.saved.borrow_mut() = Some(readme);
                    DestroyWindow(hwnd);
                }
                Err(error) => {
                    MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(),
                        wide("工况保存失败").as_ptr(), MB_OK | MB_ICONERROR);
                    SetFocus(GetDlgItem(hwnd, TEXT));
                }
            }
            0
        }
        WM_COMMAND if wp & 0xffff == IDCANCEL as usize => { DestroyWindow(hwnd); 0 }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        WM_DESTROY => { state.closed.set(true); 0 }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

unsafe fn create_window(owner: HWND, state: &State) -> Result<HWND> {
    let title = wide(&format!("工况编辑 · {}", state.editor.path().display()));
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeReadmeEditor");
    let descriptor = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance,
        hCursor: LoadCursorW(0, IDC_ARROW), hbrBackground: (COLOR_BTNFACE + 1) as _,
        lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&descriptor) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let mut bounds = std::mem::zeroed();
    GetWindowRect(owner, &mut bounds);
    let width = 620 * state.dpi / 96;
    let height = 416 * state.dpi / 96;
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        title.as_ptr(), WS_CAPTION | WS_SYSMENU, (bounds.left + bounds.right - width) / 2,
        (bounds.top + bounds.bottom - height) / 2, width, height, owner, 0, instance,
        (state as *const State).cast());
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    Ok(hwnd)
}

pub unsafe fn show(owner: HWND, font: HFONT, dpi: i32, vna: &Path) -> Result<Option<ConditionReadme>> {
    let state = State {
        editor: ReadmeEditor::open(vna)?, font, dpi,
        saved: RefCell::new(None), closed: Cell::new(false),
    };
    let hwnd = create_window(owner, &state)?;
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner, 0);
    ShowWindow(hwnd, SW_SHOW);
    SetFocus(GetDlgItem(hwnd, TEXT));
    let mut message = std::mem::zeroed();
    let result = loop {
        if state.closed.get() { break Ok(state.saved.into_inner()); }
        match GetMessageW(&mut message, 0, 0, 0) {
            -1 => { DestroyWindow(hwnd); break Err(std::io::Error::last_os_error().into()); }
            0 => { DestroyWindow(hwnd); PostQuitMessage(message.wParam as i32); break Ok(None); }
            _ if message.message == WM_KEYDOWN && message.wParam == b'S' as usize
                && GetKeyState(VK_CONTROL as i32) < 0 && IsChild(hwnd, message.hwnd) != 0 => {
                SendMessageW(hwnd, WM_COMMAND, IDOK as usize, 0);
            }
            _ => crate::dialog_layout::dispatch(hwnd, &message),
        }
    };
    EnableWindow(owner, 1);
    SetActiveWindow(owner);
    result
}

#[cfg(test)]
#[test]
fn existing_readme_can_be_edited_and_cancel_does_not_write() {
    let folder = std::env::temp_dir().join(format!("vna-readme-editor-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("readme.txt");
    let vna = folder.join("capture006.vna");
    std::fs::write(&path, "006：初始工况\n").unwrap();
    for (command, expected) in [(IDCANCEL, None), (IDOK, Some("工况已修改"))] {
        let state = State {
            editor: ReadmeEditor::open(&vna).unwrap(),
            font: 0,
            dpi: 96,
            saved: RefCell::new(None),
            closed: Cell::new(false),
        };
        unsafe {
            let hwnd = create_window(0, &state).unwrap();
            let edit = GetDlgItem(hwnd, TEXT);
            assert_eq!(controls::content(edit), "006：初始工况\r\n");
            SetWindowTextW(edit, wide("006：工况已修改\r\n007：另一组\r\n").as_ptr());
            SendMessageW(GetDlgItem(hwnd, command), BM_CLICK, 0, 0);
            if !state.closed.get() { DestroyWindow(hwnd); }
        }
        let saved = state.saved.into_inner();
        assert_eq!(saved.as_ref().and_then(|readme| readme.condition.as_deref()), expected);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, if expected.is_some() { "\u{feff}006：工况已修改\n007：另一组\n" } else { "006：初始工况\n" });
    }
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(folder).unwrap();
}
