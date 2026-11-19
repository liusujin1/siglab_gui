use crate::controls::{self, wide};
use std::{cell::{Cell, RefCell}, path::Path};
use vna_core::{Error, Result, SessionConfig};
use vna_formats::dasp::{self, Import};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Input::KeyboardAndMouse::{EnableWindow, SetActiveWindow}, WindowsAndMessaging::*},
};

const LIST: i32 = 20;
const TARGET: i32 = 21;
const GAIN: i32 = 22;
const TARGET_COLUMN: i32 = 5;
const SS_ENDELLIPSIS: u32 = 0x0000_4000;

struct Dialog<'a> {
    import: Import,
    session: &'a SessionConfig,
    filename: String,
    targets: Vec<usize>,
    mapping: RefCell<Vec<Option<usize>>>,
    result: RefCell<Option<SessionConfig>>,
    font: HFONT,
    dpi: i32,
    ready: Cell<bool>,
    closed: Cell<bool>,
}

unsafe fn text(list: HWND, row: usize, column: i32, text: &str, insert: bool) {
    let mut text = wide(text);
    let mut item: LVITEMW = std::mem::zeroed();
    item.mask = LVIF_TEXT;
    item.iItem = row as i32;
    item.iSubItem = column;
    item.pszText = text.as_mut_ptr();
    SendMessageW(list, if insert { LVM_INSERTITEMW } else { LVM_SETITEMTEXTW }, row, (&item as *const LVITEMW) as isize);
}

unsafe fn item_state(list: HWND, row: usize, mask: u32, value: u32) {
    let mut item: LVITEMW = std::mem::zeroed();
    item.stateMask = mask;
    item.state = value;
    SendMessageW(list, LVM_SETITEMSTATE, row, (&item as *const LVITEMW) as isize);
}

impl Dialog<'_> {
    fn target_name(&self, target: Option<usize>) -> &str {
        target.map_or("未映射", |index| self.session.ai_channels[index].name.as_str())
    }

    unsafe fn selected_row(&self, hwnd: HWND) -> Option<usize> {
        let row = SendMessageW(GetDlgItem(hwnd, LIST), LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize);
        (row >= 0 && (row as usize) < self.import.channels.len()).then_some(row as usize)
    }

    unsafe fn sync_target(&self, hwnd: HWND) {
        let target = GetDlgItem(hwnd, TARGET);
        let row = self.selected_row(hwnd);
        let combo_index = row.and_then(|row| self.mapping.borrow()[row]).and_then(|target| {
            self.targets.iter().position(|&position| position == target).map(|index| index + 1)
        }).unwrap_or(0);
        SendMessageW(target, CB_SETCURSEL, combo_index, 0);
        EnableWindow(target, i32::from(row.is_some()));
        let gains = row.map(|row| {
            let entry = &self.import.channels[row];
            format!("Gain: {}    External gain: {}", entry.gain, entry.external_gain)
        }).unwrap_or_default();
        SetWindowTextW(GetDlgItem(hwnd, GAIN), wide(&gains).as_ptr());
    }

    unsafe fn set_target(&self, hwnd: HWND) {
        let Some(row) = self.selected_row(hwnd) else { return; };
        let index = SendMessageW(GetDlgItem(hwnd, TARGET), CB_GETCURSEL, 0, 0);
        let target = (index > 0).then(|| self.targets.get(index as usize - 1).copied()).flatten();
        self.mapping.borrow_mut()[row] = target;
        let list = GetDlgItem(hwnd, LIST);
        text(list, row, TARGET_COLUMN, self.target_name(target), false);
        item_state(list, row, LVIS_STATEIMAGEMASK, if target.is_some() { 2 << 12 } else { 1 << 12 });
    }

    unsafe fn apply(&self, hwnd: HWND) -> Result<SessionConfig> {
        let list = GetDlgItem(hwnd, LIST);
        let mut selection = Vec::new();
        for (row, target) in self.mapping.borrow().iter().enumerate() {
            let checked = SendMessageW(list, LVM_GETITEMSTATE, row, LVIS_STATEIMAGEMASK as isize) >> 12 == 2;
            if checked {
                let target = target.ok_or_else(|| Error::Invalid(format!("请为源 CH {} 选择目标",
                    self.import.channels[row].index + 1)))?;
                selection.push((row, target));
            }
        }
        if selection.is_empty() { return Err(Error::Invalid("请选择至少一个要导入的通道".into())); }
        dasp::apply(self.session, &self.import, &selection)
    }

    unsafe fn controls(&self, hwnd: HWND) {
        let add = |class: &str, label: &str, id: i32, style, x, y, width, height| controls::add(
            hwnd, self.font, self.dpi, class, label, id as usize, style, x, y, width, height);
        add("STATIC", &self.filename, 0, SS_ENDELLIPSIS, 14, 12, 708, 23);
        let list = add("SysListView32", "", LIST, WS_TABSTOP | WS_BORDER | LVS_REPORT | LVS_SINGLESEL
            | LVS_SHOWSELALWAYS, 14, 38, 708, 218);
        SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, 0,
            (LVS_EX_FULLROWSELECT | LVS_EX_CHECKBOXES | LVS_EX_DOUBLEBUFFER | LVS_EX_GRIDLINES) as isize);
        for (index, (title, width)) in [("源通道", 83), ("标签 / 传感器", 181), ("原灵敏度", 107),
            ("EU/V", 96), ("单位", 80), ("目标", 78), ("状态", 64)].into_iter().enumerate() {
            let mut title = wide(title);
            let mut column: LVCOLUMNW = std::mem::zeroed();
            column.mask = LVCF_TEXT | LVCF_WIDTH;
            column.cx = width * self.dpi / 96;
            column.pszText = title.as_mut_ptr();
            SendMessageW(list, LVM_INSERTCOLUMNW, index, (&column as *const LVCOLUMNW) as isize);
        }
        for (row, (channel, target)) in self.import.channels.iter().zip(self.mapping.borrow().iter()).enumerate() {
            let label = if channel.transducer.is_empty() { channel.label.clone() }
                else { format!("{} / {}", channel.label, channel.transducer) };
            let cells = [format!("CH {}", channel.index + 1), label,
                format!("{} {}/{}", channel.source_sensitivity, channel.voltage_unit, channel.unit),
                format!("{:.8e}", channel.eu_per_volt), channel.unit.clone(), self.target_name(*target).into(),
                if channel.enabled { "启用".into() } else { "禁用".into() }];
            for (column, label) in cells.iter().enumerate() {
                text(list, row, column as i32, label, column == 0);
            }
            item_state(list, row, LVIS_STATEIMAGEMASK, if target.is_some() { 2 << 12 } else { 1 << 12 });
        }
        add("STATIC", "目标通道", 0, 0, 14, 273, 90, 24);
        let target = add("COMBOBOX", "", TARGET, WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            101, 268, 210, 180);
        let names = std::iter::once("未映射".into()).chain(self.targets.iter().map(|&index| {
            let channel = &self.session.ai_channels[index];
            format!("{} · {}", channel.name, channel.display_name())
        })).collect::<Vec<_>>();
        controls::combo_items(target, &names, 0);
        add("STATIC", "", GAIN, SS_ENDELLIPSIS, 326, 273, 394, 24);
        let y = if self.import.rejected.is_empty() { 313 } else {
            add("STATIC", "未导入的源通道", 0, 0, 14, 307, 190, 23);
            add("EDIT", &self.import.rejected.join("\r\n"), 0,
                WS_TABSTOP | WS_VSCROLL | ES_MULTILINE as u32 | ES_READONLY as u32, 14, 335, 708, 65);
            414
        };
        add("BUTTON", "应用选中", IDOK, WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 510, y, 100, 30);
        add("BUTTON", "取消", IDCANCEL, WS_TABSTOP | BS_PUSHBUTTON as u32, 622, y, 100, 30);
        item_state(list, 0, LVIS_SELECTED | LVIS_FOCUSED, LVIS_SELECTED | LVIS_FOCUSED);
        self.ready.set(true);
        self.sync_target(hwnd);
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
        WM_CREATE => { state.controls(hwnd); 0 }
        WM_NOTIFY if state.ready.get() => {
            let header = &*(lp as *const NMHDR);
            if header.idFrom == LIST as usize && header.code == LVN_ITEMCHANGED {
                let changed = &*(lp as *const NMLISTVIEW);
                if (changed.uOldState ^ changed.uNewState) & LVIS_SELECTED != 0 { state.sync_target(hwnd); }
            }
            0
        }
        WM_COMMAND => {
            let id = (wp & 0xffff) as i32;
            if id == IDOK {
                match state.apply(hwnd) {
                    Ok(session) => { *state.result.borrow_mut() = Some(session); DestroyWindow(hwnd); }
                    Err(error) => {
                        MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("DASP 通道参数").as_ptr(), MB_OK | MB_ICONWARNING);
                    }
                }
            } else if id == IDCANCEL {
                DestroyWindow(hwnd);
            } else if id == TARGET && ((wp >> 16) & 0xffff) == CBN_SELCHANGE as usize {
                state.set_target(hwnd);
            }
            0
        }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        WM_DESTROY => { state.closed.set(true); 0 }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub unsafe fn show(owner: HWND, font: HFONT, dpi: i32, path: &Path, session: &SessionConfig) -> Result<Option<SessionConfig>> {
    let import = dasp::load_channels(path)?;
    let targets: Vec<_> = session.ai_channels.iter().enumerate()
        .filter_map(|(index, channel)| dasp::channel_index(&channel.name).map(|_| index)).collect();
    if targets.is_empty() { return Err(Error::Invalid("会话中没有可映射的物理输入通道".into())); }
    let mapping = import.channels.iter().map(|entry| targets.iter().copied().find(|&index| {
        dasp::channel_index(&session.ai_channels[index].name) == Some(entry.index)
    })).collect();
    let height = if import.rejected.is_empty() { 387 } else { 488 };
    let state = Dialog { import, session, filename: path.to_string_lossy().into_owned(), targets,
        mapping: RefCell::new(mapping), result: RefCell::new(None), font, dpi, ready: Cell::new(false), closed: Cell::new(false) };
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeDaspImport");
    let wc = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance, hCursor: LoadCursorW(0, IDC_ARROW),
        hbrBackground: (COLOR_BTNFACE + 1) as _, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let controls = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_LISTVIEW_CLASSES };
    if InitCommonControlsEx(&controls) == 0 { return Err(std::io::Error::last_os_error().into()); }
    let mut bounds = std::mem::zeroed();
    GetWindowRect(owner, &mut bounds);
    let (width, height) = (753 * dpi / 96, height * dpi / 96);
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        wide("导入 DASP 通道参数").as_ptr(), WS_CAPTION | WS_SYSMENU, (bounds.left + bounds.right - width) / 2,
        (bounds.top + bounds.bottom - height) / 2, width, height, owner, 0, instance, (&state as *const Dialog<'_>).cast());
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner, 0);
    ShowWindow(hwnd, SW_SHOW);
    let mut message = std::mem::zeroed();
    let result = loop {
        if state.closed.get() { break Ok(state.result.take()); }
        match GetMessageW(&mut message, 0, 0, 0) {
            0 => { DestroyWindow(hwnd); PostQuitMessage(message.wParam as i32); break Ok(None); }
            -1 => { let error = std::io::Error::last_os_error(); DestroyWindow(hwnd); break Err(error.into()); }
            _ => crate::dialog_layout::dispatch(hwnd, &message),
        }
    };
    EnableWindow(owner, 1);
    SetActiveWindow(owner);
    result
}
