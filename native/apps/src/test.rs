#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if let Some(path) = args
        .iter()
        .find_map(|a| a.to_str()?.strip_prefix("--export-sample="))
    {
        let result = vna_acquisition::simulated_frame(0, vna_acquisition::FRAME_SIZE)
            .and_then(|frame| vna_formats::save_raw_csv(std::path::Path::new(path), &frame));
        if result.is_err() {
            std::process::exit(1);
        }
        return;
    }
    if let Some(path) = args
        .iter()
        .find_map(|a| a.to_str()?.strip_prefix("--probe-drivers="))
    {
        if vna_acquisition::qualification::write_report(std::path::Path::new(path)).is_err() {
            std::process::exit(1);
        }
        return;
    }
    if args.iter().any(|a| a == "--acquisition-host") {
        if vna_acquisition::host().is_err() {
            std::process::exit(1);
        }
        return;
    }
    vna_win32::launch(vna_win32::Product::Test);
}
