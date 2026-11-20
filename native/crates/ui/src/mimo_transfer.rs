use crate::{controls::{self, wide}, runtime::MimoRequest};
use std::{cell::{Cell, RefCell}, ffi::c_void};
use vna_core::{mimo::EstimateOptions, traces::TraceKind, workspace::Document, Error, Result};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::{COLOR_BTNFACE, HFONT},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};

const TITLE: usize = 100;
const INPUT_COUNT: usize = 101;
const OUTPUT_COUNT: usize = 102;
const INPUT_UNIT: usize = 110;
const OUTPUT_UNIT: usize = 120;
const MATRIX: usize = 130;
const AXES: [&str; 3] = ["X", "Y", "Z"];

struct Dialog {
    hwnd: HWND,
    font: HFONT,
    dpi: i32,
    options: EstimateOptions,
    choices: Vec<(u64, String)>,
    result: Option<MimoRequest>,
}

struct Context {
    dialog: RefCell<Dialog>,
    closed: Cell<bool>,
}

impl Dialog {
    unsafe fn control(&self, id: usize) -> HWND {
        GetDlgItem(self.hwnd, id as i32)
    }

    unsafe fn add(&self, class: &str, text: &str, id: usize, style: u32, x: i32, y: i32, w: i32, h: i32) -> HWND {
        controls::add(self.hwnd, self.font, self.dpi, class, text, id, style, x, y, w, h)
    }

    unsafe fn size(&self, id: usize) -> usize {
        (SendMessageW(self.control(id), CB_GETCURSEL, 0, 0) + 1).clamp(1, 3) as usize
    }

    unsafe fn refresh(&self) {
        let inputs = self.size(INPUT_COUNT);
        let outputs = self.size(OUTPUT_COUNT);
        for row in 0..3 {
            EnableWindow(self.control(INPUT_UNIT + row), i32::from(row < inputs));
            EnableWindow(self.control(OUTPUT_UNIT + row), i32::from(row < outputs));
            for column in 0..3 {
                EnableWindow(self.control(MATRIX + row * 3 + column), i32::from(row < outputs && column < inputs));
            }
        }
    }

    unsafe fn build(&self) {
        let combo = WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32;
        let edit = WS_TABSTOP | ES_AUTOHSCROLL as u32;
        self.add("STATIC", "模型名称", 0, 0, 16, 19, 82, 22);
        self.add("EDIT", "FRF 耦合模型", TITLE, edit, 106, 16, 600, 26);
        for (id, label, x) in [(INPUT_COUNT, "基底轴数", 16), (OUTPUT_COUNT, "顶部轴数", 230)] {
            self.add("STATIC", label, 0, 0, x, 61, 84, 22);
            let control = self.add("COMBOBOX", "", id, combo, x + 90, 57, 86, 112);
            controls::combo_items(control, &["1".into(), "2".into(), "3".into()], 2);
        }
        self.add("STATIC", "基底单位", 0, 0, 16, 104, 90, 22);
        self.add("STATIC", "顶部轴 / 单位", 0, 0, 16, 152, 112, 22);
        let labels = std::iter::once("(选择 FRF)".into())
            .chain(self.choices.iter().map(|(_, name)| name.clone())).collect::<Vec<_>>();
        for (row, axis) in AXES.iter().enumerate() {
            let x = 132 + row as i32 * 194;
            let y = 182 + row as i32 * 40;
            self.add("STATIC", axis, 0, 0, x, 103, 20, 22);
            self.add("EDIT", "", INPUT_UNIT + row, edit, x + 26, 100, 160, 26);
            self.add("STATIC", axis, 0, 0, 16, y + 3, 20, 22);
            self.add("EDIT", "", OUTPUT_UNIT + row, edit, 42, y, 79, 26);
            for column in 0..3 {
                let control = self.add("COMBOBOX", "", MATRIX + row * 3 + column, combo,
                    132 + column as i32 * 194, y, 186, 180);
                controls::combo_items(control, &labels, 0);
                SendMessageW(control, CB_SETDROPPEDWIDTH, (310 * self.dpi / 96) as usize, 0);
            }
        }
        self.add("BUTTON", "建立模型", IDOK as usize, WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 484, 314, 104, 30);
        self.add("BUTTON", "取消", IDCANCEL as usize, WS_TABSTOP | BS_PUSHBUTTON as u32, 602, 314, 104, 30);
        self.refresh();
    }

    unsafe fn request(&self) -> Result<MimoRequest> {
        let inputs = self.size(INPUT_COUNT);
        let outputs = self.size(OUTPUT_COUNT);
        let text = |id| controls::content(self.control(id)).trim().to_owned();
        let title = text(TITLE);
        let input_units: Vec<_> = (0..inputs).map(|column| text(INPUT_UNIT + column)).collect();
        let output_units: Vec<_> = (0..outputs).map(|row| text(OUTPUT_UNIT + row)).collect();
        if title.is_empty() || input_units.iter().chain(&output_units).any(|unit| unit.is_empty()) {
            return Err(Error::Invalid("请输入模型名称和各轴物理单位".into()));
        }
        let mut ids = Vec::new();
        for row in 0..outputs {
            for column in 0..inputs {
                let index = SendMessageW(self.control(MATRIX + row * 3 + column), CB_GETCURSEL, 0, 0);
                let choice = self.choices.get((index - 1) as usize).ok_or_else(|| {
                    Error::Invalid(format!("请选择顶部 {} ← 基底 {} 的 FRF", AXES[row], AXES[column]))
                })?;
                ids.push(choice.0);
            }
        }
        Ok(MimoRequest::Assemble { title, input_units, output_units, ids,
            path: vna_core::curves::Direction::BaseToTop, options: self.options.clone() })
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
    let Some(context) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Context).as_ref() else {
        return DefWindowProcW(hwnd, message, wp, lp);
    };
    if message == WM_DESTROY {
        context.closed.set(true);
        return 0;
    }
    let Ok(mut dialog) = context.dialog.try_borrow_mut() else {
        return DefWindowProcW(hwnd, message, wp, lp);
    };
    match message {
        WM_CREATE => {
            dialog.hwnd = hwnd;
            dialog.build();
            0
        }
        WM_COMMAND => {
            match wp & 0xffff {
                INPUT_COUNT | OUTPUT_COUNT if (wp >> 16) as u32 == CBN_SELCHANGE => dialog.refresh(),
                id if id == IDOK as usize => match dialog.request() {
                    Ok(request) => {
                        dialog.result = Some(request);
                        DestroyWindow(hwnd);
                    }
                    Err(error) => {
                        MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("FRF 耦合模型").as_ptr(), MB_OK | MB_ICONERROR);
                    }
                },
                id if id == IDCANCEL as usize => { DestroyWindow(hwnd); }
                _ => {}
            }
            0
        }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub unsafe fn show(owner: HWND, font: HFONT, dpi: i32, workspace: &Document, options: EstimateOptions)
    -> Result<Option<MimoRequest>> {
    let choices: Vec<_> = workspace.curves.iter()
        .filter(|curve| curve.trace == TraceKind::Frf)
        .map(|curve| {
            let kind = if curve.has_transfer_phase() { "" } else { " · 仅幅值" };
            (curve.id, format!("{} [{}]{kind}", curve.name, curve.unit))
        }).collect();
    if choices.is_empty() {
        return Err(Error::Invalid("工作区没有 FRF 曲线".into()));
    }
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeMimoTransfer");
    let window_class = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance,
        hCursor: LoadCursorW(0, IDC_ARROW), hbrBackground: (COLOR_BTNFACE + 1) as _,
        lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&window_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let context = Box::new(Context {
        dialog: RefCell::new(Dialog { hwnd: 0, font, dpi, options, choices, result: None }),
        closed: Cell::new(false),
    });
    let mut bounds = std::mem::zeroed();
    GetWindowRect(owner, &mut bounds);
    let width = 740 * dpi / 96;
    let height = 400 * dpi / 96;
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        wide("从工作区 FRF 建立耦合模型").as_ptr(), WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
        ((bounds.left + bounds.right - width) / 2).max(0), ((bounds.top + bounds.bottom - height) / 2).max(0),
        width, height, owner, 0, instance, context.as_ref() as *const Context as *const c_void);
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner, 0);
    ShowWindow(hwnd, SW_SHOW);
    let mut message = std::mem::zeroed();
    while !context.closed.get() {
        let status = GetMessageW(&mut message, 0, 0, 0);
        if status <= 0 {
            let error = std::io::Error::last_os_error();
            DestroyWindow(hwnd);
            EnableWindow(owner, 1);
            if status < 0 { return Err(error.into()); }
            PostQuitMessage(message.wParam as i32);
            break;
        }
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner, 1);
    SetForegroundWindow(owner);
    let result = context.dialog.borrow_mut().result.take();
    Ok(result)
}
