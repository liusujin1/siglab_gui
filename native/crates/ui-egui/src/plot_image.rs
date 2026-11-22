use std::time::{Duration, Instant};

use egui::{ColorImage, Context, Event, Rect, ViewportCommand};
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

#[derive(Clone, Copy)]
pub(super) enum Request {
    Queued(Action),
    Waiting(Action, Instant),
}

pub(super) fn poll(
    ctx: &Context,
    pending: &mut Option<Request>,
    painted_plot: Option<(Rect, f32)>,
    status: &mut Option<String>,
) {
    let Some(request) = pending.take() else { return };
    let action = match request {
        Request::Queued(action) => {
            ctx.send_viewport_cmd(ViewportCommand::Screenshot);
            ctx.request_repaint_after(Duration::from_millis(25));
            *pending = Some(Request::Waiting(action, Instant::now()));
            return;
        }
        Request::Waiting(action, requested_at) => {
            let viewport = ctx.viewport_id();
            let image = ctx.input(|input| input.events.iter().find_map(|event| match event {
                Event::Screenshot { viewport_id, image } if *viewport_id == viewport => Some(image.clone()),
                _ => None,
            }));
            if let Some((image, (area, scale))) = image.zip(painted_plot) {
                let result = crop(&image, area, scale)
                    .and_then(|(size, bgra)| finish(action, size, bgra));
                match result {
                    Ok(Some(message)) => *status = Some(message),
                    Ok(None) => (),
                    Err(error) => *status = Some(format!("图像操作失败：{error}")),
                }
                return;
            }
            if requested_at.elapsed() < Duration::from_secs(2) {
                ctx.request_repaint_after(Duration::from_millis(25));
                *pending = Some(request);
                return;
            }
            action
        }
    };
    *status = Some(match action {
        Action::Copy(_) => "复制图像失败：未收到当前图窗的图像".into(),
        Action::Save => "导出图像失败：未收到当前图窗的图像".into(),
    });
}

fn crop(image: &ColorImage, area: Rect, scale: f32) -> Result<([i32; 2], Vec<u8>)> {
    let invalid = || Error::Invalid("图像导出范围无效或过大".into());
    if !area.is_finite() || !scale.is_finite() || scale <= 0. {
        return Err(invalid());
    }
    let [width, height] = image.size;
    let left = ((area.left() * scale).ceil() as usize).min(width);
    let top = ((area.top() * scale).ceil() as usize).min(height);
    let right = ((area.right() * scale).floor() as usize).min(width);
    let bottom = ((area.bottom() * scale).floor() as usize).min(height);
    let size = [right.saturating_sub(left), bottom.saturating_sub(top)];
    let count = size[0].checked_mul(size[1]).filter(|count| (1..=16_777_216).contains(count))
        .ok_or_else(invalid)?;
    let mut bgra = Vec::with_capacity(count * 4);
    for row in image.pixels.chunks_exact(width).skip(top).take(size[1]) {
        for pixel in &row[left..right] {
            bgra.extend([pixel.b(), pixel.g(), pixel.r(), 255]);
        }
    }
    Ok((size.map(|value| value as i32), bgra))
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
    fn crop_uses_interior_pixels_at_high_dpi_and_excludes_other_widgets() {
        let image = ColorImage {
            size: [6, 4],
            pixels: (0..24).map(|row| egui::Color32::from_rgb(row, 64, 128)).collect(),
        };
        let area = Rect::from_min_max(egui::pos2(0.6, 0.5), egui::pos2(2.4, 4.0));
        let (size, pixels) = crop(&image, area, 2.).unwrap();
        assert_eq!(size, [2, 3]);
        assert_eq!(pixels, [8, 9, 14, 15, 20, 21].into_iter()
            .flat_map(|red| [128, 64, red, 255]).collect::<Vec<_>>());
        assert!(crop(&image, area.translate(egui::vec2(10., 0.)), 2.).is_err());
    }

    #[test]
    fn image_request_ignores_a_screenshot_from_another_window() {
        let ctx = Context::default();
        let mut pending = Some(Request::Queued(Action::Save));
        let mut status = None;
        let painted_plot = Some((Rect::from_min_size(egui::pos2(4., 4.), egui::vec2(3., 3.)), 1.));
        let output = ctx.run(egui::RawInput::default(), |ctx| {
            poll(ctx, &mut pending, painted_plot, &mut status);
        });
        assert!(output.viewport_output[&egui::ViewportId::ROOT].commands
            .contains(&ViewportCommand::Screenshot));
        for viewport_id in [egui::ViewportId::from_hash_of("other plot"), egui::ViewportId::ROOT] {
            let event = Event::Screenshot {
                viewport_id,
                image: ColorImage::new([2, 2], egui::Color32::WHITE).into(),
            };
            let input = egui::RawInput { events: vec![event], ..Default::default() };
            let _ = ctx.run(input, |ctx| poll(ctx, &mut pending, painted_plot, &mut status));
            if viewport_id != egui::ViewportId::ROOT {
                assert!(pending.is_some() && status.is_none());
            }
        }
        assert!(pending.is_none());
        assert!(status.unwrap().contains("图像导出范围无效"));
    }
}
