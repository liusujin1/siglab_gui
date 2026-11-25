use crate::dsp::{Simulation, CHANNELS, SAMPLES, SAMPLE_RATE};
use std::ffi::c_void;
use std::path::PathBuf;
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const START: usize = 101;
const AVERAGE: usize = 102;
const RESET: usize = 103;
const CHANNEL: usize = 110;
const FREQUENCY: usize = 120;
const AMPLITUDE: usize = 121;
const TBM_GETPOS: u32 = WM_USER;
const BG: u32 = rgb(245, 247, 249);
const INK: u32 = rgb(32, 43, 53);
const MUTED: u32 = rgb(100, 114, 126);
const GRID: u32 = rgb(227, 232, 236);
const COLORS: [u32; CHANNELS] = [
    rgb(0, 132, 126),
    rgb(205, 69, 115),
    rgb(211, 130, 25),
    rgb(58, 104, 205),
];

const fn rgb(r: u32, g: u32, b: u32) -> u32 {
    r | (g << 8) | (b << 16)
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

struct App {
    simulation: Simulation,
    entered: Instant,
    previous_tick: Instant,
    report: PathBuf,
    auto_close_ms: Option<u64>,
    running: bool,
    visible: [bool; CHANNELS],
    controls: Vec<HWND>,
    font: HFONT,
    control_font: HFONT,
    title_font: HFONT,
    dpi: i32,
    frames: u64,
    first_paint_ms: Option<f64>,
    calculation_ms: f64,
    paint_ms: f64,
    paint_stages_ms: [f64; 4],
    buffer_dc: HDC,
    buffer_bitmap: HBITMAP,
    buffer_original: HGDIOBJ,
    buffer_size: (i32, i32),
    display_range: f64,
    fractional_samples: f64,
    average_control: HWND,
}

impl App {
    fn report(&self) {
        if let Some(parent) = self.report.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let peaks: Vec<_> = self.simulation.psd.iter().map(|psd| {
            let bin = psd.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).unwrap().0;
            format!("{:.1}", bin as f64 * SAMPLE_RATE / SAMPLES as f64)
        }).collect();
        let text = format!(
            "Rust VNA Demo 0.1.0\r\n\
             Architecture: {}\r\n\
             Executable: {}\r\n\
             OS: Windows (Win7 compatibility build; target machine validation required)\r\n\
             Source: SIMULATED DATA ONLY; no hardware access\r\n\
             Rendering: Win32 GDI (no Qt / WebView / OpenGL)\r\n\
             Sample rate: {SAMPLE_RATE} Hz\r\nFFT size: {SAMPLES}\r\n\
             First paint after Rust entry: {:.3} ms\r\n\
             NOTE: This excludes OS executable loading and network/security scanning.\r\n\
             Frames painted: {}\r\n\
             Last four-channel DSP time: {:.3} ms\r\n\
             Last plot paint time: {:.3} ms\r\n\
             Paint stages (prepare/axes/curves/present), ms: {:.3?}\r\n\
             Averaging: {}\r\nAverage count: {}\r\n\
             Peak frequencies (Hz): {}\r\n\
             Runtime: {:.3} s\r\n",
            std::env::consts::ARCH,
            std::env::current_exe().unwrap_or_default().display(),
            self.first_paint_ms.unwrap_or(-1.0),
            self.frames,
            self.calculation_ms,
            self.paint_ms,
            self.paint_stages_ms,
            self.simulation.average,
            self.simulation.average_count,
            peaks.join(", "),
            self.entered.elapsed().as_secs_f64(),
        );
        let _ = std::fs::write(&self.report, text);
    }
}

pub fn run(entered: Instant, report: PathBuf, auto_close_ms: Option<u64>) -> Result<(), String> {
    unsafe {
        SetProcessDPIAware();
        let screen_dc = GetDC(0);
        let dpi = if screen_dc != 0 { GetDeviceCaps(screen_dc, LOGPIXELSX as i32).max(96) } else { 96 };
        if screen_dc != 0 { ReleaseDC(0, screen_dc); }
        let instance = GetModuleHandleW(std::ptr::null());
        let class = wide("RustVnaNetworkDemo");
        let common = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        };
        InitCommonControlsEx(&common);
        let wc = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(0, IDC_ARROW),
            hIcon: LoadIconW(0, IDI_APPLICATION),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(format!("RegisterClassW failed: {}", GetLastError()));
        }
        let font = CreateFontW(
            -16, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, CLEARTYPE_QUALITY as u32, 0, wide("Segoe UI").as_ptr(),
        );
        let title_font = CreateFontW(
            -19, 0, 0, 0, 600, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, CLEARTYPE_QUALITY as u32, 0, wide("Segoe UI").as_ptr(),
        );
        let control_font = CreateFontW(
            -16 * dpi / 96, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET as u32,
            0, 0, CLEARTYPE_QUALITY as u32, 0, wide("Segoe UI").as_ptr(),
        );
        let mut app = Box::new(App {
            simulation: Simulation::new(),
            entered,
            previous_tick: Instant::now(),
            report,
            auto_close_ms,
            running: true,
            visible: [true; CHANNELS],
            controls: vec![],
            font,
            control_font,
            title_font,
            dpi,
            frames: 0,
            first_paint_ms: None,
            calculation_ms: 0.0,
            paint_ms: 0.0,
            paint_stages_ms: [0.0; 4],
            buffer_dc: 0,
            buffer_bitmap: 0,
            buffer_original: 0,
            buffer_size: (0, 0),
            display_range: 1.6,
            fractional_samples: 0.0,
            average_control: 0,
        });
        let hwnd = CreateWindowExW(
            0, class.as_ptr(), wide("Rust VNA Demo | loading").as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            CW_USEDEFAULT, CW_USEDEFAULT,
            (1120 * dpi / 96).min(GetSystemMetrics(SM_CXSCREEN) - 40 * dpi / 96),
            (760 * dpi / 96).min(GetSystemMetrics(SM_CYSCREEN) - 80 * dpi / 96),
            0, 0, instance, app.as_mut() as *mut App as *const c_void,
        );
        if hwnd == 0 {
            DeleteObject(font);
            DeleteObject(control_font);
            DeleteObject(title_font);
            return Err(format!("CreateWindowExW failed: {}", GetLastError()));
        }
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        let mut message: MSG = std::mem::zeroed();
        loop {
            let status = GetMessageW(&mut message, 0, 0, 0);
            if status == 0 { break; }
            if status == -1 {
                DestroyWindow(hwnd);
                return Err(format!("GetMessageW failed: {}", GetLastError()));
            }
            if IsDialogMessageW(hwnd, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        app.report();
        if app.buffer_dc != 0 {
            if app.buffer_original != 0 { SelectObject(app.buffer_dc, app.buffer_original); }
            if app.buffer_bitmap != 0 { DeleteObject(app.buffer_bitmap); }
            DeleteDC(app.buffer_dc);
        }
        DeleteObject(app.font);
        DeleteObject(app.control_font);
        DeleteObject(app.title_font);
        Ok(())
    }
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let create = &*(lp as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as _);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut App;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    // Drawing a child control can send messages recursively. Child background
    // messages never borrow App, so the mutable borrow below is not re-entered.
    match msg {
        WM_ERASEBKGND => return 1,
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            SetBkColor(wp as HDC, BG);
            SetTextColor(wp as HDC, INK);
            return GetSysColorBrush(COLOR_BTNFACE);
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        _ => {}
    }
    match msg {
        WM_CREATE => {
            create_controls(hwnd, &mut *ptr);
            SetTimer(hwnd, 1, 33, None);
            0
        }
        WM_GETMINMAXINFO => {
            let info = &mut *(lp as *mut MINMAXINFO);
            info.ptMinTrackSize = POINT { x: 880 * (*ptr).dpi / 96, y: 600 * (*ptr).dpi / 96 };
            0
        }
        WM_COMMAND => {
            let app = &mut *ptr;
            match wp & 0xffff {
                START => {
                    app.running = !app.running;
                    app.previous_tick = Instant::now();
                    SetWindowTextW(app.controls[0], wide(if app.running { "Pause" } else { "Start" }).as_ptr());
                }
                AVERAGE => {
                    app.simulation.average = SendMessageW(app.average_control, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
                    app.simulation.reset_average();
                }
                RESET => app.simulation.reset_average(),
                id if (CHANNEL..CHANNEL + CHANNELS).contains(&id) => {
                    app.visible[id - CHANNEL] = SendMessageW(lp as HWND, BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
                }
                _ => {}
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_HSCROLL => {
            let app = &mut *ptr;
            let id = GetDlgCtrlID(lp as HWND) as usize;
            let value = SendMessageW(lp as HWND, TBM_GETPOS, 0, 0) as f64;
            if id == FREQUENCY {
                app.simulation.frequency = value;
            } else if id == AMPLITUDE {
                app.simulation.amplitude = value / 100.0;
                app.display_range = 1.6 * app.simulation.amplitude;
            }
            app.simulation.reset_average();
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_MOUSEWHEEL => {
            let app = &mut *ptr;
            let wheel = ((wp >> 16) as u16) as i16;
            app.display_range = (app.display_range * if wheel > 0 { 0.8 } else { 1.25 }).clamp(0.05, 50.0);
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_LBUTTONDBLCLK => {
            let app = &mut *ptr;
            app.display_range = 1.6 * app.simulation.amplitude;
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_TIMER => {
            let app = &mut *ptr;
            if app.auto_close_ms.map(|ms| app.entered.elapsed().as_millis() >= ms as u128).unwrap_or(false) {
                // Defer destruction until this App borrow has ended.
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
                return 0;
            }
            let dt = app.previous_tick.elapsed().as_secs_f64().min(0.25);
            app.previous_tick = Instant::now();
            if app.running {
                let start = Instant::now();
                let available = dt * SAMPLE_RATE + app.fractional_samples;
                let count = available.floor() as usize;
                app.fractional_samples = available - count as f64;
                if count > 0 {
                    app.simulation.advance(count);
                }
                app.calculation_ms = start.elapsed().as_secs_f64() * 1000.0;
            }
            if app.running { InvalidateRect(hwnd, std::ptr::null(), 0); }
            0
        }
        WM_PAINT => {
            paint(hwnd, &mut *ptr);
            0
        }
        WM_SIZE => {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_CLOSE => {
            KillTimer(hwnd, 1);
            (*ptr).report();
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn control(hwnd: HWND, app: &mut App, class: &str, text: &str, id: usize, style: u32, x: i32, y: i32, w: i32) -> HWND {
    let child = CreateWindowExW(
        0, wide(class).as_ptr(), wide(text).as_ptr(),
        WS_CHILD | WS_VISIBLE | style,
        x * app.dpi / 96, y * app.dpi / 96, w * app.dpi / 96, 28 * app.dpi / 96,
        hwnd, id as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null(),
    );
    SendMessageW(child, WM_SETFONT, app.control_font as usize, 1);
    app.controls.push(child);
    child
}

unsafe fn create_controls(hwnd: HWND, app: &mut App) {
    control(hwnd, app, "BUTTON", "Pause", START, WS_TABSTOP | BS_PUSHBUTTON as u32, 18, 12, 76);
    app.average_control = control(hwnd, app, "BUTTON", "Average PSD", AVERAGE, WS_TABSTOP | BS_AUTOCHECKBOX as u32, 112, 12, 136);
    control(hwnd, app, "BUTTON", "Reset average", RESET, WS_TABSTOP | BS_PUSHBUTTON as u32, 258, 12, 130);
    for channel in 0..CHANNELS {
        let check = control(hwnd, app, "BUTTON", &format!("CH{}", channel + 1), CHANNEL + channel,
            WS_TABSTOP | BS_AUTOCHECKBOX as u32, 414 + channel as i32 * 76, 12, 72);
        SendMessageW(check, BM_SETCHECK, BST_CHECKED as usize, 0);
    }
    control(hwnd, app, "STATIC", "Frequency", 0, 0, 18, 52, 84);
    let frequency = control(hwnd, app, "msctls_trackbar32", "", FREQUENCY,
        WS_TABSTOP | TBS_NOTICKS, 104, 49, 210);
    SendMessageW(frequency, TBM_SETRANGE, 0, (20 | (240 << 16)) as isize);
    SendMessageW(frequency, TBM_SETPOS, 1, 48);
    control(hwnd, app, "STATIC", "Amplitude", 0, 0, 338, 52, 84);
    let amplitude = control(hwnd, app, "msctls_trackbar32", "", AMPLITUDE,
        WS_TABSTOP | TBS_NOTICKS, 424, 49, 210);
    SendMessageW(amplitude, TBM_SETRANGE, 0, (10 | (300 << 16)) as isize);
    SendMessageW(amplitude, TBM_SETPOS, 1, 100);
}

unsafe fn text(dc: HDC, x: i32, y: i32, value: &str, color: u32) {
    let value: Vec<u16> = value.encode_utf16().collect();
    SetTextColor(dc, color);
    TextOutW(dc, x, y, value.as_ptr(), value.len() as i32);
}

unsafe fn fill(dc: HDC, rect: &RECT, color: u32) {
    let brush = CreateSolidBrush(color);
    FillRect(dc, rect, brush);
    DeleteObject(brush);
}

unsafe fn line(dc: HDC, x0: i32, y0: i32, x1: i32, y1: i32, color: u32, width: i32) {
    let pen = CreatePen(PS_SOLID, width, color);
    let old = SelectObject(dc, pen);
    MoveToEx(dc, x0, y0, std::ptr::null_mut());
    LineTo(dc, x1, y1);
    SelectObject(dc, old);
    DeleteObject(pen);
}

unsafe fn axes(dc: HDC, bounds: RECT, is_psd: bool, range: f64) {
    fill(dc, &bounds, rgb(255, 255, 255));
    for i in 0..=4 {
        let y = bounds.top + (bounds.bottom - bounds.top) * i / 4;
        line(dc, bounds.left, y, bounds.right, y, GRID, 1);
        let label = if is_psd { format!("{:>4} dB", -i * 30) }
            else { format!("{:>5.2}", range - 2.0 * range * i as f64 / 4.0) };
        text(dc, 18, y - 9, &label, MUTED);
    }
    for i in 0..=5 {
        let x = bounds.left + (bounds.right - bounds.left) * i / 5;
        line(dc, x, bounds.top, x, bounds.bottom, GRID, 1);
        let label = if is_psd { format!("{}", i * 200) } else { format!("{:.1}", i as f64 * 0.1) };
        text(dc, x - 9, bounds.bottom + 6, &label, MUTED);
    }
    text(dc, bounds.right - 22, bounds.top - 22, if is_psd { "Hz" } else { "s" }, MUTED);
}

unsafe fn curve(dc: HDC, bounds: RECT, data: &[f64], psd: bool, range: f64, color: u32) {
    let visible = if psd { 501.min(data.len()) } else { data.len() };
    let max_index = visible.saturating_sub(1).max(1);
    let points: Vec<POINT> = data[..visible].iter().enumerate().map(|(i, value)| {
        let proportion = if psd { -10.0 * value.max(1e-12).log10() / 120.0 }
            else { 0.5 - value / (2.0 * range) };
        POINT {
            x: bounds.left + ((bounds.right - bounds.left) as f64 * i as f64 / max_index as f64).round() as i32,
            y: bounds.top + ((bounds.bottom - bounds.top) as f64 * proportion.clamp(0.0, 1.0)).round() as i32,
        }
    }).collect();
    // Cosmetic pens avoid GDI's expensive wide-line rasterizer at high DPI.
    let pen = CreatePen(PS_SOLID, 0, color);
    let old = SelectObject(dc, pen);
    Polyline(dc, points.as_ptr(), points.len() as i32);
    OffsetViewportOrgEx(dc, 1, 0, std::ptr::null_mut());
    Polyline(dc, points.as_ptr(), points.len() as i32);
    OffsetViewportOrgEx(dc, -1, 0, std::ptr::null_mut());
    SelectObject(dc, old);
    DeleteObject(pen);
}

unsafe fn paint(hwnd: HWND, app: &mut App) {
    let started = Instant::now();
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let target = BeginPaint(hwnd, &mut ps);
    let mut client: RECT = std::mem::zeroed();
    GetClientRect(hwnd, &mut client);
    if client.right <= 0 || client.bottom <= 0 {
        EndPaint(hwnd, &ps);
        return;
    }
    if app.buffer_dc == 0 {
        app.buffer_dc = CreateCompatibleDC(target);
    }
    if app.buffer_dc == 0 {
        EndPaint(hwnd, &ps);
        return;
    }
    let dc = app.buffer_dc;
    if app.buffer_size != (client.right, client.bottom) {
        let bitmap = CreateCompatibleBitmap(target, client.right, client.bottom);
        if bitmap == 0 { EndPaint(hwnd, &ps); return; }
        let previous = SelectObject(dc, bitmap);
        if app.buffer_original == 0 { app.buffer_original = previous; }
        if app.buffer_bitmap != 0 { DeleteObject(app.buffer_bitmap); }
        app.buffer_bitmap = bitmap;
        app.buffer_size = (client.right, client.bottom);
    }
    app.paint_stages_ms[0] = started.elapsed().as_secs_f64() * 1000.0;
    let axes_started = Instant::now();
    SetMapMode(dc, MM_ANISOTROPIC);
    SetWindowExtEx(dc, 96, 96, std::ptr::null_mut());
    SetViewportExtEx(dc, app.dpi, app.dpi, std::ptr::null_mut());
    let physical_width = client.right;
    let physical_height = client.bottom;
    client.right = physical_width * 96 / app.dpi;
    client.bottom = physical_height * 96 / app.dpi;
    let old_font = SelectObject(dc, app.font);
    SetBkMode(dc, TRANSPARENT as i32);
    fill(dc, &client, BG);
    text(dc, 666, 53, &format!("{:.0} Hz / {:.2} V", app.simulation.frequency, app.simulation.amplitude), INK);
    line(dc, 0, 90, client.right, 90, GRID, 1);
    SelectObject(dc, app.title_font);
    text(dc, 18, 105, "Time waveform", INK);
    SelectObject(dc, app.font);
    text(dc, 210, 108, "4096 Hz / 2048 samples", MUTED);
    let plot_height = ((client.bottom - 286) / 2).max(90);
    let top = RECT { left: 92, top: 143, right: client.right - 26, bottom: 143 + plot_height };
    let bottom = RECT { left: 92, top: top.bottom + 83, right: client.right - 26, bottom: top.bottom + 83 + plot_height };
    axes(dc, top, false, app.display_range);
    axes(dc, bottom, true, app.display_range);
    SelectObject(dc, app.title_font);
    text(dc, 18, bottom.top - 38, "Power spectral density", INK);
    SelectObject(dc, app.font);
    text(dc, 245, bottom.top - 35, &format!(
        "{} / {} averages", if app.simulation.average { "AVERAGING" } else { "INSTANT" }, app.simulation.average_count
    ), MUTED);
    app.paint_stages_ms[1] = axes_started.elapsed().as_secs_f64() * 1000.0;
    let curves_started = Instant::now();
    for channel in 0..CHANNELS {
        if !app.visible[channel] { continue; }
        curve(dc, top, &app.simulation.signals[channel], false, app.display_range, COLORS[channel]);
        curve(dc, bottom, &app.simulation.psd[channel], true, app.display_range, COLORS[channel]);
        let x = client.right - 360 + channel as i32 * 82;
        line(dc, x, 119, x + 16, 119, COLORS[channel], 2);
        text(dc, x + 22, 108, &format!("CH{}", channel + 1), INK);
    }
    app.paint_stages_ms[2] = curves_started.elapsed().as_secs_f64() * 1000.0;
    let present_started = Instant::now();
    let footer_y = client.bottom - 28;
    fill(dc, &RECT { left: 0, top: footer_y - 6, right: client.right, bottom: client.bottom }, BG);
    line(dc, 0, footer_y - 6, client.right, footer_y - 6, GRID, 1);
    let ready_ms = app.first_paint_ms.unwrap_or_else(|| app.entered.elapsed().as_secs_f64() * 1000.0);
    text(dc, 18, footer_y, &format!(
        "{}   |   first paint (after entry): {:.1} ms   |   DSP: {:.2} ms   |   paint: {:.2} ms   |   frames: {}",
        if app.running { "RUNNING" } else { "PAUSED" }, ready_ms, app.calculation_ms, app.paint_ms, app.frames,
    ), MUTED);
    SetMapMode(dc, MM_TEXT);
    BitBlt(target, 0, 0, physical_width, physical_height, dc, 0, 0, SRCCOPY);
    SelectObject(dc, old_font);
    EndPaint(hwnd, &ps);
    app.paint_stages_ms[3] = present_started.elapsed().as_secs_f64() * 1000.0;
    app.frames += 1;
    app.paint_ms = started.elapsed().as_secs_f64() * 1000.0;
    if app.first_paint_ms.is_none() {
        app.first_paint_ms = Some(app.entered.elapsed().as_secs_f64() * 1000.0);
        app.report();
        SetWindowTextW(hwnd, wide(&format!("Rust VNA Demo | Ready | {} | simulated data", std::env::consts::ARCH)).as_ptr());
    }
}
