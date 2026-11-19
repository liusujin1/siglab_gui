pub mod runtime;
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
mod plot_data;
mod plot_interactions;
mod plot_range;
mod log_window;
mod load_report;
mod readme_editor;
mod mimo_window;
mod mimo_transfer;
mod recording_window;
mod modal_window;
mod modal_settings;
mod candidate_settings;
mod modal_plot;
mod modal_quality;
mod import_window;
mod image_export;
mod shape_window;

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
}

pub fn run(options: Options) -> vna_core::Result<()> { window::run(options) }
