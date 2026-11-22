use std::path::Path;

use egui::{Context, FontData, FontDefinitions, FontFamily, FontId, TextStyle, Ui};
use egui_plot::{Plot, PlotResponse, PlotUi};

const PLOT_FONT: &str = "Segoe UI";
pub(crate) const PLOT_AXIS_POINTS: u8 = 9;

pub(super) fn install(fonts: &mut FontDefinitions, directory: &Path) {
    if let Ok(bytes) = std::fs::read(directory.join("segoeui.ttf")) {
        let mut fallback = fonts.families[&FontFamily::Proportional].clone();
        fallback.insert(0, PLOT_FONT.to_owned());
        fonts
            .font_data
            .insert(PLOT_FONT.to_owned(), FontData::from_owned(bytes));
        fonts
            .families
            .insert(FontFamily::Name(PLOT_FONT.into()), fallback);
    }
}

pub(super) fn plot_font_size(points: u8) -> f32 {
    (f32::from(points) * (96. / 72.)).round()
}

pub(crate) fn plot_font(ctx: &Context, points: u8) -> FontId {
    let preferred = FontFamily::Name(PLOT_FONT.into());
    let family = ctx.fonts(|fonts| {
        if fonts.families().contains(&preferred) {
            preferred
        } else {
            FontFamily::Proportional
        }
    });
    FontId::new(plot_font_size(points), family)
}

pub(crate) fn show_plot<R>(
    ui: &mut Ui,
    plot: Plot,
    draw: impl FnOnce(&mut PlotUi) -> R,
) -> PlotResponse<R> {
    let font = plot_font(ui.ctx(), PLOT_AXIS_POINTS);
    let style = ui.style().clone();
    ui.style_mut().text_styles.insert(TextStyle::Body, font);
    let response = plot.show(ui, draw);
    ui.set_style(style);
    response
}
