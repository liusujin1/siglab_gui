#![cfg_attr(not(feature = "legacy-win32-ui"), allow(dead_code))]
use crate::controls::{self,wide};
use std::{borrow::Cow, cell::{Cell,RefCell}, ffi::c_void, path::Path,
    sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc}, thread::JoinHandle, time::Instant};
use vna_core::{modal::{shape::{Camera,Shape},Identification,Input,LocalPreview},Error,Result};
use vna_formats::modal::{PreviewPlayback, SingleFrequencyPreview};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::*,System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*,Input::KeyboardAndMouse::*,WindowsAndMessaging::*}};

const MODE:usize=10;
const ANIMATE:usize=11;
const FIT:usize=12;
const AMPLITUDE:usize=13;
const ORIGINAL:usize=14;
const EXPORT_IMAGE:usize=15;
const EXPORT_GIF:usize=16;
const GIF_FRAMES:usize=17;
const GIF_STATUS:usize=18;
// CommCtrl.h aliases TBM_GETPOS to WM_USER; windows-sys omits that alias.
const TBM_GETPOS:u32=WM_USER;
const AMPLITUDE_PER_GAIN: f64 = 0.2 / 3.;
struct State {
    hwnd:HWND,font:HFONT,dpi:i32,source:Source,
    lines:Vec<[String;2]>,shape:Shape,camera:Camera,mode:usize,phase:f64,gain:f64,
    animate:bool,original:bool,last:Instant,drag:Option<(i32,i32,bool)>,
    export:Option<std::path::PathBuf>,
    gif_job: Option<GifJob>,
    gif_frames: usize,
}

struct GifJob {
    cancel: Arc<AtomicBool>,
    results: mpsc::Receiver<GifEvent>,
    worker: Option<JoinHandle<()>>,
}
impl Drop for GifJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}
enum GifEvent {
    Progress(usize),
    Finished(Result<()>),
}

#[derive(Clone)]
pub struct Scene {
    pub shape: Shape,
    pub camera: Camera,
    pub amplitude: f64,
    pub original: bool,
    pub labels: bool,
}
enum Source {
    Identified(Arc<Input>, Arc<Identification>),
    Local(Arc<Input>, Arc<LocalPreview>),
    SingleFrequency(SingleFrequencyPreview),
    Skeleton(Shape),
}
impl Source {
    fn is_skeleton(&self) -> bool { matches!(self, Self::Skeleton(_)) }
    fn amplitude_only(&self) -> bool {
        matches!(self, Self::SingleFrequency(preview) if preview.quality.amplitude_only)
    }
    fn labels(&self)->Vec<String>{
        match self {
            Self::Identified(_,result)=>result.modes.iter().map(|m|format!("{:.6} Hz · {:.4}%",m.frequency_hz,m.damping_ratio*100.)).collect(),
            Self::Local(_,result)=>vec![format!("{:.6} Hz · 局部预览",result.frequency_hz)],
            Self::SingleFrequency(preview) => {
                let label = if preview.quality.amplitude_only { "幅值预览" }
                    else if preview.historical_fit.is_some() { "历史局部拟合" } else { "单频点预览" };
                vec![format!("{:.6} Hz · {label}", preview.shape.frequency_hz)]
            }
            Self::Skeleton(_)=>vec![],
        }
    }
    fn shape(&self,index:usize,lines:&[[String;2]])->Result<Shape>{
        match self {
            Self::Identified(input,result)=>Shape::from_mode(input,result.modes.get(index)
                .ok_or_else(||Error::Invalid("请选择已拟合模态".into()))?,lines),
            Self::Local(input,result)=>Shape::from_local(input,result,lines),
            Self::SingleFrequency(preview) => Ok(preview.shape.clone()),
            Self::Skeleton(shape)=>Ok(shape.clone()),
        }
    }
    fn summary(&self,index:usize)->String{
        match self {
            Self::Identified(_,result)=>{let m=&result.modes[index];format!("{:.6} Hz · 阻尼 {:.4}% · {}",m.frequency_hz,m.damping_ratio*100.,m.status)}
            Self::Local(_,result)=>format!("{:.6} Hz · 阻尼 {:.4}% · 局部拟合预览 · 无质量结果 · 有效通道 {}/{}",
                result.frequency_hz,result.damping_ratio*100.,result.accepted.iter().filter(|v|**v).count(),result.accepted.len()),
            Self::SingleFrequency(preview) => {
                if let Some(fit) = &preview.historical_fit {
                    let error = fit.errors.iter().copied().fold(0., f64::max);
                    format!("历史局部拟合 · {:.6} Hz · 最大误差 {:.3}% · 仅供预览", fit.frequency_hz, error * 100.)
                } else {
                    let missing = preview.quality.missing_directions.len();
                    let kind = if preview.quality.amplitude_only { "幅值预览" } else { "单频点振型" };
                    format!("{kind} · 请求 {:.6} Hz · 实际 {:.6} Hz · 缺测方向 {missing}",
                        preview.requested_frequency_hz, preview.shape.frequency_hz)
                }
            }
            Self::Skeleton(shape)=>format!("{} 个测点 · {} 条连线",shape.points.len(),shape.lines.len()),
        }
    }

    fn amplitude_per_gain(&self) -> f64 {
        match self {
            Self::SingleFrequency(preview) => preview.amplitude_per_gain(),
            _ => AMPLITUDE_PER_GAIN,
        }
    }
}
struct Context {state:RefCell<State>,closed:Cell<bool>}
fn rgb(r:u32,g:u32,b:u32)->u32{r|(g<<8)|(b<<16)}
unsafe fn label(dc:HDC,x:i32,y:i32,value:&str,color:u32){
    SetTextColor(dc,color);let text:Vec<_>=value.encode_utf16().collect();
    TextOutW(dc,x,y,text.as_ptr(),text.len()as i32);
}
unsafe fn segment(dc:HDC,a:[f64;2],b:[f64;2]){
    MoveToEx(dc,a[0].round()as i32,a[1].round()as i32,std::ptr::null_mut());
    LineTo(dc,b[0].round()as i32,b[1].round()as i32);
}

unsafe fn draw_scene(dc: HDC, canvas: RECT, dpi: i32, shape: &Shape, camera: &Camera,
    show_original: bool, show_labels: bool, phase: f64, amplitude: f64) {
    let scale = |value: i32| value * dpi / 96;
    let saved = SaveDC(dc);
    if saved == 0 { return; }
    IntersectClipRect(dc, canvas.left, canvas.top, canvas.right, canvas.bottom);
    SetViewportOrgEx(dc, canvas.left, canvas.top, std::ptr::null_mut());
    let width = (canvas.right - canvas.left).max(1) as f64;
    let height = (canvas.bottom - canvas.top).max(1) as f64;
    let original: Vec<_> = shape.points.iter().map(|point| point.coordinates).collect();
    let deformed = shape.positions(phase, amplitude).unwrap_or_else(|_| original.clone());
    let displaced = camera.project(&deformed, width, height).unwrap_or_default();
    let draw_lines = |projected: &[Option<[f64; 2]>]| {
        for [start, end] in &shape.lines {
            if let (Some(Some(start)), Some(Some(end))) = (projected.get(*start), projected.get(*end)) {
                segment(dc, *start, *end);
            }
        }
    };
    let grey = CreatePen(PS_DOT, 1, rgb(171, 178, 185));
    if show_original {
        SelectObject(dc, grey);
        draw_lines(&camera.project(&original, width, height).unwrap_or_default());
    }
    let teal = CreatePen(PS_SOLID, scale(2).max(1), rgb(0, 127, 119));
    SelectObject(dc, teal);
    draw_lines(&displaced);
    let brush = CreateSolidBrush(rgb(194, 55, 105));
    SelectObject(dc, brush);
    let point_radius = scale(4).max(2);
    for (point, position) in shape.points.iter().zip(&displaced) {
        if let Some([x, y]) = position {
            let x = x.round() as i32;
            let y = y.round() as i32;
            Ellipse(dc, x - point_radius, y - point_radius, x + point_radius, y + point_radius);
            if show_labels {
                label(dc, x + scale(8), y - scale(10), &point.label, rgb(35, 46, 58));
            }
        }
    }
    let (_, radius) = shape.center_radius();
    let mut axes = vec![camera.center];
    for axis in 0..3 {
        let mut point = camera.center;
        point[axis] += radius * 0.35;
        axes.push(point);
    }
    let mut axis_camera = camera.clone();
    axis_camera.zoom = 1.;
    axis_camera.pan = [0., 0.];
    if let Ok(projected) = axis_camera.project(&axes, scale(200) as f64, scale(200) as f64) {
        if let Some(Some(origin)) = projected.first() {
            let anchor = [scale(48) as f64, height - scale(54) as f64];
            for (axis, color) in [rgb(202,59,85), rgb(23,134,87), rgb(50,108,206)].into_iter().enumerate() {
                if let Some(Some(end)) = projected.get(axis + 1) {
                    let endpoint = [anchor[0] + end[0] - origin[0], anchor[1] + end[1] - origin[1]];
                    let pen = CreatePen(PS_SOLID, scale(2).max(1), color);
                    let previous = SelectObject(dc, pen);
                    segment(dc, anchor, endpoint);
                    SelectObject(dc, previous);
                    DeleteObject(pen);
                    label(dc, endpoint[0] as i32 + scale(4), endpoint[1] as i32, &["X", "Y", "Z"][axis], color);
                }
            }
        }
    }
    RestoreDC(dc, saved);
    DeleteObject(grey);
    DeleteObject(teal);
    DeleteObject(brush);
}

fn encode_gif(path: &Path, width: u16, height: u16, count: usize, cancel: &AtomicBool,
    mut frame_pixels: impl FnMut(f64) -> Result<Vec<u8>>, mut progress: impl FnMut(usize)) -> Result<()> {
    if width == 0 || height == 0 || !(8..=96).contains(&count) {
        return Err(Error::Invalid("GIF 图像尺寸或帧数无效".into()));
    }
    let gif_error = |error: gif::EncodingError| Error::Invalid(format!("GIF 编码失败：{error}"));
    let colors: Vec<_> = (0..=255u16).flat_map(|index| [
        (((index >> 5) & 7) * 255 / 7) as u8,
        (((index >> 2) & 7) * 255 / 7) as u8,
        ((index & 3) * 255 / 3) as u8,
    ]).collect();
    vna_formats::session::atomic_write(path, |file| {
        let mut encoder = gif::Encoder::new(file, width, height, &colors).map_err(gif_error)?;
        encoder.set_repeat(gif::Repeat::Infinite).map_err(gif_error)?;
        for index in 0..count {
            if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("GIF 导出已取消".into())); }
            let pixels = frame_pixels(std::f64::consts::TAU * index as f64 / count as f64)?;
            if pixels.len() != usize::from(width) * usize::from(height) * 4 {
                return Err(Error::Invalid("GIF 帧像素数量不匹配".into()));
            }
            let indexed: Vec<_> = pixels.chunks_exact(4)
                .map(|pixel| (pixel[2] & 0xe0) | ((pixel[1] >> 3) & 0x1c) | (pixel[0] >> 6)).collect();
            let elapsed = |frames: usize| (100 * frames + count / 2) / count;
            let frame = gif::Frame {
                width, height, delay: (elapsed(index + 1) - elapsed(index)) as u16,
                buffer: Cow::Owned(indexed), ..Default::default()
            };
            encoder.write_frame(&frame).map_err(gif_error)?;
            progress(index + 1);
        }
        encoder.into_inner()?;
        if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("GIF 导出已取消".into())); }
        Ok(())
    })
}

fn with_scene_bitmap(width: i32, height: i32, render: impl FnOnce(HDC, HBITMAP, RECT) -> Result<()>) -> Result<()> {
    unsafe {
        let screen = GetDC(0);
        if screen == 0 { return Err(std::io::Error::last_os_error().into()); }
        let dc = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        ReleaseDC(0, screen);
        if dc == 0 || bitmap == 0 {
            let error = std::io::Error::last_os_error();
            if dc != 0 { DeleteDC(dc); }
            if bitmap != 0 { DeleteObject(bitmap); }
            return Err(error.into());
        }
        let canvas = RECT { left: 0, top: 0, right: width, bottom: height };
        SetBkMode(dc, TRANSPARENT as i32);
        SelectObject(dc, GetStockObject(DEFAULT_GUI_FONT));
        let result = render(dc, bitmap, canvas);
        DeleteObject(bitmap);
        DeleteDC(dc);
        result
    }
}

unsafe fn render_to_bitmap(dc: HDC, bitmap: HBITMAP, canvas: RECT, scene: &Scene, phase: f64) -> Result<()> {
    let previous = SelectObject(dc, bitmap);
    if previous == 0 { return Err(std::io::Error::last_os_error().into()); }
    FillRect(dc, &canvas, GetStockObject(WHITE_BRUSH) as _);
    draw_scene(dc, canvas, 96, &scene.shape, &scene.camera, scene.original, scene.labels, phase, scene.amplitude);
    SelectObject(dc, previous);
    Ok(())
}

pub(crate) fn write_scene_image(path: &Path, scene: &Scene, [width, height]: [i32; 2], phase: f64) -> Result<()> {
    with_scene_bitmap(width, height, |dc, bitmap, canvas| unsafe {
        render_to_bitmap(dc, bitmap, canvas, scene, phase)?;
        crate::image_export::save_bitmap(dc, bitmap, width, height, path)
    })
}

pub(crate) fn write_gif(path: &Path, scene: &Scene, width: i32, height: i32, count: usize,
    cancel: &AtomicBool, progress: impl FnMut(usize)) -> Result<()> {
    with_scene_bitmap(width, height, |dc, bitmap, canvas| {
        encode_gif(path, width as u16, height as u16, count, cancel, |phase| unsafe {
            render_to_bitmap(dc, bitmap, canvas, scene, phase)?;
            crate::image_export::read_bitmap(dc, bitmap, width, height)
        }, progress)
    })
}
impl State {
    unsafe fn control(&self,id:usize)->HWND{GetDlgItem(self.hwnd,id as i32)}
    fn scale(&self,v:i32)->i32{v*self.dpi/96}
    fn scene(&self) -> Scene {
        Scene { shape: self.shape.clone(), camera: self.camera.clone(), amplitude: self.gain * self.source.amplitude_per_gain(),
            original: self.original, labels: true }
    }
    unsafe fn paint(&mut self){
        let mut ps=std::mem::zeroed();let target=BeginPaint(self.hwnd,&mut ps);
        let mut bounds=std::mem::zeroed();GetClientRect(self.hwnd,&mut bounds);
        let width=bounds.right;let height=bounds.bottom;
        if width<=0||height<=0{EndPaint(self.hwnd,&ps);return;}
        let dc=CreateCompatibleDC(target);let bitmap=CreateCompatibleBitmap(target,width,height);
        if dc==0||bitmap==0 {
            if bitmap!=0{DeleteObject(bitmap);}if dc!=0{DeleteDC(dc);}EndPaint(self.hwnd,&ps);return;
        }
        let previous=SelectObject(dc,bitmap);let old_font=SelectObject(dc,self.font);
        SetBkMode(dc,TRANSPARENT as i32);SetDCBrushColor(dc,rgb(249,250,252));
        FillRect(dc,&bounds,GetStockObject(DC_BRUSH)as _);
        let top=self.scale(90);let footer=height-self.scale(30);
        let canvas=RECT{left:0,top,right:width,bottom:footer};
        SetDCBrushColor(dc,rgb(255,255,255));FillRect(dc,&canvas,GetStockObject(DC_BRUSH)as _);
        draw_scene(dc, canvas, self.dpi, &self.shape, &self.camera, self.original, true, self.phase,
            self.gain * self.source.amplitude_per_gain());
        label(dc,self.scale(14),footer+self.scale(5),&self.source.summary(self.mode),rgb(82,95,108));
        BitBlt(target,0,0,width,height,dc,0,0,SRCCOPY);
        SelectObject(dc,old_font);SelectObject(dc,previous);
        if let Some(path)=self.export.take(){
            if let Err(error)=crate::image_export::save_bitmap(dc,bitmap,width,height,&path){
                MessageBoxW(self.hwnd,wide(&error.to_string()).as_ptr(),wide("导出振型图像").as_ptr(),MB_OK|MB_ICONERROR);
            }
        }
        DeleteObject(bitmap);DeleteDC(dc);
        EndPaint(self.hwnd,&ps);
    }
    unsafe fn change_mode(&mut self)->Result<()>{
        let mode=SendMessageW(self.control(MODE),CB_GETCURSEL,0,0);
        if mode<0||mode as usize>=self.source.labels().len(){return Ok(());}
        self.shape=self.source.shape(mode as usize,&self.lines)?;
        self.mode=mode as usize;
        self.phase = 0.;
        self.camera = Camera::fit_animation(&self.shape, self.gain * self.source.amplitude_per_gain());
        Ok(())
    }

    unsafe fn export_gif(&mut self) -> Result<()> {
        if let Some(job) = &self.gif_job {
            job.cancel.store(true, Ordering::Relaxed);
            return Ok(());
        }
        let count = self.selected_gif_frames()
            .ok_or_else(|| Error::Invalid("GIF 帧数必须为 8 到 96".into()))?;
        self.gif_frames = count;
        let Some(path) = controls::choose_file(self.hwnd, true, "导出振型动画",
            "GIF 动画\0*.gif\0\0", "modal-shape.gif", "gif")? else { return Ok(()) };
        let mut bounds = std::mem::zeroed();
        GetClientRect(self.hwnd, &mut bounds);
        let logical_width = (bounds.right * 96 / self.dpi).max(1);
        let logical_height = ((bounds.bottom - self.scale(120)) * 96 / self.dpi).max(1);
        let scale = (1280. / logical_width.max(logical_height) as f64).min(1.);
        let width = (logical_width as f64 * scale).round().max(1.) as i32;
        let height = (logical_height as f64 * scale).round().max(1.) as i32;
        let scene = self.scene();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let (sender, results) = mpsc::channel();
        let worker = std::thread::Builder::new().name("vna-gif-export".into()).spawn(move || {
            let result = write_gif(&path, &scene, width, height, count, &worker_cancel, |frame| {
                let _ = sender.send(GifEvent::Progress(frame * 100 / count));
            });
            let _ = sender.send(GifEvent::Finished(result));
        })?;
        self.gif_job = Some(GifJob { cancel, results, worker: Some(worker) });
        SetWindowTextW(self.control(EXPORT_GIF), wide("取消 GIF").as_ptr());
        SetWindowTextW(self.control(GIF_STATUS), wide("导出中 0%").as_ptr());
        Ok(())
    }

    unsafe fn selected_gif_frames(&self) -> Option<usize> {
        controls::content(self.control(GIF_FRAMES)).trim().parse::<usize>().ok()
            .filter(|count| (8..=96).contains(count))
    }

    fn playback(&self) -> PreviewPlayback {
        PreviewPlayback {
            gain: self.gain,
            gif_frames: self.gif_frames,
            phase_turns: (self.phase / std::f64::consts::TAU).rem_euclid(1.).min(1. - f64::EPSILON),
            animate: self.animate,
            original: self.original,
        }
    }

    unsafe fn poll_gif(&mut self) {
        let Some(job) = &self.gif_job else { return };
        loop {
            match job.results.try_recv() {
                Ok(GifEvent::Progress(percent)) => {
                    SetWindowTextW(self.control(GIF_STATUS), wide(&format!("导出中 {percent}%")).as_ptr());
                }
                message => {
                    let result = match message {
                        Ok(GifEvent::Finished(result)) => result,
                        Err(mpsc::TryRecvError::Disconnected) => Err(Error::Invalid("GIF 导出线程已退出".into())),
                        _ => return,
                    };
                    let cancelled = job.cancel.load(Ordering::Relaxed);
                    self.gif_job = None;
                    SetWindowTextW(self.control(EXPORT_GIF), wide("导出 GIF…").as_ptr());
                    let status = if result.is_ok() { "导出完成" }
                        else if cancelled { "已取消" } else { "导出失败" };
                    SetWindowTextW(self.control(GIF_STATUS), wide(status).as_ptr());
                    if let Err(error) = result {
                        if !cancelled {
                            MessageBoxW(self.hwnd, wide(&error.to_string()).as_ptr(), wide("导出振型动画").as_ptr(), MB_OK | MB_ICONERROR);
                        }
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_complex::Complex64;
    use vna_core::modal::shape::Point;

    #[test]
    fn gif_exports_deformed_frames_and_cancellation_preserves_the_previous_file() {
        let path = std::env::temp_dir().join(format!("vna-shape-{}.gif", std::process::id()));
        let first = Point { label: "P1".into(), coordinates: [0., 0., 0.],
            displacement: [Complex64::default(); 3] };
        let second = Point { label: "P2".into(), coordinates: [1., 0., 0.],
            displacement: [Complex64::new(1., 0.), Complex64::new(0., 1.), Complex64::default()] };
        let shape = Shape { points: vec![first, second], lines: vec![[0, 1]], frequency_hz: 25., preview_only: true };
        let scene = Scene { camera: Camera::fit(&shape), shape, amplitude: 0.3, original: true, labels: true };
        let cancel = AtomicBool::new(false);
        write_gif(&path, &scene, 320, 200, 24, &cancel, |_| {}).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let mut decoder = gif::DecodeOptions::new().read_info(bytes.as_slice()).unwrap();
        assert_eq!(decoder.repeat(), gif::Repeat::Infinite);
        let mut count = 0;
        let mut duration = 0;
        let mut first_frame = Vec::new();
        let mut changed = false;
        while let Some(frame) = decoder.read_next_frame().unwrap() {
            assert_eq!((frame.width, frame.height), (320, 200));
            assert!(frame.buffer.iter().any(|pixel| *pixel != 255));
            if count == 0 { first_frame.extend_from_slice(&frame.buffer); }
            else { changed |= frame.buffer.as_ref() != first_frame.as_slice(); }
            count += 1;
            duration += frame.delay;
        }
        assert_eq!((count, duration), (24, 100));
        assert!(changed);
        assert!(write_gif(&path, &scene, 320, 200, 8, &cancel, |frame| {
            if frame == 2 { cancel.store(true, Ordering::Relaxed); }
        }).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(path).unwrap();
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE {
        SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd,message,wp,lp);
    }
    if message==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()
        else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{
        if let Ok(state) = context.state.try_borrow() {
            if let Some(job) = &state.gif_job { job.cancel.store(true, Ordering::Relaxed); }
        }
        context.closed.set(true);return 0;
    }
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message {
        WM_CREATE=>{
            state.hwnd=hwnd;
            if state.source.is_skeleton() {
                controls::add(hwnd,state.font,state.dpi,"BUTTON","适应",FIT,
                    WS_TABSTOP|BS_PUSHBUTTON as u32,12,12,66,28);
                controls::positioned_toolbar(hwnd,state.font,state.dpi,150,92,10,40,
                    &[(EXPORT_IMAGE,STD_FILESAVE,"导出测点骨架 BMP")]);
                return 0;
            }
            let combo=controls::add(hwnd,state.font,state.dpi,"COMBOBOX","",MODE,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,12,12,270,240);
            controls::combo_items(combo,&state.source.labels(),state.mode);
            let animate=controls::add(hwnd,state.font,state.dpi,"BUTTON","动画",ANIMATE,WS_TABSTOP|BS_AUTOCHECKBOX as u32,300,12,72,28);
            SendMessageW(animate,BM_SETCHECK,if state.animate { BST_CHECKED } else { BST_UNCHECKED } as usize,0);
            controls::add(hwnd,state.font,state.dpi,"BUTTON","适应",FIT,WS_TABSTOP|BS_PUSHBUTTON as u32,378,12,66,28);
            controls::add(hwnd,state.font,state.dpi,"STATIC","幅值",0,0,456,16,48,24);
            let slider=controls::add(hwnd,state.font,state.dpi,"msctls_trackbar32","",AMPLITUDE,WS_TABSTOP|TBS_NOTICKS,502,10,140,32);
            SendMessageW(slider, TBM_SETRANGE, 1, ((200u32 << 16) | 1) as isize);
            SendMessageW(slider, TBM_SETPOS, 1, (state.playback().gain * 10.).round() as isize);
            let original=controls::add(hwnd,state.font,state.dpi,"BUTTON","未变形骨架",ORIGINAL,WS_TABSTOP|BS_AUTOCHECKBOX as u32,654,12,144,28);
            SendMessageW(original,BM_SETCHECK,if state.original { BST_CHECKED } else { BST_UNCHECKED } as usize,0);
            controls::positioned_toolbar(hwnd,state.font,state.dpi,150,804,10,40,&[(EXPORT_IMAGE,STD_FILESAVE,"导出振型 BMP 图像")]);
            controls::add(hwnd, state.font, state.dpi, "STATIC", "GIF 帧数", 0, 0, 14, 58, 72, 24);
            controls::add(hwnd, state.font, state.dpi, "EDIT", &state.gif_frames.to_string(), GIF_FRAMES,
                WS_TABSTOP | ES_NUMBER as u32, 88, 52, 65, 28);
            controls::add(hwnd, state.font, state.dpi, "BUTTON", "导出 GIF…", EXPORT_GIF,
                WS_TABSTOP | BS_PUSHBUTTON as u32, 164, 52, 126, 28);
            controls::add(hwnd, state.font, state.dpi, "STATIC", "", GIF_STATUS, 0, 304, 58, 240, 24);
            if state.source.amplitude_only() {
                for control in [ANIMATE, EXPORT_GIF, GIF_FRAMES] {
                    EnableWindow(state.control(control), 0);
                }
            }
            SetTimer(hwnd,1,33,None);0
        }
        WM_GETMINMAXINFO=>{let info=&mut*(lp as *mut MINMAXINFO);
            let minimum = if state.source.is_skeleton() { 360 } else { 880 };
            info.ptMinTrackSize=POINT{x:state.scale(minimum),y:state.scale(360)};0}
        WM_COMMAND=>{
            match wp&0xffff {
                EXPORT_GIF if !state.source.amplitude_only() => {
                    if let Err(error) = state.export_gif() {
                        MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("导出振型动画").as_ptr(), MB_OK | MB_ICONERROR);
                    }
                }
                EXPORT_IMAGE=>{
                    let (title,name) = if state.source.is_skeleton() { ("导出测点骨架","modal-skeleton.bmp") }
                        else { ("导出振型图像","modal-shape.bmp") };
                    match controls::choose_file(hwnd,true,title,"BMP 图像\0*.bmp\0\0",name,"bmp"){
                        Ok(Some(path))=>state.export=Some(path),Ok(None)=>{},
                        Err(error)=>{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("导出振型图像").as_ptr(),MB_OK|MB_ICONERROR);}
                    }
                }
                MODE=>{if let Err(error)=state.change_mode(){MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("振型预览").as_ptr(),MB_OK|MB_ICONERROR);}}
                ANIMATE if !state.source.amplitude_only()=>state.animate=SendMessageW(state.control(ANIMATE),BM_GETCHECK,0,0)==BST_CHECKED as isize,
                ORIGINAL=>state.original=SendMessageW(state.control(ORIGINAL),BM_GETCHECK,0,0)==BST_CHECKED as isize,
                FIT => {
                    state.camera = Camera::fit_animation(&state.shape, state.gain * state.source.amplitude_per_gain());
                }
                _=>{}
            }
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_HSCROLL=>{
            state.gain = (SendMessageW(state.control(AMPLITUDE), TBM_GETPOS, 0, 0) as f64 / 10.).clamp(0.1, 20.);
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_TIMER=>{
            state.poll_gif();
            let now=Instant::now();let elapsed=now.duration_since(state.last).as_secs_f64();state.last=now;
            if state.animate {state.phase=(state.phase+elapsed*2.*std::f64::consts::PI).rem_euclid(2.*std::f64::consts::PI);InvalidateRect(hwnd,std::ptr::null(),0);}0
        }
        WM_LBUTTONDOWN|WM_RBUTTONDOWN=>{
            let x=lp as u16 as i16 as i32;let y=((lp>>16)as u16)as i16 as i32;
            if y>state.scale(90){state.drag=Some((x,y,message==WM_RBUTTONDOWN));SetCapture(hwnd);}0
        }
        WM_MOUSEMOVE=>{
            if let Some((old_x,old_y,pan))=state.drag {
                let x=lp as u16 as i16 as i32;let y=((lp>>16)as u16)as i16 as i32;
                let mut bounds=std::mem::zeroed();GetClientRect(hwnd,&mut bounds);
                if pan {state.camera.pan[0]+=(x-old_x)as f64/bounds.right.max(1)as f64;
                    state.camera.pan[1]+=(y-old_y)as f64/(bounds.bottom-state.scale(120)).max(1)as f64;}
                else {state.camera.azimuth+=(x-old_x)as f64*0.5;state.camera.elevation=(state.camera.elevation+(y-old_y)as f64*0.5).clamp(-89.,89.);}
                state.drag=Some((x,y,pan));InvalidateRect(hwnd,std::ptr::null(),0);
            }0
        }
        WM_LBUTTONUP|WM_RBUTTONUP|WM_CAPTURECHANGED=>{state.drag=None;if message!=WM_CAPTURECHANGED{ReleaseCapture();}0}
        WM_MOUSEWHEEL=>{let delta=((wp>>16)as u16)as i16;state.camera.zoom=(state.camera.zoom*if delta>0{1.15}else{1./1.15}).clamp(0.05,50.);
            InvalidateRect(hwnd,std::ptr::null(),0);0}
        WM_SIZE=>{InvalidateRect(hwnd,std::ptr::null(),0);0}
        WM_ERASEBKGND=>1,
        WM_PAINT=>{state.paint();0}
        WM_CLOSE=>{
            if let Some(count) = state.selected_gif_frames() { state.gif_frames = count; }
            KillTimer(hwnd,1);DestroyWindow(hwnd);0
        }
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,input:std::sync::Arc<Input>,result:std::sync::Arc<Identification>,
    mode:usize,lines:Vec<[String;2]>,camera:&mut Option<Camera>,playback:&mut Option<PreviewPlayback>)->Result<()> {
    show_source(owner,font,dpi,Source::Identified(input,result),mode,lines,camera,Some(playback))
}
pub unsafe fn show_local(owner:HWND,font:HFONT,dpi:i32,input:std::sync::Arc<Input>,result:std::sync::Arc<LocalPreview>,
    lines:Vec<[String;2]>,camera:&mut Option<Camera>,playback:&mut Option<PreviewPlayback>)->Result<()> {
    show_source(owner,font,dpi,Source::Local(input,result),0,lines,camera,Some(playback))
}
pub unsafe fn show_skeleton(owner:HWND,font:HFONT,dpi:i32,shape:Shape,camera:&mut Option<Camera>)->Result<()> {
    show_source(owner,font,dpi,Source::Skeleton(shape),0,vec![],camera,None)
}
pub unsafe fn show_single_frequency(owner: HWND, font: HFONT, dpi: i32, preview: SingleFrequencyPreview,
    camera: &mut Option<Camera>, playback: &mut Option<PreviewPlayback>) -> Result<()> {
    show_source(owner, font, dpi, Source::SingleFrequency(preview), 0, vec![], camera, Some(playback))
}
unsafe fn show_source(owner:HWND,font:HFONT,dpi:i32,source:Source,
    mode:usize,lines:Vec<[String;2]>,saved_camera:&mut Option<Camera>,
    saved_playback:Option<&mut Option<PreviewPlayback>>)->Result<()> {
    let shape = source.shape(mode, &lines)?;
    let skeleton = source.is_skeleton();
    let amplitude_only = source.amplitude_only();
    let playback = saved_playback.as_deref().copied().flatten().unwrap_or_default();
    let camera = saved_camera.clone().unwrap_or_else(|| {
        Camera::fit_animation(&shape, playback.gain * source.amplitude_per_gain())
    });
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeShape");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,source,lines,shape,camera,mode,
        phase: if amplitude_only { 0. } else { playback.phase_turns * std::f64::consts::TAU }, gain: playback.gain,
        animate: !skeleton && !amplitude_only && playback.animate, original: !skeleton && playback.original,
        last:Instant::now(),drag:None,export:None,gif_job:None,gif_frames:playback.gif_frames}),closed:Cell::new(false)});
    let width=920*dpi/96;let height=560*dpi/96;let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let title=if skeleton{"测点骨架 · 软件三维预览"}else{"模态振型 · 软件三维预览"};
    let hwnd=CreateWindowExW(WS_EX_CONTROLPARENT,class.as_ptr(),wide(title).as_ptr(),WS_OVERLAPPEDWINDOW,
        ((bounds.left+bounds.right-width)/2).max(0),((bounds.top+bounds.bottom-height)/2).max(0),width,height,
        owner,0,instance,context.as_ref()as *const Context as *const c_void);
    if hwnd==0{return Err(std::io::Error::last_os_error().into());}
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
    let mut message=std::mem::zeroed();
    while !context.closed.get(){
        let status=GetMessageW(&mut message,0,0,0);
        if status<=0 {DestroyWindow(hwnd);EnableWindow(owner,1);
            if status==0{PostQuitMessage(message.wParam as i32);}else{return Err(std::io::Error::last_os_error().into());}break;}
        if IsDialogMessageW(hwnd,&message)==0{TranslateMessage(&message);DispatchMessageW(&message);}
    }
    let state = context.state.borrow();
    *saved_camera = Some(state.camera.clone());
    if let Some(saved_playback) = saved_playback { *saved_playback = Some(state.playback()); }
    EnableWindow(owner,1);SetForegroundWindow(owner);Ok(())
}
