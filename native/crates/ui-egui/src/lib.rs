mod acquisition_plot_split;
mod acquisition_setup;
mod acquisition_save_name;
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
mod software_backend;
mod windows_font_hinting;
#[cfg(feature = "font-demo")]
pub mod font_demo;
mod theme;
mod tray;
mod close_flow;
mod update_ui;
mod tools_view;
mod trace_data;
mod trace_file_list;
mod trace_plot_rules;
mod trace_view;
mod workbench_coherence;
mod window_title;
mod workspace_operation_view;
mod workspace_parameters;
mod workspace_target_selection;
mod curve_manager_selection;
mod workspace_slot_picker;
mod workspace_slot_selection;
mod workspace_view;

use std::sync::Arc;
use vna_core::{Error, Result};
use vna_ui::{Options, Product};

fn brand_icon(product: Product) -> egui::IconData {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    let (bg_r, bg_g, bg_b): (f32, f32, f32) = match product {
        Product::Analysis => (15.0, 107.0, 120.0),
        Product::Test => (16.0, 42.0, 50.0),
    };
    let (fg_r, fg_g, fg_b): (f32, f32, f32) = match product {
        Product::Analysis => (255.0, 255.0, 255.0),
        Product::Test => (58.0, 216.0, 230.0),
    };
    // 4x4 supersampled anti-aliasing for sharp icons across 100%-200% DPI taskbars.
    let sub = 4usize;
    let inv_samples = 1.0 / (sub * sub) as f32;
    let center = (size as f32 - 1.0) * 0.5;
    let half_box = size as f32 * 0.4375;
    let corner_r = size as f32 * 0.15625;
    let inner_box = half_box - corner_r;
    for y in 0..size {
        for x in 0..size {
            let (mut r_acc, mut g_acc, mut b_acc, mut a_acc) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
            for sy in 0..sub {
                let py = y as f32 + (sy as f32 + 0.5) / sub as f32 - 0.5;
                let dy = (py - center).abs();
                for sx in 0..sub {
                    let px = x as f32 + (sx as f32 + 0.5) / sub as f32 - 0.5;
                    let dx = (px - center).abs();
                    let inside = dx <= half_box
                        && dy <= half_box
                        && (dx - inner_box).max(0.0).hypot((dy - inner_box).max(0.0)) <= corner_r;
                    if !inside {
                        continue;
                    }
                    let t = (px - size as f32 * 0.15625) / (size as f32 * 0.6875);
                    let wave_y = if (0.0..=1.0).contains(&t) {
                        center - (t * std::f32::consts::TAU * 1.5).sin() * (1.0 - 0.55 * t) * (size as f32 * 0.25)
                    } else {
                        -1000.0
                    };
                    let on_wave = (py - wave_y).abs() <= size as f32 * 0.052;
                    if on_wave {
                        r_acc += fg_r;
                        g_acc += fg_g;
                        b_acc += fg_b;
                    } else {
                        r_acc += bg_r;
                        g_acc += bg_g;
                        b_acc += bg_b;
                    }
                    a_acc += 1.0;
                }
            }
            let idx = (y * size + x) * 4;
            if a_acc > 0.0 {
                rgba[idx] = (r_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (g_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (b_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (a_acc * inv_samples * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

fn analysis_startup_size(work: [i32; 2]) -> [f32; 2] {
    let [width, height] = work;
    [
        1560.min((width * 94 / 100).max(760)).min((width - 24).max(640)) as f32,
        920.min((height * 92 / 100).max(520)).min((height - 24).max(480)) as f32,
    ]
}

fn test_startup_size(work: [i32; 2]) -> [f32; 2] {
    let [width, height] = work;
    [
        1180.min((width * 92 / 100).max(720)).min((width - 24).max(720)) as f32,
        760.min((height * 88 / 100).max(460)).min((height - 56).max(420)) as f32,
    ]
}

fn centered_work_area_position(origin: [f32; 2], work: [i32; 2], size: [f32; 2]) -> [f32; 2] {
    let [left, top] = origin;
    let [width, height] = work;
    // Account for the Windows title bar & frame so the outer window never clips above or below the work area.
    let frame_h = 36.0_f32;
    let x = left + ((width as f32 - size[0]) * 0.5).max(4.0);
    let y = top + ((height as f32 - size[1] - frame_h) * 0.5).max(4.0);
    [x, y]
}

fn primary_work_area() -> Option<([f32; 2], [i32; 2])> {
    use windows_sys::Win32::{
        Foundation::RECT,
        Graphics::Gdi::{GetDC, GetDeviceCaps, ReleaseDC, LOGPIXELSX},
        UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWORKAREA},
    };
    // Query the primary work area in the same logical units as the viewport.
    unsafe {
        let mut bounds = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut bounds as *mut RECT).cast(), 0) == 0 {
            return None;
        }
        let dc = GetDC(0);
        let dpi = if dc == 0 { 96 } else {
            let dpi = GetDeviceCaps(dc, LOGPIXELSX as i32).max(96);
            ReleaseDC(0, dc);
            dpi
        };
        let scale = 96. / dpi as f32;
        Some((
            [bounds.left as f32 * scale, bounds.top as f32 * scale],
            [(bounds.right - bounds.left) * 96 / dpi, (bounds.bottom - bounds.top) * 96 / dpi],
        ))
    }
}

pub fn run(startup: Options) -> Result<()> {
    let entered = std::time::Instant::now();
    let title = match startup.product {
        Product::Analysis => window_title::ANALYSIS,
        Product::Test => window_title::TEST,
    };
    let analysis = startup.product == Product::Analysis;
    let work_area = primary_work_area();
    let default_size = match startup.product {
        Product::Test => work_area.map_or([1180.0, 720.0], |(_, work)| test_startup_size(work)),
        Product::Analysis => work_area.map_or([1360., 800.], |(_, work)| analysis_startup_size(work)),
    };
    let size = startup.window_size.map_or(default_size, |(width, height)| {
        [width as f32, height as f32]
    });
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(title)
        .with_icon(Arc::new(brand_icon(startup.product)))
        .with_inner_size(size)
        .with_min_inner_size(if analysis { [760., 520.] } else { [720., 400.] })
        .with_drag_and_drop(true);
    if let Some((origin, work)) = work_area {
        viewport = viewport.with_position(centered_work_area_position(origin, work, size));
    }
    if software_backend::should_use_software_renderer() {
        return software_backend::run(startup, viewport, entered);
    }
    let options = eframe::NativeOptions {
        viewport,
        centered: work_area.is_none(),
        ..Default::default()
    };
    let result = eframe::run_native(
        match startup.product {
            Product::Analysis => "VIanalysis",
            Product::Test => "VNATest",
        },
        options,
        Box::new(move |cc| Box::new(app::VnaEguiApp::new(cc, startup, entered))),
    );
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            let message = format!("egui 启动失败: {error}");
            if !software_backend::software_render_requested()
                && software_backend::is_opengl_startup_error(&message)
            {
                return software_backend::relaunch_with_software_renderer();
            }
            Err(Error::Invalid(message))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn analysis_startup_size_follows_the_reference_work_area() {
        assert_eq!(analysis_startup_size([1440, 852]), [1353., 783.]);
        assert_eq!(analysis_startup_size([1920, 1040]), [1560., 920.]);
        assert_eq!(analysis_startup_size([760, 520]), [736., 496.]);
    }

    #[test]
    fn test_startup_size_and_position_stay_inside_desktop_work_area() {
        for work in [[1920, 1040], [1536, 824], [1280, 680], [960, 600]] {
            let size = test_startup_size(work);
            let pos = centered_work_area_position([0.0, 0.0], work, size);
            assert!(size[0] <= work[0] as f32 - 20.0, "width overflow for {work:?}: {size:?}");
            assert!(size[1] + 36.0 <= work[1] as f32, "height+caption overflow for {work:?}: {size:?}");
            assert!(pos[0] >= 4.0 && pos[1] >= 4.0, "negative/clipped origin for {work:?}: {pos:?}");
            assert!(pos[0] + size[0] <= work[0] as f32, "right overflow for {work:?}: pos={pos:?} size={size:?}");
            assert!(pos[1] + size[1] + 36.0 <= work[1] as f32, "bottom overflow for {work:?}: pos={pos:?} size={size:?}");
        }
    }

    #[test]
    fn brand_icon_has_expected_dimensions() {
        let icon = brand_icon(Product::Analysis);
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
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
