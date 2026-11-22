pub mod runtime;
pub mod host_logs;
mod window;
mod analysis_settings;
mod acquisition_settings;
pub mod acquisition_defaults;
mod dasp_import;
mod impact_window;
mod controls;
mod dialog_layout;
mod workspace_window;
mod curve_editor;
mod curve_presentation;
pub mod plot_data;
pub mod plot_interactions;
mod plot_range;
mod log_window;
mod load_report;
mod readme_editor;
mod mimo_window;
pub mod mimo_display;
pub mod workspace_display;
pub mod workspace_export;
pub mod workspace_input;
mod workspace_input_labels;
mod mimo_transfer;
pub mod foundation;
mod recipe_import;
mod recording_window;
mod modal_window;
pub mod modal_inputs;
mod modal_settings;
mod candidate_settings;
mod modal_plot;
mod modal_quality;
mod modal_gif;
mod import_window;
pub mod image_export;
mod shape_window;
pub use shape_window::Scene as ModalShapeScene;
pub use vna_daq::{
    netdaq::{channel_controls as netdaq_channel_controls, preview_profile as preview_netdaq_profile, validate_address as validate_netdaq_address},
    usb::{read_profile as read_usb_profile, dasp::{build as build_dasp_usb_profile, save as save_dasp_usb_profile}},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Product { Test, Analysis }

#[derive(Clone)]
pub struct StartupAcquisition{
    pub session:vna_core::SessionConfig,
    pub replay:Option<std::path::PathBuf>,
}
pub struct Options {
    pub product: Product,
    pub smoke_ms: Option<u64>,
    pub startup_path: Option<std::path::PathBuf>,
    pub workspace_path: Option<std::path::PathBuf>,
    pub report: Option<std::path::PathBuf>,
    pub window_size: Option<(i32, i32)>,
    pub startup_acquisition:Option<StartupAcquisition>,
    pub startup_measurement_stdin: bool,
}

pub fn run(options: Options) -> vna_core::Result<()> { window::run(options) }
