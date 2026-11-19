use crate::{controls::{self, wide}, runtime::{Client, LoadReport}};
use std::{cell::{Cell, RefCell}, sync::Arc};
use vna_core::{quality, Result};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::{COLOR_BTNFACE, HFONT, UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,
    UI::{Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};

enum Source {
    Batch(Client),
    Acquisition { report: Arc<quality::Report>, text: String },
    Verification(String),
}

struct State {
    source: Source,
    font: HFONT,
    dpi: i32,
    shown: RefCell<Option<Arc<LoadReport>>>,
    closed: Cell<bool>,
}

unsafe fn refresh(hwnd: HWND, state: &State) {
    let Source::Batch(client) = &state.source else { return; };
    let report = client.snapshot().load_report;
    let mut shown = state.shown.borrow_mut();
    if let Some((previous, current)) = shown.as_ref().zip(report.as_ref()) {
        if Arc::ptr_eq(previous, current) { return; }
    }
    if shown.is_none() && report.is_none() { return; }
    let text = if let Some(report) = &report {
        let mut text = report.summary();
        for item in &report.outcomes {
            let name = item.path.file_name().unwrap_or_default().to_string_lossy();
            match &item.result {
                Ok(()) => text.push_str(&format!("\r\n\r\n{name} · 成功")),
                Err(error) => text.push_str(&format!("\r\n\r\n{name} · 失败\r\n{error}")),
            }
        }
        text
    } else { "暂无批量导入结果".into() };
    SetWindowTextW(GetDlgItem(hwnd, 10), wide(&text).as_ptr());
    *shown = report;
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    let Some(state) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref()
        else { return DefWindowProcW(hwnd, message, wp, lp); };
    match message {
        WM_CREATE => {
            let text = match &state.source {
                Source::Batch(_) => "暂无批量导入结果",
                Source::Acquisition { text, .. } | Source::Verification(text) => text,
            };
            controls::add(hwnd, state.font, state.dpi, "EDIT", text, 10,
                WS_TABSTOP | WS_VSCROLL | ES_MULTILINE as u32 | ES_READONLY as u32, 12, 12, 580, 298);
            controls::add(hwnd, state.font, state.dpi, "BUTTON", "关闭", 1,
                WS_TABSTOP | BS_DEFPUSHBUTTON as u32, 492, 320, 100, 30);
            if matches!(&state.source, Source::Batch(_)) {
                refresh(hwnd, state);
                SetTimer(hwnd, 1, 150, None);
            } else if matches!(&state.source, Source::Acquisition { .. }) {
                controls::add(hwnd, state.font, state.dpi, "BUTTON", "导出 JSON…", 3,
                    WS_TABSTOP | BS_PUSHBUTTON as u32, 340, 320, 136, 30);
            }
            0
        }
        WM_TIMER => { refresh(hwnd, state); 0 }
        WM_COMMAND if matches!(wp & 0xffff, 1 | 2) => { DestroyWindow(hwnd); 0 }
        WM_COMMAND if wp & 0xffff == 3 => {
            if let Source::Acquisition { report, .. } = &state.source {
                let result = controls::choose_file(hwnd, true, "导出采集质量报告",
                    "JSON 报告\0*.json\0\0", "acquisition_quality.json", "json")
                    .and_then(|path| match path {
                        Some(path) => vna_formats::session::write_acquisition_quality(&path, report),
                        None => Ok(()),
                    });
                if let Err(error) = result {
                    MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("导出采集质量报告").as_ptr(),
                        MB_OK | MB_ICONERROR);
                }
            }
            0
        }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        WM_DESTROY => { KillTimer(hwnd, 1); state.closed.set(true); 0 }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub unsafe fn show(owner: HWND, font: HFONT, dpi: i32, client: Client) -> Result<()> {
    show_report(owner, font, dpi, "批量导入结果", Source::Batch(client))
}

pub unsafe fn show_acquisition(owner: HWND, font: HFONT, dpi: i32, report: Arc<quality::Report>) -> Result<()> {
    let summary = format!("交付 {} 包 · {:.2} 秒 · {:.1} KiB/s\r\n\r\n",
        report.frames, report.elapsed_seconds, report.bytes_per_second / 1024.0);
    let text = summary + &serde_json::to_string_pretty(&report)?.replace('\n', "\r\n");
    show_report(owner, font, dpi, "采集质量报告（电压统计）", Source::Acquisition { report, text })
}

pub unsafe fn show_derivation(owner: HWND, font: HFONT, dpi: i32, curves: &[&vna_core::workspace::WorkspaceCurve]) -> Result<()> {
    use std::fmt::Write;
    use vna_core::workspace::verification::{self, MetricKind};
    let mut text = String::new();
    for curve in curves {
        let _ = write!(text, "{}\r\n", curve.name);
        for item in verification::metrics(curve) {
            let label = match item.kind {
                MetricKind::PsdRms => "PSD RMS",
                MetricKind::TimeRms => "时程 RMS",
                MetricKind::SyntheticTimeRms => "近似时程 RMS",
                MetricKind::CumulativeThreeSigma => "累计 3σ",
                MetricKind::ThirdOctavePeak => "1/3 倍频程峰值",
            };
            let _ = write!(text, "  {label}  {:.5e} {}\r\n", item.value, item.unit);
        }
        text.push_str("\r\n");
    }
    show_report(owner, font, dpi, "派生结果校核", Source::Verification(text))
}

unsafe fn show_report(owner: HWND, font: HFONT, dpi: i32, title: &str, source: Source) -> Result<()> {
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeLoadReport");
    let descriptor = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance,
        hCursor: LoadCursorW(0, IDC_ARROW), hbrBackground: (COLOR_BTNFACE + 1) as _,
        lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&descriptor) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let state = State { source, font, dpi, shown: RefCell::new(None), closed: Cell::new(false) };
    let mut bounds = std::mem::zeroed();
    GetWindowRect(owner, &mut bounds);
    let width = 620 * dpi / 96;
    let height = 406 * dpi / 96;
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        wide(title).as_ptr(), WS_CAPTION | WS_SYSMENU,
        (bounds.left + bounds.right - width) / 2, (bounds.top + bounds.bottom - height) / 2,
        width, height, owner, 0, instance, (&state as *const State).cast());
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner, 0);
    ShowWindow(hwnd, SW_SHOW);
    let mut message = std::mem::zeroed();
    let result = loop {
        if state.closed.get() { break Ok(()); }
        match GetMessageW(&mut message, 0, 0, 0) {
            -1 => { DestroyWindow(hwnd); break Err(std::io::Error::last_os_error().into()); }
            0 => { DestroyWindow(hwnd); PostQuitMessage(message.wParam as i32); break Ok(()); }
            _ => crate::dialog_layout::dispatch(hwnd, &message),
        }
    };
    EnableWindow(owner, 1);
    UpdateWindow(owner);
    result
}
