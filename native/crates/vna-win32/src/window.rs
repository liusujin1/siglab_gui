use crate::{plot::*, Product};
use std::{
    ffi::c_void,
    path::PathBuf,
    sync::mpsc::{self, Receiver},
    time::Instant,
};
use vna_acquisition::{Acquisition, ProcessedFrame};
use vna_core::{BASELINE_VERSION, PREVIEW_VERSION};
use vna_dsp::{Processor, Window};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::Dialogs::*, Controls::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const START: usize = 101;
const AVERAGE: usize = 102;
const STOP: usize = 103;
const OPEN: usize = 104;
const SAVE: usize = 105;
const SAMPLE: usize = 106;
const FIT: usize = 107;
const CHANNEL: usize = 120;

pub fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

enum IoResult {
    Loaded(ProcessedFrame, PathBuf),
    Saved(PathBuf),
}

struct App {
    product: Product,
    entered: Instant,
    ready_ms: Option<f64>,
    report: PathBuf,
    smoke_ms: Option<u64>,
    dpi: i32,
    font: HFONT,
    control_font: HFONT,
    controls: Vec<(usize, HWND)>,
    data: Option<ProcessedFrame>,
    acquisition: Option<Acquisition>,
    io: Option<Receiver<Result<IoResult, String>>>,
    pending_error: Option<String>,
    last_error: Option<String>,
    status: String,
    visible: [bool; 4],
    range: Option<f64>,
    closing: bool,
    frames: u64,
    dc: HDC,
    bitmap: HBITMAP,
    original: HGDIOBJ,
    buffer_size: (i32, i32),
}

impl App {
    fn report(&self) {
        if let Some(parent) = self.report.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let value = serde_json::json!({
            "product": self.product.name(), "preview_version": PREVIEW_VERSION,
            "python_baseline": BASELINE_VERSION, "first_paint_after_entry_ms": self.ready_ms,
            "paint_count": self.frames, "runtime_ms": self.entered.elapsed().as_millis() as u64,
            "source": self.data.as_ref().and_then(|d| d.raw.metadata.get("source")),
            "received_sequence": self.data.as_ref().map(|d| d.raw.sequence),
            "average_count": self.data.as_ref().map(|d| d.measurement.average_count),
            "status": self.status, "error": self.last_error.as_ref().or(self.pending_error.as_ref()),
            "acquisition_active": self.acquisition.is_some(), "io_active": self.io.is_some(),
            "note": "Does not measure OS/network executable loading or establish hardware compatibility."
        });
        let _ = std::fs::write(&self.report, serde_json::to_vec_pretty(&value).unwrap());
    }

    fn busy(&self) -> bool {
        self.acquisition.is_some() || self.io.is_some() || self.closing
    }

    fn load(&mut self, path: PathBuf) {
        self.status = "正在读取快照…".into();
        let (sender, receiver) = mpsc::sync_channel(1);
        self.io = Some(receiver);
        std::thread::spawn(move || {
            let result = (|| {
                let raw = vna_formats::load_raw_csv(&path)?;
                let measurement =
                    Processor::new(&raw, Window::HannPeriodic)?.process(&raw, false)?;
                Ok(IoResult::Loaded(ProcessedFrame { raw, measurement }, path))
            })();
            let _ = sender.send(result);
        });
    }

    fn sample(&mut self) {
        let result = (|| {
            let raw = vna_acquisition::simulated_frame(0, vna_acquisition::FRAME_SIZE)?;
            let measurement = Processor::new(&raw, Window::HannPeriodic)?.process(&raw, false)?;
            Ok::<_, String>(ProcessedFrame { raw, measurement })
        })();
        match result {
            Ok(data) => {
                self.data = Some(data);
                self.status = "模拟示例 · 四通道 · 原始电压".into();
            }
            Err(error) => self.pending_error = Some(error),
        }
    }

    fn start(&mut self, average: bool) {
        if self.busy() {
            return;
        }
        let result = std::env::current_exe()
            .map_err(|e| e.to_string())
            .and_then(|path| Acquisition::start(&path, average));
        match result {
            Ok(worker) => {
                self.acquisition = Some(worker);
                self.range = None;
                self.status = if average {
                    "模拟采集 · 线性平均"
                } else {
                    "模拟采集 · 瞬时"
                }
                .into();
            }
            Err(error) => self.pending_error = Some(error),
        }
    }

    fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(worker) = &self.acquisition {
            while let Ok(data) = worker.results.try_recv() {
                self.data = Some(data);
                changed = true;
            }
            if worker.is_finished() {
                if let Ok(Err(error)) = worker.finished.try_recv() {
                    self.pending_error = Some(error);
                }
                self.acquisition = None;
                self.status = "采集已停止 · 保留最后一帧".into();
                changed = true;
            }
        }
        if let Some(job) = &self.io {
            match job.try_recv() {
                Ok(result) => {
                    changed = true;
                    self.io = None;
                    match result {
                        Ok(IoResult::Loaded(data, path)) => {
                            self.data = Some(data);
                            self.range = None;
                            self.status = format!(
                                "已加载：{}",
                                path.file_name().unwrap_or_default().to_string_lossy()
                            );
                        }
                        Ok(IoResult::Saved(path)) => {
                            self.status = format!("已保存：{}", path.display())
                        }
                        Err(error) => {
                            self.status = "操作失败".into();
                            self.pending_error = Some(error);
                        }
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    changed = true;
                    self.io = None;
                    self.pending_error = Some("文件任务意外退出".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        changed
    }
}

pub fn run(product: Product) -> Result<(), String> {
    let entered = Instant::now();
    let args: Vec<_> = std::env::args().skip(1).collect();
    let smoke_ms = args
        .iter()
        .find_map(|a| a.strip_prefix("--smoke-ms="))
        .and_then(|v| v.parse().ok());
    let open = args
        .iter()
        .find_map(|a| a.strip_prefix("--open="))
        .map(PathBuf::from);
    let sample = args.iter().any(|a| a == "--sample") || smoke_ms.is_some();
    let report = args
        .iter()
        .find_map(|a| a.strip_prefix("--report="))
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join("PythonVNA-native").join(format!(
                "{}-{}.json",
                product.name(),
                std::process::id()
            ))
        });
    let size = args
        .iter()
        .find_map(|a| a.strip_prefix("--size="))
        .and_then(|v| v.split_once('x'))
        .and_then(|(w, h)| Some((w.parse::<i32>().ok()?, h.parse::<i32>().ok()?)))
        .unwrap_or((1220, 800));
    unsafe {
        SetProcessDPIAware();
        let screen = GetDC(0);
        let dpi = if screen != 0 {
            GetDeviceCaps(screen, LOGPIXELSX as i32).max(96)
        } else {
            96
        };
        if screen != 0 {
            ReleaseDC(0, screen);
        }
        let font = CreateFontW(
            -16,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            wide("Microsoft YaHei UI").as_ptr(),
        );
        if font == 0 {
            return Err("Could not create UI font".into());
        }
        let control_font = CreateFontW(
            -16 * dpi / 96,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            0,
            wide("Microsoft YaHei UI").as_ptr(),
        );
        if control_font == 0 {
            DeleteObject(font);
            return Err("Could not create control font".into());
        }
        let class_name = wide(&format!("PythonVNANative{}", product.name()));
        let instance = GetModuleHandleW(std::ptr::null());
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(0, IDC_ARROW),
            hIcon: LoadIconW(instance, 1usize as *const u16),
            lpszClassName: class_name.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&class) == 0 {
            DeleteObject(font);
            DeleteObject(control_font);
            return Err("Could not register native window".into());
        }
        let mut app = Box::new(App {
            product,
            entered,
            ready_ms: None,
            report,
            smoke_ms,
            dpi,
            font,
            control_font,
            controls: vec![],
            data: None,
            acquisition: None,
            io: None,
            pending_error: None,
            last_error: None,
            status: "就绪 · 原生预览 · 设备采集尚未迁移".into(),
            visible: [true; 4],
            range: None,
            closing: false,
            frames: 0,
            dc: 0,
            bitmap: 0,
            original: 0,
            buffer_size: (0, 0),
        });
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide(&format!(
                "{} · Rust 原生预览 {} · 基线 {}",
                product.name(),
                PREVIEW_VERSION,
                BASELINE_VERSION
            ))
            .as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            (size.0.clamp(760, 3000) * dpi / 96).min(GetSystemMetrics(SM_CXSCREEN) - 32),
            (size.1.clamp(520, 2000) * dpi / 96).min(GetSystemMetrics(SM_CYSCREEN) - 64),
            0,
            0,
            instance,
            app.as_mut() as *mut App as *const c_void,
        );
        if hwnd == 0 {
            DeleteObject(font);
            DeleteObject(control_font);
            return Err(format!("CreateWindowExW: {}", GetLastError()));
        }
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        if let Some(path) = open {
            app.load(path);
        } else if sample {
            if product == Product::Test {
                app.start(true);
            } else {
                app.sample();
            }
        }
        InvalidateRect(hwnd, std::ptr::null(), 0);
        let mut message: MSG = std::mem::zeroed();
        let failed = loop {
            let result = GetMessageW(&mut message, 0, 0, 0);
            if result <= 0 {
                break result < 0;
            }
            if IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        };
        app.report();
        if app.dc != 0 {
            SelectObject(app.dc, app.original);
            DeleteObject(app.bitmap);
            DeleteDC(app.dc);
        }
        DeleteObject(font);
        DeleteObject(control_font);
        if failed {
            Err("Native message loop failed".into())
        } else {
            Ok(())
        }
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        SetWindowLongPtrW(
            hwnd,
            GWLP_USERDATA,
            (*(lp as *const CREATESTRUCTW)).lpCreateParams as _,
        );
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let app = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if app.is_null() {
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    match message {
        WM_ERASEBKGND => 1,
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            SetBkColor(wp as HDC, BACKGROUND);
            SetTextColor(wp as HDC, INK);
            GetSysColorBrush(COLOR_BTNFACE)
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            DefWindowProcW(hwnd, message, wp, lp)
        }
        WM_CREATE => {
            create_controls(hwnd, &mut *app);
            SetTimer(hwnd, 1, 33, None);
            0
        }
        WM_GETMINMAXINFO => {
            (*(lp as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                x: 760 * (*app).dpi / 96,
                y: 520 * (*app).dpi / 96,
            };
            0
        }
        WM_COMMAND => {
            let id = wp & 0xffff;
            if id == OPEN || id == SAVE {
                if !(*app).busy() {
                    // Native dialogs pump messages; do not hold an App borrow across them.
                    if let Some(path) = choose_file(hwnd, id == SAVE) {
                        if id == OPEN {
                            (*app).load(path);
                        } else if let Some(data) = &(*app).data {
                            let raw = data.raw.clone();
                            let (sender, receiver) = mpsc::sync_channel(1);
                            (*app).io = Some(receiver);
                            (*app).status = "正在保存原始快照…".into();
                            std::thread::spawn(move || {
                                let result = vna_formats::save_raw_csv(&path, &raw)
                                    .map(|_| IoResult::Saved(path));
                                let _ = sender.send(result);
                            });
                        }
                    }
                }
            } else {
                let app = &mut *app;
                match id {
                    START => app.start(false),
                    AVERAGE => app.start(true),
                    STOP => {
                        if let Some(worker) = &app.acquisition {
                            worker.request_stop();
                            app.status = "正在停止…".into();
                        }
                    }
                    SAMPLE if !app.busy() => app.sample(),
                    FIT => app.range = None,
                    channel if (CHANNEL..CHANNEL + 4).contains(&channel) => {
                        app.visible[channel - CHANNEL] =
                            SendMessageW(lp as HWND, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
                    }
                    _ => {}
                }
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_TIMER => {
            let error = {
                let state = &mut *app;
                let changed = state.poll();
                if state
                    .smoke_ms
                    .map(|ms| state.entered.elapsed().as_millis() >= ms as u128)
                    .unwrap_or(false)
                {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                if state.closing && state.acquisition.is_none() && state.io.is_none() {
                    PostMessageW(hwnd, WM_CLOSE, 0, 0);
                }
                update_controls(state);
                if changed {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                }
                state.pending_error.take()
            };
            if let Some(error) = error {
                (*app).last_error = Some(error.clone());
                (*app).status = format!("错误：{error}");
                InvalidateRect(hwnd, std::ptr::null(), 0);
                if (*app).smoke_ms.is_none() {
                    MessageBoxW(
                        hwnd,
                        wide(&error).as_ptr(),
                        wide("操作失败").as_ptr(),
                        MB_ICONERROR,
                    );
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) as u16) as i16;
            let range = (*app).range.unwrap_or_else(|| auto_range(&*app));
            (*app).range = Some((range * if delta > 0 { 0.8 } else { 1.25 }).clamp(1e-9, 1e12));
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_LBUTTONDBLCLK => {
            (*app).range = None;
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_SIZE => {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_PAINT => {
            paint(hwnd, &mut *app);
            0
        }
        WM_CLOSE => {
            if (*app).acquisition.is_some() || (*app).io.is_some() {
                (*app).closing = true;
                if let Some(worker) = &(*app).acquisition {
                    worker.request_stop();
                }
                (*app).status = "正在结束后台任务…".into();
            } else {
                KillTimer(hwnd, 1);
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

unsafe fn control(
    hwnd: HWND,
    app: &mut App,
    text: &str,
    id: usize,
    style: u32,
    x: i32,
    y: i32,
    width: i32,
) {
    let child = CreateWindowExW(
        0,
        wide("BUTTON").as_ptr(),
        wide(text).as_ptr(),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
        x * app.dpi / 96,
        y * app.dpi / 96,
        width * app.dpi / 96,
        30 * app.dpi / 96,
        hwnd,
        id as HMENU,
        GetModuleHandleW(std::ptr::null()),
        std::ptr::null(),
    );
    SendMessageW(child, WM_SETFONT, app.control_font as usize, 1);
    app.controls.push((id, child));
}

unsafe fn create_controls(hwnd: HWND, app: &mut App) {
    if app.product == Product::Test {
        control(
            hwnd,
            app,
            "瞬时采集",
            START,
            BS_PUSHBUTTON as u32,
            206,
            16,
            100,
        );
        control(
            hwnd,
            app,
            "平均采集",
            AVERAGE,
            BS_PUSHBUTTON as u32,
            316,
            16,
            100,
        );
        control(hwnd, app, "停止", STOP, BS_PUSHBUTTON as u32, 426, 16, 70);
    } else {
        control(
            hwnd,
            app,
            "打开快照",
            OPEN,
            BS_PUSHBUTTON as u32,
            206,
            16,
            100,
        );
        control(
            hwnd,
            app,
            "载入示例",
            SAMPLE,
            BS_PUSHBUTTON as u32,
            316,
            16,
            100,
        );
    }
    control(
        hwnd,
        app,
        "保存快照",
        SAVE,
        BS_PUSHBUTTON as u32,
        506,
        16,
        100,
    );
    control(
        hwnd,
        app,
        "自动范围",
        FIT,
        BS_PUSHBUTTON as u32,
        616,
        16,
        100,
    );
    if app.product == Product::Test {
        control(
            hwnd,
            app,
            "打开快照",
            OPEN,
            BS_PUSHBUTTON as u32,
            16,
            352,
            164,
        );
    }
    for ch in 0..4 {
        control(
            hwnd,
            app,
            &format!("CH{}  /  ai{}", ch + 1, ch),
            CHANNEL + ch,
            BS_AUTOCHECKBOX as u32,
            16,
            198 + ch as i32 * 34,
            164,
        );
        SendMessageW(
            app.controls.last().unwrap().1,
            BM_SETCHECK,
            BST_CHECKED as usize,
            0,
        );
    }
    update_controls(app);
}

unsafe fn update_controls(app: &App) {
    for (id, hwnd) in &app.controls {
        let enabled = match *id {
            START | AVERAGE | SAMPLE | OPEN => !app.busy(),
            SAVE => !app.busy() && app.data.is_some(),
            STOP => app.acquisition.is_some() && !app.closing,
            _ => !app.closing,
        };
        // Avoid repeatedly reconfiguring an unchanged native control.
        if IsWindowEnabled(*hwnd) != enabled as i32 {
            EnableWindow(*hwnd, enabled as i32);
        }
    }
}

unsafe fn choose_file(hwnd: HWND, save: bool) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    let filter = wide("PythonVNA 原始快照 (*.csv)\0*.csv\0");
    let mut options: OPENFILENAMEW = std::mem::zeroed();
    options.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    options.hwndOwner = hwnd;
    options.lpstrFilter = filter.as_ptr();
    options.lpstrFile = buffer.as_mut_ptr();
    options.nMaxFile = buffer.len() as u32;
    let extension = wide("csv");
    options.lpstrDefExt = extension.as_ptr();
    options.Flags = OFN_EXPLORER
        | OFN_NOCHANGEDIR
        | OFN_PATHMUSTEXIST
        | if save { 0 } else { OFN_FILEMUSTEXIST };
    let selected = if save {
        GetSaveFileNameW(&mut options)
    } else {
        GetOpenFileNameW(&mut options)
    };
    if selected == 0 {
        return None;
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..end])))
}

fn auto_range(app: &App) -> f64 {
    app.data
        .as_ref()
        .map(|d| {
            d.raw
                .volts
                .iter()
                .enumerate()
                .filter(|(i, _)| app.visible.get(*i).copied().unwrap_or(false))
                .flat_map(|(_, row)| row)
                .fold(0.0f64, |max, v| max.max(v.abs()))
                * 1.15
        })
        .unwrap_or(1.0)
        .max(1e-6)
}

unsafe fn paint(hwnd: HWND, app: &mut App) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let target = BeginPaint(hwnd, &mut ps);
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    if client.right <= 0 || client.bottom <= 0 {
        EndPaint(hwnd, &ps);
        return;
    }
    if app.dc == 0 {
        app.dc = CreateCompatibleDC(target);
    }
    if app.dc == 0 {
        EndPaint(hwnd, &ps);
        return;
    }
    if app.buffer_size != (client.right, client.bottom) {
        let bitmap = CreateCompatibleBitmap(target, client.right, client.bottom);
        if bitmap == 0 {
            EndPaint(hwnd, &ps);
            return;
        }
        let previous = SelectObject(app.dc, bitmap);
        if app.original == 0 {
            app.original = previous;
        }
        if app.bitmap != 0 {
            DeleteObject(app.bitmap);
        }
        app.bitmap = bitmap;
        app.buffer_size = (client.right, client.bottom);
    }
    let dc = app.dc;
    SetMapMode(dc, MM_ANISOTROPIC);
    SetWindowExtEx(dc, 96, 96, std::ptr::null_mut());
    SetViewportExtEx(dc, app.dpi, app.dpi, std::ptr::null_mut());
    let width = client.right * 96 / app.dpi;
    let height = client.bottom * 96 / app.dpi;
    let previous_font = SelectObject(dc, app.font);
    SetBkMode(dc, TRANSPARENT as i32);
    fill(
        dc,
        RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        BACKGROUND,
    );
    text(dc, 16, 22, app.product.name(), INK);
    text(
        dc,
        16,
        66,
        if app.product == Product::Test {
            "振动采集"
        } else {
            "振动分析"
        },
        INK,
    );
    text(dc, 16, 98, "数据源：模拟 / 快照", MUTED);
    text(dc, 16, 128, "设备驱动：待验收", MUTED);
    text(dc, 16, 166, "显示通道", INK);
    line(dc, (192, 0), (192, height - 34), GRID);
    line(dc, (192, 60), (width, 60), GRID);
    text(dc, 210, 76, "时域  [V]", INK);
    let chart_height = ((height - 254) / 2).max(80);
    let top = RECT {
        left: 280,
        top: 112,
        right: width - 30,
        bottom: 112 + chart_height,
    };
    let bottom = RECT {
        left: 280,
        top: top.bottom + 70,
        right: width - 30,
        bottom: top.bottom + 70 + chart_height,
    };
    let range = app.range.unwrap_or_else(|| auto_range(app));
    let rate = app
        .data
        .as_ref()
        .map(|d| d.raw.actual_sample_rate)
        .unwrap_or(4096.0);
    let count = app
        .data
        .as_ref()
        .map(|d| d.raw.volts[0].len())
        .unwrap_or(2048);
    let first = app.data.as_ref().map(|d| d.raw.first_sample).unwrap_or(0) as f64 / rate;
    axes(
        dc,
        top,
        first,
        first + (count - 1) as f64 / rate,
        -range,
        range,
    );
    axes(
        dc,
        bottom,
        0.0,
        (count / 2) as f64 * rate / count as f64,
        -150.0,
        10.0,
    );
    text(dc, 210, bottom.top - 30, "PSD  [dB re 1 V²/Hz]", INK);
    if let Some(data) = &app.data {
        for channel in 0..data.raw.volts.len().min(4) {
            if app.visible[channel] {
                curve(
                    dc,
                    top,
                    &data.raw.volts[channel],
                    -range,
                    range,
                    COLORS[channel],
                    false,
                );
                curve(
                    dc,
                    bottom,
                    &data.measurement.psd[channel],
                    -150.0,
                    10.0,
                    COLORS[channel],
                    true,
                );
            }
        }
        text(
            dc,
            410,
            76,
            &format!(
                "{rate:.3} Hz  /  {count} 点  /  平均 {} 次",
                data.measurement.average_count
            ),
            MUTED,
        );
    } else {
        text(dc, 300, top.top + 28, "等待采集或载入原始快照", MUTED);
    }
    let status_rect = RECT {
        left: 0,
        top: height - 34,
        right: width,
        bottom: height,
    };
    fill(dc, status_rect, BACKGROUND);
    line(dc, (0, height - 34), (width, height - 34), GRID);
    // Clip long paths and errors so they cannot draw over the plotting area.
    let mut status_rect = RECT {
        left: 16,
        top: height - 28,
        right: width - 16,
        bottom: height - 4,
    };
    let status = wide(&app.status);
    SetTextColor(dc, MUTED);
    DrawTextW(
        dc,
        status.as_ptr(),
        -1,
        &mut status_rect,
        DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    SetMapMode(dc, MM_TEXT);
    BitBlt(target, 0, 0, client.right, client.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, previous_font);
    EndPaint(hwnd, &ps);
    app.frames += 1;
    if app.ready_ms.is_none() {
        app.ready_ms = Some(app.entered.elapsed().as_secs_f64() * 1000.0);
        app.report();
    }
}
