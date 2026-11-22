use egui::{Color32, Context, FontData, FontDefinitions, FontFamily, Frame, Margin, Rounding, Stroke, Style, Vec2, Visuals};

#[path = "plot_typography.rs"]
mod plot_typography;
pub(crate) use plot_typography::{plot_font, show_plot, PLOT_AXIS_POINTS};

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub window_bg: Color32,
    pub panel_bg: Color32,
    pub card_bg: Color32,
    pub plot_bg: Color32,
    pub axis: Color32,
    pub grid_alpha: u8,
    pub legend_bg: Color32,
    pub legend_border: Color32,
    pub plot_workspace_bg: Color32,
    pub cell_bg: Color32,
    pub control_bg: Color32,
    pub border: Color32,
    pub subtle_border: Color32,
    pub text: Color32,
    pub muted_text: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_soft: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub danger: Color32,
    pub nav_bg: Color32,
    pub nav_hover: Color32,
    pub nav_selected_bg: Color32,
    pub nav_selected_text: Color32,
    pub nav_text: Color32,
    pub nav_muted: Color32,
}

impl Palette {
    pub fn of(dark: bool) -> Self {
        if !dark {
            // Directly aligned with python_vna/ui/diagnostic_theme.py light theme
            Self {
                dark: false,
                window_bg: Color32::from_rgb(0xE8, 0xEE, 0xF1),
                panel_bg: Color32::from_rgb(0xF7, 0xFA, 0xFB),
                card_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                plot_bg: Color32::from_rgb(0xFB, 0xFD, 0xFE),
                axis: Color32::from_rgb(0x1F, 0x36, 0x40),
                grid_alpha: (0.14 * 255.) as u8,
                legend_bg: Color32::from_rgba_unmultiplied(255, 255, 255, 224),
                legend_border: Color32::from_rgb(0x9B, 0xB4, 0xC2),
                plot_workspace_bg: Color32::from_rgb(0xDF, 0xE8, 0xEB),
                cell_bg: Color32::from_rgb(0xE3, 0xEC, 0xEF),
                control_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                border: Color32::from_rgb(0xC5, 0xD2, 0xD7),
                subtle_border: Color32::from_rgb(0xDC, 0xE5, 0xE8),
                text: Color32::from_rgb(0x15, 0x24, 0x2B),
                muted_text: Color32::from_rgb(0x5A, 0x6D, 0x76),
                accent: Color32::from_rgb(0x0F, 0x6B, 0x78),
                accent_hover: Color32::from_rgb(0x0B, 0x55, 0x60),
                accent_soft: Color32::from_rgb(0xD6, 0xEC, 0xEF),
                success: Color32::from_rgb(0x2F, 0x7A, 0x5F),
                warning: Color32::from_rgb(0xC9, 0x85, 0x1F),
                danger: Color32::from_rgb(0xC2, 0x3B, 0x4A),
                nav_bg: Color32::from_rgb(0x10, 0x2A, 0x32),
                nav_hover: Color32::from_rgb(0x1A, 0x3D, 0x48),
                nav_selected_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                nav_selected_text: Color32::from_rgb(0x10, 0x2A, 0x32),
                nav_text: Color32::from_rgb(0xE4, 0xEE, 0xF1),
                nav_muted: Color32::from_rgb(0x8E, 0xAB, 0xB4),
            }
        } else {
            // Directly aligned with python_vna/ui/diagnostic_theme.py dark theme
            Self {
                dark: true,
                window_bg: Color32::from_rgb(0x0D, 0x14, 0x18),
                panel_bg: Color32::from_rgb(0x14, 0x1E, 0x24),
                card_bg: Color32::from_rgb(0x18, 0x25, 0x2C),
                plot_bg: Color32::from_rgb(0x07, 0x0B, 0x0E),
                axis: Color32::from_rgb(0xD5, 0xE4, 0xE9),
                grid_alpha: (0.26 * 255.) as u8,
                legend_bg: Color32::from_rgba_unmultiplied(10, 18, 22, 220),
                legend_border: Color32::from_rgb(0x4A, 0x61, 0x6C),
                plot_workspace_bg: Color32::from_rgb(0x0F, 0x18, 0x1D),
                cell_bg: Color32::from_rgb(0x1C, 0x2B, 0x33),
                control_bg: Color32::from_rgb(0x1E, 0x2D, 0x36),
                border: Color32::from_rgb(0x2B, 0x3F, 0x4A),
                subtle_border: Color32::from_rgb(0x21, 0x32, 0x3B),
                text: Color32::from_rgb(0xE7, 0xF0, 0xF3),
                muted_text: Color32::from_rgb(0x8E, 0xA3, 0xAC),
                accent: Color32::from_rgb(0x3A, 0xB4, 0xC4),
                accent_hover: Color32::from_rgb(0x2D, 0x96, 0xA4),
                accent_soft: Color32::from_rgb(0x18, 0x3E, 0x47),
                success: Color32::from_rgb(0x3D, 0xB8, 0x8A),
                warning: Color32::from_rgb(0xE0, 0xA3, 0x3A),
                danger: Color32::from_rgb(0xE0, 0x52, 0x63),
                nav_bg: Color32::from_rgb(0x0A, 0x16, 0x1B),
                nav_hover: Color32::from_rgb(0x16, 0x2D, 0x36),
                nav_selected_bg: Color32::from_rgb(0x1D, 0x46, 0x52),
                nav_selected_text: Color32::from_rgb(0xE7, 0xF8, 0xFA),
                nav_text: Color32::from_rgb(0xD5, 0xE6, 0xEC),
                nav_muted: Color32::from_rgb(0x78, 0x95, 0xA0),
            }
        }
    }
}

pub const LIGHT_TRACE_COLORS: [Color32; 12] = [
    Color32::from_rgb(0x18, 0x75, 0xA6),
    Color32::from_rgb(0xDC, 0x6B, 0x2F),
    Color32::from_rgb(0x3F, 0x9B, 0x55),
    Color32::from_rgb(0x8A, 0x5A, 0xB7),
    Color32::from_rgb(0xC4, 0x3B, 0x62),
    Color32::from_rgb(0x28, 0x7D, 0x8E),
    Color32::from_rgb(0xBD, 0x8A, 0x22),
    Color32::from_rgb(0x52, 0x6F, 0xB4),
    Color32::from_rgb(0x8B, 0x6F, 0x47),
    Color32::from_rgb(0x1C, 0x9B, 0x8E),
    Color32::from_rgb(0xB4, 0x4C, 0x9B),
    Color32::from_rgb(0x6D, 0x7A, 0x86),
];

pub const DARK_TRACE_COLORS: [Color32; 12] = [
    Color32::from_rgb(0x20, 0xFF, 0x50),
    Color32::from_rgb(0x6C, 0xC8, 0xFF),
    Color32::from_rgb(0xFF, 0xE4, 0x4D),
    Color32::from_rgb(0xFF, 0x7B, 0x89),
    Color32::from_rgb(0xC7, 0x92, 0xEA),
    Color32::from_rgb(0xFF, 0xA7, 0x26),
    Color32::from_rgb(0x26, 0xEE, 0xE6),
    Color32::from_rgb(0xA6, 0xB8, 0xFF),
    Color32::from_rgb(0x80, 0xFF, 0x00),
    Color32::from_rgb(0xFF, 0xFF, 0xFF),
    Color32::from_rgb(0xFF, 0x6E, 0xC7),
    Color32::from_rgb(0x4D, 0xA6, 0xFF),
];

pub fn trace_color(index: usize, dark: bool) -> Color32 {
    let table = if dark { &DARK_TRACE_COLORS } else { &LIGHT_TRACE_COLORS };
    table[index % table.len()]
}

pub fn vc_color(index: usize) -> Color32 {
    const COLORS: [Color32; 6] = [
        Color32::from_rgb(0x30, 0x30, 0x30),
        Color32::from_rgb(0x1F, 0x5F, 0xBF),
        Color32::from_rgb(0xC6, 0x28, 0x28),
        Color32::from_rgb(0x2E, 0x7D, 0x32),
        Color32::from_rgb(0x8A, 0x5A, 0x00),
        Color32::from_rgb(0x6A, 0x3F, 0xA0),
    ];
    COLORS[index % COLORS.len()]
}

pub fn install_cjk_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let directory = std::path::PathBuf::from(windows).join("Fonts");
    let candidates = [
        "msyh.ttc",
        "msyh.ttf",
        "simhei.ttf",
        "simsun.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(directory.join(path)) {
            fonts.font_data.insert("cjk_ui".to_owned(), FontData::from_owned(bytes));
            if let Some(family) = fonts.families.get_mut(&FontFamily::Proportional) {
                family.insert(0, "cjk_ui".to_owned());
            }
            if let Some(family) = fonts.families.get_mut(&FontFamily::Monospace) {
                family.push("cjk_ui".to_owned());
            }
            break;
        }
    }
    plot_typography::install(&mut fonts, &directory);
    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &Context, dark: bool) {
    let p = Palette::of(dark);
    let mut visuals = if dark { Visuals::dark() } else { Visuals::light() };
    visuals.window_fill = p.card_bg;
    visuals.panel_fill = p.window_bg;
    visuals.extreme_bg_color = p.plot_bg;
    visuals.faint_bg_color = p.panel_bg;
    visuals.code_bg_color = p.control_bg;
    visuals.override_text_color = Some(p.text);
    visuals.selection.bg_fill = p.accent_soft;
    visuals.selection.stroke = Stroke::new(1.0, p.accent);
    visuals.hyperlink_color = p.accent;
    visuals.window_rounding = Rounding::same(8.0);
    visuals.menu_rounding = Rounding::same(6.0);
    visuals.window_stroke = Stroke::new(1.0, p.border);

    let r = Rounding::same(5.0);
    visuals.widgets.noninteractive.bg_fill = p.panel_bg;
    visuals.widgets.noninteractive.weak_bg_fill = p.panel_bg;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.subtle_border);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    visuals.widgets.noninteractive.rounding = r;

    visuals.widgets.inactive.bg_fill = p.control_bg;
    visuals.widgets.inactive.weak_bg_fill = p.control_bg;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, p.border);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
    visuals.widgets.inactive.rounding = r;

    visuals.widgets.hovered.bg_fill = p.accent_soft;
    visuals.widgets.hovered.weak_bg_fill = p.accent_soft;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.2, p.text);
    visuals.widgets.hovered.rounding = r;

    visuals.widgets.active.bg_fill = p.accent;
    visuals.widgets.active.weak_bg_fill = p.accent;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0, p.accent_hover);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
    visuals.widgets.active.rounding = r;

    visuals.widgets.open.bg_fill = p.accent_soft;
    visuals.widgets.open.weak_bg_fill = p.accent_soft;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, p.accent);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0, p.text);
    visuals.widgets.open.rounding = r;

    let mut style = Style::default();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.window_margin = Margin::same(10.0);
    style.spacing.interact_size = Vec2::new(36.0, 24.0);
    style.spacing.combo_width = 128.0;
    style.spacing.scroll = egui::style::ScrollStyle::thin();
    ctx.set_style(style);
}

pub fn card_frame(p: Palette) -> Frame {
    Frame::none()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0, p.border))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::symmetric(12.0, 10.0))
}

pub fn soft_panel_frame(p: Palette) -> Frame {
    Frame::none()
        .fill(p.panel_bg)
        .stroke(Stroke::new(1.0, p.subtle_border))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(10.0, 8.0))
}

pub fn pill_badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    Frame::none()
        .fill(bg)
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(8.0, 2.5))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).color(fg).size(11.5).strong());
        });
}

pub fn primary_button(ui: &mut egui::Ui, text: &str, p: Palette) -> egui::Response {
    let button = egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).strong())
        .fill(p.accent)
        .stroke(Stroke::new(1.0, p.accent_hover))
        .rounding(Rounding::same(5.0));
    ui.add(button)
}

pub fn danger_button(ui: &mut egui::Ui, text: &str, p: Palette) -> egui::Response {
    let button = egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).strong())
        .fill(p.danger)
        .stroke(Stroke::new(1.0, p.danger))
        .rounding(Rounding::same(5.0));
    ui.add(button)
}

pub fn section_title(ui: &mut egui::Ui, title: &str, subtitle: Option<&str>, p: Palette) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).size(14.5).strong().color(p.text));
        if let Some(sub) = subtitle {
            ui.label(egui::RichText::new(sub).size(11.5).color(p.muted_text));
        }
    });
}

#[allow(dead_code)]
pub fn group_box_frame(p: Palette) -> Frame {
    Frame::none()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0, p.border))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::symmetric(8.0, 7.0))
}

pub fn white_list_frame(p: Palette) -> Frame {
    Frame::none()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0, p.border))
        .rounding(Rounding::same(5.0))
        .inner_margin(Margin::symmetric(6.0, 5.0))
}

pub fn plot_paper_frame(p: Palette) -> Frame {
    Frame::none()
        .fill(p.plot_bg)
        .stroke(Stroke::new(1.0, p.subtle_border))
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(4.0, 4.0))
}

pub fn legacy_panel_header(ui: &mut egui::Ui, title: &str, p: Palette) {
    let w = ui.available_width().max(40.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 20.0), egui::Sense::hover());
    let bar = egui::Rect::from_min_size(
        egui::pos2(rect.left(), rect.top() + 2.0),
        Vec2::new(3.0, rect.height() - 4.0),
    );
    ui.painter().rect_filled(bar, Rounding::same(1.5), p.accent);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        title,
        egui::FontId::proportional(12.5),
        p.accent,
    );
}

pub fn gray_cell_bar(ui: &mut egui::Ui, text: &str, p: Palette) {
    Frame::none()
        .fill(p.cell_bg)
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(6.0, 3.0))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width().max(24.0));
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(text).size(11.0).color(p.text));
            });
        });
}

pub fn gray_cell_label(ui: &mut egui::Ui, text: &str, p: Palette) {
    Frame::none()
        .fill(p.cell_bg)
        .rounding(Rounding::same(4.0))
        .inner_margin(Margin::symmetric(5.0, 2.5))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(10.5).color(p.text));
        });
}

pub fn success_toggle_button(ui: &mut egui::Ui, active: bool, text: &str, p: Palette) -> egui::Response {
    let btn = if active {
        egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).strong())
            .fill(p.success)
            .stroke(Stroke::new(1.0, p.success))
            .rounding(Rounding::same(5.0))
    } else {
        egui::Button::new(egui::RichText::new(text).color(p.text))
            .fill(p.control_bg)
            .stroke(Stroke::new(1.0, p.border))
            .rounding(Rounding::same(5.0))
    };
    ui.add(btn)
}

#[allow(dead_code)]
pub fn secondary_button(ui: &mut egui::Ui, text: &str, p: Palette) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).color(p.text))
            .fill(p.control_bg)
            .stroke(Stroke::new(1.0, p.border))
            .rounding(Rounding::same(5.0)),
    )
}

pub fn tab_button(ui: &mut egui::Ui, active: bool, text: &str, p: Palette) -> egui::Response {
    let text_color = if active { p.accent } else { p.muted_text };
    let fill = if active { p.card_bg } else { Color32::TRANSPARENT };
    let resp = ui.add(
        egui::Button::new(
            egui::RichText::new(text)
                .color(text_color)
                .size(12.5)
                .strong(),
        )
        .fill(fill)
        .stroke(Stroke::NONE)
        .rounding(Rounding { nw: 5.0, ne: 5.0, sw: 0.0, se: 0.0 }),
    );
    if active {
        let r = resp.rect;
        ui.painter().line_segment(
            [egui::pos2(r.left() + 2.0, r.bottom() - 1.0), egui::pos2(r.right() - 2.0, r.bottom() - 1.0)],
            Stroke::new(2.0, p.accent),
        );
    }
    resp
}

pub fn group_label_above(ui: &mut egui::Ui, text: &str, p: Palette) {
    ui.label(egui::RichText::new(text).size(11.5).strong().color(p.text));
}
