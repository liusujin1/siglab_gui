use crate::app::VnaEguiApp;
use egui::{Color32, ColorImage, FullOutput, Pos2, Rect, TextureId, ViewportCommand, ViewportId, ViewportInfo};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{
    collections::HashMap,
    ffi::{c_void, CStr},
    sync::Arc,
    time::{Duration, Instant},
};
use vna_core::{library::Library, Error, Result};
use vna_ui::Options;
use windows_sys::{
    w,
    Win32::{
        Foundation::HWND,
        Graphics::Gdi::{
            GetDC, ReleaseDC, SetDIBitsToDevice,
            BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HDC,
        },
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP},
    },
};
use winit::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoop, EventLoopBuilder, EventLoopWindowTarget},
    window::Window,
};

pub(crate) const SOFTWARE_RENDER_ENV: &str = "VNA_SOFTWARE_RENDER";

#[derive(Debug, Clone, Copy)]
enum UserEvent {
    Repaint(ViewportId, Duration),
    #[cfg(test)]
    ExitTest,
}

pub(crate) fn software_render_requested() -> bool {
    if std::env::args().any(|a| a == "--software-render") {
        return true;
    }
    std::env::var(SOFTWARE_RENDER_ENV).ok().is_some_and(|v| {
        let trimmed = v.trim();
        trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("yes")
    })
}

pub(crate) fn should_use_software_renderer() -> bool {
    software_render_requested() || !system_supports_opengl2()
}

pub(crate) fn is_opengl_startup_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("opengl")
        || lower.contains("egui_glow")
        || lower.contains("glutin")
        || lower.contains("wgl")
        || lower.contains("shader")
        || lower.contains("gl context")
}

pub(crate) fn relaunch_with_software_renderer() -> Result<()> {
    let exe = std::env::current_exe()?;
    let status = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env(SOFTWARE_RENDER_ENV, "1")
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "软件渲染回退进程异常退出（退出码 {:?}）",
            status.code()
        )))
    }
}

pub(crate) fn parse_gl_major_version(version: &str) -> Option<u32> {
    let trimmed = version.trim();
    let start = trimmed.find(|c: char| c.is_ascii_digit())?;
    let digits: String = trimmed[start..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u32>().ok()
}

pub(crate) fn system_supports_opengl2() -> bool {
    const GL_RENDERER: u32 = 0x1F01;
    const GL_VERSION: u32 = 0x1F02;
    const PFD_DOUBLEBUFFER: u32 = 0x0000_0001;
    const PFD_DRAW_TO_WINDOW: u32 = 0x0000_0004;
    const PFD_SUPPORT_OPENGL: u32 = 0x0000_0020;
    const PFD_TYPE_RGBA: u8 = 0;
    const PFD_MAIN_PLANE: u8 = 0;

    #[repr(C)]
    struct PixelFormatDescriptor {
        n_size: u16,
        n_version: u16,
        dw_flags: u32,
        i_pixel_type: u8,
        c_color_bits: u8,
        c_red_bits: u8,
        c_red_shift: u8,
        c_green_bits: u8,
        c_green_shift: u8,
        c_blue_bits: u8,
        c_blue_shift: u8,
        c_alpha_bits: u8,
        c_alpha_shift: u8,
        c_accum_bits: u8,
        c_accum_red_bits: u8,
        c_accum_green_bits: u8,
        c_accum_blue_bits: u8,
        c_accum_alpha_bits: u8,
        c_depth_bits: u8,
        c_stencil_bits: u8,
        c_aux_buffers: u8,
        i_layer_type: u8,
        b_reserved: u8,
        dw_layer_mask: u32,
        dw_visible_mask: u32,
        dw_damage_mask: u32,
    }

    type Hglrc = isize;
    type ChoosePixelFormatFn = unsafe extern "system" fn(HDC, *const PixelFormatDescriptor) -> i32;
    type SetPixelFormatFn = unsafe extern "system" fn(HDC, i32, *const PixelFormatDescriptor) -> i32;
    type WglCreateContextFn = unsafe extern "system" fn(HDC) -> Hglrc;
    type WglMakeCurrentFn = unsafe extern "system" fn(HDC, Hglrc) -> i32;
    type WglDeleteContextFn = unsafe extern "system" fn(Hglrc) -> i32;
    type WglGetProcAddressFn = unsafe extern "system" fn(*const u8) -> *const c_void;
    type GlGetStringFn = unsafe extern "system" fn(u32) -> *const u8;

    let Ok(gdi) = Library::system("gdi32.dll") else {
        return false;
    };
    let Ok(lib) = Library::system("opengl32.dll") else {
        return false;
    };
    unsafe {
        let Ok(choose_pixel_format): Result<ChoosePixelFormatFn> = gdi.symbol(b"ChoosePixelFormat\0") else {
            return false;
        };
        let Ok(set_pixel_format): Result<SetPixelFormatFn> = gdi.symbol(b"SetPixelFormat\0") else {
            return false;
        };
        let Ok(wgl_create): Result<WglCreateContextFn> = lib.symbol(b"wglCreateContext\0") else {
            return false;
        };
        let Ok(wgl_make_current): Result<WglMakeCurrentFn> = lib.symbol(b"wglMakeCurrent\0") else {
            return false;
        };
        let Ok(wgl_delete): Result<WglDeleteContextFn> = lib.symbol(b"wglDeleteContext\0") else {
            return false;
        };
        let Ok(wgl_get_proc): Result<WglGetProcAddressFn> = lib.symbol(b"wglGetProcAddress\0") else {
            return false;
        };
        let Ok(gl_get_string): Result<GlGetStringFn> = lib.symbol(b"glGetString\0") else {
            return false;
        };

        let hwnd = CreateWindowExW(
            0,
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            0,
            0,
            0,
            std::ptr::null(),
        );
        if hwnd == 0 {
            return false;
        }
        let hdc = GetDC(hwnd);
        if hdc == 0 {
            DestroyWindow(hwnd);
            return false;
        }

        let mut pfd: PixelFormatDescriptor = std::mem::zeroed();
        pfd.n_size = std::mem::size_of::<PixelFormatDescriptor>() as u16;
        pfd.n_version = 1;
        pfd.dw_flags = PFD_DRAW_TO_WINDOW | PFD_SUPPORT_OPENGL | PFD_DOUBLEBUFFER;
        pfd.i_pixel_type = PFD_TYPE_RGBA;
        pfd.c_color_bits = 24;
        pfd.c_alpha_bits = 8;
        pfd.i_layer_type = PFD_MAIN_PLANE;

        let mut supported = false;
        let fmt = choose_pixel_format(hdc, &pfd);
        if fmt != 0 && set_pixel_format(hdc, fmt, &pfd) != 0 {
            let hglrc = wgl_create(hdc);
            if hglrc != 0 {
                if wgl_make_current(hdc, hglrc) != 0 {
                    let ver_ptr = gl_get_string(GL_VERSION);
                    let ren_ptr = gl_get_string(GL_RENDERER);
                    let version_ok = !ver_ptr.is_null()
                        && CStr::from_ptr(ver_ptr.cast())
                            .to_str()
                            .ok()
                            .and_then(parse_gl_major_version)
                            .is_some_and(|major| major >= 2);
                    let not_gdi_generic = ren_ptr.is_null()
                        || CStr::from_ptr(ren_ptr.cast())
                            .to_str()
                            .ok()
                            .map_or(true, |r| !r.to_ascii_lowercase().contains("gdi generic"));
                    let shader_proc = wgl_get_proc(b"glCreateShader\0".as_ptr()) as isize;
                    let has_shaders = !matches!(shader_proc, 0 | 1 | 2 | 3 | -1);
                    supported = version_ok && not_gdi_generic && has_shaders;
                    let _ = wgl_make_current(0, 0);
                }
                let _ = wgl_delete(hglrc);
            }
        }
        ReleaseDC(hwnd, hdc);
        DestroyWindow(hwnd);
        supported
    }
}

struct SoftTexture {
    width: usize,
    height: usize,
    /// Premultiplied sRGBA `[r, g, b, a]` pixels in row-major order.
    pixels: Vec<[u8; 4]>,
    linear: bool,
    subpixel: bool,
}

impl SoftTexture {
    fn sample_nearest(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [255, 255, 255, 255];
        }
        let tx = ((u.clamp(0.0, 1.0) * self.width as f32).floor() as isize)
            .clamp(0, self.width as isize - 1) as usize;
        let ty = ((v.clamp(0.0, 1.0) * self.height as f32).floor() as isize)
            .clamp(0, self.height as isize - 1) as usize;
        self.pixels[ty * self.width + tx]
    }

    fn sample(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [255, 255, 255, 255];
        }
        if !self.linear {
            return self.sample_nearest(u, v);
        }
        let fx = (u.clamp(0.0, 1.0) * self.width as f32 - 0.5).clamp(0.0, (self.width - 1) as f32);
        let fy = (v.clamp(0.0, 1.0) * self.height as f32 - 0.5).clamp(0.0, (self.height - 1) as f32);
        let x0 = fx as usize;
        let y0 = fy as usize;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let wx = ((fx - x0 as f32) * 256.0).round() as u32;
        let wy = ((fy - y0 as f32) * 256.0).round() as u32;
        if wx == 0 && wy == 0 {
            return self.pixels[y0 * self.width + x0];
        }
        let inv_wx = 256 - wx;
        let inv_wy = 256 - wy;
        let w00 = inv_wx * inv_wy;
        let w10 = wx * inv_wy;
        let w01 = inv_wx * wy;
        let w11 = wx * wy;
        let p00 = self.pixels[y0 * self.width + x0];
        let p10 = self.pixels[y0 * self.width + x1];
        let p01 = self.pixels[y1 * self.width + x0];
        let p11 = self.pixels[y1 * self.width + x1];
        [
            ((p00[0] as u32 * w00 + p10[0] as u32 * w10 + p01[0] as u32 * w01 + p11[0] as u32 * w11 + 32768) >> 16) as u8,
            ((p00[1] as u32 * w00 + p10[1] as u32 * w10 + p01[1] as u32 * w01 + p11[1] as u32 * w11 + 32768) >> 16) as u8,
            ((p00[2] as u32 * w00 + p10[2] as u32 * w10 + p01[2] as u32 * w01 + p11[2] as u32 * w11 + 32768) >> 16) as u8,
            ((p00[3] as u32 * w00 + p10[3] as u32 * w10 + p01[3] as u32 * w01 + p11[3] as u32 * w11 + 32768) >> 16) as u8,
        ]
    }
}

#[derive(Default)]
pub(crate) struct SoftwareTextures {
    map: HashMap<TextureId, SoftTexture>,
    window: bool,
}

impl SoftwareTextures {
    pub(crate) fn for_window() -> Self {
        Self {
            window: true,
            ..Self::default()
        }
    }

    pub(crate) fn apply_set(&mut self, set: &[(TextureId, egui::epaint::ImageDelta)]) {
        for (id, delta) in set {
            let mut subpixel = false;
            let (w, h, src_pixels): (usize, usize, Vec<[u8; 4]>) = match &delta.image {
                egui::ImageData::Color(image) => (
                    image.size[0],
                    image.size[1],
                    image.pixels.iter().map(|c| c.to_array()).collect(),
                ),
                egui::ImageData::Font(image) => (
                    image.size[0],
                    image.size[1],
                    eframe::egui_glow::font_texels(image, self.window)
                        .map(|(texel, rgb)| {
                            subpixel |= rgb;
                            texel
                        })
                        .collect(),
                ),
            };
            let linear = delta.options.magnification == egui::TextureFilter::Linear;
            if let Some([px, py]) = delta.pos {
                if let Some(existing) = self.map.get_mut(id) {
                    existing.linear = linear;
                    existing.subpixel |= subpixel;
                    for row in 0..h {
                        let dy = py + row;
                        if dy >= existing.height {
                            break;
                        }
                        let dst_start = dy * existing.width + px;
                        let copy_w = w.min(existing.width.saturating_sub(px));
                        let src_start = row * w;
                        existing.pixels[dst_start..dst_start + copy_w]
                            .copy_from_slice(&src_pixels[src_start..src_start + copy_w]);
                    }
                    continue;
                }
            }
            self.map.insert(
                *id,
                SoftTexture {
                    width: w,
                    height: h,
                    pixels: src_pixels,
                    linear,
                    subpixel,
                },
            );
        }
    }

    pub(crate) fn apply_free(&mut self, free: &[TextureId]) {
        for id in free {
            self.map.remove(id);
        }
    }
}

#[inline]
fn blend_texel(dst: u32, color: [u8; 4], texel: [u8; 4], subpixel: bool) -> u32 {
    if !subpixel || (texel[0] == texel[3] && texel[1] == texel[3] && texel[2] == texel[3]) {
        return blend_premul_over_opaque(dst, mul_premul(color, texel));
    }
    let blend = |source: u8, background: u8, coverage: u8| {
        let coverage = u32::from(coverage);
        let alpha = (coverage * u32::from(color[3]) + 127) / 255;
        let mixed = (u32::from(source) * coverage + u32::from(background) * (255 - alpha) + 127) / 255;
        mixed.min(255) as u8
    };
    pack_bgra(
        blend(color[0], (dst >> 16) as u8, texel[0]),
        blend(color[1], (dst >> 8) as u8, texel[1]),
        blend(color[2], dst as u8, texel[2]),
    )
}

#[inline(always)]
fn pack_bgra(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

#[inline(always)]
fn mul_premul(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    [
        ((u32::from(a[0]) * u32::from(b[0]) + 127) / 255) as u8,
        ((u32::from(a[1]) * u32::from(b[1]) + 127) / 255) as u8,
        ((u32::from(a[2]) * u32::from(b[2]) + 127) / 255) as u8,
        ((u32::from(a[3]) * u32::from(b[3]) + 127) / 255) as u8,
    ]
}

#[inline(always)]
fn blend_premul_over_opaque(dst: u32, src: [u8; 4]) -> u32 {
    let sa = u32::from(src[3]);
    if sa == 0 {
        return dst;
    }
    if sa == 255 {
        return pack_bgra(src[0], src[1], src[2]);
    }
    let inv_a = 255 - sa;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;
    let r = (u32::from(src[0]) + (dr * inv_a + 127) / 255).min(255) as u8;
    let g = (u32::from(src[1]) + (dg * inv_a + 127) / 255).min(255) as u8;
    let b = (u32::from(src[2]) + (db * inv_a + 127) / 255).min(255) as u8;
    pack_bgra(r, g, b)
}

#[derive(Default)]
pub(crate) struct SoftwareCanvas {
    pub(crate) width: usize,
    pub(crate) height: usize,
    /// Top-down 32-bit BGRA framebuffer (`0xFFRRGGBB` in little-endian u32).
    pub(crate) pixels: Vec<u32>,
}

impl SoftwareCanvas {
    pub(crate) fn resize(&mut self, width: usize, height: usize) {
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            self.pixels.resize(width.saturating_mul(height), 0xFFFF_FFFF);
        }
    }

    pub(crate) fn clear(&mut self, color: Color32) {
        self.pixels.fill(pack_bgra(color.r(), color.g(), color.b()));
    }

    pub(crate) fn paint(
        &mut self,
        primitives: &[egui::ClippedPrimitive],
        textures: &SoftwareTextures,
        pixels_per_point: f32,
    ) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        for clipped in primitives {
            let egui::epaint::Primitive::Mesh(mesh) = &clipped.primitive else {
                continue;
            };
            if mesh.indices.len() < 3 || mesh.vertices.is_empty() {
                continue;
            }
            let clip = clip_rect_px(clipped.clip_rect, pixels_per_point, self.width, self.height);
            if clip.x0 >= clip.x1 || clip.y0 >= clip.y1 {
                continue;
            }
            let tex = textures.map.get(&mesh.texture_id);
            let mut idx = 0usize;
            while idx + 2 < mesh.indices.len() {
                // Fast path: axis-aligned quads (2 consecutive triangles sharing a diagonal),
                // which covers nearly all egui panels, borders, buttons, and 100% of text glyphs.
                if idx + 5 < mesh.indices.len() {
                    if let Some(quad) = detect_axis_aligned_quad(
                        &mesh.vertices,
                        &mesh.indices[idx..idx + 6],
                        pixels_per_point,
                    ) {
                        self.paint_quad(&quad, tex, clip);
                        idx += 6;
                        continue;
                    }
                }
                let i0 = mesh.indices[idx] as usize;
                let i1 = mesh.indices[idx + 1] as usize;
                let i2 = mesh.indices[idx + 2] as usize;
                if i0 < mesh.vertices.len() && i1 < mesh.vertices.len() && i2 < mesh.vertices.len() {
                    self.paint_triangle(
                        &mesh.vertices[i0],
                        &mesh.vertices[i1],
                        &mesh.vertices[i2],
                        tex,
                        clip,
                        pixels_per_point,
                    );
                }
                idx += 3;
            }
        }
    }

    fn paint_quad(&mut self, quad: &AxisQuad, tex: Option<&SoftTexture>, clip: ClipPx) {
        let x0 = (quad.min_x.round() as i32).max(clip.x0);
        let y0 = (quad.min_y.round() as i32).max(clip.y0);
        let x1 = (quad.max_x.round() as i32).min(clip.x1);
        let y1 = (quad.max_y.round() as i32).min(clip.y1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let ux0 = x0 as usize;
        let ux1 = x1 as usize;
        let solid_uv = (quad.u1 - quad.u0).abs() < 1e-6 && (quad.v1 - quad.v0).abs() < 1e-6;
        if solid_uv || tex.is_none() {
            let texel = tex.map_or([255, 255, 255, 255], |t| t.sample_nearest(quad.u0, quad.v0));
            let src = mul_premul(quad.color, texel);
            if src[3] == 0 {
                return;
            }
            if src[3] == 255 {
                let packed = pack_bgra(src[0], src[1], src[2]);
                for y in y0 as usize..y1 as usize {
                    let row = &mut self.pixels[y * self.width..y * self.width + self.width];
                    row[ux0..ux1].fill(packed);
                }
            } else {
                for y in y0 as usize..y1 as usize {
                    let row = &mut self.pixels[y * self.width..y * self.width + self.width];
                    for px in &mut row[ux0..ux1] {
                        *px = blend_premul_over_opaque(*px, src);
                    }
                }
            }
            return;
        }

        let tex = tex.unwrap();
        let inv_dx = 1.0 / (quad.max_x - quad.min_x).max(1e-6);
        let inv_dy = 1.0 / (quad.max_y - quad.min_y).max(1e-6);
        let du_dx = (quad.u1 - quad.u0) * inv_dx;
        let dv_dy = (quad.v1 - quad.v0) * inv_dy;

        // Ultra-fast 1:1 texel-aligned glyph blit path (standard crisp egui text).
        let texel_step_x = du_dx * tex.width as f32;
        let texel_step_y = dv_dy * tex.height as f32;
        let aligned_1to1 = (texel_step_x - 1.0).abs() < 1e-3 && (texel_step_y - 1.0).abs() < 1e-3;

        if aligned_1to1 {
            let base_tx = ((quad.u0 + (x0 as f32 + 0.5 - quad.min_x) * du_dx) * tex.width as f32).floor() as i32;
            let base_ty = ((quad.v0 + (y0 as f32 + 0.5 - quad.min_y) * dv_dy) * tex.height as f32).floor() as i32;
            let tw = tex.width as i32;
            let th = tex.height as i32;
            let c = quad.color;
            for (dy, y) in (y0..y1).enumerate() {
                let ty = (base_ty + dy as i32).clamp(0, th - 1) as usize;
                let tex_row = &tex.pixels[ty * tex.width..ty * tex.width + tex.width];
                let dst_row = &mut self.pixels[y as usize * self.width..y as usize * self.width + self.width];
                for (dx, x) in (ux0..ux1).enumerate() {
                    let tx = (base_tx + dx as i32).clamp(0, tw - 1) as usize;
                    let texel = tex_row[tx];
                    if texel[3] == 0 {
                        continue;
                    }
                    dst_row[x] = blend_texel(dst_row[x], c, texel, tex.subpixel);
                }
            }
            return;
        }

        let c = quad.color;
        for y in y0..y1 {
            let v = quad.v0 + (y as f32 + 0.5 - quad.min_y) * dv_dy;
            let dst_row = &mut self.pixels[y as usize * self.width..y as usize * self.width + self.width];
            for x in ux0..ux1 {
                let u = quad.u0 + (x as f32 + 0.5 - quad.min_x) * du_dx;
                let texel = tex.sample(u, v);
                if texel[3] == 0 {
                    continue;
                }
                dst_row[x] = blend_texel(dst_row[x], c, texel, tex.subpixel);
            }
        }
    }

    fn paint_triangle(
        &mut self,
        v0: &egui::epaint::Vertex,
        v1: &egui::epaint::Vertex,
        v2: &egui::epaint::Vertex,
        tex: Option<&SoftTexture>,
        clip: ClipPx,
        ppp: f32,
    ) {
        let p0 = Pos2::new(v0.pos.x * ppp, v0.pos.y * ppp);
        let mut p1 = Pos2::new(v1.pos.x * ppp, v1.pos.y * ppp);
        let mut p2 = Pos2::new(v2.pos.x * ppp, v2.pos.y * ppp);
        let c0 = v0.color.to_array();
        let mut c1 = v1.color.to_array();
        let mut c2 = v2.color.to_array();
        let uv0 = v0.uv;
        let mut uv1 = v1.uv;
        let mut uv2 = v2.uv;

        let mut area = edge(p0, p1, p2);
        if area.abs() < 1e-4 {
            return;
        }
        if area < 0.0 {
            std::mem::swap(&mut p1, &mut p2);
            std::mem::swap(&mut c1, &mut c2);
            std::mem::swap(&mut uv1, &mut uv2);
            area = -area;
        }

        let min_x = (p0.x.min(p1.x).min(p2.x).floor() as i32).max(clip.x0);
        let min_y = (p0.y.min(p1.y).min(p2.y).floor() as i32).max(clip.y0);
        let max_x = (p0.x.max(p1.x).max(p2.x).ceil() as i32).min(clip.x1);
        let max_y = (p0.y.max(p1.y).max(p2.y).ceil() as i32).min(clip.y1);
        if min_x >= max_x || min_y >= max_y {
            return;
        }

        let inv_area = 1.0 / area;
        // Edge step increments for (p1->p2), (p2->p0), (p0->p1).
        let a0 = p1.y - p2.y;
        let b0 = p2.x - p1.x;
        let a1 = p2.y - p0.y;
        let b1 = p0.x - p2.x;
        let a2 = p0.y - p1.y;
        let b2 = p1.x - p0.x;

        // Top-left fill convention bias so shared edges neither double-blend nor leave cracks.
        let bias0 = if is_top_left(p1, p2) { 0.0 } else { -1e-5 };
        let bias1 = if is_top_left(p2, p0) { 0.0 } else { -1e-5 };
        let bias2 = if is_top_left(p0, p1) { 0.0 } else { -1e-5 };

        let start_x = min_x as f32 + 0.5;
        let start_y = min_y as f32 + 0.5;
        let mut row_w0 = edge(p1, p2, Pos2::new(start_x, start_y)) + bias0;
        let mut row_w1 = edge(p2, p0, Pos2::new(start_x, start_y)) + bias1;
        let mut row_w2 = edge(p0, p1, Pos2::new(start_x, start_y)) + bias2;

        let uniform_color = c0 == c1 && c1 == c2;
        let uniform_uv = (uv0.x - uv1.x).abs() < 1e-6
            && (uv1.x - uv2.x).abs() < 1e-6
            && (uv0.y - uv1.y).abs() < 1e-6
            && (uv1.y - uv2.y).abs() < 1e-6;

        if uniform_color && (uniform_uv || tex.is_none()) {
            let texel = tex.map_or([255, 255, 255, 255], |t| t.sample_nearest(uv0.x, uv0.y));
            let src = mul_premul(c0, texel);
            if src[3] == 0 {
                return;
            }
            for y in min_y..max_y {
                let mut w0 = row_w0;
                let mut w1 = row_w1;
                let mut w2 = row_w2;
                let dst_row = &mut self.pixels[y as usize * self.width..y as usize * self.width + self.width];
                for x in min_x as usize..max_x as usize {
                    if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                        dst_row[x] = blend_premul_over_opaque(dst_row[x], src);
                    }
                    w0 += a0;
                    w1 += a1;
                    w2 += a2;
                }
                row_w0 += b0;
                row_w1 += b1;
                row_w2 += b2;
            }
            return;
        }

        let const_texel = if uniform_uv || tex.is_none() {
            Some(tex.map_or([255, 255, 255, 255], |t| t.sample_nearest(uv0.x, uv0.y)))
        } else {
            None
        };

        for y in min_y..max_y {
            let mut w0 = row_w0;
            let mut w1 = row_w1;
            let mut w2 = row_w2;
            let dst_row = &mut self.pixels[y as usize * self.width..y as usize * self.width + self.width];
            for x in min_x as usize..max_x as usize {
                if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                    let l0 = w0 * inv_area;
                    let l1 = w1 * inv_area;
                    let l2 = (1.0 - l0 - l1).max(0.0);
                    let vc = if uniform_color {
                        c0
                    } else {
                        [
                            (c0[0] as f32 * l0 + c1[0] as f32 * l1 + c2[0] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                            (c0[1] as f32 * l0 + c1[1] as f32 * l1 + c2[1] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                            (c0[2] as f32 * l0 + c1[2] as f32 * l1 + c2[2] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                            (c0[3] as f32 * l0 + c1[3] as f32 * l1 + c2[3] as f32 * l2 + 0.5).clamp(0.0, 255.0) as u8,
                        ]
                    };
                    let texel = match const_texel {
                        Some(t) => t,
                        None => {
                            let u = uv0.x * l0 + uv1.x * l1 + uv2.x * l2;
                            let v = uv0.y * l0 + uv1.y * l1 + uv2.y * l2;
                            tex.unwrap().sample(u, v)
                        }
                    };
                    dst_row[x] = blend_texel(dst_row[x], vc, texel, tex.is_some_and(|tex| tex.subpixel));
                }
                w0 += a0;
                w1 += a1;
                w2 += a2;
            }
            row_w0 += b0;
            row_w1 += b1;
            row_w2 += b2;
        }
    }

    pub(crate) fn present_to_hwnd(&self, hwnd: HWND) {
        if hwnd == 0 || self.width == 0 || self.height == 0 {
            return;
        }
        unsafe {
            let hdc = GetDC(hwnd);
            if hdc == 0 {
                return;
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.width as i32,
                    biHeight: -(self.height as i32), // Top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: 0,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [std::mem::zeroed()],
            };
            SetDIBitsToDevice(
                hdc,
                0,
                0,
                self.width as u32,
                self.height as u32,
                0,
                0,
                0,
                self.height as u32,
                self.pixels.as_ptr().cast(),
                &bmi,
                DIB_RGB_COLORS,
            );
            ReleaseDC(hwnd, hdc);
        }
    }

    pub(crate) fn to_color_image(&self) -> ColorImage {
        let mut pixels = Vec::with_capacity(self.pixels.len());
        for &px in &self.pixels {
            let r = ((px >> 16) & 0xFF) as u8;
            let g = ((px >> 8) & 0xFF) as u8;
            let b = (px & 0xFF) as u8;
            pixels.push(Color32::from_rgb(r, g, b));
        }
        ColorImage {
            size: [self.width, self.height],
            pixels,
        }
    }
}

#[derive(Clone, Copy)]
struct ClipPx {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

fn clip_rect_px(rect: Rect, ppp: f32, width: usize, height: usize) -> ClipPx {
    ClipPx {
        x0: (rect.min.x * ppp).floor().max(0.0) as i32,
        y0: (rect.min.y * ppp).floor().max(0.0) as i32,
        x1: (rect.max.x * ppp).ceil().min(width as f32) as i32,
        y1: (rect.max.y * ppp).ceil().min(height as f32) as i32,
    }
}

struct AxisQuad {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    u0: f32,
    v0: f32,
    u1: f32,
    v1: f32,
    color: [u8; 4],
}

fn detect_axis_aligned_quad(
    vertices: &[egui::epaint::Vertex],
    indices: &[u32],
    ppp: f32,
) -> Option<AxisQuad> {
    let mut uniq = [0usize; 4];
    let mut count = 0usize;
    for &raw in indices {
        let idx = raw as usize;
        if idx >= vertices.len() {
            return None;
        }
        if !uniq[..count].contains(&idx) {
            if count == 4 {
                return None;
            }
            uniq[count] = idx;
            count += 1;
        }
    }
    if count != 4 {
        return None;
    }
    let vs = [
        &vertices[uniq[0]],
        &vertices[uniq[1]],
        &vertices[uniq[2]],
        &vertices[uniq[3]],
    ];
    let color = vs[0].color.to_array();
    if vs[1].color.to_array() != color || vs[2].color.to_array() != color || vs[3].color.to_array() != color {
        return None;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for v in vs {
        let x = v.pos.x * ppp;
        let y = v.pos.y * ppp;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    if max_x - min_x <= 0.01 || max_y - min_y <= 0.01 {
        return None;
    }
    let eps = 1e-3;
    let mut tl = None;
    let mut tr = None;
    let mut bl = None;
    let mut br = None;
    for v in vs {
        let x = v.pos.x * ppp;
        let y = v.pos.y * ppp;
        let left = (x - min_x).abs() <= eps;
        let right = (x - max_x).abs() <= eps;
        let top = (y - min_y).abs() <= eps;
        let bottom = (y - max_y).abs() <= eps;
        match (left, right, top, bottom) {
            (true, false, true, false) => tl = Some(v),
            (false, true, true, false) => tr = Some(v),
            (true, false, false, true) => bl = Some(v),
            (false, true, false, true) => br = Some(v),
            _ => return None,
        }
    }
    let (tl, tr, bl, br) = (tl?, tr?, bl?, br?);
    // Require axis-aligned UV mapping (no rotation/skew).
    if (tl.uv.y - tr.uv.y).abs() > 1e-5
        || (bl.uv.y - br.uv.y).abs() > 1e-5
        || (tl.uv.x - bl.uv.x).abs() > 1e-5
        || (tr.uv.x - br.uv.x).abs() > 1e-5
    {
        return None;
    }
    Some(AxisQuad {
        min_x,
        min_y,
        max_x,
        max_y,
        u0: tl.uv.x,
        v0: tl.uv.y,
        u1: br.uv.x,
        v1: br.uv.y,
        color,
    })
}

#[inline(always)]
fn edge(a: Pos2, b: Pos2, c: Pos2) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[inline(always)]
fn is_top_left(a: Pos2, b: Pos2) -> bool {
    let dy = b.y - a.y;
    let dx = b.x - a.x;
    dy < 0.0 || (dy == 0.0 && dx > 0.0)
}

pub(crate) fn window_hwnd(window: &winit::window::Window) -> Option<HWND> {
    let RawWindowHandle::Win32(handle) = window.window_handle().ok()?.as_raw() else {
        return None;
    };
    Some(handle.hwnd.get())
}

struct SoftwareWindow {
    window: Window,
    input: egui_winit::State,
    info: ViewportInfo,
    builder: egui::ViewportBuilder,
    callback: Option<Arc<egui::DeferredViewportUiCallback>>,
    canvas: SoftwareCanvas,
    redraw_at: Option<Instant>,
    pending_screenshot: Option<Arc<ColorImage>>,
    screenshot_requested: bool,
}

impl SoftwareWindow {
    fn new(ctx: &egui::Context, event_loop: &EventLoopWindowTarget<UserEvent>, id: ViewportId,
        builder: egui::ViewportBuilder,
    ) -> Result<Self> {
        let window = egui_winit::create_window(ctx, event_loop, &builder)
            .map_err(|error| Error::Invalid(format!("软件渲染窗口创建失败: {error}")))?;
        let input = egui_winit::State::new(ctx.clone(), id, event_loop,
            Some(window.scale_factor() as f32), Some(8192));
        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, ctx, &window);
        window.request_redraw();
        Ok(Self { window, input, info, builder, callback: None, canvas: SoftwareCanvas::default(),
            redraw_at: None, pending_screenshot: None, screenshot_requested: false })
    }

    fn request_repaint(&mut self, delay: Duration) {
        if delay.is_zero() {
            self.redraw_at = None;
            self.window.request_redraw();
        } else if let Some(deadline) = Instant::now().checked_add(delay) {
            self.redraw_at = Some(self.redraw_at.map_or(deadline, |old| old.min(deadline)));
        }
    }

    fn paint(&mut self, ctx: &egui::Context, textures: &SoftwareTextures, shapes: Vec<egui::epaint::ClippedShape>,
        pixels_per_point: f32,
    ) {
        let inner = self.window.inner_size();
        if inner.width == 0 || inner.height == 0 { return; }
        self.canvas.resize(inner.width as usize, inner.height as usize);
        self.canvas.clear(ctx.style().visuals.window_fill());
        let primitives = ctx.tessellate(shapes, pixels_per_point);
        self.canvas.paint(&primitives, textures, pixels_per_point);
        if let Some(hwnd) = window_hwnd(&self.window) {
            self.canvas.present_to_hwnd(hwnd);
        }
        if std::mem::take(&mut self.screenshot_requested) {
            self.pending_screenshot = Some(Arc::new(self.canvas.to_color_image()));
            self.request_repaint(Duration::ZERO);
        }
    }
}

pub(crate) fn run(startup: Options, viewport: egui::ViewportBuilder, entered: Instant) -> Result<()> {
    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build()
        .map_err(|error| Error::Invalid(format!("软件渲染事件循环初始化失败: {error}")))?;
    run_windows(event_loop, viewport, move |ctx| {
        let mut app = VnaEguiApp::new_with_context(ctx, startup, entered);
        move |ctx, hwnd| app.update_with_hwnd(ctx, hwnd, "software-gdi")
    })
}

fn run_windows<F>(
    event_loop: EventLoop<UserEvent>, viewport: egui::ViewportBuilder,
    initialize: impl FnOnce(&egui::Context) -> F,
) -> Result<()>
where F: FnMut(&egui::Context, Option<HWND>) + 'static,
{
    let proxy = event_loop.create_proxy();
    let ctx = egui::Context::default();
    ctx.set_embed_viewports(false);
    ctx.set_request_repaint_callback(move |info| {
        let _ = proxy.send_event(UserEvent::Repaint(info.viewport_id, info.delay));
    });
    let root = SoftwareWindow::new(&ctx, &event_loop, ViewportId::ROOT, viewport)?;
    let root_hwnd = window_hwnd(&root.window);
    let mut windows = HashMap::from([(ViewportId::ROOT, root)]);
    let mut show_root = initialize(&ctx);
    let mut textures = SoftwareTextures::for_window();

    event_loop.run(move |event, elwt| match event {
        #[cfg(test)]
        Event::UserEvent(UserEvent::ExitTest) => elwt.exit(),
        Event::UserEvent(UserEvent::Repaint(id, delay)) => {
            if let Some(window) = windows.get_mut(&id) { window.request_repaint(delay); }
        }
        Event::WindowEvent { window_id, event } => {
            let Some(id) = windows.iter().find_map(|(&id, window)| (window.window.id() == window_id).then_some(id))
            else { return; };
            let window = windows.get_mut(&id).unwrap();
            if matches!(event, WindowEvent::CloseRequested) {
                window.info.events.push(egui::ViewportEvent::Close);
                window.request_repaint(Duration::ZERO);
                return;
            }
            if !matches!(event, WindowEvent::RedrawRequested) {
                let response = window.input.on_window_event(&window.window, &event);
                if response.repaint || matches!(event, WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                    | WindowEvent::Focused(_) | WindowEvent::Moved(_))
                {
                    window.request_repaint(Duration::ZERO);
                }
                return;
            }

            window.redraw_at = None;
            egui_winit::update_viewport_info(&mut window.info, &ctx, &window.window);
            let close_requested = window.info.close_requested();
            let callback = window.callback.clone();
            let mut raw = window.input.take_egui_input(&window.window);
            if let Some(image) = window.pending_screenshot.take() {
                raw.events.push(egui::Event::Screenshot { viewport_id: id, image });
            }
            raw.viewports = windows.iter().map(|(&id, window)| (id, window.info.clone())).collect();
            windows.get_mut(&id).unwrap().info.events.clear();
            let FullOutput { platform_output, textures_delta, shapes, pixels_per_point, viewport_output } =
                ctx.run(raw, |ctx| {
                    if id == ViewportId::ROOT {
                        show_root(ctx, root_hwnd);
                    } else if let Some(callback) = &callback {
                        callback(ctx);
                    }
                });

            let window = windows.get_mut(&id).unwrap();
            window.input.handle_platform_output(&window.window, platform_output);
            let root_commands = viewport_output.get(&ViewportId::ROOT).map(|out| &out.commands[..]).unwrap_or(&[]);
            let cancel_close = root_commands.iter().any(|command| matches!(command, ViewportCommand::CancelClose));
            if root_commands.iter().any(|command| matches!(command, ViewportCommand::Close))
                || (id == ViewportId::ROOT && close_requested && !cancel_close)
            {
                elwt.exit();
                return;
            }

            textures.apply_set(&textures_delta.set);
            for (&viewport_id, output) in &viewport_output {
                if viewport_id != ViewportId::ROOT && output.viewport_ui_cb.is_none() { continue; }
                if let std::collections::hash_map::Entry::Vacant(entry) = windows.entry(viewport_id) {
                    match SoftwareWindow::new(&ctx, elwt, viewport_id, output.builder.clone()) {
                        Ok(window) => { entry.insert(window); }
                        Err(error) => {
                            eprintln!("{error}");
                            ctx.set_embed_viewports(true);
                            ctx.request_repaint_of(ViewportId::ROOT);
                            continue;
                        }
                    }
                }
                let window = windows.get_mut(&viewport_id).unwrap();
                window.info.parent = (viewport_id != ViewportId::ROOT).then_some(output.parent);
                window.callback.clone_from(&output.viewport_ui_cb);
                let (commands, _) = window.builder.patch(output.builder.clone());
                egui_winit::process_viewport_commands(&ctx, &mut window.info,
                    commands.into_iter().chain(output.commands.iter().cloned()),
                    &window.window, window.window.has_focus(), &mut window.screenshot_requested);
                if !output.commands.is_empty() {
                    window.request_repaint(Duration::ZERO);
                } else if viewport_id == id && output.repaint_delay < Duration::from_secs(3600) {
                    window.request_repaint(output.repaint_delay);
                }
            }
            if let Some(window) = windows.get_mut(&id) {
                window.paint(&ctx, &textures, shapes, pixels_per_point);
            }
            textures.apply_free(&textures_delta.free);
            windows.retain(|id, _| *id == ViewportId::ROOT || viewport_output.contains_key(id));
        }
        Event::AboutToWait => {
            let now = Instant::now();
            for window in windows.values_mut() {
                if window.redraw_at.is_some_and(|deadline| deadline <= now) {
                    window.request_repaint(Duration::ZERO);
                }
            }
            let next = windows.values().filter_map(|window| window.redraw_at).min();
            elwt.set_control_flow(next.map_or(ControlFlow::Wait, ControlFlow::WaitUntil));
        }
        _ => {}
    }).map_err(|error| Error::Invalid(format!("软件渲染事件循环错误: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_renderer_opens_and_closes_a_native_child_viewport() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
        use winit::platform::windows::EventLoopBuilderExtWindows;

        let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().with_any_thread(true)
            .build().unwrap();
        let phase = Arc::new(AtomicUsize::new(0));
        let root_phase = phase.clone();
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(8));
            let _ = proxy.send_event(UserEvent::ExitTest);
        });
        run_windows(event_loop, egui::ViewportBuilder::default()
            .with_title("VNA GDI viewport test root").with_inner_size([320., 230.]), |_| {
            move |ctx, root| {
                let native_child = || unsafe { FindWindowW(std::ptr::null(), w!("VNA GDI viewport test child")) };
                if root_phase.load(Ordering::Relaxed) < 4 {
                    let child_phase = root_phase.clone();
                    let child_id = egui::ViewportId::from_hash_of("software-test-child");
                    ctx.show_viewport_deferred(child_id,
                        egui::ViewportBuilder::default().with_title("VNA GDI viewport test child")
                            .with_inner_size([320., 230.]),
                        move |ctx, class| {
                            assert!(class == egui::ViewportClass::Deferred);
                            let child = native_child();
                            assert!(child != 0 && Some(child) != root);
                            egui::CentralPanel::default().show(ctx, |ui| { ui.label("Detached plot"); });
                            match child_phase.load(Ordering::Relaxed) {
                                0 => {
                                    child_phase.store(1, Ordering::Relaxed);
                                    ctx.send_viewport_cmd(ViewportCommand::InnerSize(egui::vec2(420., 300.)));
                                }
                                1 if ctx.input(|input| input.screen_rect().width()) >= 419. => {
                                    child_phase.store(2, Ordering::Relaxed);
                                    ctx.send_viewport_cmd(ViewportCommand::Screenshot);
                                }
                                2 if ctx.input(|input| input.events.iter().any(
                                    |event| matches!(event, egui::Event::Screenshot { viewport_id, image }
                                        if *viewport_id == child_id && image.size[0] > 0)
                                )) => {
                                    child_phase.store(3, Ordering::Relaxed);
                                    ctx.send_viewport_cmd(ViewportCommand::Close);
                                }
                                3 if ctx.input(|input| input.viewport().close_requested()) => {
                                    child_phase.store(4, Ordering::Relaxed);
                                    ctx.request_repaint_of(ViewportId::ROOT);
                                }
                                _ => {}
                            }
                        },
                    );
                } else if native_child() == 0 {
                    root_phase.store(5, Ordering::Relaxed);
                }
                if root_phase.load(Ordering::Relaxed) == 5 {
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                } else {
                    ctx.request_repaint_after(Duration::from_millis(30));
                }
            }
        }).unwrap();
        assert_eq!(phase.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn parses_gl_major_version_strings() {
        assert_eq!(parse_gl_major_version("1.1.0"), Some(1));
        assert_eq!(parse_gl_major_version("2.1 Mesa 23.0"), Some(2));
        assert_eq!(parse_gl_major_version("4.6.0 NVIDIA 551.86"), Some(4));
        assert_eq!(parse_gl_major_version("OpenGL ES 2.0"), Some(2));
        assert_eq!(parse_gl_major_version(""), None);
    }

    #[test]
    fn detects_opengl_startup_errors() {
        assert!(is_opengl_startup_error(
            "egui 启动失败: egui_glow: OpenGL: egui_glow requires opengl 2.0+."
        ));
        assert!(is_opengl_startup_error("glutin context creation failed"));
        assert!(!is_opengl_startup_error("invalid command-line flag"));
    }

    #[test]
    fn software_canvas_renders_egui_panels_text_and_clips_cleanly() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(320.0, 200.0));
        let mut textures = SoftwareTextures::default();
        let mut canvas = SoftwareCanvas::default();
        canvas.resize(320, 200);

        let full = ctx.run(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.heading("VNA Software Render Test");
                    let _ = ui.button("OK");
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(80.0, 40.0), egui::Sense::hover());
                    ui.painter().rect_filled(rect, 6.0, Color32::from_rgb(15, 107, 120));
                    ui.painter().line_segment(
                        [rect.left_top(), rect.right_bottom()],
                        egui::Stroke::new(2.0, Color32::from_rgb(240, 80, 40)),
                    );
                });
            },
        );
        textures.apply_set(&full.textures_delta.set);
        canvas.clear(Color32::WHITE);
        let primitives = ctx.tessellate(full.shapes, 1.0);
        canvas.paint(&primitives, &textures, 1.0);
        textures.apply_free(&full.textures_delta.free);

        let accent = pack_bgra(15, 107, 120);
        let accent_count = canvas.pixels.iter().filter(|&&px| px == accent).count();
        assert!(accent_count > 500, "expected accent rect pixels, got {accent_count}");

        let non_white = canvas.pixels.iter().filter(|&&px| px != pack_bgra(255, 255, 255)).count();
        assert!(non_white > 2000, "expected full UI rasterization, got {non_white} non-white pixels");
        let shot = canvas.to_color_image();
        assert_eq!(shot.size, [320, 200]);
    }
}
