mod acquisition_plot_split;
mod acquisition_setup;
mod acquisition_view;
mod channel_hardware;
mod analysis_main_controls;
mod analysis_data_manager;
#[path = "modal_result_selection.rs"]
mod table_selection;
mod analysis_series;
mod batch_targets;
mod channel_range;
mod analysis_view;
mod app;
mod curve_edit_history;
mod dialogs;
mod device_choice;
mod device_dialog;
mod foundation_channels;
mod foundation_view;
mod host_log_selection;
mod host_frequency;
mod host_frequency_columns;
mod log_subplot;
mod mimo_view;
mod modal_view;
mod modal_table_input;
mod modal_line_table;
mod plot;
mod theme;
mod tray;
mod close_flow;
mod tools_view;
mod trace_data;
mod trace_plot_rules;
mod trace_view;
mod workbench_coherence;
mod window_title;
mod workspace_operation_view;
mod workspace_parameters;
mod workspace_target_selection;
mod workspace_slot_picker;
mod workspace_slot_selection;
mod workspace_view;

use std::sync::Arc;
use vna_core::{Error, Result};
use vna_ui::{Options, Product};

fn brand_icon(product: Product) -> egui::IconData {
    let size = 32usize;
    let mut rgba = vec![0u8; size * size * 4];
    let (bg_r, bg_g, bg_b) = match product {
        Product::Analysis => (0x0F, 0x6B, 0x78),
        Product::Test => (0x10, 0x2A, 0x32),
    };
    let (fg_r, fg_g, fg_b) = match product {
        Product::Analysis => (0xFF, 0xFF, 0xFF),
        Product::Test => (0x3A, 0xD8, 0xE6),
    };
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 - 15.5).abs();
            let dy = (y as f32 - 15.5).abs();
            let inside = dx <= 14.0 && dy <= 14.0 && ((dx - 9.0).max(0.0).hypot((dy - 9.0).max(0.0)) <= 5.0);
            if !inside {
                continue;
            }
            let t = (x as f32 - 5.0) / 22.0;
            let wave_y = if (0.0..=1.0).contains(&t) {
                16.0 - (t * std::f32::consts::TAU * 1.5).sin() * (1.0 - 0.55 * t) * 8.0
            } else {
                -100.0
            };
            let on_wave = (y as f32 - wave_y).abs() <= 1.65;
            let idx = (y * size + x) * 4;
            if on_wave {
                rgba[idx] = fg_r;
                rgba[idx + 1] = fg_g;
                rgba[idx + 2] = fg_b;
                rgba[idx + 3] = 255;
            } else {
                rgba[idx] = bg_r;
                rgba[idx + 1] = bg_g;
                rgba[idx + 2] = bg_b;
                rgba[idx + 3] = 255;
            }
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

pub fn run(startup: Options) -> Result<()> {
    let entered = std::time::Instant::now();
    let title = match startup.product {
        Product::Analysis => window_title::ANALYSIS,
        Product::Test => window_title::TEST,
    };
    let size = startup.window_size.map_or([1380.0, 840.0], |(width, height)| {
        [width as f32, height as f32]
    });
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title(title)
            .with_icon(Arc::new(brand_icon(startup.product)))
            .with_inner_size(size)
            .with_min_inner_size([720.0, 400.0])
            .with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native(
        match startup.product {
            Product::Analysis => "VIanalysis",
            Product::Test => "PythonVNATest",
        },
        options,
        Box::new(move |cc| Box::new(app::VnaEguiApp::new(cc, startup, entered))),
    )
    .map_err(|e| Error::Invalid(format!("egui 启动失败: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_icon_has_expected_dimensions() {
        let icon = brand_icon(Product::Analysis);
        assert_eq!(icon.width, 32);
        assert_eq!(icon.height, 32);
        assert_eq!(icon.rgba.len(), 32 * 32 * 4);
    }

    #[test]
    fn demo_modal_plate_projects_cleanly() {
        let mut state = modal_view::ModalViewState::default();
        state.load_demo_plate();
        let shape = state.preview_shape.as_ref().expect("demo shape");
        assert_eq!(shape.points.len(), 15);
        let pos = shape.positions(0.5, 0.25).unwrap();
        let proj = state.camera.project(&pos, 600.0, 400.0).unwrap();
        assert!(proj.iter().all(Option::is_some));
    }

    #[test]
    fn decimation_preserves_spike_extremes() {
        let n = 20_000;
        let x: Vec<f64> = (0..n).map(|i| i as f64 / 1000.0).collect();
        let mut y = vec![0.0; n];
        y[7777] = 123.45;
        y[14321] = -98.76;
        let dec = plot::decimate_preserve_peaks(&x, &y, false, false, 1000);
        assert!(dec.len() <= 1002);
        let max_y = dec.iter().map(|p| p[1]).fold(f64::NEG_INFINITY, f64::max);
        let min_y = dec.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
        assert!((max_y - 123.45).abs() < 1e-12);
        assert!((min_y + 98.76).abs() < 1e-12);
    }
}
