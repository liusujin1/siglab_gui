pub mod runtime;
pub mod host_logs;
#[cfg(feature = "legacy-win32-ui")]
mod window;
#[cfg(feature = "legacy-win32-ui")]
mod analysis_settings;
#[cfg(feature = "legacy-win32-ui")]
mod acquisition_settings;
pub mod acquisition_defaults;
#[cfg(feature = "legacy-win32-ui")]
mod dasp_import;
#[cfg(feature = "legacy-win32-ui")]
mod impact_window;
mod controls;
#[cfg(feature = "legacy-win32-ui")]
mod dialog_layout;
#[cfg(feature = "legacy-win32-ui")]
mod workspace_window;
#[cfg(feature = "legacy-win32-ui")]
mod curve_editor;
#[cfg(feature = "legacy-win32-ui")]
mod curve_presentation;
pub mod plot_data;
pub mod plot_interactions;
#[cfg(feature = "legacy-win32-ui")]
mod plot_range;
#[cfg(feature = "legacy-win32-ui")]
mod log_window;
#[cfg(feature = "legacy-win32-ui")]
mod load_report;
#[cfg(feature = "legacy-win32-ui")]
mod readme_editor;
#[cfg(feature = "legacy-win32-ui")]
mod mimo_window;
pub mod mimo_display;
pub mod workspace_display;
pub mod workspace_export;
pub mod workspace_input;
mod workspace_input_labels;
#[cfg(feature = "legacy-win32-ui")]
mod mimo_transfer;
pub mod foundation;
mod recipe_import;
#[cfg(feature = "legacy-win32-ui")]
mod recording_window;
#[cfg(feature = "legacy-win32-ui")]
mod modal_window;
pub mod modal_inputs;
#[cfg(feature = "legacy-win32-ui")]
mod modal_settings;
#[cfg(feature = "legacy-win32-ui")]
mod candidate_settings;
#[cfg(feature = "legacy-win32-ui")]
mod modal_plot;
#[cfg(feature = "legacy-win32-ui")]
mod modal_quality;
mod modal_gif;
#[cfg(feature = "legacy-win32-ui")]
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

#[cfg(feature = "legacy-win32-ui")]
pub fn run(options: Options) -> vna_core::Result<()> { window::run(options) }
