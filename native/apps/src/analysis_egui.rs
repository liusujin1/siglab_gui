#![windows_subsystem = "windows"]
#![allow(non_snake_case)]
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--daq-host") {
        if let Err(err) = vna_daq::host::run() {
            eprintln!("{err}");
            std::process::exit(1);
        }
        return;
    }
    let paths: Vec<PathBuf> = args
        .into_iter()
        .filter(|a| !a.starts_with('-'))
        .map(PathBuf::from)
        .collect();
    if let Err(err) = vna_ui_egui::run(vna_ui::Product::Analysis, paths) {
        eprintln!("{err}");
        std::process::exit(1);
    }
}
