use std::{
    ffi::{c_void, OsString},
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    ptr,
};
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND, LPARAM},
        System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        },
        UI::{
            Controls::Dialogs::{
                GetOpenFileNameW, GetSaveFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER,
                OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
                OFN_PATHMUSTEXIST, OPENFILENAMEW,
            },
            Input::KeyboardAndMouse::GetActiveWindow,
            Shell::{BIF_EDITBOX, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS},
            WindowsAndMessaging::{
                MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONQUESTION, MB_YESNO,
            },
        },
    },
};

type HResult = i32;

const FOS_OVERWRITEPROMPT: u32 = 0x0000_0002;
const FOS_NOCHANGEDIR: u32 = 0x0000_0008;
const FOS_PICKFOLDERS: u32 = 0x0000_0020;
const FOS_FORCEFILESYSTEM: u32 = 0x0000_0040;
const FOS_ALLOWMULTISELECT: u32 = 0x0000_0200;
const FOS_PATHMUSTEXIST: u32 = 0x0000_0800;
const FOS_FILEMUSTEXIST: u32 = 0x0000_1000;
const SIGDN_FILESYSPATH: u32 = 0x8005_8000;

const CLSID_FILE_OPEN_DIALOG: GUID = GUID::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
const CLSID_FILE_SAVE_DIALOG: GUID = GUID::from_u128(0xc0b4e2f3_ba21_4773_8dba_335ec946eb8b);
const IID_IFILE_DIALOG: GUID = GUID::from_u128(0x42f85136_db7e_439c_85f1_e4075d135fc8);
const IID_IFILE_OPEN_DIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
const IID_ISHELL_ITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

const fn hresult_from_win32(code: u32) -> HResult {
    if code == 0 {
        0
    } else {
        ((code & 0x0000_FFFF) | (7 << 16) | 0x8000_0000) as HResult
    }
}

#[repr(C)]
struct ComDlgFilterSpec {
    psz_name: *const u16,
    psz_spec: *const u16,
}

#[repr(C)]
struct IUnknownVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HResult,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
struct IShellItemVtbl {
    base: IUnknownVtbl,
    bind_to_handler: *const c_void,
    get_parent: *const c_void,
    get_display_name: unsafe extern "system" fn(*mut IShellItem, u32, *mut *mut u16) -> HResult,
    get_attributes: *const c_void,
    compare: *const c_void,
}

#[repr(C)]
struct IShellItem {
    vtbl: *const IShellItemVtbl,
}

#[repr(C)]
struct IShellItemArrayVtbl {
    base: IUnknownVtbl,
    bind_to_handler: *const c_void,
    get_property_store: *const c_void,
    get_property_description_list: *const c_void,
    get_attributes: *const c_void,
    get_count: unsafe extern "system" fn(*mut IShellItemArray, *mut u32) -> HResult,
    get_item_at: unsafe extern "system" fn(*mut IShellItemArray, u32, *mut *mut IShellItem) -> HResult,
    enum_items: *const c_void,
}

#[repr(C)]
struct IShellItemArray {
    vtbl: *const IShellItemArrayVtbl,
}

#[repr(C)]
struct IFileDialogVtbl {
    base: IUnknownVtbl,
    // IModalWindow
    show: unsafe extern "system" fn(*mut IFileDialog, HWND) -> HResult,
    // IFileDialog
    set_file_types: unsafe extern "system" fn(*mut IFileDialog, u32, *const ComDlgFilterSpec) -> HResult,
    set_file_type_index: unsafe extern "system" fn(*mut IFileDialog, u32) -> HResult,
    get_file_type_index: *const c_void,
    advise: *const c_void,
    unadvise: *const c_void,
    set_options: unsafe extern "system" fn(*mut IFileDialog, u32) -> HResult,
    get_options: *const c_void,
    set_default_folder: *const c_void,
    set_folder: unsafe extern "system" fn(*mut IFileDialog, *mut IShellItem) -> HResult,
    get_folder: *const c_void,
    get_current_selection: *const c_void,
    set_file_name: unsafe extern "system" fn(*mut IFileDialog, *const u16) -> HResult,
    get_file_name: *const c_void,
    set_title: unsafe extern "system" fn(*mut IFileDialog, *const u16) -> HResult,
    set_ok_button_label: *const c_void,
    set_file_name_label: *const c_void,
    get_result: unsafe extern "system" fn(*mut IFileDialog, *mut *mut IShellItem) -> HResult,
    add_place: *const c_void,
    set_default_extension: unsafe extern "system" fn(*mut IFileDialog, *const u16) -> HResult,
    close: *const c_void,
    set_client_guid: *const c_void,
    clear_client_data: *const c_void,
    set_filter: *const c_void,
}

#[repr(C)]
struct IFileDialog {
    vtbl: *const IFileDialogVtbl,
}

#[repr(C)]
struct IFileOpenDialogVtbl {
    base: IFileDialogVtbl,
    get_results: unsafe extern "system" fn(*mut IFileOpenDialog, *mut *mut IShellItemArray) -> HResult,
    get_selected_items: *const c_void,
}

#[repr(C)]
struct IFileOpenDialog {
    vtbl: *const IFileOpenDialogVtbl,
}

#[link(name = "shell32")]
extern "system" {
    fn SHCreateItemFromParsingName(
        psz_path: *const u16,
        pbc: *mut c_void,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> HResult;
}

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
    open_files_in(title, filters, multi, None)
}

pub fn open_files_in(
    title: &str, filters: &[(&str, &str)], multi: bool, directory: Option<&Path>,
) -> Vec<PathBuf> {
    common_open_dialog(title, filters, multi, false, directory)
        .unwrap_or_else(|_| legacy_open_files(title, filters, multi, directory))
}

fn legacy_open_files(
    title: &str, filters: &[(&str, &str)], multi: bool, directory: Option<&Path>,
) -> Vec<PathBuf> {
    let filter = build_filter(filters);
    let title = wide(title);
    let directory = directory.map(|path| path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>());
    let mut buffer = vec![0u16; if multi { 65536 } else { 4096 }];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    // Keep the native chooser modal to the window that opened it.
    ofn.hwndOwner = unsafe { GetActiveWindow() };
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrInitialDir = directory.as_ref().map_or(std::ptr::null(), |path| path.as_ptr());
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
    save_file_in(title, default_name, default_ext, filters, None)
}

pub fn save_file_in(
    title: &str,
    default_name: &str,
    default_ext: &str,
    filters: &[(&str, &str)],
    directory: Option<&Path>,
) -> Option<PathBuf> {
    let suggestion = directory.map_or_else(|| PathBuf::from(default_name), |path| path.join(default_name));
    save_file_at(title, &suggestion, default_ext, filters)
}

pub fn save_file_at(
    title: &str, suggestion: &Path, default_ext: &str, filters: &[(&str, &str)],
) -> Option<PathBuf> {
    match common_save_dialog(title, suggestion, default_ext, filters) {
        Ok(path) => path,
        Err(_) => legacy_save_dialog(title, suggestion, default_ext, filters),
    }
}

struct ComApartment;

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: This guard is created on the UI thread after successful CoInitializeEx.
        unsafe { CoUninitialize() };
    }
}

struct ShellInterface<T>(*mut T);

impl<T> Drop for ShellInterface<T> {
    fn drop(&mut self) {
        // SAFETY: Each stored pointer owns one reference to a COM interface starting with IUnknownVtbl.
        unsafe {
            let vtbl = *(self.0 as *const *const IUnknownVtbl);
            ((*vtbl).release)(self.0.cast());
        }
    }
}

fn check_hresult(status: HResult) -> Result<(), HResult> {
    if status >= 0 { Ok(()) } else { Err(status) }
}

fn common_open_dialog(
    title: &str, filters: &[(&str, &str)], multi: bool, folder: bool, directory: Option<&Path>,
) -> Result<Vec<PathBuf>, HResult> {
    let options = FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR | FOS_PATHMUSTEXIST
        | if folder { FOS_PICKFOLDERS } else { FOS_FILEMUSTEXIST }
        | if multi { FOS_ALLOWMULTISELECT } else { 0 };
    // SAFETY: COM and all interface references stay on the UI thread until Show returns.
    unsafe {
        check_hresult(CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED as u32))?;
        let _apartment = ComApartment;
        let mut dialog: *mut IFileOpenDialog = ptr::null_mut();
        check_hresult(CoCreateInstance(&CLSID_FILE_OPEN_DIALOG, ptr::null_mut(), CLSCTX_INPROC_SERVER,
            &IID_IFILE_OPEN_DIALOG, (&mut dialog as *mut *mut IFileOpenDialog).cast()))?;
        let owned = ShellInterface(dialog);
        let base = owned.0.cast::<IFileDialog>();
        configure_picker(base, title, filters, directory, options)?;
        if !show_picker(base)? { return Ok(Vec::new()); }
        if !multi {
            let mut item: *mut IShellItem = ptr::null_mut();
            check_hresult(((*(*base).vtbl).get_result)(base, &mut item))?;
            let item = ShellInterface(item);
            return shell_item_path(item.0).map(|path| vec![path]);
        }
        let mut results: *mut IShellItemArray = ptr::null_mut();
        check_hresult(((*(*owned.0).vtbl).get_results)(owned.0, &mut results))?;
        let results = ShellInterface(results);
        let mut count = 0;
        check_hresult(((*(*results.0).vtbl).get_count)(results.0, &mut count))?;
        (0..count).map(|index| {
            let mut item: *mut IShellItem = ptr::null_mut();
            check_hresult(((*(*results.0).vtbl).get_item_at)(results.0, index, &mut item))?;
            let item = ShellInterface(item);
            shell_item_path(item.0)
        }).collect()
    }
}

// The caller holds a live COM dialog interface in an initialized apartment.
unsafe fn configure_picker(
    dialog: *mut IFileDialog, title: &str, filters: &[(&str, &str)], directory: Option<&Path>, options: u32,
) -> Result<(), HResult> {
    let vtbl = &*(*dialog).vtbl;
    check_hresult((vtbl.set_options)(dialog, options))?;
    check_hresult((vtbl.set_title)(dialog, wide(title).as_ptr()))?;
    if !filters.is_empty() {
        let text: Vec<_> = filters.iter().map(|(label, pattern)| (wide(label), wide(pattern))).collect();
        let specs: Vec<_> = text.iter().map(|(label, pattern)| ComDlgFilterSpec {
            psz_name: label.as_ptr(), psz_spec: pattern.as_ptr(),
        }).collect();
        check_hresult((vtbl.set_file_types)(dialog, specs.len() as u32, specs.as_ptr()))?;
        check_hresult((vtbl.set_file_type_index)(dialog, 1))?;
    }
    if let Some(directory) = directory.filter(|path| !path.as_os_str().is_empty()) {
        let absolute = std::env::current_dir().map_or_else(|_| directory.to_owned(), |cwd| cwd.join(directory));
        let directory: Vec<u16> = absolute.as_os_str().encode_wide().chain(Some(0)).collect();
        let mut folder: *mut IShellItem = ptr::null_mut();
        if SHCreateItemFromParsingName(directory.as_ptr(), ptr::null_mut(), &IID_ISHELL_ITEM,
            (&mut folder as *mut *mut IShellItem).cast()) >= 0
        {
            let folder = ShellInterface(folder);
            check_hresult((vtbl.set_folder)(dialog, folder.0))?;
        }
    }
    Ok(())
}

unsafe fn show_picker(dialog: *mut IFileDialog) -> Result<bool, HResult> {
    let status = ((*(*dialog).vtbl).show)(dialog, GetActiveWindow());
    if status == hresult_from_win32(ERROR_CANCELLED) { return Ok(false); }
    check_hresult(status).map(|()| true)
}

unsafe fn shell_item_path(item: *mut IShellItem) -> Result<PathBuf, HResult> {
    let mut text = ptr::null_mut();
    check_hresult(((*(*item).vtbl).get_display_name)(item, SIGDN_FILESYSPATH, &mut text))?;
    let len = (0..).take_while(|&index| *text.add(index) != 0).count();
    let path = OsString::from_wide(std::slice::from_raw_parts(text, len));
    CoTaskMemFree(text.cast());
    Ok(PathBuf::from(path))
}

fn common_save_dialog(
    title: &str, suggestion: &Path, default_ext: &str, filters: &[(&str, &str)],
) -> Result<Option<PathBuf>, HResult> {
    let extension = wide(default_ext);
    let filename: Vec<u16> = suggestion.file_name().unwrap_or(suggestion.as_os_str())
        .encode_wide().chain(Some(0)).collect();

    // SAFETY: COM is used on the calling UI thread. Successful out parameters own a
    // reference, and all UTF-16 strings and filter arrays live through Show.
    unsafe {
        check_hresult(CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED as u32))?;
        let _apartment = ComApartment;
        let mut dialog: *mut IFileDialog = ptr::null_mut();
        check_hresult(CoCreateInstance(&CLSID_FILE_SAVE_DIALOG, ptr::null_mut(), CLSCTX_INPROC_SERVER,
            &IID_IFILE_DIALOG, (&mut dialog as *mut *mut IFileDialog).cast()))?;
        let dialog = ShellInterface(dialog);
        let ptr = dialog.0;
        let vtbl = &*(*ptr).vtbl;
        configure_picker(ptr, title, filters, suggestion.parent(), FOS_FORCEFILESYSTEM
            | FOS_NOCHANGEDIR | FOS_OVERWRITEPROMPT | FOS_PATHMUSTEXIST)?;
        check_hresult((vtbl.set_default_extension)(ptr, extension.as_ptr()))?;
        check_hresult((vtbl.set_file_name)(ptr, filename.as_ptr()))?;
        if !show_picker(ptr)? { return Ok(None); }
        let mut item: *mut IShellItem = ptr::null_mut();
        check_hresult((vtbl.get_result)(ptr, &mut item))?;
        let item = ShellInterface(item);
        shell_item_path(item.0).map(Some)
    }
}

fn legacy_save_dialog(
    title: &str, suggestion: &Path, default_ext: &str, filters: &[(&str, &str)],
) -> Option<PathBuf> {
    let directory = suggestion.parent().filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>());
    let filter = build_filter(filters);
    let title = wide(title);
    let ext = wide(default_ext);
    let mut buffer = vec![0u16; 4096];
    let init: Vec<u16> = suggestion.as_os_str().encode_wide().collect();
    let copy_len = init.len().min(buffer.len() - 1);
    buffer[..copy_len].copy_from_slice(&init[..copy_len]);

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = unsafe { GetActiveWindow() };
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.lpstrDefExt = ext.as_ptr();
    ofn.lpstrInitialDir = directory.as_ref().map_or(std::ptr::null(), |path| path.as_ptr());
    ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_HIDEREADONLY | OFN_NOCHANGEDIR;
    let ok = unsafe { GetSaveFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        None
    } else {
        Some(PathBuf::from(OsString::from_wide(&buffer[..len])))
    }
}

pub fn pick_folder(title: &str) -> Option<PathBuf> {
    pick_folder_in(title, None)
}

pub fn pick_folder_in(title: &str, directory: Option<&Path>) -> Option<PathBuf> {
    common_open_dialog(title, &[], false, true, directory)
        .map(|paths| paths.into_iter().next()).unwrap_or_else(|_| legacy_pick_folder(title))
}

fn legacy_pick_folder(title: &str) -> Option<PathBuf> {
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

pub const SAVE_TEST_SESSION_FILTERS: &[(&str, &str)] = &[
    ("VNA Files (*.vna)", "*.vna"),
    ("JSON Session (*.json)", "*.json"),
];

pub const OPEN_TEST_SESSION_FILTERS: &[(&str, &str)] = &[
    ("VNA Files (*.vna)", "*.vna"),
    ("MAT Files (*.mat)", "*.mat"),
    ("JSON Session (*.json)", "*.json"),
    ("其他支持数据", DATA_FILTERS[0].1),
    ("所有文件 (*.*)", "*.*"),
];

pub const REPLAY_FILTERS: &[(&str, &str)] = &[
    ("采集数据 (*.vna *.mat *.par *.sts *.json *.bin *.dat *.zip)",
        "*.vna;*.mat;*.par;*.sts;*.json;*.bin;*.dat;*.zip"),
    ("其他回放数据", "*.gz;*.h5;*.hdf5;*.npz;*.csv;*.txt;*.sdm;*.xlsx;*.xls;*.xlsb;*.ods;*.rpt;*.para"),
    ("所有文件 (*.*)", "*.*"),
];

pub const EXPORT_TEST_MEASUREMENT_FILTERS: &[(&str, &str)] = &[
    ("JSON Session (*.json)", "*.json"),
    ("NPZ Data (*.npz)", "*.npz"),
    ("CSV Time Data (*.csv)", "*.csv"),
    ("HDF5 Data (*.h5)", "*.h5"),
    ("MATLAB 快照 (*.mat)", "*.mat"),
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
