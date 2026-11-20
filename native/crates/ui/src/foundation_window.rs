use super::{detached_plot, fill, paint_plot, theme_background, App, Plot, PlotPaint, View};
use crate::{
    controls::{self, wide},
    foundation::{self, Report, Selection, Source, SourceKey},
    runtime::{Client, Request, WorkspaceRequest},
};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    sync::Arc,
};
use vna_core::{
    ground::RealCurve,
    traces::{TraceKind, ValueMode, XAxisUnit},
    vc, Error, Result,
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};

const VIBRATION: usize = 101;
const STIFFNESS: usize = 102;
const VIBRATION_CHANNELS: usize = 103;
const RESPONSES: usize = 104;
const REFERENCE: usize = 105;
const CALCULATE: usize = 106;
const CANCEL: usize = 107;
const DETACH: usize = 109;
const EXPORT: usize = 110;
const ADD: usize = 111;
const STATUS: usize = 112;
const GRAPH: usize = 113;
const VC_BASE: usize = 120;
const CHART_BASE: usize = 130;
const SS_OWNERDRAW: u32 = 0x000d;
const CLOSE: usize = IDCANCEL as usize;

const TRACES: [(TraceKind, &str); 3] = [
    (TraceKind::ThirdOctave, "地面振动 / µm/s"),
    (TraceKind::DynamicStiffness, "动刚度 / N/m"),
    (TraceKind::Coherence, "相干性"),
];

struct Dialog {
    closed: Cell<bool>,
    state: RefCell<State>,
}

struct State {
    hwnd: HWND,
    owner: HWND,
    dpi: i32,
    font: HFONT,
    plot_font: HFONT,
    heading: HFONT,
    dark: bool,
    client: Client,
    vibration_sources: Vec<Source>,
    stiffness_sources: Vec<Source>,
    report: Option<Arc<Report>>,
    waiting: Option<u64>,
    calculation: bool,
    selected_chart: usize,
    curves: Vec<(String, usize, RealCurve)>,
    primary_count: usize,
}

impl State {
    unsafe fn control(&self, id: usize) -> HWND {
        GetDlgItem(self.hwnd, id as i32)
    }

    unsafe fn combo(&self, id: usize) -> Option<usize> {
        SendMessageW(self.control(id), CB_GETCURSEL, 0, 0)
            .try_into()
            .ok()
    }

    fn sources(&self, id: usize) -> &[Source] {
        if id == VIBRATION {
            &self.vibration_sources
        } else {
            &self.stiffness_sources
        }
    }

    unsafe fn source(&self, id: usize) -> Option<&Source> {
        self.combo(id)
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| self.sources(id).get(index))
    }

    unsafe fn selection(&self, id: usize, source: &Source) -> Vec<usize> {
        source
            .channels
            .keys()
            .copied()
            .enumerate()
            .filter_map(|(index, number)| {
                (SendMessageW(self.control(id), LB_GETSEL, index, 0) > 0).then_some(number)
            })
            .collect()
    }

    unsafe fn status(&self, text: &str) {
        SetWindowTextW(self.control(STATUS), wide(text).as_ptr());
    }

    unsafe fn update_channels(&self, source: usize) {
        let vibration = source == VIBRATION;
        let selected = self.source(source);
        let list = self.control(if vibration {
            VIBRATION_CHANNELS
        } else {
            RESPONSES
        });
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        let labels = selected
            .into_iter()
            .flat_map(|source| source.channels.values());
        for label in labels {
            SendMessageW(list, LB_ADDSTRING, 0, wide(label).as_ptr() as isize);
        }
        if vibration {
            if let Some(source) = selected {
                let skip_first =
                    matches!(source.key, SourceKey::Dataset(_)) && source.channels.len() > 1;
                let first = usize::from(skip_first);
                for index in (first..source.channels.len()).take(3) {
                    SendMessageW(list, LB_SETSEL, 1, index as isize);
                }
            }
        } else {
            let labels: Vec<_> = selected
                .into_iter()
                .flat_map(|source| source.references.values().cloned())
                .collect();
            controls::combo_items(self.control(REFERENCE), &labels, 0);
            if let Some(source) = selected {
                let reference = source.references.keys().next();
                if let Some(index) = source
                    .channels
                    .keys()
                    .take(4)
                    .enumerate()
                    .filter_map(|(i, number)| (Some(number) != reference).then_some(i))
                    .last()
                {
                    SendMessageW(list, LB_SETSEL, 1, index as isize);
                }
            }
        }
    }

    fn chart(&self) -> (TraceKind, &'static str) {
        TRACES[self.selected_chart]
    }

    unsafe fn select_chart(&mut self, index: usize) {
        self.selected_chart = index;
        for offset in 0..TRACES.len() {
            SendMessageW(
                self.control(CHART_BASE + offset),
                BM_SETCHECK,
                usize::from(index == offset),
                0,
            );
        }
    }

    unsafe fn view(&self, trace: TraceKind) -> View {
        View {
            log_axes: [true, trace != TraceKind::Coherence],
            ..View::default()
        }
    }

    unsafe fn refresh_graph(&mut self) {
        let (trace, _) = self.chart();
        let data = self
            .report
            .as_ref()
            .map_or(&[][..], |report| report.curves(trace));
        let levels: Vec<_> = vc::LEVELS
            .into_iter()
            .enumerate()
            .filter_map(|(index, level)| {
                (SendMessageW(self.control(VC_BASE + index), BM_GETCHECK, 0, 0)
                    == BST_CHECKED as isize)
                    .then_some(level)
            })
            .collect();
        let primary = data.iter().map(|curve| {
            (
                curve.name.clone(),
                crate::plot_data::workspace_curve(
                    curve,
                    &vna_core::traces::PowerDisplay {
                        mode: ValueMode::Raw,
                        ..Default::default()
                    },
                ),
            )
        });
        self.primary_count = data.len();
        self.curves = primary
            .chain(foundation::reference_curves(trace, data, &levels))
            .enumerate()
            .map(|(index, (name, curve))| (name, index, curve))
            .collect();
        InvalidateRect(self.control(GRAPH), std::ptr::null(), 0);
        self.buttons();
    }

    unsafe fn buttons(&self) {
        let busy = self.waiting.is_some();
        let has_source = self.source(VIBRATION).is_some() || self.source(STIFFNESS).is_some();
        EnableWindow(self.control(CALCULATE), i32::from(!busy && has_source));
        EnableWindow(self.control(CANCEL), i32::from(busy && self.calculation));
        for id in [
            VIBRATION,
            STIFFNESS,
            VIBRATION_CHANNELS,
            RESPONSES,
            REFERENCE,
        ] {
            EnableWindow(self.control(id), i32::from(!busy));
        }
        for id in [DETACH, EXPORT, ADD] {
            EnableWindow(self.control(id), i32::from(!busy && self.primary_count > 0));
        }
    }

    unsafe fn refresh(&mut self) {
        let Some(revision) = self.waiting else {
            return;
        };
        let snapshot = self.client.snapshot();
        if snapshot.revision == revision {
            return;
        }
        if snapshot.busy {
            self.status(&snapshot.status);
            return;
        }
        self.waiting = None;
        if self.calculation && snapshot.error.is_none() && snapshot.status != "已取消" {
            self.report = snapshot.foundation_report;
            if let Some(report) = &self.report {
                let index = TRACES
                    .iter()
                    .position(|(trace, _)| !report.curves(*trace).is_empty())
                    .unwrap_or(0);
                self.select_chart(index);
            }
        }
        let status = match (&snapshot.error, &self.report) {
            (Some(error), _) => error.clone(),
            (None, Some(report)) if self.calculation && !report.warnings.is_empty() => {
                report.warnings.join(" / ")
            }
            _ => snapshot.status,
        };
        self.status(&status);
        self.refresh_graph();
    }

    unsafe fn build(&mut self) {
        let add = |class, label, id, style, x, y, width, height| {
            controls::add(
                self.hwnd, self.font, self.dpi, class, label, id, style, x, y, width, height,
            )
        };
        let combo = WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32;
        let list = WS_TABSTOP
            | WS_BORDER
            | WS_VSCROLL
            | LBS_MULTIPLESEL as u32
            | LBS_NOTIFY as u32
            | LBS_NOINTEGRALHEIGHT as u32;
        add("STATIC", "振动数据源", 0, 0, 16, 15, 100, 20);
        add("STATIC", "动刚度数据源", 0, 0, 368, 15, 108, 20);
        for (id, x) in [(VIBRATION, 16), (STIFFNESS, 368)] {
            let control = add("COMBOBOX", "", id, combo, x, 37, 336, 210);
            SendMessageW(
                control,
                CB_SETDROPPEDWIDTH,
                (510 * self.dpi / 96) as usize,
                0,
            );
        }
        add("STATIC", "振动通道", 0, 0, 16, 69, 90, 20);
        add("LISTBOX", "", VIBRATION_CHANNELS, list, 16, 91, 336, 94);
        add("STATIC", "参考通道", 0, 0, 368, 72, 76, 20);
        add("COMBOBOX", "", REFERENCE, combo, 446, 67, 258, 190);
        add("STATIC", "响应通道", 0, 0, 368, 100, 76, 20);
        add("LISTBOX", "", RESPONSES, list, 446, 96, 258, 89);

        for id in [VIBRATION, STIFFNESS] {
            let sources = self.sources(id);
            let labels: Vec<_> = std::iter::once("无".into())
                .chain(sources.iter().map(|source| source.label.clone()))
                .collect();
            let preferred = sources
                .iter()
                .position(|source| matches!(source.key, SourceKey::Archive(_)))
                .map_or_else(
                    || {
                        if id == VIBRATION {
                            usize::from(!sources.is_empty())
                        } else {
                            sources.len()
                        }
                    },
                    |index| index + 1,
                );
            controls::combo_items(self.control(id), &labels, preferred);
        }
        self.update_channels(VIBRATION);
        self.update_channels(STIFFNESS);

        for (index, level) in vc::LEVELS.iter().enumerate() {
            let control = add(
                "BUTTON",
                level.name(),
                VC_BASE + index,
                WS_TABSTOP | BS_AUTOCHECKBOX as u32,
                16 + 64 * index as i32,
                198,
                62,
                24,
            );
            SendMessageW(
                control,
                BM_SETCHECK,
                usize::from(matches!(level, vc::Level::B | vc::Level::C)),
                0,
            );
        }
        add(
            "BUTTON",
            "计算",
            CALCULATE,
            WS_TABSTOP | BS_DEFPUSHBUTTON as u32,
            448,
            195,
            78,
            28,
        );
        add("BUTTON", "取消计算", CANCEL, WS_TABSTOP, 534, 195, 82, 28);
        add("BUTTON", "关闭", CLOSE, WS_TABSTOP, 624, 195, 80, 28);
        for (index, (label, x, width)) in [
            ("地面振动", 16, 107),
            ("动刚度", 123, 86),
            ("相干性", 209, 89),
        ]
        .into_iter()
        .enumerate()
        {
            let group = if index == 0 { WS_GROUP | WS_TABSTOP } else { 0 };
            add(
                "BUTTON",
                label,
                CHART_BASE + index,
                group | BS_AUTORADIOBUTTON as u32,
                x,
                235,
                width,
                27,
            );
        }
        for (id, label, x, width) in [
            (DETACH, "独立图窗", 382, 94),
            (EXPORT, "导出 CSV", 484, 96),
            (ADD, "加入工作区", 588, 116),
        ] {
            add(
                "BUTTON",
                label,
                id,
                WS_TABSTOP | if id == DETACH { WS_GROUP } else { 0 },
                x,
                235,
                width,
                27,
            );
        }
        add("STATIC", "", GRAPH, SS_OWNERDRAW, 16, 274, 688, 228);
        add("STATIC", "", STATUS, 0, 16, 514, 688, 35);
        self.select_chart(0);
        self.buttons();
        SetTimer(self.hwnd, 1, 70, None);
    }

    unsafe fn start(&mut self, command: Request, calculation: bool) {
        self.waiting = Some(self.client.snapshot().revision);
        self.calculation = calculation;
        self.client.request(command);
        self.buttons();
    }

    unsafe fn command(&mut self, id: usize, notification: u32) -> Result<()> {
        let reset = matches!(id, VIBRATION | STIFFNESS | REFERENCE)
            && notification == CBN_SELCHANGE
            || matches!(id, VIBRATION_CHANNELS | RESPONSES) && notification == LBN_SELCHANGE;
        if reset {
            if matches!(id, VIBRATION | STIFFNESS) {
                self.update_channels(id);
            }
            if id == REFERENCE {
                if let Some(source) = self.source(STIFFNESS) {
                    if let Some(number) = self
                        .combo(REFERENCE)
                        .and_then(|index| source.references.keys().nth(index))
                    {
                        if let Some(index) =
                            source.channels.keys().position(|channel| channel == number)
                        {
                            SendMessageW(self.control(RESPONSES), LB_SETSEL, 0, index as isize);
                        }
                    }
                }
            }
            self.report = None;
            self.status("");
            self.refresh_graph();
            return Ok(());
        }
        match id {
            CALCULATE if self.waiting.is_none() => {
                let vibration = self.source(VIBRATION);
                let stiffness = self.source(STIFFNESS);
                let selection = Selection {
                    vibration_source: vibration.map(|source| source.key.clone()),
                    stiffness_source: stiffness.map(|source| source.key.clone()),
                    vibration_channels: vibration.map_or_else(Vec::new, |source| {
                        self.selection(VIBRATION_CHANNELS, source)
                    }),
                    response_channels: stiffness
                        .map_or_else(Vec::new, |source| self.selection(RESPONSES, source)),
                    reference_channel: stiffness
                        .and_then(|source| {
                            source
                                .references
                                .keys()
                                .nth(self.combo(REFERENCE)?)
                                .copied()
                        })
                        .unwrap_or(0),
                };
                self.report = None;
                self.status("正在计算…");
                self.refresh_graph();
                self.start(Request::Foundation(selection), true);
            }
            CANCEL if self.calculation && self.waiting.is_some() => {
                self.client.request(Request::Stop)
            }
            DETACH if self.primary_count > 0 => {
                let (trace, label) = self.chart();
                detached_plot::show(
                    self.owner,
                    self.dpi,
                    self.plot_font,
                    self.heading,
                    label.into(),
                    self.curves.clone(),
                    self.primary_count,
                    self.view(trace),
                    self.dark,
                    Plot::from_kind(trace),
                    ValueMode::Raw,
                    XAxisUnit::choices(trace),
                    false,
                )?;
            }
            EXPORT if self.primary_count > 0 => {
                if let Some(path) = controls::choose_file(
                    self.hwnd,
                    true,
                    "导出地面振动分析曲线",
                    "CSV\0*.csv\0\0",
                    "foundation.csv",
                    "csv",
                )? {
                    crate::plot_interactions::export(
                        &path,
                        &self.curves[..self.primary_count],
                        &Default::default(),
                        XAxisUnit::Native,
                    )?;
                    self.status(&format!("已导出 {}", path.display()));
                }
            }
            ADD if self.waiting.is_none() => {
                if let Some(report) = &self.report {
                    let curves = report.curves(self.chart().0);
                    if !curves.is_empty() {
                        self.start(
                            Request::Workspace(WorkspaceRequest::AddCurves(curves.to_vec())),
                            false,
                        );
                    }
                }
            }
            CLOSE => self.close(),
            id if (CHART_BASE..CHART_BASE + TRACES.len()).contains(&id) => {
                self.select_chart(id - CHART_BASE);
                self.refresh_graph();
            }
            id if (VC_BASE..VC_BASE + vc::LEVELS.len()).contains(&id) => self.refresh_graph(),
            _ => {}
        }
        Ok(())
    }

    unsafe fn close(&self) {
        if self.waiting.is_some() && self.calculation {
            self.client.request(Request::Stop);
        }
        DestroyWindow(self.hwnd);
    }

    unsafe fn paint(&self, item: &DRAWITEMSTRUCT) {
        let dc = item.hDC;
        let saved = SaveDC(dc);
        SetMapMode(dc, MM_ANISOTROPIC);
        SetWindowExtEx(dc, 96, 96, std::ptr::null_mut());
        SetViewportExtEx(dc, self.dpi, self.dpi, std::ptr::null_mut());
        let width = item.rcItem.right * 96 / self.dpi;
        let height = item.rcItem.bottom * 96 / self.dpi;
        SetBkMode(dc, TRANSPARENT as i32);
        fill(
            dc,
            &RECT {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            theme_background(self.dark),
        );
        let (trace, title) = self.chart();
        paint_plot(
            dc,
            RECT {
                left: 79,
                top: 67,
                right: width - 18,
                bottom: height - 30,
            },
            &self.curves,
            PlotPaint {
                title,
                dark: self.dark,
                kind: Plot::from_kind(trace),
                value_mode: ValueMode::Raw,
                font: self.plot_font,
                heading: self.heading,
                view: &self.view(trace),
                zoom: 1.,
                primary_count: self.primary_count,
                drag: None,
                cursor_time: None,
                stored_vna: false,
                x_unit: XAxisUnit::Native,
                fixed_linear: false,
            },
        );
        RestoreDC(dc, saved);
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match message {
        WM_NCCREATE => {
            SetWindowLongPtrW(
                hwnd,
                GWLP_USERDATA,
                (*(lp as *const CREATESTRUCTW)).lpCreateParams as isize,
            );
            return DefWindowProcW(hwnd, message, wp, lp);
        }
        WM_NCDESTROY => {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            return DefWindowProcW(hwnd, message, wp, lp);
        }
        _ => {}
    }
    let Some(dialog) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Dialog).as_ref() else {
        return DefWindowProcW(hwnd, message, wp, lp);
    };
    if message == WM_DESTROY {
        KillTimer(hwnd, 1);
        dialog.closed.set(true);
        return 0;
    }
    let Ok(mut state) = dialog.state.try_borrow_mut() else {
        return DefWindowProcW(hwnd, message, wp, lp);
    };
    match message {
        WM_CREATE => {
            state.hwnd = hwnd;
            state.build();
            0
        }
        WM_COMMAND => {
            if let Err(error) = state.command(wp & 0xffff, (wp >> 16) as u32) {
                state.status(&error.to_string());
            }
            0
        }
        WM_TIMER => {
            state.refresh();
            0
        }
        WM_DRAWITEM if wp == GRAPH => {
            state.paint(&*(lp as *const DRAWITEMSTRUCT));
            1
        }
        WM_CLOSE => {
            state.close();
            0
        }
        _ => DefWindowProcW(hwnd, message, wp, lp),
    }
}

pub(super) unsafe fn show(app: &App) -> Result<()> {
    let snapshot = app.runtime.snapshot();
    let vibration_sources = foundation::sources(&snapshot, true);
    let stiffness_sources = foundation::sources(&snapshot, false);
    if vibration_sources.is_empty() && stiffness_sources.is_empty() {
        return Err(Error::Invalid("请先打开用于地面振动分析的数据".into()));
    }
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeFoundation");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: instance,
        hCursor: LoadCursorW(0, IDC_ARROW),
        hbrBackground: (COLOR_BTNFACE + 1) as _,
        lpszClassName: class.as_ptr(),
        ..std::mem::zeroed()
    };
    if RegisterClassW(&wc) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let dialog = Dialog {
        closed: Cell::new(false),
        state: RefCell::new(State {
            hwnd: 0,
            owner: app.hwnd,
            dpi: app.dpi,
            font: app.font,
            plot_font: app.plot_font,
            heading: app.heading_font,
            dark: app.dark,
            client: app.runtime.client(),
            vibration_sources,
            stiffness_sources,
            report: None,
            waiting: None,
            calculation: false,
            selected_chart: 0,
            curves: vec![],
            primary_count: 0,
        }),
    };
    let mut bounds: RECT = std::mem::zeroed();
    GetWindowRect(app.hwnd, &mut bounds);
    let width = 744 * app.dpi / 96;
    let height = 592 * app.dpi / 96;
    let hwnd = CreateWindowExW(
        WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT,
        class.as_ptr(),
        wide("地面振动").as_ptr(),
        WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
        (bounds.left + bounds.right - width) / 2,
        (bounds.top + bounds.bottom - height) / 2,
        width,
        height,
        app.hwnd,
        0,
        instance,
        (&dialog as *const Dialog).cast::<c_void>(),
    );
    if hwnd == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    crate::dialog_layout::fit(hwnd, app.hwnd);
    EnableWindow(app.hwnd, 0);
    ShowWindow(hwnd, SW_SHOW);
    UpdateWindow(hwnd);
    let mut message = std::mem::zeroed();
    while !dialog.closed.get() {
        let status = GetMessageW(&mut message, 0, 0, 0);
        if status <= 0 {
            dialog.state.borrow().close();
            EnableWindow(app.hwnd, 1);
            if status < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            PostQuitMessage(message.wParam as i32);
            break;
        }
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(app.hwnd, 1);
    SetForegroundWindow(app.hwnd);
    Ok(())
}
