use serde::Serialize;
use windows_sys::Win32::{
    Foundation::{FreeLibrary, GetLastError},
    System::{
        LibraryLoader::{GetProcAddress, LoadLibraryW},
        SystemInformation::GetSystemDirectoryW,
    },
};

#[derive(Serialize)]
pub struct DriverProbe {
    pub driver: &'static str,
    pub path: String,
    pub loaded: bool,
    pub missing_exports: Vec<String>,
    pub windows_error: Option<u32>,
    pub acquisition_verified: bool,
}

/// Only load installed x64 drivers and inspect exports. No device configuration.
pub fn driver_probes() -> Vec<DriverProbe> {
    let mut directory = vec![0u16; 32768];
    let size = unsafe { GetSystemDirectoryW(directory.as_mut_ptr(), directory.len() as u32) };
    if size == 0 || size as usize >= directory.len() {
        return vec![];
    }
    let directory = std::path::PathBuf::from(String::from_utf16_lossy(&directory[..size as usize]));
    [
        (
            "NI-DAQmx",
            "nicaiu.dll",
            &[
                "DAQmxGetSysDevNames",
                "DAQmxCreateTask",
                "DAQmxReadAnalogF64",
                "DAQmxStopTask",
                "DAQmxClearTask",
            ][..],
        ),
        (
            "libusb-win32",
            "libusb0.dll",
            &[
                "usb_init",
                "usb_open",
                "usb_close",
                "usb_bulk_read",
                "usb_cancel_async",
            ][..],
        ),
    ]
    .into_iter()
    .map(|(driver, name, symbols)| {
        let path = directory.join(name);
        let wide: Vec<_> = path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let library = unsafe { LoadLibraryW(wide.as_ptr()) };
        let windows_error = if library == 0 {
            Some(unsafe { GetLastError() })
        } else {
            None
        };
        let missing_exports = if library == 0 {
            Vec::new()
        } else {
            symbols
                .iter()
                .filter(|symbol| {
                    let mut symbol = symbol.as_bytes().to_vec();
                    symbol.push(0);
                    unsafe { GetProcAddress(library, symbol.as_ptr()).is_none() }
                })
                .map(|s| s.to_string())
                .collect()
        };
        if library != 0 {
            unsafe {
                FreeLibrary(library);
            }
        }
        DriverProbe {
            driver,
            path: path.display().to_string(),
            loaded: library != 0,
            missing_exports,
            windows_error,
            acquisition_verified: false,
        }
    })
    .collect()
}

pub fn write_report(path: &std::path::Path) -> Result<(), String> {
    let probes = driver_probes();
    if probes.len() != 2 {
        return Err("Could not resolve the Windows system driver directory".into());
    }
    let report = serde_json::json!({
        "preview_version": vna_core::PREVIEW_VERSION, "baseline": vna_core::BASELINE_VERSION,
        "architecture": std::env::consts::ARCH, "drivers": probes,
        "device_configuration_changed": false,
        "win7_real_acquisition_verified": false,
        "note": "Driver presence/exports are prerequisites only, not acquisition or OS compatibility evidence.",
    });
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).map_err(|e| e.to_string())
}
