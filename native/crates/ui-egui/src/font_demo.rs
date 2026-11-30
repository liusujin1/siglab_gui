mod fonts;
mod native;

use crate::{
    software_backend::{window_hwnd, SoftwareCanvas, SoftwareTextures},
    theme::{self, Palette},
    windows_font_hinting::{with_demo_style, DemoStyle},
};
use egui::{pos2, vec2, Align2, Color32, ColorImage, FontId, Pos2, Rect};
use std::path::{Path, PathBuf};
use vna_core::{Error, Result};
use winit::{
    event::{Event, WindowEvent},
    event_loop::EventLoop,
};

const SAMPLE_WIDTH: f32 = 272.0;
const SAMPLE_HEIGHT: f32 = 107.0;

struct SampleLine {
    text: &'static str,
    chinese: bool,
    bold: bool,
    muted: bool,
}

const LINES: [SampleLine; 5] = [
    SampleLine {
        text: "数据源　频率下限　相干修正",
        chinese: true,
        bold: false,
        muted: false,
    },
    SampleLine {
        text: "Input 1   /   4096   /   −73.94 dB",
        chinese: false,
        bold: false,
        muted: false,
    },
    SampleLine {
        text: "采集配置　工程单位　当前工况",
        chinese: true,
        bold: true,
        muted: false,
    },
    SampleLine {
        text: "Signal 1.0 Hz    FRF / PSD",
        chinese: false,
        bold: true,
        muted: false,
    },
    SampleLine {
        text: "Hz   ·   0.0025   ·   250.00",
        chinese: false,
        bold: false,
        muted: true,
    },
];

impl SampleLine {
    fn top(&self, index: usize) -> f32 {
        5.0 + 20.0 * index as f32
    }

    fn points(&self) -> f32 {
        if self.muted {
            11.0
        } else {
            12.0
        }
    }

    fn color(&self, palette: Palette, contrast: bool) -> Color32 {
        if contrast {
            if palette.dark {
                Color32::WHITE
            } else {
                Color32::BLACK
            }
        } else if self.muted {
            palette.muted_text
        } else {
            palette.text
        }
    }
}

#[derive(Clone, Copy)]
enum Render {
    Atlas(DemoStyle),
    Larger,
    HighContrast,
    Native(u8, native::ChineseFace),
    Font(fonts::Choice),
}

type Case = (&'static str, &'static str, Render);

const RENDER_CASES: [Case; 9] = [
    ("R1", "当前 font-edge", Render::Atlas(DemoStyle::Baseline)),
    ("R2", "egui 原始轮廓", Render::Atlas(DemoStyle::Outline)),
    (
        "R3",
        "加强笔画中间灰阶",
        Render::Atlas(DemoStyle::DarkerMidtones),
    ),
    (
        "R4",
        "减浅灰边，提高边缘反差",
        Render::Atlas(DemoStyle::SteeperEdges),
    ),
    ("R5", "字号加 1 DIP", Render::Larger),
    ("R6", "文字提高对比度", Render::HighContrast),
    (
        "R7",
        "Windows 灰度抗锯齿",
        Render::Native(native::GRAYSCALE, native::ChineseFace::YaHei),
    ),
    (
        "R8",
        "Windows ClearType",
        Render::Native(native::CLEARTYPE, native::ChineseFace::YaHei),
    ),
    (
        "R9",
        "Windows 无抗锯齿",
        Render::Native(native::MONOCHROME, native::ChineseFace::YaHei),
    ),
];

const FONT_CASES: [Case; 9] = [
    (
        "F1",
        "Segoe UI + 微软雅黑",
        Render::Atlas(DemoStyle::Baseline),
    ),
    (
        "F2",
        "Segoe UI + 微软雅黑 UI",
        Render::Font(fonts::Choice::YaHeiUi),
    ),
    ("F3", "Segoe UI + 宋体", Render::Font(fonts::Choice::Song)),
    ("F4", "Segoe UI + 黑体", Render::Font(fonts::Choice::Hei)),
    (
        "F5",
        "Segoe UI + 等线",
        Render::Font(fonts::Choice::DengXian),
    ),
    (
        "F6",
        "Tahoma + 微软雅黑",
        Render::Font(fonts::Choice::Tahoma),
    ),
    ("F7", "Arial + 微软雅黑", Render::Font(fonts::Choice::Arial)),
    (
        "F8",
        "Verdana + 微软雅黑",
        Render::Font(fonts::Choice::Verdana),
    ),
    (
        "F9",
        "中英文均用微软雅黑 UI",
        Render::Font(fonts::Choice::AllYaHeiUi),
    ),
];

const COMPARISON_CASES: [Case; 4] = [
    RENDER_CASES[0],
    RENDER_CASES[7],
    FONT_CASES[2],
    (
        "C1",
        "ClearType + Segoe UI / 宋体",
        Render::Native(native::CLEARTYPE, native::ChineseFace::Song),
    ),
];

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Comparison,
    Render,
    Fonts,
}

impl Page {
    fn cases(self) -> &'static [Case] {
        match self {
            Self::Comparison => &COMPARISON_CASES,
            Self::Render => &RENDER_CASES,
            Self::Fonts => &FONT_CASES,
        }
    }
}

fn sample_image(render: Render, scale: f32, palette: Palette) -> Result<Option<ColorImage>> {
    let width = (SAMPLE_WIDTH * scale).round() as usize;
    let height = (SAMPLE_HEIGHT * scale).round() as usize;
    if let Render::Native(quality, chinese) = render {
        return native::draw(width, height, scale, palette, quality, chinese);
    }
    let definitions = if let Render::Font(choice) = render {
        let Some(definitions) = choice.definitions() else {
            return Ok(None);
        };
        Some(definitions)
    } else {
        None
    };
    let custom_fonts = definitions.is_some();
    let style = match render {
        Render::Atlas(style) => style,
        _ => DemoStyle::Baseline,
    };
    let extra_points = if matches!(render, Render::Larger) {
        1.0
    } else {
        0.0
    };
    let high_contrast = matches!(render, Render::HighContrast);
    Ok(Some(with_demo_style(style, || {
        let ctx = egui::Context::default();
        if let Some(definitions) = definitions {
            crate::windows_font_hinting::install();
            ctx.set_fonts(definitions);
        } else {
            theme::install_font_demo_baseline(&ctx);
        }
        theme::apply_theme(&ctx, palette.dark);
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                vec2(SAMPLE_WIDTH, SAMPLE_HEIGHT),
            )),
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&egui::ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(scale);
        let output = ctx.run(input, |ctx| {
            let painter = ctx.debug_painter();
            for (index, line) in LINES.iter().enumerate() {
                let points = line.points() + extra_points;
                let font = if !line.bold {
                    FontId::proportional(points)
                } else if custom_fonts {
                    FontId::new(points, fonts::bold_family())
                } else {
                    theme::bold_font(ctx, points)
                };
                painter.text(
                    pos2(5.0, line.top(index)),
                    Align2::LEFT_TOP,
                    line.text,
                    font,
                    line.color(palette, high_contrast),
                );
            }
        });
        let mut textures = SoftwareTextures::default();
        textures.apply_set(&output.textures_delta.set);
        let mut canvas = SoftwareCanvas::default();
        canvas.resize(width, height);
        canvas.clear(palette.card_bg);
        canvas.paint(&ctx.tessellate(output.shapes, scale), &textures, scale);
        canvas.to_color_image()
    })))
}

#[derive(Default)]
struct Demo {
    page: Page,
    dark: bool,
    show_details: bool,
    selected: [Option<usize>; 3],
    cache_key: Option<(u32, bool, Page)>,
    samples: Vec<Option<egui::TextureHandle>>,
}

impl Demo {
    fn show(&mut self, ctx: &egui::Context) -> Result<()> {
        let scale = ctx.pixels_per_point();
        let palette = Palette::of(self.dark);
        let page = self.page;
        let cases = page.cases();
        let page_index = page as usize;
        let key = (scale.to_bits(), self.dark, page);
        if self.cache_key != Some(key) {
            theme::apply_theme(ctx, self.dark);
            self.samples = cases
                .iter()
                .map(|&(code, _, render)| {
                    Ok(sample_image(render, scale, palette)?
                        .map(|image| ctx.load_texture(code, image, egui::TextureOptions::NEAREST)))
                })
                .collect::<Result<_>>()?;
            self.cache_key = Some(key);
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(palette.window_bg)
                    .inner_margin(14.0),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.heading("VNA 字体对照");
                    ui.separator();
                    ui.label(format!("{:.0} DPI · {:.0}%", scale * 96.0, scale * 100.0));
                    ui.separator();
                    ui.checkbox(&mut self.dark, "深色");
                    if page != Page::Comparison {
                        ui.checkbox(&mut self.show_details, "显示方案");
                    }
                });
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.page, Page::Comparison, "四组对照");
                    ui.selectable_value(&mut self.page, Page::Render, "渲染方式");
                    ui.selectable_value(&mut self.page, Page::Fonts, "字体");
                    ui.separator();
                    ui.label(match page {
                        Page::Comparison => "点选最清楚的一组。F3 和 C1 的中文强调行使用常规宋体。",
                        Page::Render => "点选你看得最清楚的一组，可分别比较明暗背景。",
                        Page::Fonts => "同字号、同渲染方式。没有独立粗体的字体使用常规字形。",
                    });
                    if let Some(index) = self.selected[page_index] {
                        ui.label(
                            egui::RichText::new(format!("已选 {}", cases[index].0))
                                .font(theme::bold_font(ctx, 12.0))
                                .color(palette.text),
                        );
                    }
                });
                ui.add_space(6.0);
                let card_width = SAMPLE_WIDTH + 16.0;
                let gap = ui.spacing().item_spacing.x;
                let columns = (((ui.available_width() + gap) / (card_width + gap)).floor()
                    as usize)
                    .clamp(1, if page == Page::Comparison { 2 } else { 3 });
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for row in (0..cases.len()).step_by(columns) {
                            ui.horizontal_top(|ui| {
                                for index in row..(row + columns).min(cases.len()) {
                                    Self::card(
                                        ui,
                                        palette,
                                        scale,
                                        cases[index],
                                        self.samples[index].as_ref(),
                                        page == Page::Comparison || self.show_details,
                                        index,
                                        &mut self.selected[page_index],
                                    );
                                }
                            });
                        }
                    });
            });
        if self.cache_key != Some((scale.to_bits(), self.dark, self.page)) {
            ctx.request_repaint();
        }
        Ok(())
    }

    fn card(
        ui: &mut egui::Ui,
        palette: Palette,
        scale: f32,
        (code, description, _): Case,
        texture: Option<&egui::TextureHandle>,
        show_details: bool,
        index: usize,
        selected: &mut Option<usize>,
    ) {
        let active = *selected == Some(index);
        let border = if active {
            palette.accent
        } else {
            palette.border
        };
        egui::Frame::none()
            .fill(palette.card_bg)
            .stroke(egui::Stroke::new(1.0, border))
            .rounding(6.0)
            .inner_margin(egui::Margin::symmetric(7.0, 4.0))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        let label = egui::RichText::new(code)
                            .font(theme::bold_font(ui.ctx(), 12.0))
                            .color(palette.text);
                        if ui
                            .add_enabled(
                                texture.is_some(),
                                egui::SelectableLabel::new(active, label),
                            )
                            .clicked()
                        {
                            *selected = Some(index);
                        }
                        if show_details {
                            ui.label(description);
                        }
                    });
                    let Some(texture) = texture else {
                        ui.allocate_ui(vec2(SAMPLE_WIDTH, SAMPLE_HEIGHT), |ui| {
                            ui.centered_and_justified(|ui| ui.label("本机缺少该字体"));
                        });
                        return;
                    };
                    let size = texture.size_vec2() / scale;
                    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
                    if response.clicked() {
                        *selected = Some(index);
                    }
                    let top = pos2(
                        (rect.left() * scale).round() / scale,
                        (rect.top() * scale).round() / scale,
                    );
                    ui.painter().image(
                        texture.id(),
                        Rect::from_min_size(top, size),
                        Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                });
            });
    }
}

pub fn run() -> Result<()> {
    let smoke_dir = std::env::args_os()
        .skip(1)
        .collect::<Vec<_>>()
        .windows(2)
        .find(|pair| pair[0] == "--smoke-dir")
        .map(|pair| PathBuf::from(&pair[1]));
    let event_loop = EventLoop::new().map_err(|error| Error::Invalid(error.to_string()))?;
    let ctx = egui::Context::default();
    let viewport = egui::ViewportBuilder::default()
        .with_title("VNA 字体对照")
        .with_inner_size([932.0, 540.0])
        .with_min_inner_size([320.0, 300.0]);
    let window = egui_winit::create_window(&ctx, &event_loop, &viewport)
        .map_err(|error| Error::Invalid(error.to_string()))?;
    theme::install_cjk_fonts(&ctx);
    let mut input = egui_winit::State::new(
        ctx.clone(),
        egui::ViewportId::ROOT,
        &event_loop,
        Some(window.scale_factor() as f32),
        Some(8192),
    );
    let mut viewport_info = egui::ViewportInfo::default();
    let mut demo = Demo::default();
    let mut textures = SoftwareTextures::default();
    let mut canvas = SoftwareCanvas::default();
    let mut error = None;
    let mut smoke_frames = 0;
    window.request_redraw();
    event_loop
        .run(|event, target| {
            let Event::WindowEvent { event, .. } = event else {
                return;
            };
            if matches!(event, WindowEvent::CloseRequested) {
                target.exit();
                return;
            }
            if input.on_window_event(&window, &event).repaint {
                window.request_redraw();
            }
            if !matches!(event, WindowEvent::RedrawRequested) {
                return;
            }
            let size = window.inner_size();
            if size.width == 0 || size.height == 0 {
                return;
            }
            egui_winit::update_viewport_info(&mut viewport_info, &ctx, &window);
            let mut raw = input.take_egui_input(&window);
            raw.viewports
                .insert(egui::ViewportId::ROOT, viewport_info.clone());
            let output = ctx.run(raw, |ctx| {
                if let Err(failure) = demo.show(ctx) {
                    error = Some(failure);
                }
            });
            if error.is_some() {
                target.exit();
                return;
            }
            input.handle_platform_output(&window, output.platform_output);
            textures.apply_set(&output.textures_delta.set);
            canvas.resize(size.width as usize, size.height as usize);
            canvas.clear(Palette::of(demo.dark).window_bg);
            canvas.paint(
                &ctx.tessellate(output.shapes, output.pixels_per_point),
                &textures,
                output.pixels_per_point,
            );
            if let Some(hwnd) = window_hwnd(&window) {
                canvas.present_to_hwnd(hwnd);
            }
            textures.apply_free(&output.textures_delta.free);
            if let Some(directory) = &smoke_dir {
                smoke_frames += 1;
                if smoke_frames % 2 == 0 {
                    let name = match (demo.page, demo.dark) {
                        (Page::Comparison, false) => "comparison-light.bmp",
                        (Page::Comparison, true) => "comparison-dark.bmp",
                        (Page::Render, false) => "render-light.bmp",
                        (Page::Render, true) => "render-dark.bmp",
                        (Page::Fonts, false) => "fonts-light.bmp",
                        (Page::Fonts, true) => "fonts-dark.bmp",
                    };
                    if let Err(failure) = save_frame(&canvas, &directory.join(name)) {
                        error = Some(failure);
                        target.exit();
                        return;
                    }
                    demo.dark = !demo.dark;
                    if !demo.dark {
                        demo.page = match demo.page {
                            Page::Comparison => Page::Render,
                            Page::Render | Page::Fonts => Page::Fonts,
                        };
                    }
                    demo.show_details = true;
                }
                if smoke_frames >= 12 {
                    target.exit();
                    return;
                }
                window.request_redraw();
            }
            if output
                .viewport_output
                .values()
                .any(|viewport| viewport.repaint_delay.is_zero())
            {
                window.request_redraw();
            }
        })
        .map_err(|failure| Error::Invalid(failure.to_string()))?;
    error.map_or(Ok(()), Err)
}

fn save_frame(canvas: &SoftwareCanvas, path: &Path) -> Result<()> {
    let pixels = canvas
        .pixels
        .iter()
        .flat_map(|pixel| pixel.to_le_bytes())
        .collect();
    vna_ui::image_export::Bitmap::from_bgra(canvas.width as i32, canvas.height as i32, pixels)?
        .save(path)
}
