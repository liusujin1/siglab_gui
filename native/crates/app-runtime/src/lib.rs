use std::path::PathBuf;
use vna_core::{Error, Result};
use vna_ui::{Options, Product, StartupAcquisition};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|v| v == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .or_else(|| {
            args.iter()
                .find_map(|v| v.strip_prefix(&format!("{name}=")).map(String::from))
        })
}

fn execute(product: Product) -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--daq-host") {
        return vna_daq::host::run();
    }
    let window_size = arg(&args, "--size")
        .map(|value| -> Result<(i32, i32)> {
            let (width, height) = value
                .split_once('x')
                .ok_or_else(|| Error::Invalid("--size expects WIDTHxHEIGHT".into()))?;
            let width: i32 = width
                .parse()
                .map_err(|_| Error::Invalid("Invalid window width".into()))?;
            let height: i32 = height
                .parse()
                .map_err(|_| Error::Invalid("Invalid window height".into()))?;
            if !(960..=7680).contains(&width) || !(600..=4320).contains(&height) {
                return Err(Error::Invalid(
                    "Window size must be between 960x600 and 7680x4320".into(),
                ));
            }
            Ok((width, height))
        })
        .transpose()?;
    let startup_measurement_stdin = args.iter().any(|arg| arg == "--measurement-stdin");
    if startup_measurement_stdin && product != Product::Analysis {
        return Err(Error::Invalid(
            "Only VIanalysis accepts a transferred measurement".into(),
        ));
    }
    if ["--open", "--workspace", "--offline-session"]
        .iter()
        .filter(|name| arg(&args, name).is_some())
        .count()
        + usize::from(startup_measurement_stdin)
        > 1
    {
        return Err(Error::Invalid(
            "Choose one startup data, workspace or offline acquisition session".into(),
        ));
    }
    if arg(&args, "--replay-file").is_some() && arg(&args, "--offline-session").is_none() {
        return Err(Error::Invalid(
            "--replay-file requires --offline-session".into(),
        ));
    }
    let startup_acquisition = arg(&args, "--offline-session")
        .map(|path| -> Result<_> {
            if product != Product::Test {
                return Err(Error::Invalid(
                    "Offline acquisition startup is available in VNATest".into(),
                ));
            }
            Ok(StartupAcquisition {
                session: vna_formats::session::read_session(PathBuf::from(path).as_path())?,
                replay: arg(&args, "--replay-file").map(PathBuf::from),
            })
        })
        .transpose()?;
    let startup_path = arg(&args, "--open")
        .map(PathBuf::from)
        .or_else(|| match args.as_slice() {
            [path] if !path.starts_with('-') => Some(PathBuf::from(path)),
            _ => None,
        });
    vna_ui_egui::run(Options {
        product,
        smoke_ms: arg(&args, "--smoke-ms").and_then(|v| v.parse().ok()),
        window_size,
        startup_acquisition,
        startup_measurement_stdin,
        startup_path,
        workspace_path: arg(&args, "--workspace").map(PathBuf::from),
        report: arg(&args, "--report").map(PathBuf::from),
    })
}

/// Shared C ABI entry point invoked by the lightweight `VNATest.exe` (0) and `VIanalysis.exe` (1) launchers.
#[no_mangle]
pub extern "C" fn vna_app_main(product_code: u32) -> i32 {
    let product = match product_code {
        1 => Product::Analysis,
        _ => Product::Test,
    };
    match execute(product) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{error}");
            if !std::env::args().any(|a| a == "--daq-host" || a == "--no-dialog") {
                unsafe {
                    let message: Vec<u16> = error.to_string().encode_utf16().chain(Some(0)).collect();
                    let title: Vec<u16> = "VNA".encode_utf16().chain(Some(0)).collect();
                    windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                        0,
                        message.as_ptr(),
                        title.as_ptr(),
                        windows_sys::Win32::UI::WindowsAndMessaging::MB_ICONERROR,
                    );
                }
            }
            1
        }
    }
}
