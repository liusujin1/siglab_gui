#[cfg(not(windows))]
compile_error!("The native interface requires Windows.");

mod plot;
mod window;

#[derive(Clone, Copy, PartialEq)]
pub enum Product {
    Test,
    Analysis,
}

impl Product {
    pub fn name(self) -> &'static str {
        match self {
            Self::Test => "PythonVNATest",
            Self::Analysis => "VIanalysis",
        }
    }
}

pub fn launch(product: Product) {
    if let Err(error) = window::run(product) {
        unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                0,
                window::wide(&error).as_ptr(),
                window::wide("原生预览启动失败").as_ptr(),
                windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
            );
        }
        std::process::exit(1);
    }
}
