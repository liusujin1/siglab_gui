#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

fn main() {
    vna_win32::launch(vna_win32::Product::Analysis);
}
