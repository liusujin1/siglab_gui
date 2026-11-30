use std::{
    ffi::c_void,
    os::windows::ffi::OsStrExt,
    path::PathBuf,
};

type HModule = isize;
type EntryFn = extern "C" fn(u32) -> i32;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> HModule;
    fn GetProcAddress(module: HModule, name: *const u8) -> *const c_void;
    fn GetLastError() -> u32;
}

#[link(name = "user32")]
extern "system" {
    fn MessageBoxW(hwnd: isize, text: *const u16, caption: *const u16, utype: u32) -> i32;
}

const MB_ICONERROR: u32 = 0x0000_0010;

fn wide_os(path: &std::ffi::OsStr) -> Vec<u16> {
    path.encode_wide().chain(Some(0)).collect()
}

fn wide_str(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn report_error(message: &str) -> ! {
    eprintln!("{message}");
    if !std::env::args().any(|a| a == "--daq-host" || a == "--no-dialog") {
        let text = wide_str(message);
        let title = wide_str("VNA");
        unsafe {
            MessageBoxW(0, text.as_ptr(), title.as_ptr(), MB_ICONERROR);
        }
    }
    std::process::exit(1);
}

fn load_runtime() -> HModule {
    let mut candidates: Vec<PathBuf> = Vec::with_capacity(4);
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("vna_app.dll"));
            candidates.push(dir.join("deps").join("vna_app.dll"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("vna_app.dll"));
            }
        }
    }
    for path in &candidates {
        if path.is_file() {
            let wide = wide_os(path.as_os_str());
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if module != 0 {
                return module;
            }
        }
    }
    let fallback = wide_str("vna_app.dll");
    let module = unsafe { LoadLibraryW(fallback.as_ptr()) };
    if module != 0 {
        return module;
    }
    let err = unsafe { GetLastError() };
    report_error(&format!(
        "无法加载核心运行库 vna_app.dll（Win32 错误码 {err}）。请确认 vna_app.dll 与程序位于同一目录。"
    ));
}

pub fn run(product_code: u32) -> ! {
    let module = load_runtime();
    let symbol = unsafe { GetProcAddress(module, b"vna_app_main\0".as_ptr()) };
    if symbol.is_null() {
        report_error("vna_app.dll 缺少入口符号 vna_app_main，请重新安装程序。");
    }
    let entry: EntryFn = unsafe { std::mem::transmute(symbol) };
    let code = entry(product_code);
    std::process::exit(code);
}
