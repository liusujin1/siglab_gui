use std::path::Path;
use vna_core::{Error,Result};
use windows_sys::Win32::Graphics::Gdi::*;

fn dib_header(width: i32, height: i32, pixel_bytes: u32) -> [u8; 40] {
    let mut header = [0; 40];
    header[0..4].copy_from_slice(&40u32.to_le_bytes());
    header[4..8].copy_from_slice(&width.to_le_bytes());
    header[8..12].copy_from_slice(&(-height).to_le_bytes());
    header[12..14].copy_from_slice(&1u16.to_le_bytes());
    header[14..16].copy_from_slice(&32u16.to_le_bytes());
    header[20..24].copy_from_slice(&pixel_bytes.to_le_bytes());
    header
}

fn write_bgra(path:&Path,width:i32,height:i32,pixels:&[u8])->Result<()>{
    use std::io::Write;
    let size=(width as usize).checked_mul(height as usize).and_then(|v|v.checked_mul(4))
        .filter(|v|width>0&&height>0&&*v<=256*1024*1024).ok_or_else(||Error::Invalid("导出图像尺寸过大或无效".into()))?;
    if pixels.len()!=size{return Err(Error::Invalid("导出图像数据不完整".into()));}
    vna_formats::session::atomic_write(path,|file|{
        file.write_all(b"BM")?;file.write_all(&((size+54)as u32).to_le_bytes())?;
        file.write_all(&[0;4])?;file.write_all(&54u32.to_le_bytes())?;
        file.write_all(&dib_header(width, height, size as u32))?;
        file.write_all(pixels)?;Ok(())
    })
}

/// The bitmap must be deselected from its memory DC before GetDIBits.
pub unsafe fn save_bitmap(dc:HDC,bitmap:HBITMAP,width:i32,height:i32,path:&Path)->Result<()>{
    let pixels = read_bitmap(dc, bitmap, width, height)?;
    write_bgra(path,width,height,&pixels)
}

pub unsafe fn read_bitmap(dc: HDC, bitmap: HBITMAP, width: i32, height: i32) -> Result<Vec<u8>> {
    let size=(width as usize).checked_mul(height as usize).and_then(|v|v.checked_mul(4))
        .filter(|v|width>0&&height>0&&*v<=256*1024*1024).ok_or_else(||Error::Invalid("导出图像尺寸过大或无效".into()))?;
    let mut pixels=vec![0u8;size];let mut info:BITMAPINFO=std::mem::zeroed();
    info.bmiHeader.biSize=std::mem::size_of::<BITMAPINFOHEADER>()as u32;
    info.bmiHeader.biWidth=width;info.bmiHeader.biHeight=-height;
    info.bmiHeader.biPlanes=1;info.bmiHeader.biBitCount=32;info.bmiHeader.biCompression=BI_RGB;
    if GetDIBits(dc,bitmap,0,height as u32,pixels.as_mut_ptr()as *mut _,&mut info,DIB_RGB_COLORS)!=height{
        return Err(std::io::Error::last_os_error().into());
    }
    for pixel in pixels.chunks_exact_mut(4){pixel[3]=255;}
    Ok(pixels)
}

pub unsafe fn save_region(source:HDC,area:windows_sys::Win32::Foundation::RECT,path:&Path)->Result<()>{
    read_region(source, area)?.save(path)
}

unsafe fn read_region(source:HDC,area:windows_sys::Win32::Foundation::RECT)->Result<Bitmap>{
    let width=area.right-area.left;let height=area.bottom-area.top;
    if width<=0||height<=0||width as u64*height as u64>64*1024*1024{
        return Err(Error::Invalid("绘图导出范围无效或过大".into()));
    }
    let dc=CreateCompatibleDC(source);let bitmap=CreateCompatibleBitmap(source,width,height);
    if dc==0||bitmap==0{
        if bitmap!=0{DeleteObject(bitmap);}if dc!=0{DeleteDC(dc);}
        return Err(std::io::Error::last_os_error().into());
    }
    let previous=SelectObject(dc,bitmap);
    let result = if previous == 0 {
        Err(std::io::Error::last_os_error().into())
    } else {
        let copied=BitBlt(dc,0,0,width,height,source,area.left,area.top,SRCCOPY);
        SelectObject(dc,previous);
        if copied != 0 {
            read_bitmap(dc, bitmap, width, height).map(|pixels| Bitmap { width, height, pixels })
        } else {
            Err(std::io::Error::last_os_error().into())
        }
    };
    DeleteObject(bitmap);DeleteDC(dc);result
}

pub struct Bitmap {
    width: i32,
    height: i32,
    pixels: Vec<u8>,
}

impl Bitmap {
    pub fn save(&self, path: &Path) -> Result<()> {
        write_bgra(path, self.width, self.height, &self.pixels)
    }

    pub fn copy_to_clipboard(&self, window: isize) -> Result<()> {
        use clipboard_win::{formats::CF_DIB, raw, Clipboard};
        let mut dib = Vec::with_capacity(40 + self.pixels.len());
        dib.extend_from_slice(&dib_header(self.width, self.height, self.pixels.len() as u32));
        dib.extend_from_slice(&self.pixels);
        let _clipboard = Clipboard::new_attempts_for(window as _, 5)
            .map_err(|error| Error::Invalid(format!("无法打开剪贴板：{error}")))?;
        raw::set(CF_DIB, &dib).map_err(|error| Error::Invalid(format!("无法复制图像：{error}")))
    }
}

pub fn read_window_region(window: isize, area: [i32; 4]) -> Result<Bitmap> {
    use windows_sys::Win32::{Foundation::RECT, UI::WindowsAndMessaging::GetClientRect};
    let [left, top, right, bottom] = area;
    unsafe {
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        if GetClientRect(window, &mut client) == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let bounds = RECT {
            left: left.max(client.left), top: top.max(client.top),
            right: right.min(client.right), bottom: bottom.min(client.bottom),
        };
        let width = bounds.right - bounds.left;
        let height = bounds.bottom - bounds.top;
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 16_777_216 {
            return Err(Error::Invalid("绘图导出范围无效或过大".into()));
        }
        let source = GetDC(window);
        if source == 0 { return Err(std::io::Error::last_os_error().into()); }
        let result = read_region(source, bounds);
        ReleaseDC(window, source);
        result
    }
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn gdi_bitmap_export_reads_real_pixels_after_deselection(){
        let path=std::env::temp_dir().join(format!("vna-gdi-image-{}.bmp",std::process::id()));
        unsafe{
            let screen=GetDC(0);assert_ne!(screen,0);
            let dc=CreateCompatibleDC(screen);let bitmap=CreateCompatibleBitmap(screen,2,2);
            assert_ne!(dc,0);assert_ne!(bitmap,0);
            let previous=SelectObject(dc,bitmap);
            SetPixel(dc,0,0,0x0000ff);SetPixel(dc,1,0,0x00ff00);
            SetPixel(dc,0,1,0xff0000);SetPixel(dc,1,1,0xffffff);
            SelectObject(dc,previous);
            let result=save_bitmap(dc,bitmap,2,2,&path);
            DeleteObject(bitmap);DeleteDC(dc);ReleaseDC(0,screen);
            result.unwrap();
        }
        let bytes=std::fs::read(&path).unwrap();
        assert_eq!(&bytes[54..],&[0,0,255,255,0,255,0,255,255,0,0,255,255,255,255,255]);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn bitmap_export_has_top_down_bgra_pixels_and_keeps_existing_file_on_invalid_data(){
        let root=std::env::temp_dir().join(format!("vna-image-{}.bmp",std::process::id()));
        let pixels=[0,0,255,255,0,255,0,255,255,0,0,255,255,255,255,255];
        write_bgra(&root,2,2,&pixels).unwrap();let bytes=std::fs::read(&root).unwrap();
        assert_eq!(&bytes[..2],b"BM");assert_eq!(bytes.len(),70);
        assert_eq!(i32::from_le_bytes(bytes[22..26].try_into().unwrap()),-2);
        assert_eq!(&bytes[54..],&pixels);
        assert!(write_bgra(&root,2,2,&[0]).is_err());assert_eq!(std::fs::read(&root).unwrap(),bytes);
        std::fs::remove_file(root).unwrap();
    }
    #[test]
    fn selected_plot_region_exports_the_actual_cropped_pixels(){
        let path=std::env::temp_dir().join(format!("vna-cropped-image-{}.bmp",std::process::id()));
        unsafe{
            let screen=GetDC(0);let dc=CreateCompatibleDC(screen);let bitmap=CreateCompatibleBitmap(screen,3,3);
            assert_ne!(dc,0);assert_ne!(bitmap,0);
            let previous=SelectObject(dc,bitmap);SetPixel(dc,1,2,0x123456);
            let result=save_region(dc,windows_sys::Win32::Foundation::RECT{left:1,top:2,right:2,bottom:3},&path);
            SelectObject(dc,previous);DeleteObject(bitmap);DeleteDC(dc);ReleaseDC(0,screen);result.unwrap();
        }
        let bytes=std::fs::read(&path).unwrap();assert_eq!(&bytes[54..],&[0x12,0x34,0x56,255]);
        std::fs::remove_file(path).unwrap();
    }
}
