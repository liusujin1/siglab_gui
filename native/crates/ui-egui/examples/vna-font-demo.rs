#![windows_subsystem = "windows"]

fn main() {
    if let Err(error) = vna_ui_egui::font_demo::run() {
        use windows_sys::{
            w,
            Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR},
        };

        let message: Vec<u16> = error.to_string().encode_utf16().chain([0]).collect();
        unsafe { MessageBoxW(0, message.as_ptr(), w!("VNA 字体对照"), MB_ICONERROR) };
        std::process::exit(1);
    }
}
