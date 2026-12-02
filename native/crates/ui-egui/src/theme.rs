use egui::{Color32, Context, FontData, FontDefinitions, FontFamily, Frame, Margin, Rounding, Stroke, Style, Vec2, Visuals};

const HAS_BOLD_FONT_KEY: &str = "vna_has_cjk_bold";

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
                window_bg: Color32::from_rgb(0xEC, 0xF1, 0xF5),
                panel_bg: Color32::from_rgb(0xF7, 0xFA, 0xFC),
                card_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                plot_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                axis: Color32::from_rgb(0x33, 0x41, 0x55),
                grid_alpha: (0.30 * 255.) as u8,
                legend_bg: Color32::from_rgba_unmultiplied(255, 255, 255, 232),
                legend_border: Color32::from_rgb(0xCB, 0xD5, 0xE1),
                plot_workspace_bg: Color32::from_rgb(0xE6, 0xEC, 0xF2),
                cell_bg: Color32::from_rgb(0xE8, 0xEF, 0xF4),
                control_bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                border: Color32::from_rgb(0xCB, 0xD5, 0xE1),
                subtle_border: Color32::from_rgb(0xDD, 0xE6, 0xEE),
                text: Color32::from_rgb(0x0F, 0x17, 0x2A),
                muted_text: Color32::from_rgb(0x52, 0x62, 0x74),
                accent: Color32::from_rgb(0x0F, 0x6B, 0x78),
                accent_hover: Color32::from_rgb(0x0B, 0x55, 0x60),
                accent_soft: Color32::from_rgb(0xD6, 0xEC, 0xEF),
                success: Color32::from_rgb(0x16, 0x80, 0x5B),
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
            Self {
                dark: true,
                window_bg: Color32::from_rgb(0x0B, 0x10, 0x17),
                panel_bg: Color32::from_rgb(0x12, 0x1A, 0x25),
                card_bg: Color32::from_rgb(0x14, 0x1D, 0x29),
                plot_bg: Color32::from_rgb(0x0A, 0x0F, 0x16),
                axis: Color32::from_rgb(0xCB, 0xD5, 0xE1),
                grid_alpha: (0.26 * 255.) as u8,
                legend_bg: Color32::from_rgba_unmultiplied(15, 23, 36, 228),
                legend_border: Color32::from_rgb(0x33, 0x41, 0x55),
                plot_workspace_bg: Color32::from_rgb(0x0E, 0x15, 0x20),
                cell_bg: Color32::from_rgb(0x19, 0x24, 0x33),
                control_bg: Color32::from_rgb(0x1A, 0x25, 0x34),
                border: Color32::from_rgb(0x2A, 0x39, 0x4D),
                subtle_border: Color32::from_rgb(0x1E, 0x2B, 0x3B),
                text: Color32::from_rgb(0xE6, 0xEE, 0xF5),
                muted_text: Color32::from_rgb(0x8E, 0xA0, 0xB5),
                accent: Color32::from_rgb(0x38, 0xBD, 0xF8),
                accent_hover: Color32::from_rgb(0x0E, 0xA5, 0xE9),
                accent_soft: Color32::from_rgb(0x16, 0x35, 0x4A),
                success: Color32::from_rgb(0x34, 0xD3, 0x99),
                warning: Color32::from_rgb(0xF5, 0x9E, 0x0B),
                danger: Color32::from_rgb(0xF4, 0x3F, 0x5E),
                nav_bg: Color32::from_rgb(0x09, 0x11, 0x1A),
                nav_hover: Color32::from_rgb(0x15, 0x25, 0x36),
                nav_selected_bg: Color32::from_rgb(0x1A, 0x3A, 0x52),
                nav_selected_text: Color32::from_rgb(0xE6, 0xF6, 0xFF),
                nav_text: Color32::from_rgb(0xD5, 0xE3, 0xF0),
                nav_muted: Color32::from_rgb(0x78, 0x90, 0xA8),
            }
        }
    }
}

pub const LIGHT_TRACE_COLORS: [Color32; 12] = [
    Color32::from_rgb(0x00, 0x57, 0xD9), // Deep Royal Blue
    Color32::from_rgb(0xD9, 0x38, 0x1E), // Vermilion Red
    Color32::from_rgb(0x0D, 0x8A, 0x4E), // Forest Emerald
    Color32::from_rgb(0xD9, 0x77, 0x06), // Rich Amber Gold
    Color32::from_rgb(0xB8, 0x1D, 0x7A), // Deep Magenta-Rose
    Color32::from_rgb(0x00, 0x86, 0x99), // Deep Petrol Teal
    Color32::from_rgb(0x7A, 0x4B, 0x1E), // Warm Saddle Brown
    Color32::from_rgb(0x6B, 0x21, 0xA8), // Deep Plum
    Color32::from_rgb(0x4D, 0x7C, 0x0F), // Moss Olive
    Color32::from_rgb(0x33, 0x41, 0x55), // Charcoal Slate
    Color32::from_rgb(0xBE, 0x12, 0x3C), // Deep Crimson
    Color32::from_rgb(0x0F, 0x76, 0x6E), // Pine Cyan
];

pub const DARK_TRACE_COLORS: [Color32; 12] = [
    Color32::from_rgb(0x38, 0xBD, 0xF8), // Luminous Sky Blue
    Color32::from_rgb(0xFF, 0x6B, 0x6B), // Vivid Coral Red
    Color32::from_rgb(0x34, 0xD3, 0x99), // Bright Mint Emerald
    Color32::from_rgb(0xFB, 0xBF, 0x24), // Bright Solar Gold
    Color32::from_rgb(0xF4, 0x72, 0xB6), // Vivid Flamingo Pink
    Color32::from_rgb(0xFB, 0x92, 0x3C), // Luminous Tangerine
    Color32::from_rgb(0x2D, 0xD4, 0xBF), // Electric Turquoise
    Color32::from_rgb(0xC0, 0x84, 0xFC), // Bright Orchid
    Color32::from_rgb(0xA3, 0xE6, 0x35), // Neon Lime
    Color32::from_rgb(0xE2, 0xE8, 0xF0), // Crisp Silver White
    Color32::from_rgb(0xFD, 0xE0, 0x47), // Lemon Yellow
    Color32::from_rgb(0x60, 0xA5, 0xFA), // Periwinkle Sky
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TraceColorOverrides {
    pub light: std::collections::BTreeMap<usize, [u8; 3]>,
    pub dark: std::collections::BTreeMap<usize, [u8; 3]>,
}

struct TracePaletteState {
    overrides: TraceColorOverrides,
    revision: u64,
}

fn trace_colors_path() -> Option<std::path::PathBuf> {
    let dir = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())?;
    Some(dir.join("PythonVNA").join("NativePreview").join("trace_colors.json"))
}

fn parse_color_map(value: Option<&serde_json::Value>) -> std::collections::BTreeMap<usize, [u8; 3]> {
    let mut map = std::collections::BTreeMap::new();
    let Some(obj) = value.and_then(|v| v.as_object()) else {
        return map;
    };
    for (k, v) in obj {
        let Ok(slot) = k.parse::<usize>() else { continue };
        let Some(arr) = v.as_array() else { continue };
        if arr.len() == 3 {
            if let (Some(r), Some(g), Some(b)) = (arr[0].as_u64(), arr[1].as_u64(), arr[2].as_u64()) {
                if r <= 255 && g <= 255 && b <= 255 {
                    map.insert(slot, [r as u8, g as u8, b as u8]);
                }
            }
        }
    }
    map
}

fn serialize_color_map(map: &std::collections::BTreeMap<usize, [u8; 3]>) -> serde_json::Map<String, serde_json::Value> {
    let mut obj = serde_json::Map::new();
    for (&slot, &[r, g, b]) in map {
        obj.insert(slot.to_string(), serde_json::json!([r, g, b]));
    }
    obj
}

pub fn load_trace_colors_from(path: &std::path::Path) -> TraceColorOverrides {
    let Ok(bytes) = std::fs::read(path) else {
        return TraceColorOverrides::default();
    };
    let Ok(doc) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return TraceColorOverrides::default();
    };
    TraceColorOverrides {
        light: parse_color_map(doc.get("light")),
        dark: parse_color_map(doc.get("dark")),
    }
}

pub fn save_trace_colors_to(path: &std::path::Path, overrides: &TraceColorOverrides) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let doc = serde_json::json!({
        "version": 1,
        "light": serialize_color_map(&overrides.light),
        "dark": serialize_color_map(&overrides.dark),
    });
    let data = serde_json::to_vec_pretty(&doc)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    vna_formats::session::atomic_write(path, |file| {
        use std::io::Write;
        file.write_all(&data)?;
        Ok(())
    })
    .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e.to_string()))
}

fn trace_palette_store() -> &'static std::sync::RwLock<TracePaletteState> {
    static STORE: std::sync::OnceLock<std::sync::RwLock<TracePaletteState>> = std::sync::OnceLock::new();
    STORE.get_or_init(|| {
        let overrides = if cfg!(test) {
            TraceColorOverrides::default()
        } else {
            trace_colors_path()
                .map(|path| load_trace_colors_from(&path))
                .unwrap_or_default()
        };
        std::sync::RwLock::new(TracePaletteState { overrides, revision: 1 })
    })
}

fn hsl_to_color32(hue_deg: f32, sat: f32, light: f32) -> Color32 {
    let h = hue_deg.rem_euclid(360.0) / 60.0;
    let c = (1.0 - (2.0 * light - 1.0).abs()) * sat;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r1, g1, b1) = if h < 1.0 {
        (c, x, 0.0)
    } else if h < 2.0 {
        (x, c, 0.0)
    } else if h < 3.0 {
        (0.0, c, x)
    } else if h < 4.0 {
        (0.0, x, c)
    } else if h < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = light - c * 0.5;
    Color32::from_rgb(
        ((r1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((g1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
        ((b1 + m).clamp(0.0, 1.0) * 255.0).round() as u8,
    )
}

pub fn default_trace_color(index: usize, dark: bool) -> Color32 {
    let table = if dark { &DARK_TRACE_COLORS } else { &LIGHT_TRACE_COLORS };
    if let Some(&color) = table.get(index) {
        return color;
    }
    // Golden-angle hue progression generates distinct, non-repeating high-contrast colors for 12+ curves.
    let step = (index - table.len()) as f32;
    let hue = (step * 137.50776 + 23.0) % 360.0;
    let band = (index - table.len()) % 3;
    if dark {
        let sat = [0.88_f32, 0.78, 0.94][band];
        let light = [0.68_f32, 0.78, 0.58][band];
        hsl_to_color32(hue, sat, light)
    } else {
        let sat = [0.78_f32, 0.68, 0.85][band];
        let light = [0.38_f32, 0.48, 0.30][band];
        hsl_to_color32(hue, sat, light)
    }
}

pub fn trace_color(index: usize, dark: bool) -> Color32 {
    if let Ok(guard) = trace_palette_store().read() {
        let map = if dark { &guard.overrides.dark } else { &guard.overrides.light };
        if let Some(&[r, g, b]) = map.get(&index) {
            return Color32::from_rgb(r, g, b);
        }
    }
    default_trace_color(index, dark)
}

pub fn trace_palette_revision() -> u64 {
    trace_palette_store()
        .read()
        .map(|guard| guard.revision)
        .unwrap_or(1)
}

pub fn trace_slot_for_color(color: Color32, dark: bool) -> Option<usize> {
    let rgb = [color.r(), color.g(), color.b()];
    let max_override = trace_palette_store()
        .read()
        .ok()
        .and_then(|guard| {
            let map = if dark { &guard.overrides.dark } else { &guard.overrides.light };
            map.keys().next_back().copied()
        })
        .unwrap_or(0);
    let search_limit = (max_override + 1).max(64);
    (0..search_limit).find(|&slot| {
        let c = trace_color(slot, dark);
        [c.r(), c.g(), c.b()] == rgb
    })
}

pub fn set_trace_color(index: usize, dark: bool, color: Color32) {
    let rgb = [color.r(), color.g(), color.b()];
    let snapshot = if let Ok(mut guard) = trace_palette_store().write() {
        let default = default_trace_color(index, dark);
        let map = if dark { &mut guard.overrides.dark } else { &mut guard.overrides.light };
        if rgb == [default.r(), default.g(), default.b()] {
            map.remove(&index);
        } else {
            map.insert(index, rgb);
        }
        guard.revision = guard.revision.wrapping_add(1);
        Some(guard.overrides.clone())
    } else {
        None
    };
    if !cfg!(test) {
        if let (Some(path), Some(overrides)) = (trace_colors_path(), snapshot) {
            let _ = save_trace_colors_to(&path, &overrides);
        }
    }
}

pub fn reset_trace_colors(dark: bool) {
    let snapshot = if let Ok(mut guard) = trace_palette_store().write() {
        let map = if dark { &mut guard.overrides.dark } else { &mut guard.overrides.light };
        if !map.is_empty() {
            map.clear();
            guard.revision = guard.revision.wrapping_add(1);
        }
        Some(guard.overrides.clone())
    } else {
        None
    };
    if !cfg!(test) {
        if let (Some(path), Some(overrides)) = (trace_colors_path(), snapshot) {
            let _ = save_trace_colors_to(&path, &overrides);
        }
    }
}

pub fn has_custom_trace_colors(dark: bool) -> bool {
    trace_palette_store()
        .read()
        .map(|guard| {
            let map = if dark { &guard.overrides.dark } else { &guard.overrides.light };
            !map.is_empty()
        })
        .unwrap_or(false)
}

pub(crate) fn trace_color_index(label: &str) -> usize {
    use std::sync::OnceLock;
    static NI_CHANNEL: OnceLock<regex::Regex> = OnceLock::new();
    static DISPLAY_CHANNEL: OnceLock<regex::Regex> = OnceLock::new();
    let normalized = label.replace('\\', "/").split_whitespace().collect::<Vec<_>>().join(" ");
    let primary = normalized.rsplit_once("->").or_else(|| normalized.rsplit_once('→'))
        .map(|(_, response)| response)
        .unwrap_or_else(|| normalized.split(['/', '|', '←']).next().unwrap_or_default())
        .trim();
    let primary = if primary.is_empty() { normalized.as_str() } else { primary };
    let number = |pattern: &regex::Regex| pattern.captures(primary)
        .and_then(|captures| captures.get(1))
        .and_then(|digits| digits.as_str().parse::<usize>().ok());
    if let Some(index) = number(NI_CHANNEL.get_or_init(|| regex::Regex::new(r"(?i)\b(?:ai|ao)\s*([0-9]+)\b").unwrap())) {
        return index;
    }
    if let Some(channel) = number(DISPLAY_CHANNEL.get_or_init(|| regex::Regex::new(r"(?i)(?:ch|channel|通道)\s*([0-9]+)").unwrap()))
        .or_else(|| primary.parse().ok().filter(|_| primary.bytes().all(|byte| byte.is_ascii_digit())))
    {
        return channel.saturating_sub(1);
    }
    (normalized.to_lowercase().chars().fold(0_u32, |digest, character| {
        digest.wrapping_mul(131).wrapping_add(character as u32)
    }) as usize) % LIGHT_TRACE_COLORS.len()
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

fn load_cached_cjk_fonts(prefer_song: bool) -> &'static (FontDefinitions, bool) {
    static SONG: std::sync::OnceLock<(FontDefinitions, bool)> = std::sync::OnceLock::new();
    static BASELINE: std::sync::OnceLock<(FontDefinitions, bool)> = std::sync::OnceLock::new();
    let cache = if prefer_song { &SONG } else { &BASELINE };
    cache.get_or_init(|| {
        let mut fonts = FontDefinitions::default();
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let directory = std::path::PathBuf::from(windows).join("Fonts");
        let mut prop_chain = Vec::new();
        if let Ok(bytes) = std::fs::read(directory.join("segoeui.ttf")) {
            fonts.font_data.insert("ui_latin".to_owned(), FontData::from_owned(bytes));
            prop_chain.push("ui_latin".to_owned());
        }
        let cjk_candidates = [
            "msyh.ttc",
            "msyh.ttf",
            "simhei.ttf",
            "simsun.ttc",
            "arial.ttf",
            "tahoma.ttf",
        ];
        let mut uses_song = false;
        for path in prefer_song.then_some("simsun.ttc").into_iter().chain(cjk_candidates) {
            if let Ok(bytes) = std::fs::read(directory.join(path)) {
                fonts.font_data.insert("cjk_ui".to_owned(), FontData::from_owned(bytes));
                prop_chain.push("cjk_ui".to_owned());
                fonts.families.entry(FontFamily::Monospace).or_default().push("cjk_ui".to_owned());
                uses_song = prefer_song && path == "simsun.ttc";
                break;
            }
        }
        if !prop_chain.is_empty() {
            let entry = fonts.families.entry(FontFamily::Proportional).or_default();
            for (idx, name) in prop_chain.into_iter().enumerate() {
                entry.insert(idx, name);
            }
        }
        let mono_candidates = ["consola.ttf", "lucon.ttf", "cour.ttf"];
        for path in mono_candidates {
            if let Ok(bytes) = std::fs::read(directory.join(path)) {
                fonts.font_data.insert("mono_ui".to_owned(), FontData::from_owned(bytes));
                fonts.families.entry(FontFamily::Monospace).or_default().insert(0, "mono_ui".to_owned());
                break;
            }
        }
        let mut bold_chain = Vec::new();
        if let Ok(bytes) = std::fs::read(directory.join("segoeuib.ttf")) {
            fonts.font_data.insert("ui_latin_bold".to_owned(), FontData::from_owned(bytes));
            bold_chain.push("ui_latin_bold".to_owned());
        }
        let bold_candidates = ["msyhbd.ttc", "msyhbd.ttf", "arialbd.ttf"];
        if !uses_song {
            for path in bold_candidates {
                if let Ok(bytes) = std::fs::read(directory.join(path)) {
                    fonts.font_data.insert("cjk_bold".to_owned(), FontData::from_owned(bytes));
                    bold_chain.push("cjk_bold".to_owned());
                    break;
                }
            }
        }
        let loaded_bold = !bold_chain.is_empty();
        if loaded_bold {
            let mut chain = fonts
                .families
                .get(&FontFamily::Proportional)
                .cloned()
                .unwrap_or_default();
            for (idx, name) in bold_chain.into_iter().enumerate() {
                chain.insert(idx, name);
            }
            fonts.families.insert(FontFamily::Name("cjk_bold".into()), chain);
        }
        plot_typography::install(&mut fonts, &directory);
        (fonts, loaded_bold)
    })
}

pub fn install_cjk_fonts(ctx: &Context) {
    install_fonts(ctx, true);
}

#[cfg(feature = "font-demo")]
pub(crate) fn install_font_demo_baseline(ctx: &Context) {
    install_fonts(ctx, false);
}

fn install_fonts(ctx: &Context, prefer_song: bool) {
    crate::windows_font_hinting::install();
    let (fonts, loaded_bold) = load_cached_cjk_fonts(prefer_song);
    ctx.data_mut(|data| data.insert_temp(egui::Id::new(HAS_BOLD_FONT_KEY), *loaded_bold));
    ctx.set_fonts(fonts.clone());
}

pub fn bold_font(ctx: &Context, size: f32) -> egui::FontId {
    let has_bold = ctx.data(|data| data.get_temp::<bool>(egui::Id::new(HAS_BOLD_FONT_KEY)).unwrap_or(false));
    let family = if has_bold {
        FontFamily::Name("cjk_bold".into())
    } else {
        FontFamily::Proportional
    };
    egui::FontId::new(size, family)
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
    visuals.selection.bg_fill = if dark {
        Color32::from_rgb(37, 93, 140)
    } else {
        Color32::from_rgb(99, 169, 231)
    };
    visuals.selection.stroke = Stroke::new(1.0, p.accent);
    visuals.hyperlink_color = p.accent;
    visuals.window_rounding = Rounding::same(8.0);
    visuals.menu_rounding = Rounding::same(6.0);
    visuals.window_stroke = Stroke::new(1.0, p.border);
    let shadow_alpha = if dark { 80 } else { 28 };
    visuals.window_shadow = egui::epaint::Shadow {
        offset: Vec2::new(0.0, 4.0),
        blur: 14.0,
        spread: 0.0,
        color: Color32::from_black_alpha(shadow_alpha),
    };
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: Vec2::new(0.0, 2.0),
        blur: 8.0,
        spread: 0.0,
        color: Color32::from_black_alpha(shadow_alpha),
    };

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
    // Use crisp integer font pixel sizes so strokes align cleanly on 100% DPI (1.0x) monitors.
    style.text_styles.insert(egui::TextStyle::Small, egui::FontId::proportional(11.0));
    style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(12.0));
    style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(12.0));
    style.text_styles.insert(egui::TextStyle::Monospace, egui::FontId::monospace(12.0));
    style.text_styles.insert(egui::TextStyle::Heading, bold_font(ctx, 15.0));
    ctx.tessellation_options_mut(|opts| {
        opts.round_text_to_pixels = true;
        opts.feathering_size_in_pixels = 0.85;
    });
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.window_margin = Margin::same(10.0);
    style.spacing.interact_size = Vec2::new(36.0, 24.0);
    style.spacing.combo_width = 128.0;
    let mut scroll = egui::style::ScrollStyle::solid();
    scroll.bar_width = 9.0;
    scroll.handle_min_length = 24.0;
    scroll.bar_inner_margin = 3.0;
    scroll.bar_outer_margin = 1.0;
    scroll.floating = false;
    scroll.foreground_color = true;
    style.spacing.scroll = scroll;
    ctx.set_style(style);
}

pub fn card_frame(p: Palette) -> Frame {
    Frame::none()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0, p.subtle_border))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::symmetric(12.0, 10.0))
}

pub(crate) const DIALOG_BACKDROP: Color32 = Color32::from_black_alpha(64);

pub(crate) fn dialog_frame(style: &Style) -> Frame {
    let p = Palette::of(style.visuals.dark_mode);
    Frame::window(style)
        .fill(p.panel_bg)
        .stroke(Stroke::new(1., p.border))
        .rounding(Rounding::same(6.))
        .inner_margin(Margin::same(10.))
}

pub(crate) fn dialog_window<'a>(ctx: &Context, title: impl Into<egui::WidgetText>) -> egui::Window<'a> {
    egui::Window::new(title)
        .collapsible(false)
        .frame(dialog_frame(&ctx.style()))
}

pub(crate) fn modal_backdrop(ctx: &Context, dialog_id: egui::Id) {
    let screen = ctx.screen_rect();
    egui::Area::new(dialog_id.with("backdrop"))
        .order(egui::Order::Middle)
        .movable(false)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
            ui.painter().rect_filled(rect, 0., DIALOG_BACKDROP);
        });
    ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, dialog_id));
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

fn solid_tone_button(
    ui: &mut egui::Ui,
    text: &str,
    idle: Color32,
    hover: Color32,
    active: Color32,
) -> egui::Response {
    let saved = ui.visuals().widgets.clone();
    {
        let visuals = ui.visuals_mut();
        visuals.widgets.inactive.weak_bg_fill = idle;
        visuals.widgets.inactive.bg_fill = idle;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, hover);
        visuals.widgets.hovered.weak_bg_fill = hover;
        visuals.widgets.hovered.bg_fill = hover;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, hover);
        visuals.widgets.active.weak_bg_fill = active;
        visuals.widgets.active.bg_fill = active;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, active);
    }
    let resp = ui
        .add(
            egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).strong())
                .rounding(Rounding::same(5.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    ui.visuals_mut().widgets = saved;
    resp
}

pub fn primary_button(ui: &mut egui::Ui, text: &str, p: Palette) -> egui::Response {
    let active = p.accent_hover.gamma_multiply(0.9);
    solid_tone_button(ui, text, p.accent, p.accent_hover, active)
}

pub(crate) fn primary_action(text: &str, p: Palette) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).strong())
        .fill(p.accent)
        .stroke(Stroke::new(1.0, p.accent_hover))
        .rounding(Rounding::same(5.0))
}

pub(crate) fn centered_button(
    ui: &mut egui::Ui,
    size: Vec2,
    enabled: bool,
    button: egui::Button<'_>,
) -> egui::Response {
    let resp = ui.add_enabled(enabled, |ui: &mut egui::Ui| ui.add_sized(size, button));
    if enabled {
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        resp
    }
}

pub fn toolbar_divider(ui: &mut egui::Ui, p: Palette) {
    let height = ui.spacing().interact_size.y.max(20.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(6.0, height), egui::Sense::hover());
    ui.painter().vline(
        rect.center().x,
        (rect.top() + 4.0)..=(rect.bottom() - 4.0),
        Stroke::new(1.0, p.subtle_border),
    );
}

pub fn section_disclosure(
    ui: &mut egui::Ui,
    open: bool,
    title: &str,
    p: Palette,
) -> egui::Response {
    let width = ui.available_width().max(48.0);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 22.0), egui::Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, Rounding::same(4.0), p.accent_soft.gamma_multiply(0.55));
    }
    let c = egui::pos2(rect.left() + 8.0, rect.center().y);
    let tri = if open {
        vec![
            egui::pos2(c.x - 4.0, c.y - 2.0),
            egui::pos2(c.x + 4.0, c.y - 2.0),
            egui::pos2(c.x, c.y + 3.0),
        ]
    } else {
        vec![
            egui::pos2(c.x - 2.0, c.y - 4.0),
            egui::pos2(c.x + 3.0, c.y),
            egui::pos2(c.x - 2.0, c.y + 4.0),
        ]
    };
    ui.painter().add(egui::Shape::convex_polygon(tri, p.accent, Stroke::NONE));
    ui.painter().text(
        egui::pos2(rect.left() + 18.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        title,
        bold_font(ui.ctx(), 12.0),
        p.text,
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
#[test]
fn wide_action_label_centers_in_columns_and_rows_at_both_scales() {
    for scale in [1., 2.] {
        let ctx = Context::default();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(960., 600.))),
            ..Default::default()
        };
        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
            .native_pixels_per_point = Some(scale);
        let mut buttons = Vec::new();
        let size = Vec2::new(112., 30.);
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.columns(2, |cols| {
                    let column = Vec2::new(cols[0].available_width(), size.y);
                    buttons.push(centered_button(&mut cols[0], column, true, egui::Button::new("Plot")));
                });
                ui.horizontal(|ui| {
                    buttons.push(centered_button(ui, size, false, egui::Button::new("Delete")));
                });
            });
        });
        for (button, label) in buttons.iter().zip(["Plot", "Delete"]) {
            let center = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label =>
                    Some(text.pos + text.galley.size() * 0.5),
                _ => None,
            }).expect("button label");
            assert!((center - button.rect.center()).length() <= 1., "{label} at {scale}x");
            assert_eq!(button.rect.height(), size.y);
            assert!(button.rect.width() >= size.x);
        }
        assert!(buttons[0].enabled());
        assert!(!buttons[1].enabled());
    }
}

pub fn danger_button(ui: &mut egui::Ui, text: &str, p: Palette) -> egui::Response {
    let hover = p.danger.gamma_multiply(0.88);
    let active = p.danger.gamma_multiply(0.76);
    solid_tone_button(ui, text, p.danger, hover, active)
}

pub fn section_title(ui: &mut egui::Ui, title: &str, subtitle: Option<&str>, p: Palette) {
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(title).font(bold_font(ui.ctx(), 14.5)).color(p.text));
        if let Some(sub) = subtitle {
            ui.label(egui::RichText::new(sub).size(11.5).color(p.muted_text));
        }
    });
}

#[allow(dead_code)]
pub fn group_box_frame(p: Palette) -> Frame {
    Frame::none()
        .fill(p.card_bg)
        .stroke(Stroke::new(1.0, p.subtle_border))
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
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin { left: 6.0, right: 6.0, top: 2.0, bottom: 1.0 })
}

pub fn legacy_panel_header(ui: &mut egui::Ui, title: &str, p: Palette) {
    let w = ui.available_width().max(40.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, ui.spacing().interact_size.y), egui::Sense::hover());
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

pub fn legacy_control_bar(ui: &mut egui::Ui, text: &str, p: Palette) {
    let size = Vec2::new(ui.available_width().max(24.0), ui.spacing().interact_size.y);
    legacy_cell(ui, size, text, p);
}

fn legacy_cell(ui: &mut egui::Ui, size: Vec2, text: &str, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 4.0, p.cell_bg);
    ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text,
        egui::FontId::proportional(11.0), p.text);
}

pub fn legacy_number_row(ui: &mut egui::Ui, min: &str, max: &str, height: f32, value: egui::DragValue<'_>, p: Palette) {
    let width = ui.available_width();
    ui.horizontal(|ui| {
        let edge = (width * 0.24).clamp(25.0, 40.0);
        legacy_cell(ui, Vec2::new(edge, height), min, p);
        ui.add_sized([(width - 2.0 * (edge + ui.spacing().item_spacing.x)).max(30.0), height], value);
        legacy_cell(ui, Vec2::new(edge, height), max, p);
    });
}

pub fn legacy_slider(ui: &mut egui::Ui, slider: egui::Slider<'_>, p: Palette) -> egui::Response {
    ui.scope(|ui| {
        let width = ui.available_width();
        let spacing = ui.spacing_mut();
        spacing.slider_width = width;
        spacing.slider_rail_height = 0.0;
        spacing.interact_size.y = 16.0;
        let visuals = ui.visuals_mut();
        visuals.widgets.inactive.bg_fill = p.success;
        for widget in [&mut visuals.widgets.inactive, &mut visuals.widgets.hovered, &mut visuals.widgets.active] {
            widget.rounding = Rounding::same(2.0);
            widget.expansion = 0.0;
            widget.fg_stroke = Stroke::new(1.0, p.border);
        }
        visuals.widgets.hovered.bg_fill = p.success;
        visuals.widgets.active.bg_fill = p.success;
        // Insert the rail behind egui's focused/dragged handle.
        let rail = ui.painter().add(egui::Shape::Noop);
        let response = ui.add(slider.show_value(false).handle_shape(egui::style::HandleShape::Rect { aspect_ratio: 0.72 }));
        let track = egui::Rect::from_center_size(response.rect.center(), Vec2::new(width, 14.0));
        ui.painter().set(rail, egui::Shape::rect_filled(track, 6.0, p.window_bg));
        ui.painter().rect_stroke(track, 6.0, Stroke::new(1.0, p.border));
        response
    }).inner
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

pub(crate) fn success_toggle(active: bool, text: &str, p: Palette) -> egui::Button<'_> {
    if active {
        egui::Button::new(egui::RichText::new(text).color(Color32::WHITE).strong())
            .fill(p.success)
            .stroke(Stroke::new(1.0, p.success))
            .rounding(Rounding::same(5.0))
    } else {
        egui::Button::new(egui::RichText::new(text).color(p.text))
            .fill(p.control_bg)
            .stroke(Stroke::new(1.0, p.border))
            .rounding(Rounding::same(5.0))
    }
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

fn tab_button(ui: &mut egui::Ui, active: bool, text: &str, p: Palette) -> egui::Response {
    let text_color = if active { p.accent } else { p.muted_text };
    let fill = if active { p.card_bg } else { Color32::TRANSPARENT };
    let mut font = egui::TextStyle::Button.resolve(ui.style());
    font.size = 12.5;
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, text_color);
    let padding = ui.spacing().button_padding;
    let mut size = galley.size() + 2. * padding;
    size.y = size.y.max(ui.spacing().interact_size.y);
    let sense = egui::Sense { focusable: active, ..egui::Sense::click() };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, text));
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        painter.rect_filled(rect, Rounding { nw: 5., ne: 5., sw: 0., se: 0. }, fill);
        // The Latin and CJK fonts have different ascenders and descenders.
        // Center the visible glyphs instead of the font's line box.
        let center_y = galley.mesh_bounds.center().y;
        let pos = egui::pos2(rect.left() + padding.x, rect.center().y - center_y);
        painter.galley(pos, galley, text_color);
        if active {
            painter.hline((rect.left() + 2.)..=(rect.right() - 2.), rect.bottom() - 1., Stroke::new(2., p.accent));
        }
    }
    response
}

pub(crate) fn tab_group<T: Copy + Eq, const N: usize>(
    ui: &mut egui::Ui,
    selected: T,
    tabs: [(T, &str); N],
    p: Palette,
) -> T {
    let responses = tabs.map(|(value, text)| tab_button(ui, selected == value, text, p));
    let clicked = responses.iter().position(egui::Response::clicked);
    let focused = clicked.or_else(|| responses.iter().position(egui::Response::has_focus));
    let Some(index) = focused else { return selected; };
    let destination = if clicked.is_some() {
        Some(index)
    } else if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)) {
        Some(index.saturating_sub(1))
    } else if ui.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)) {
        Some((index + 1).min(N - 1))
    } else {
        None
    };
    let target = &responses[destination.unwrap_or(index)];
    if !target.has_focus() {
        target.request_focus();
        // egui installs the key filter after the widget has held focus for a frame.
        ui.ctx().request_repaint();
    }
    ui.memory_mut(|memory| memory.set_focus_lock_filter(target.id, egui::EventFilter {
        horizontal_arrows: true,
        ..Default::default()
    }));
    destination.map_or(selected, |index| tabs[index].0)
}

pub fn group_label_above(ui: &mut egui::Ui, text: &str, p: Palette) {
    ui.label(egui::RichText::new(text).size(11.5).strong().color(p.text));
}
