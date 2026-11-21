use std::{ffi::{c_void, OsString}, os::windows::ffi::OsStringExt, path::PathBuf};
use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST,
    OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows_sys::Win32::UI::Shell::{BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS};
use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO};

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub fn confirm(title: &str, message: &str) -> bool {
    let title = wide(title);
    let message = wide(message);
    // SAFETY: The active window handle is obtained on the UI thread and both strings
    // remain null-terminated and valid for the duration of this modal call.
    unsafe {
        MessageBoxW(GetActiveWindow(), message.as_ptr(), title.as_ptr(),
            MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) == IDYES
    }
}

fn build_filter(pairs: &[(&str, &str)]) -> Vec<u16> {
    let mut out = Vec::new();
    for (label, pattern) in pairs {
        out.extend(label.encode_utf16());
        out.push(0);
        out.extend(pattern.encode_utf16());
        out.push(0);
    }
    out.push(0);
    out
}

pub fn open_files(title: &str, filters: &[(&str, &str)], multi: bool) -> Vec<PathBuf> {
    let filter = build_filter(filters);
    let title = wide(title);
    let mut buffer = vec![0u16; if multi { 65536 } else { 4096 }];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY | OFN_NOCHANGEDIR
        | if multi { OFN_ALLOWMULTISELECT } else { 0 };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return Vec::new();
    }
    let mut segments: Vec<String> = Vec::new();
    let mut start = 0;
    while start < buffer.len() {
        let len = buffer[start..].iter().position(|&c| c == 0).unwrap_or(0);
        if len == 0 {
            break;
        }
        segments.push(String::from_utf16_lossy(&buffer[start..start + len]));
        start += len + 1;
    }
    if segments.is_empty() {
        Vec::new()
    } else if segments.len() == 1 {
        vec![PathBuf::from(&segments[0])]
    } else {
        let dir = PathBuf::from(&segments[0]);
        segments[1..].iter().map(|name| dir.join(name)).collect()
    }
}

pub fn open_file(title: &str, filters: &[(&str, &str)]) -> Option<PathBuf> {
    open_files(title, filters, false).into_iter().next()
}

pub fn save_file(title: &str, default_name: &str, default_ext: &str, filters: &[(&str, &str)]) -> Option<PathBuf> {
    let filter = build_filter(filters);
    let title = wide(title);
    let ext = wide(default_ext);
    let mut buffer = vec![0u16; 4096];
    let init: Vec<u16> = default_name.encode_utf16().collect();
    let copy_len = init.len().min(buffer.len() - 1);
    buffer[..copy_len].copy_from_slice(&init[..copy_len]);

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrDefExt = ext.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
    let ok = unsafe { GetSaveFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        None
    } else {
        Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
    }
}

pub fn pick_folder(title: &str) -> Option<PathBuf> {
    #[repr(C)]
    struct BrowseInfo {
        owner: HWND,
        root: *const c_void,
        display: *mut u16,
        title: *const u16,
        flags: u32,
        callback: Option<unsafe extern "system" fn(HWND, u32, LPARAM, LPARAM) -> i32>,
        parameter: LPARAM,
        image: i32,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHBrowseForFolderW(info: *const BrowseInfo) -> *mut c_void;
        fn SHGetPathFromIDListW(item: *const c_void, path: *mut u16) -> i32;
    }
    unsafe {
        let initialized = CoInitializeEx(std::ptr::null_mut(), COINIT_APARTMENTTHREADED as u32) >= 0;
        let title = wide(title);
        let bi = BrowseInfo {
            owner: GetActiveWindow(),
            root: std::ptr::null(),
            display: std::ptr::null_mut(),
            title: title.as_ptr(),
            flags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE | BIF_EDITBOX,
            callback: None,
            parameter: 0,
            image: 0,
        };
        let pidl = SHBrowseForFolderW(&bi);
        if pidl.is_null() {
            if initialized {
                CoUninitialize();
            }
            return None;
        }
        let mut path = vec![0u16; 4096];
        let ok = SHGetPathFromIDListW(pidl, path.as_mut_ptr());
        CoTaskMemFree(pidl as *const _);
        if initialized {
            CoUninitialize();
        }
        if ok == 0 {
            return None;
        }
        let len = path.iter().position(|&c| c == 0).unwrap_or(0);
        (len > 0).then(|| PathBuf::from(OsString::from_wide(&path[..len])))
    }
}

pub const DATA_FILTERS: &[(&str, &str)] = &[
    ("全部支持数据", "*.vna;*.mat;*.h5;*.hdf5;*.npz;*.csv;*.txt;*.dat;*.sdm;*.xlsx;*.xls;*.xlsb;*.ods;*.json;*.par;*.sts;*.rpt;*.para;*.zip;*.gz"),
    ("VNA / MAT (*.vna;*.mat)", "*.vna;*.mat"),
    ("HDF5 (*.h5;*.hdf5)", "*.h5;*.hdf5"),
    ("表格 / 文本 / SDM / Excel", "*.csv;*.txt;*.dat;*.sdm;*.xlsx;*.xls;*.xlsb;*.ods;*.rpt;*.para"),
    ("连续记录和 DASP", "*.dat;*.zip;*.gz;*.par;*.sts;manifest.json"),
    ("NPZ / JSON (*.npz;*.json)", "*.npz;*.json"),
    ("所有文件 (*.*)", "*.*"),
];

pub const SAVE_MEASUREMENT_FILTERS: &[(&str, &str)] = &[
    ("旧版 VNA 文件 (*.vna)", "*.vna"),
    ("HDF5 测量文件 (*.h5)", "*.h5"),
    ("NumPy 压缩包 (*.npz)", "*.npz"),
    ("MATLAB 快照 (*.mat)", "*.mat"),
    ("CSV 原始数据 (*.csv)", "*.csv"),
    ("JSON 会话快照 (*.json)", "*.json"),
];

pub const PROJECT_FILTERS: &[(&str, &str)] = &[
    ("VIanalysis 分析工程 (*.vnaproject)", "*.vnaproject"),
    ("所有文件 (*.*)", "*.*"),
];

pub const WORKSPACE_FILTERS: &[(&str, &str)] = &[
    ("曲线工作区 (*.vnaworkspace)", "*.vnaworkspace"),
    ("所有文件 (*.*)", "*.*"),
];

pub const MODAL_FILTERS: &[(&str, &str)] = &[
    ("模态会话 (*.vnamodal)", "*.vnamodal"),
    ("所有文件 (*.*)", "*.*"),
];

pub const MIMO_FILTERS: &[(&str, &str)] = &[
    ("三轴耦合模型 (*.vnamimo;*.json)", "*.vnamimo;*.json"),
    ("所有文件 (*.*)", "*.*"),
];

pub const CSV_FILTERS: &[(&str, &str)] = &[
    ("CSV 表格 (*.csv)", "*.csv"),
    ("所有文件 (*.*)", "*.*"),
];
