#![cfg_attr(not(test), windows_subsystem = "windows")]

mod dsp;
mod ui;

use std::path::PathBuf;
use std::time::Instant;

fn main() {
    let entered = Instant::now();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let auto_close_ms = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--smoke-ms="))
        .and_then(|value| value.parse::<u64>().ok());
    let report = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--report="))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join("RustVNADemo")
                .join(format!("demo-{}.txt", std::process::id()))
        });
    if let Err(error) = ui::run(entered, report, auto_close_ms) {
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                0,
                ui::wide(&error).as_ptr(),
                ui::wide("Rust VNA Demo - startup error").as_ptr(),
                windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }
}
