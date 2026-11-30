#![windows_subsystem = "windows"]
#![allow(non_snake_case)]

use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};
use vna_core::Error;
use vna_formats::updater::{
    run_update_workflow, schedule_runner_cleanup, write_update_log, ProgressUpdate, WorkflowArgs,
    WorkflowOutcome,
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    Graphics::Gdi::{
        CreateFontW, DeleteObject, GetDC, GetDeviceCaps, GetStockObject, ReleaseDC,
        CLEARTYPE_QUALITY, DEFAULT_CHARSET, DEFAULT_GUI_FONT, DEFAULT_PITCH, FF_SWISS,
        FW_NORMAL, LOGPIXELSX, LOGPIXELSY, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
    },
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Controls::{
            InitCommonControlsEx, INITCOMMONCONTROLSEX, ICC_PROGRESS_CLASS, PBM_SETMARQUEE,
            PBM_SETPOS, PBM_SETRANGE32, PBS_MARQUEE,
        },
        WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
            GetSystemMetrics, LoadCursorW, MessageBoxW, PostMessageW, PostQuitMessage,
            RegisterClassW, SendMessageW, SetWindowTextW, ShowWindow, TranslateMessage,
            UnregisterClassW, IDC_ARROW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG,
            SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY,
            WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_SYSMENU, WS_VISIBLE,
        },
    },
};

const IDC_CANCEL: usize = 1001;
const WM_APP_PROGRESS: u32 = WM_APP + 1;
const WM_APP_DONE: u32 = WM_APP + 2;
const BS_PUSHBUTTON: u32 = 0x0000_0000;
const SS_LEFT: u32 = 0x0000_0000;

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|v| v == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
        .or_else(|| {
            args.iter()
                .find_map(|v| v.strip_prefix(&format!("{name}=")).map(String::from))
        })
}

fn show_message(title: &str, message: &str, flags: u32, no_dialog: bool) {
    if no_dialog {
        if flags & MB_ICONERROR != 0 {
            eprintln!("{title}: {message}");
        } else {
            println!("{title}: {message}");
        }
        return;
    }
    let t = wide(title);
    let m = wide(message);
    unsafe {
        MessageBoxW(0, m.as_ptr(), t.as_ptr(), MB_OK | flags);
    }
}

struct SharedUi {
    latest: Mutex<ProgressUpdate>,
    cancel: Arc<AtomicBool>,
    done: Mutex<Option<vna_core::Result<WorkflowOutcome>>>,
}

static GLOBAL_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

struct CancelGuard;

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = GLOBAL_CANCEL.lock() {
            *guard = None;
        }
    }
}

fn trigger_global_cancel() {
    if let Ok(guard) = GLOBAL_CANCEL.lock() {
        if let Some(ref cancel) = *guard {
            cancel.store(true, Ordering::Release);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND => {
            if (wparam & 0xFFFF) == IDC_CANCEL {
                trigger_global_cancel();
                return 0;
            }
        }
        WM_CLOSE => {
            trigger_global_cancel();
            return 0;
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            return 0;
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn run_with_win32_progress(args: WorkflowArgs) -> vna_core::Result<WorkflowOutcome> {
    let cancel = Arc::new(AtomicBool::new(false));
    let shared = Arc::new(SharedUi {
        latest: Mutex::new(ProgressUpdate {
            current: 0,
            total: 0,
            text: "正在准备更新…".into(),
        }),
        cancel: cancel.clone(),
        done: Mutex::new(None),
    });

    if let Ok(mut guard) = GLOBAL_CANCEL.lock() {
        *guard = Some(cancel.clone());
    }
    let _cancel_guard = CancelGuard;

    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_PROGRESS_CLASS,
        };
        InitCommonControlsEx(&icc);

        let (dpi_x, dpi_y) = {
            let dc = GetDC(0);
            if dc == 0 {
                (96, 96)
            } else {
                let x = GetDeviceCaps(dc, LOGPIXELSX as i32).max(96);
                let y = GetDeviceCaps(dc, LOGPIXELSY as i32).max(96);
                ReleaseDC(0, dc);
                (x, y)
            }
        };
        let sx = |px: i32| (px * dpi_x + 48) / 96;
        let sy = |px: i32| (px * dpi_y + 48) / 96;

        let hinstance = GetModuleHandleW(std::ptr::null());
        let class_name = wide("VNAUpdaterProgressClass");
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: 0,
            hCursor: LoadCursorW(0, IDC_ARROW),
            hbrBackground: 16, // COLOR_BTNFACE + 1
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        let registered = RegisterClassW(&wc) != 0;

        let width = sx(460);
        let height = sy(168);
        let screen_w = GetSystemMetrics(SM_CXSCREEN);
        let screen_h = GetSystemMetrics(SM_CYSCREEN);
        let x = ((screen_w - width) / 2).max(40);
        let y = ((screen_h - height) / 2).max(40);

        let title = wide("VNA 更新");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_CAPTION | WS_SYSMENU | WS_VISIBLE,
            x,
            y,
            width,
            height,
            0,
            0,
            hinstance,
            std::ptr::null(),
        );
        if hwnd == 0 {
            if registered {
                UnregisterClassW(class_name.as_ptr(), hinstance);
            }
            return Err(Error::Backend("无法创建更新进度窗口".into()));
        }

        let face = wide("Microsoft YaHei UI");
        let custom_font = CreateFontW(
            -sy(14),
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_SWISS) as u32,
            face.as_ptr(),
        );
        let font = if custom_font != 0 {
            custom_font
        } else {
            GetStockObject(DEFAULT_GUI_FONT)
        };

        let static_cls = wide("STATIC");
        let init_text = wide("正在检查更新…");
        let label_hwnd = CreateWindowExW(
            0,
            static_cls.as_ptr(),
            init_text.as_ptr(),
            WS_CHILD | WS_VISIBLE | SS_LEFT,
            sx(16),
            sy(14),
            sx(416),
            sy(44),
            hwnd,
            0,
            hinstance,
            std::ptr::null(),
        );
        SendMessageW(label_hwnd, WM_SETFONT, font as WPARAM, 1);

        let prog_cls = wide("msctls_progress32");
        let prog_hwnd = CreateWindowExW(
            0,
            prog_cls.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | PBS_MARQUEE,
            sx(16),
            sy(66),
            sx(416),
            sy(22),
            hwnd,
            0,
            hinstance,
            std::ptr::null(),
        );
        SendMessageW(prog_hwnd, PBM_SETMARQUEE, 1, 30);

        let btn_cls = wide("BUTTON");
        let btn_text = wide("取消");
        let btn_hwnd = CreateWindowExW(
            0,
            btn_cls.as_ptr(),
            btn_text.as_ptr(),
            WS_CHILD | WS_VISIBLE | BS_PUSHBUTTON,
            sx(344),
            sy(98),
            sx(88),
            sy(28),
            hwnd,
            IDC_CANCEL as isize,
            hinstance,
            std::ptr::null(),
        );
        SendMessageW(btn_hwnd, WM_SETFONT, font as WPARAM, 1);
        ShowWindow(hwnd, SW_SHOW);

        // Start worker AFTER progress window is created (so --ready-file is written only once GUI is alive).
        let worker_shared = shared.clone();
        let target_hwnd = hwnd as isize;
        let worker = thread::spawn(move || {
            let outcome = run_update_workflow(&args, &worker_shared.cancel, &mut |update| {
                if let Ok(mut guard) = worker_shared.latest.lock() {
                    *guard = update;
                }
                let _ = PostMessageW(target_hwnd as HWND, WM_APP_PROGRESS, 0, 0);
            });
            if let Ok(mut guard) = worker_shared.done.lock() {
                *guard = Some(outcome);
            }
            let _ = PostMessageW(target_hwnd as HWND, WM_APP_DONE, 0, 0);
        });

        let mut last_text = String::new();
        let mut marquee = true;
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            if msg.message == WM_APP_PROGRESS {
                if let Ok(guard) = shared.latest.lock() {
                    if guard.text != last_text {
                        last_text = guard.text.clone();
                        let w = wide(&last_text);
                        SetWindowTextW(label_hwnd, w.as_ptr());
                    }
                    if guard.total > 0 {
                        if marquee {
                            SendMessageW(prog_hwnd, PBM_SETMARQUEE, 0, 0);
                            SendMessageW(prog_hwnd, PBM_SETRANGE32, 0, 1000);
                            marquee = false;
                        }
                        let pos = ((guard.current.min(guard.total) * 1000) / guard.total) as WPARAM;
                        SendMessageW(prog_hwnd, PBM_SETPOS, pos, 0);
                    }
                }
            } else if msg.message == WM_APP_DONE {
                break;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        DestroyWindow(hwnd);
        if custom_font != 0 {
            DeleteObject(custom_font);
        }
        if registered {
            UnregisterClassW(class_name.as_ptr(), hinstance);
        }
        let _ = worker.join();
    }

    let outcome = shared
        .done
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_else(|| Err(Error::Backend("更新线程异常结束".into())));
    outcome
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let no_dialog = args.iter().any(|a| a == "--no-dialog");
    let cleanup_root = arg(&args, "--cleanup-root")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from);
    let target_dir = arg(&args, "--target-dir").map(PathBuf::from);

    let exit_code = match execute(&args, no_dialog) {
        Ok(WorkflowOutcome::UpToDate(msg)) => {
            if !no_dialog {
                show_message("VNA 更新", &msg, MB_ICONINFORMATION, false);
            }
            0
        }
        Ok(WorkflowOutcome::Applied { .. }) => 0,
        Ok(WorkflowOutcome::CancelledAfterApply { .. }) => {
            show_message(
                "VNA 更新",
                "更新已应用；自动启动已取消，请手动启动程序。",
                MB_ICONINFORMATION,
                no_dialog,
            );
            0
        }
        Err(ref error) if vna_formats::updater::is_cancelled(error) => {
            if let Some(ref target) = target_dir {
                let _ = write_update_log(target, "Update cancelled by user.");
            }
            show_message("VNA 更新", "更新已取消。", MB_ICONINFORMATION, no_dialog);
            2
        }
        Err(error) => {
            let mut message = error.to_string();
            if let Some(ref target) = target_dir {
                if target.is_dir() {
                    if let Err(log_err) = write_update_log(target, &format!("Update failed: {message}")) {
                        message.push_str(&format!("\nCould not write update log: {log_err}"));
                    }
                }
            }
            show_message("VNA 更新失败", &message, MB_ICONERROR, no_dialog);
            1
        }
    };

    schedule_runner_cleanup(cleanup_root.as_deref());
    std::process::exit(exit_code);
}

fn execute(args: &[String], no_dialog: bool) -> vna_core::Result<WorkflowOutcome> {
    let manifest_url = arg(args, "--manifest-url")
        .ok_or_else(|| Error::Invalid("Missing --manifest-url".into()))?;
    let current_version = arg(args, "--current-version")
        .ok_or_else(|| Error::Invalid("Missing --current-version".into()))?;
    let target_dir = PathBuf::from(
        arg(args, "--target-dir").ok_or_else(|| Error::Invalid("Missing --target-dir".into()))?,
    );
    let cleanup_root = arg(args, "--cleanup-root")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from);
    let restart = arg(args, "--restart").unwrap_or_default();
    let wait_seconds = arg(args, "--wait-seconds")
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(3.0);
    let ready_file = arg(args, "--ready-file")
        .filter(|v| !v.trim().is_empty())
        .map(PathBuf::from);
    let running_executable_name = std::env::current_exe()
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));

    let workflow = WorkflowArgs {
        manifest_url,
        current_version,
        target_dir,
        cleanup_root,
        restart,
        wait_seconds,
        ready_file,
        running_executable_name,
        retry_attempts: 90,
        retry_initial_delay: Duration::from_millis(500),
    };

    if no_dialog {
        let cancel = AtomicBool::new(false);
        run_update_workflow(&workflow, &cancel, &mut |_| {})
    } else {
        run_with_win32_progress(workflow)
    }
}
