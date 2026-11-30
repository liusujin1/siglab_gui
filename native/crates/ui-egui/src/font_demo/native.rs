use super::{Color32, ColorImage, Palette, LINES};
use std::ptr::{null_mut, NonNull};
use vna_core::{Error, Result};
use windows_sys::{
    w,
    Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, GdiFlush,
        GetTextFaceW, SelectObject, SetBkMode, SetTextColor, TextOutW, ANTIALIASED_QUALITY,
        BITMAPINFO, BI_RGB, CLEARTYPE_QUALITY, DEFAULT_CHARSET, DIB_RGB_COLORS, HBITMAP, HDC,
        NONANTIALIASED_QUALITY, OUT_TT_ONLY_PRECIS, TRANSPARENT,
    },
};

pub(super) const GRAYSCALE: u8 = ANTIALIASED_QUALITY;
pub(super) const CLEARTYPE: u8 = CLEARTYPE_QUALITY;
pub(super) const MONOCHROME: u8 = NONANTIALIASED_QUALITY;

#[derive(Clone, Copy)]
pub(super) enum ChineseFace {
    YaHei,
    Song,
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    pixels: NonNull<u32>,
}

impl Surface {
    fn new(width: usize, height: usize) -> Option<Self> {
        let dc = unsafe { CreateCompatibleDC(0) };
        if dc == 0 {
            return None;
        }
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader.biSize = std::mem::size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = width as i32;
        info.bmiHeader.biHeight = -(height as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = null_mut();
        let bitmap = unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, 0, 0) };
        let Some(pixels) = NonNull::new(bits.cast()).filter(|_| bitmap != 0) else {
            unsafe { DeleteDC(dc) };
            if bitmap != 0 {
                unsafe { DeleteObject(bitmap) };
            }
            return None;
        };
        let surface = Self { dc, bitmap, pixels };
        let previous = unsafe { SelectObject(dc, bitmap) };
        if previous == 0 || previous == -1 || unsafe { SetBkMode(dc, TRANSPARENT as i32) } == 0 {
            return None;
        }
        Some(surface)
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
        }
    }
}

pub(super) fn draw(
    width: usize,
    height: usize,
    scale: f32,
    palette: Palette,
    quality: u8,
    chinese: ChineseFace,
) -> Result<Option<ColorImage>> {
    let surface = Surface::new(width, height)
        .ok_or_else(|| Error::Invalid("无法创建 Windows 绘字样本".into()))?;
    let bg = palette.card_bg;
    let fill = u32::from_le_bytes([bg.b(), bg.g(), bg.r(), 0]);
    for index in 0..width * height {
        unsafe { surface.pixels.as_ptr().add(index).write(fill) };
    }

    for (index, line) in LINES.iter().enumerate() {
        let use_song = line.chinese && matches!(chinese, ChineseFace::Song);
        let family = match (line.chinese, chinese) {
            (true, ChineseFace::Song) => w!("SimSun"),
            (true, ChineseFace::YaHei) => w!("Microsoft YaHei"),
            (false, _) => w!("Segoe UI"),
        };
        let weight = if line.bold && !use_song { 700 } else { 400 };
        let font = unsafe {
            CreateFontW(
                -((line.points() * scale).round() as i32),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET.into(),
                OUT_TT_ONLY_PRECIS.into(),
                0,
                quality.into(),
                0,
                family,
            )
        };
        if font == 0 {
            return Err(Error::Invalid("无法创建 Windows 样本字体".into()));
        }
        let color = line.color(palette, false);
        let color_ref = u32::from_le_bytes([color.r(), color.g(), color.b(), 0]);
        let text: Vec<u16> = line.text.encode_utf16().collect();
        let (drawn, missing_song) = unsafe {
            let previous = SelectObject(surface.dc, font);
            let success = previous != 0 && previous != -1;
            let missing_song = success && use_song && !is_song_selected(surface.dc);
            let drawn = if success && !missing_song {
                SetTextColor(surface.dc, color_ref);
                TextOutW(
                    surface.dc,
                    (5.0 * scale).round() as i32,
                    (line.top(index) * scale).round() as i32,
                    text.as_ptr(),
                    text.len() as i32,
                ) != 0
            } else {
                false
            };
            if success {
                SelectObject(surface.dc, previous);
            }
            DeleteObject(font);
            (drawn, missing_song)
        };
        if missing_song {
            return Ok(None);
        }
        if !drawn {
            return Err(Error::Invalid("Windows 绘字样本生成失败".into()));
        }
    }
    if unsafe { GdiFlush() } == 0 {
        return Err(Error::Invalid("Windows 绘字样本提交失败".into()));
    }
    let pixels = unsafe { std::slice::from_raw_parts(surface.pixels.as_ptr(), width * height) };
    Ok(Some(ColorImage {
        size: [width, height],
        pixels: pixels
            .iter()
            .map(|pixel| {
                let [blue, green, red, _] = pixel.to_le_bytes();
                Color32::from_rgb(red, green, blue)
            })
            .collect(),
    }))
}

fn is_song_selected(dc: HDC) -> bool {
    let mut name = [0; 32];
    if unsafe { GetTextFaceW(dc, name.len() as i32, name.as_mut_ptr()) } == 0 {
        return false;
    }
    let end = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(name.len());
    let name = String::from_utf16_lossy(&name[..end]);
    name.eq_ignore_ascii_case("SimSun") || name == "宋体"
}
