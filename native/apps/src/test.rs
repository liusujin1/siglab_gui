#![windows_subsystem = "windows"]
#![allow(non_snake_case)]
mod common;
fn main() { common::main(vna_ui::Product::Test, vna_ui_egui::run); }
