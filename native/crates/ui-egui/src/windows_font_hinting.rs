mod cleartype;

use ab_glyph::{point, Font as _, FontVec, Glyph, GlyphRasterizer, OutlinedGlyph};
use std::{
    cell::RefCell,
    collections::HashMap,
    ptr::null_mut,
    sync::{Arc, OnceLock},
};
use ttf_parser::{name, name_id, os2};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontW, DeleteDC, DeleteObject, GetFontData, GetGlyphOutlineW,
    SelectObject, ANTIALIASED_QUALITY, CLEARTYPE_QUALITY, DEFAULT_CHARSET, FIXED, GDI_ERROR,
    GGO_GLYPH_INDEX, GGO_GRAY8_BITMAP, GLYPHMETRICS, HDC, HFONT, MAT2, OUT_TT_ONLY_PRECIS,
};

const MAX_HINTED_PPEM: f32 = 24.0;
const EPAINT_FONT_ATLAS_GAMMA: f32 = 0.55;
const GDI_GRAY_LEVEL_MAX: u8 = 64;

pub(crate) fn install() {
    ab_glyph::set_rasterizer_factory(font_rasterizer);
}

#[derive(PartialEq, Eq, Hash)]
struct GdiFace {
    family: Vec<u16>,
    cleartype: bool,
    weight: i32,
    head: [u8; 54],
    maxp: [u8; 32],
}

fn gdi_face(font: &FontVec) -> Option<GdiFace> {
    let names = name::Table::parse(font.font_table(*b"name")?)?;
    let family = names
        .names
        .into_iter()
        .filter(|entry| entry.name_id == name_id::FAMILY)
        .filter_map(|entry| Some((entry.language_id != 0x0409, entry.to_string()?)))
        .min_by_key(|(localized, _)| *localized)?
        .1;
    let os2 = os2::Table::parse(font.font_table(*b"OS/2")?)?;
    Some(GdiFace {
        family: family.encode_utf16().chain([0]).collect(),
        cleartype: matches!(family.as_str(), "Segoe UI" | "SimSun" | "宋体"),
        weight: i32::from(os2.weight().to_number()),
        head: font.font_table(*b"head")?.try_into().ok()?,
        maxp: font.font_table(*b"maxp")?.try_into().ok()?,
    })
}

fn font_rasterizer(font: &FontVec) -> Option<GlyphRasterizer> {
    #[cfg(feature = "font-demo")]
    let demo_style = DEMO_STYLE.with(std::cell::Cell::get);
    #[cfg(feature = "font-demo")]
    if let Some(DemoStyle::Outline) = demo_style {
        return None;
    }
    #[cfg(not(feature = "font-demo"))]
    let prefer_cleartype = true;
    #[cfg(feature = "font-demo")]
    let prefer_cleartype = demo_style.is_none();
    let coverage = gray_atlas_coverage();
    #[cfg(feature = "font-demo")]
    let coverage = demo_style.map_or(coverage, |style| style.atlas_coverage(coverage));
    make_rasterizer(font, prefer_cleartype, coverage)
}

fn gray_atlas_coverage() -> [f32; GDI_GRAY_LEVEL_MAX as usize + 1] {
    static ATLAS_COVERAGE: OnceLock<[f32; GDI_GRAY_LEVEL_MAX as usize + 1]> = OnceLock::new();
    *ATLAS_COVERAGE.get_or_init(|| {
        std::array::from_fn(|level| {
            (level as f32 / f32::from(GDI_GRAY_LEVEL_MAX)).powf(EPAINT_FONT_ATLAS_GAMMA.recip())
        })
    })
}

fn make_rasterizer(
    font: &FontVec,
    prefer_cleartype: bool,
    atlas_coverage: [f32; GDI_GRAY_LEVEL_MAX as usize + 1],
) -> Option<GlyphRasterizer> {
    let face = Arc::new(gdi_face(font)?);
    let em_ratio = font.units_per_em()? / font.height_unscaled();
    Some(Arc::new(move |glyph| {
        let ppem = (glyph.scale.y * em_ratio).round();
        if !(1.0..=MAX_HINTED_PPEM).contains(&ppem)
            || glyph.scale.x != glyph.scale.y
            || glyph.position.x.fract() != 0.0
            || glyph.position.y.fract() != 0.0
        {
            return None;
        }
        RASTERIZER.with(|rasterizer| {
            let mut rasterizer = rasterizer.borrow_mut();
            if prefer_cleartype && face.cleartype {
                if let Some(outlined) = rasterizer.draw_cleartype(&face, ppem as i32, glyph) {
                    return Some(outlined);
                }
            }
            rasterizer.draw(&face, ppem as i32, glyph, |value| {
                atlas_coverage[usize::from(value)]
            })
        })
    }))
}

#[cfg(feature = "font-demo")]
#[derive(Clone, Copy)]
pub(super) enum DemoStyle {
    Baseline,
    Outline,
    DarkerMidtones,
    SteeperEdges,
}

#[cfg(feature = "font-demo")]
thread_local! {
    static DEMO_STYLE: std::cell::Cell<Option<DemoStyle>> = const {
        std::cell::Cell::new(None)
    };
}

#[cfg(feature = "font-demo")]
pub(super) fn with_demo_style<T>(style: DemoStyle, draw: impl FnOnce() -> T) -> T {
    DEMO_STYLE.with(|current| {
        let previous = current.replace(Some(style));
        let result = draw();
        current.set(previous);
        result
    })
}

#[cfg(feature = "font-demo")]
impl DemoStyle {
    fn atlas_coverage(
        self,
        baseline: [f32; GDI_GRAY_LEVEL_MAX as usize + 1],
    ) -> [f32; GDI_GRAY_LEVEL_MAX as usize + 1] {
        match self {
            Self::Baseline | Self::Outline => baseline,
            Self::DarkerMidtones | Self::SteeperEdges => std::array::from_fn(|level| {
                let value = level as f32 / f32::from(GDI_GRAY_LEVEL_MAX);
                let adjusted = match self {
                    Self::DarkerMidtones => value.powf(0.84),
                    _ => value + 0.8 * value * (1.0 - value) * (2.0 * value - 1.0),
                };
                adjusted.powf(EPAINT_FONT_ATLAS_GAMMA.recip())
            }),
        }
    }
}

thread_local! {
    static RASTERIZER: RefCell<GdiRasterizer> = RefCell::new(GdiRasterizer::new());
}

struct FontHandle(HFONT);

impl Drop for FontHandle {
    fn drop(&mut self) {
        unsafe { DeleteObject(self.0) };
    }
}

struct GdiRasterizer {
    dc: HDC,
    bitmap: Option<cleartype::GlyphBitmap>,
    fonts: HashMap<(Arc<GdiFace>, i32, u8), Option<FontHandle>>,
}

impl GdiRasterizer {
    fn new() -> Self {
        Self {
            dc: unsafe { CreateCompatibleDC(0) },
            bitmap: cleartype::GlyphBitmap::new(),
            fonts: HashMap::new(),
        }
    }

    fn draw(
        &mut self,
        face: &Arc<GdiFace>,
        ppem: i32,
        glyph: &Glyph,
        coverage: impl Fn(u8) -> f32,
    ) -> Option<OutlinedGlyph> {
        if self.dc == 0 {
            return None;
        }
        let dc = self.dc;
        let font = self
            .fonts
            .entry((Arc::clone(face), ppem, ANTIALIASED_QUALITY))
            .or_insert_with(|| load_gdi_font(dc, face, ppem, ANTIALIASED_QUALITY))
            .as_ref()?;
        with_selected_font(dc, font, || read_glyph(dc, glyph, coverage))?
    }

    fn draw_cleartype(
        &mut self,
        face: &Arc<GdiFace>,
        ppem: i32,
        glyph: &Glyph,
    ) -> Option<OutlinedGlyph> {
        let bitmap = self.bitmap.as_mut()?;
        let dc = bitmap.dc;
        let font = self
            .fonts
            .entry((Arc::clone(face), ppem, CLEARTYPE_QUALITY))
            .or_insert_with(|| load_gdi_font(dc, face, ppem, CLEARTYPE_QUALITY))
            .as_ref()?;
        with_selected_font(dc, font, || {
            bitmap.draw(glyph, |coverage| {
                (f32::from(coverage) / 255.0).powf(EPAINT_FONT_ATLAS_GAMMA.recip())
            })
        })?
    }
}

impl Drop for GdiRasterizer {
    fn drop(&mut self) {
        if self.dc != 0 {
            unsafe { DeleteDC(self.dc) };
        }
    }
}

fn load_gdi_font(dc: HDC, face: &GdiFace, ppem: i32, quality: u8) -> Option<FontHandle> {
    let raw = unsafe {
        CreateFontW(
            -ppem,
            0,
            0,
            0,
            face.weight,
            0,
            0,
            0,
            DEFAULT_CHARSET.into(),
            OUT_TT_ONLY_PRECIS.into(),
            0,
            quality.into(),
            0,
            face.family.as_ptr(),
        )
    };
    if raw == 0 {
        return None;
    }
    let font = FontHandle(raw);
    let matches = with_selected_font(dc, &font, || {
        font_table_matches(dc, *b"head", &face.head) && font_table_matches(dc, *b"maxp", &face.maxp)
    })?;
    matches.then_some(font)
}

fn with_selected_font<T>(dc: HDC, font: &FontHandle, operation: impl FnOnce() -> T) -> Option<T> {
    let previous = unsafe { SelectObject(dc, font.0) };
    if previous == 0 || previous == -1 {
        return None;
    }
    let result = operation();
    unsafe { SelectObject(dc, previous) };
    Some(result)
}

fn font_table_matches<const SIZE: usize>(dc: HDC, tag: [u8; 4], expected: &[u8; SIZE]) -> bool {
    let mut actual = [0; SIZE];
    let size = unsafe {
        GetFontData(
            dc,
            u32::from_le_bytes(tag),
            0,
            actual.as_mut_ptr().cast(),
            SIZE as u32,
        )
    };
    size == SIZE as u32 && &actual == expected
}

fn read_glyph(dc: HDC, glyph: &Glyph, coverage: impl Fn(u8) -> f32) -> Option<OutlinedGlyph> {
    let zero = FIXED { fract: 0, value: 0 };
    let one = FIXED { fract: 0, value: 1 };
    let matrix = MAT2 {
        eM11: one,
        eM12: zero,
        eM21: zero,
        eM22: one,
    };
    let mut metrics: GLYPHMETRICS = unsafe { std::mem::zeroed() };
    let format = GGO_GRAY8_BITMAP | GGO_GLYPH_INDEX;
    let index = u32::from(glyph.id.0);
    let size = unsafe { GetGlyphOutlineW(dc, index, format, &mut metrics, 0, null_mut(), &matrix) };
    if size == 0 || size == GDI_ERROR as u32 {
        return None;
    }
    let mut buffer = vec![0_u8; size as usize];
    let read = unsafe {
        GetGlyphOutlineW(
            dc,
            index,
            format,
            &mut metrics,
            size,
            buffer.as_mut_ptr().cast(),
            &matrix,
        )
    };
    let width = metrics.gmBlackBoxX as usize;
    let height = metrics.gmBlackBoxY as usize;
    let stride = width.checked_add(3)? & !3;
    if width == 0 || height == 0 || read != size || stride.checked_mul(height)? > buffer.len() {
        return None;
    }
    let pixels = buffer
        .chunks_exact(stride)
        .take(height)
        .flat_map(|row| {
            row[..width]
                .iter()
                .map(|value| coverage((*value).min(GDI_GRAY_LEVEL_MAX)))
        })
        .collect();
    let origin = metrics.gmptGlyphOrigin;
    OutlinedGlyph::from_coverage(
        glyph.clone(),
        glyph.position + point(origin.x as f32, -origin.y as f32),
        [metrics.gmBlackBoxX, metrics.gmBlackBoxY],
        pixels,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_latin_and_cjk_use_native_masks_without_reflow() {
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let directory = std::path::PathBuf::from(root).join("Fonts");
        install();
        for (filename, sample) in [
            ("segoeui.ttf", "Signal 1.0 Hz"),
            ("segoeuib.ttf", "Signal 1.0 Hz"),
            ("msyh.ttc", "数据处理"),
            ("msyhbd.ttc", "数据处理"),
        ] {
            let Ok(bytes) = std::fs::read(directory.join(filename)) else {
                continue;
            };
            let font = FontVec::try_from_vec(bytes.clone()).unwrap();
            let native = ab_glyph::FontArc::from(FontVec::try_from_vec(bytes).unwrap());
            let rasterizer = make_rasterizer(&font, false, gray_atlas_coverage()).unwrap();
            let em_ratio = font.height_unscaled() / font.units_per_em().unwrap();
            for ppem in [12.0_f32, 15.0, 18.0, 24.0] {
                let size = (ppem * em_ratio).round();
                let mut outline_solid = 0;
                let mut hinted_solid = 0;
                for character in sample
                    .chars()
                    .filter(|character| !character.is_whitespace())
                {
                    let id = font.glyph_id(character);
                    assert_eq!(font.h_advance_unscaled(id), native.h_advance_unscaled(id));
                    let glyph = id.with_scale_and_position(size, point(0.0, 0.0));
                    let hint = rasterizer(&glyph)
                        .unwrap_or_else(|| panic!("{filename} {character} at {ppem}px"));
                    font.outline_glyph(glyph)
                        .unwrap()
                        .draw(|_, _, value| outline_solid += usize::from(value >= 0.999));
                    hint.draw(|_, _, value| hinted_solid += usize::from(value >= 0.999));
                }
                println!(
                    "{filename} {ppem}px fully covered pixels: {outline_solid} -> {hinted_solid}"
                );
                if ppem == 12.0 {
                    assert!(hinted_solid > outline_solid, "{filename}");
                }
            }
            let large = font
                .glyph_id(sample.chars().next().unwrap())
                .with_scale_and_position(36.0 * em_ratio, point(0.0, 0.0));
            assert!(rasterizer(&large).is_none());
        }
    }

    #[test]
    fn c1_glyphs_reach_window_in_rgb_and_image_exports_in_grayscale() {
        use crate::software_backend::{SoftwareCanvas, SoftwareTextures};
        use egui::{pos2, vec2, Align2, Color32, Pos2, Rect};

        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let directory = std::path::PathBuf::from(root).join("Fonts");
        let mut gdi = GdiRasterizer::new();
        let mut max_error = 0;
        for (filename, bold, character) in [
            ("segoeui.ttf", false, 'R'),
            ("segoeuib.ttf", true, 'R'),
            ("simsun.ttc", false, '据'),
            ("simsun.ttc", true, '据'),
        ] {
            let Ok(bytes) = std::fs::read(directory.join(filename)) else {
                continue;
            };
            let font = FontVec::try_from_vec(bytes).unwrap();
            let face = Arc::new(gdi_face(&font).unwrap());
            for (ppem, dark) in [(12, false), (15, true)] {
                let size = ppem as f32;
                let scale = (size * font.height_unscaled() / font.units_per_em().unwrap()).round();
                let glyph = font
                    .glyph_id(character)
                    .with_scale_and_position(scale, point(0.0, 0.0));
                let mask = gdi.draw_cleartype(&face, ppem, &glyph).unwrap();
                let mut expected_image = egui::FontImage::new([
                    mask.px_bounds().width() as usize,
                    mask.px_bounds().height() as usize,
                ]);
                mask.draw(|x, y, coverage| expected_image[(x as usize, y as usize)] = coverage);
                let expected = eframe::egui_glow::font_texels(&expected_image, true)
                    .map(|(texel, _)| [texel[0], texel[1], texel[2]]);

                let ctx = egui::Context::default();
                crate::theme::install_cjk_fonts(&ctx);
                let (foreground, background) = if dark {
                    (Color32::WHITE, Color32::BLACK)
                } else {
                    (Color32::BLACK, Color32::WHITE)
                };
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(64.0, 48.0));
                let output = ctx.run(
                    egui::RawInput {
                        screen_rect: Some(screen),
                        ..Default::default()
                    },
                    |ctx| {
                        let font_id = if bold {
                            crate::theme::bold_font(ctx, size)
                        } else {
                            egui::FontId::proportional(size)
                        };
                        ctx.debug_painter().text(
                            pos2(16.0, 12.0),
                            Align2::LEFT_TOP,
                            character,
                            font_id,
                            foreground,
                        );
                    },
                );
                let mut textures = SoftwareTextures::for_window();
                textures.apply_set(&output.textures_delta.set);
                let mut canvas = SoftwareCanvas::default();
                canvas.resize(64, 48);
                canvas.clear(background);
                let primitives = ctx.tessellate(output.shapes, 1.0);
                canvas.paint(&primitives, &textures, 1.0);
                let mut expected: Vec<_> = expected.filter(|&pixel| pixel != [0; 3]).collect();
                let mut actual: Vec<_> = canvas
                    .pixels
                    .iter()
                    .filter_map(|pixel| {
                        let [blue, green, red, _] = pixel.to_le_bytes();
                        let rgb =
                            [red, green, blue]
                                .map(|channel| if dark { channel } else { 255 - channel });
                        (rgb != [0; 3]).then_some(rgb)
                    })
                    .collect();
                expected.sort_unstable();
                actual.sort_unstable();
                assert_eq!(actual.len(), expected.len(), "{filename} {size}px");
                let error = actual
                    .iter()
                    .zip(&expected)
                    .flat_map(|(actual, expected)| actual.iter().zip(expected))
                    .map(|(actual, expected)| actual.abs_diff(*expected))
                    .max()
                    .unwrap();
                let subpixel_count = actual
                    .iter()
                    .filter(|pixel| pixel[0] != pixel[1] || pixel[1] != pixel[2])
                    .count();
                println!(
                    "{filename} {size}px: {subpixel_count} RGB edge pixels, max error {error}/255"
                );
                max_error = max_error.max(error);

                let mut textures = SoftwareTextures::default();
                textures.apply_set(&output.textures_delta.set);
                canvas.clear(background);
                canvas.paint(&primitives, &textures, 1.0);
                assert!(canvas.pixels.iter().all(|pixel| {
                    let [blue, green, red, _] = pixel.to_le_bytes();
                    red == green && green == blue
                }));
            }
        }
        assert!(
            max_error <= 1,
            "changed native edge coverage by up to {max_error}/255"
        );
    }
}
