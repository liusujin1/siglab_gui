use egui::{Context, Rect};
use vna_core::{Error, Result};
use vna_ui::image_export::Bitmap;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Copy(isize),
    Save,
}

impl Action {
    pub(super) fn copy() -> Self {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
        // SAFETY: The clipboard owner is the active HWND on this UI thread.
        // It is only used for clipboard ownership, never to select rendered pixels.
        Self::Copy(unsafe { GetActiveWindow() })
    }
}

pub(super) fn compute_export_scale(logical_size: egui::Vec2) -> f32 {
    let w = logical_size.x.max(1.0);
    let h = logical_size.y.max(1.0);
    let desired = (2200.0 / w).max(1200.0 / h).clamp(3.0, 4.0);
    let max_pixels = 12_000_000.0_f32;
    let max_scale = (max_pixels / (w * h)).sqrt();
    desired.min(max_scale).max(1.0)
}

pub(super) fn render_high_res(
    logical_size: egui::Vec2,
    dark: bool,
    mut draw: impl FnMut(&mut egui::Ui),
) -> Result<([i32; 2], Vec<u8>)> {
    let w = logical_size.x.round().max(64.0);
    let h = logical_size.y.round().max(64.0);
    let scale = compute_export_scale(egui::vec2(w, h));
    let px_w = (w * scale).round().max(1.0) as usize;
    let px_h = (h * scale).round().max(1.0) as usize;
    if px_w.checked_mul(px_h).map_or(true, |n| n == 0 || n > 16_777_216) {
        return Err(Error::Invalid("高清图像导出尺寸无效或过大".into()));
    }

    let off_ctx = Context::default();
    crate::theme::install_cjk_fonts(&off_ctx);
    crate::theme::apply_theme(&off_ctx, dark);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));

    let mut textures = crate::software_backend::SoftwareTextures::default();
    let mut canvas = crate::software_backend::SoftwareCanvas::default();
    canvas.resize(px_w, px_h);

    let bg = crate::theme::Palette::of(dark).plot_bg;
    let mut last_shapes = Vec::new();
    // Run 2 frames so egui_plot settles axis ticks, legend layout, and auto-sizing cleanly.
    for pass in 0..2 {
        let mut raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        if let Some(vp) = raw.viewports.get_mut(&egui::ViewportId::ROOT) {
            vp.native_pixels_per_point = Some(scale);
        }
        let full = off_ctx.run(raw, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(bg))
                .show(ctx, |ui| {
                    draw(ui);
                });
        });
        textures.apply_set(&full.textures_delta.set);
        if pass == 1 {
            last_shapes = full.shapes;
        }
        textures.apply_free(&full.textures_delta.free);
    }

    canvas.clear(bg);
    let primitives = off_ctx.tessellate(last_shapes, scale);
    canvas.paint(&primitives, &textures, scale);

    let mut bgra = Vec::with_capacity(px_w * px_h * 4);
    for &px in &canvas.pixels {
        let b = (px & 0xFF) as u8;
        let g = ((px >> 8) & 0xFF) as u8;
        let r = ((px >> 16) & 0xFF) as u8;
        bgra.extend_from_slice(&[b, g, r, 255]);
    }
    Ok(([px_w as i32, px_h as i32], bgra))
}

pub(super) fn finish_high_res(
    action: Action,
    logical_size: egui::Vec2,
    dark: bool,
    draw: impl FnMut(&mut egui::Ui),
    status: &mut Option<String>,
) {
    match render_high_res(logical_size, dark, draw).and_then(|(size, bgra)| finish(action, size, bgra)) {
        Ok(Some(message)) => *status = Some(message),
        Ok(None) => (),
        Err(error) => *status = Some(format!("图像操作失败：{error}")),
    }
}

fn finish(action: Action, [width, height]: [i32; 2], bgra: Vec<u8>) -> Result<Option<String>> {
    let image = Bitmap::from_bgra(width, height, bgra)?;
    match action {
        Action::Copy(owner) => {
            image.copy_to_clipboard(owner)?;
            Ok(Some("已复制图像到剪贴板".into()))
        }
        Action::Save => {
            let path = crate::dialogs::save_file("导出图像", "plot.bmp", "bmp", &[("BMP (*.bmp)", "*.bmp")]);
            let Some(path) = path else { return Ok(None) };
            image.save(&path)?;
            Ok(Some(format!("已导出图像 {}", path.display())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_high_res_produces_crisp_hidpi_bitmap() {
        let ([w, h], bgra) = render_high_res(egui::vec2(600.0, 300.0), false, |ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(600.0, 300.0), egui::Sense::hover());
            ui.painter().line_segment(
                [rect.left_bottom(), rect.right_top()],
                egui::Stroke::new(2.0, egui::Color32::from_rgb(0, 87, 217)),
            );
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "FRF 幅值 (dB)",
                egui::FontId::proportional(14.0),
                egui::Color32::BLACK,
            );
        })
        .expect("high-res render should succeed");
        assert!(w >= 1800 && h >= 900, "expected crisp >=3x HiDPI image, got {w}x{h}");
        assert_eq!(bgra.len(), (w as usize) * (h as usize) * 4);
        assert!(bgra.chunks_exact(4).any(|px| px[0] > 180 && px[2] < 40), "curve pixels missing");
    }
}
