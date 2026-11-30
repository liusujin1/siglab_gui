use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::{
    w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        UI::{
            Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass, Shell_NotifyIconW,
                NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_INFO, NIM_ADD,
                NIM_DELETE, NIM_MODIFY, NIM_SETFOCUS, NIM_SETVERSION, NINF_KEY, NIN_SELECT,
                NOTIFYICONDATAW, NOTIFYICON_VERSION_4},
            WindowsAndMessaging::*,
        },
    },
};

const NOTIFICATION: u32 = WM_APP + 0x12b;
const ICON_ID: u32 = 1;
const SUBCLASS_ID: usize = 1;
const SHOW: usize = 1;
const EXIT: usize = 2;
const NIN_KEYSELECT: u32 = NIN_SELECT | NINF_KEY;

pub(crate) struct Tray(HWND);

impl Tray {
    pub(crate) fn install_hwnd(hwnd: HWND) -> Option<Self> {
        if hwnd == 0 {
            return None;
        }
        // SAFETY: Caller invokes this on the owning UI thread with a live HWND.
        // The subclass data is a message number and does not borrow Rust memory.
        unsafe {
            let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
            if SetWindowSubclass(hwnd, Some(tray_message), SUBCLASS_ID, taskbar_created as usize) == 0 {
                return None;
            }
            Some(Self(hwnd))
        }
    }

    pub(crate) fn hwnd_from_frame(frame: &eframe::Frame) -> Option<HWND> {
        let RawWindowHandle::Win32(handle) = frame.window_handle().ok()?.as_raw() else {
            return None;
        };
        Some(handle.hwnd.get())
    }

    pub(crate) fn minimize(&self) -> bool {
        let mut data = icon_data(self.0);
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        data.Anonymous.uTimeout = 2500;
        copy_text(&mut data.szInfoTitle, "VNA");
        copy_text(&mut data.szInfo, "程序仍在运行，双击托盘图标可恢复主界面。");
        // SAFETY: This is the live owner-thread HWND. The Shell copies NOTIFYICONDATAW.
        unsafe {
            if Shell_NotifyIconW(NIM_MODIFY, &data) == 0 {
                if !add_icon(self.0) {
                    return false;
                }
                Shell_NotifyIconW(NIM_MODIFY, &data);
            }
            ShowWindow(self.0, SW_HIDE);
        }
        true
    }

    pub(crate) fn is_visible(&self) -> bool {
        // SAFETY: The HWND is borrowed from the app's root viewport on this UI thread.
        unsafe { IsWindowVisible(self.0) != 0 }
    }

    pub(crate) fn take_exit_request(&self) -> bool {
        // SAFETY: This named property is a numeric flag set only by the subclass.
        unsafe { RemovePropW(self.0, w!("PythonVNA.TrayExit")) != 0 }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        // SAFETY: The subclass and shell icon belong to the current UI thread.
        // WM_NCDESTROY has already cleaned them up if the HWND was closed first.
        unsafe {
            if IsWindow(self.0) != 0 {
                Shell_NotifyIconW(NIM_DELETE, &icon_data(self.0));
                RemovePropW(self.0, w!("PythonVNA.TrayExit"));
                RemoveWindowSubclass(self.0, Some(tray_message), SUBCLASS_ID);
            }
        }
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    // SAFETY: Zero is valid for all fields of this Win32 C structure.
    let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = ICON_ID;
    data
}

fn copy_text(buffer: &mut [u16], text: &str) {
    for (slot, value) in buffer.iter_mut().zip(text.encode_utf16()) {
        *slot = value;
    }
}

unsafe fn add_icon(hwnd: HWND) -> bool {
    let mut data = icon_data(hwnd);
    data.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = NOTIFICATION;
    data.hIcon = SendMessageW(hwnd, WM_GETICON, ICON_SMALL as usize, 0);
    if data.hIcon == 0 {
        data.hIcon = LoadIconW(0, IDI_APPLICATION);
    }
    if GetWindowTextW(hwnd, data.szTip.as_mut_ptr(), data.szTip.len() as i32) == 0 {
        copy_text(&mut data.szTip, "VNA");
    }
    if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
        return false;
    }
    data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
    Shell_NotifyIconW(NIM_SETVERSION, &data);
    true
}

unsafe fn show_menu(hwnd: HWND, position: POINT) -> usize {
    let menu = CreatePopupMenu();
    if menu == 0 {
        return 0;
    }
    AppendMenuW(menu, MF_STRING, SHOW, w!("显示主界面"));
    AppendMenuW(menu, MF_STRING, EXIT, w!("退出程序"));
    SetForegroundWindow(hwnd);
    let command = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, position.x, position.y, 0, hwnd, std::ptr::null());
    DestroyMenu(menu);
    PostMessageW(hwnd, WM_NULL, 0, 0);
    if command == 0 {
        Shell_NotifyIconW(NIM_SETFOCUS, &icon_data(hwnd));
    }
    command as usize
}

unsafe fn restore(hwnd: HWND) {
    ShowWindow(hwnd, SW_RESTORE);
    SetForegroundWindow(hwnd);
}

unsafe extern "system" fn tray_message(
    hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM,
    _id: usize, taskbar_created: usize,
) -> LRESULT {
    // SAFETY: Comctl32 invokes this on the HWND's owner thread. The icon and menu use local
    // structures valid for the duration of each call, and the icon handle is borrowed.
    if message == NOTIFICATION {
        let event = lparam as u32 & 0xffff;
        let command = match event {
            NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => SHOW,
            WM_CONTEXTMENU => show_menu(hwnd, POINT {
                x: wparam as i16 as i32,
                y: (wparam >> 16) as i16 as i32,
            }),
            WM_RBUTTONUP => {
                let mut position = POINT { x: 0, y: 0 };
                GetCursorPos(&mut position);
                show_menu(hwnd, position)
            }
            _ => 0,
        };
        match command {
            SHOW => restore(hwnd),
            EXIT if SetPropW(hwnd, w!("PythonVNA.TrayExit"), 1) != 0 => {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            _ => {}
        }
        return 0;
    }
    if message == WM_NCDESTROY {
        Shell_NotifyIconW(NIM_DELETE, &icon_data(hwnd));
        RemovePropW(hwnd, w!("PythonVNA.TrayExit"));
        RemoveWindowSubclass(hwnd, Some(tray_message), SUBCLASS_ID);
    } else if taskbar_created != 0 && message as usize == taskbar_created
        && !add_icon(hwnd) && IsWindowVisible(hwnd) == 0 {
        restore(hwnd);
    }
    DefSubclassProc(hwnd, message, wparam, lparam)
}
