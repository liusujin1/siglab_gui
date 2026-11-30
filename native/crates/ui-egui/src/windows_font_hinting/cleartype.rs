use ab_glyph::{pack_subpixel_coverage, point, Glyph, OutlinedGlyph};
use std::ptr::{null, null_mut, NonNull};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, ExtTextOutW, GdiFlush,
    SelectObject, SetBkMode, SetTextAlign, SetTextColor, BITMAPINFO, BI_RGB, DIB_RGB_COLORS,
    ETO_GLYPH_INDEX, GDI_ERROR, HBITMAP, HDC, TA_BASELINE, TRANSPARENT,
};

const SIDE: usize = 64;
const BASELINE: i32 = 32;

pub(super) struct GlyphBitmap {
    pub(super) dc: HDC,
    bitmap: HBITMAP,
    pixels: NonNull<u32>,
}

impl GlyphBitmap {
    pub(super) fn new() -> Option<Self> {
        let dc = unsafe { CreateCompatibleDC(0) };
        if dc == 0 {
            return None;
        }
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader.biSize = std::mem::size_of_val(&info.bmiHeader) as u32;
        info.bmiHeader.biWidth = SIDE as i32;
        info.bmiHeader.biHeight = -(SIDE as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB;
        let mut bits = null_mut();
        let bitmap = unsafe { CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, 0, 0) };
        let Some(pixels) = NonNull::new(bits.cast()).filter(|_| bitmap != 0) else {
            unsafe {
                DeleteDC(dc);
                if bitmap != 0 {
                    DeleteObject(bitmap);
                }
            }
            return None;
        };
        let surface = Self { dc, bitmap, pixels };
        let previous = unsafe { SelectObject(dc, bitmap) };
        if previous == 0 || previous == -1 {
            return None;
        }
        if unsafe {
            SetBkMode(dc, TRANSPARENT as i32) == 0
                || SetTextAlign(dc, TA_BASELINE) == GDI_ERROR as u32
                || SetTextColor(dc, 0) == u32::MAX
        } {
            return None;
        }
        Some(surface)
    }

    pub(super) fn draw(
        &mut self,
        glyph: &Glyph,
        gray_coverage: impl Fn(u8) -> f32,
    ) -> Option<OutlinedGlyph> {
        unsafe { std::slice::from_raw_parts_mut(self.pixels.as_ptr(), SIDE * SIDE) }
            .fill(0x00ff_ffff);
        if unsafe {
            ExtTextOutW(
                self.dc,
                BASELINE,
                BASELINE,
                ETO_GLYPH_INDEX,
                null(),
                &glyph.id.0,
                1,
                null(),
            ) == 0
                || GdiFlush() == 0
        } {
            return None;
        }
        let pixels = unsafe { std::slice::from_raw_parts(self.pixels.as_ptr(), SIDE * SIDE) };
        let (mut left, mut top, mut right, mut bottom) = (SIDE, SIDE, 0, 0);
        for (index, &pixel) in pixels.iter().enumerate() {
            if pixel & 0x00ff_ffff != 0x00ff_ffff {
                let x = index % SIDE;
                let y = index / SIDE;
                left = left.min(x);
                top = top.min(y);
                right = right.max(x + 1);
                bottom = bottom.max(y + 1);
            }
        }
        if right <= left
            || bottom <= top
            || left == 0
            || top == 0
            || right == SIDE
            || bottom == SIDE
        {
            return None;
        }
        let mut coverage = Vec::with_capacity((right - left) * (bottom - top));
        for row in pixels.chunks_exact(SIDE).take(bottom).skip(top) {
            coverage.extend(row[left..right].iter().map(|pixel| {
                let [blue, green, red, _] = pixel.to_le_bytes();
                if red == green && green == blue {
                    gray_coverage(255 - red)
                } else {
                    pack_subpixel_coverage([255 - red, 255 - green, 255 - blue])
                }
            }));
        }
        OutlinedGlyph::from_coverage(
            glyph.clone(),
            glyph.position + point(left as f32 - BASELINE as f32, top as f32 - BASELINE as f32),
            [(right - left) as u32, (bottom - top) as u32],
            coverage,
        )
    }
}

impl Drop for GlyphBitmap {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.bitmap);
        }
    }
}
