use crate::{runtime::{Mode, PlotSlot,Request, Runtime, Snapshot,WorkspaceRequest}, Options, Product};
use std::{cell::RefCell, ffi::c_void, path::PathBuf, sync::Arc, time::Instant};
use vna_core::{dsp::min_max_envelope, Error, Result, SessionConfig};
use vna_core::{analysis::AnalysisOptions, ground::RealCurve, traces::{PowerDisplay, TraceKind, ValueMode, XAxisUnit}};
use crate::plot_interactions::{curve_label, curve_visible, from_axis, scaled_curves, to_axis, Bounds, View};
use vna_formats::project::{CurveStyle, StrokePattern};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Controls::Dialogs::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*}};
#[path = "detached_plot.rs"]
mod detached_plot;

const OPEN: usize = 101;
const SAVE: usize = 102;
const INST: usize = 103;
const AVG: usize = 104;
const RECORD: usize = 105;
const STOP: usize = 106;
const PROBE: usize = 107;
const DEVICE_LABEL: usize = 126;
const CONFIG: usize = 108;
const BACKEND: usize = 120;
const DEVICE: usize = 121;
const RATE: usize = 122;
const SIZE: usize = 123;
const WINDOW: usize = 124;
const AVERAGES: usize = 125;
const COUPLING: usize = 140;
const SENSITIVITY: usize = 150;
const ENABLED: usize = 160;
const PLOT_TOP: usize = 180;
const PLOT_BOTTOM: usize = 181;
const VALUE_MODE: usize = 182;
const CHANNEL: usize = 190;
const ALL_CHANNELS: usize = 194;
const NO_CHANNELS: usize = 195;
const FIT: usize = 200;
const DARK: usize = 201;
const NOTES: usize = 210;
const WORKSPACE: usize = 211;
const TOGGLE_README: usize = 212;
const README_TEXT: usize = 213;
const ANALYSIS_SETTINGS: usize = 220;
const RECALCULATE: usize = 221;
const WORKSPACE_WINDOW:usize=222;
const MIMO_WINDOW:usize=223;
const RECORDING_RANGE:usize=224;
const MODAL_WINDOW:usize=225;
const IMPORT_TABLE:usize=226;
const EXPORT_TABLE:usize=227;
const REIMPORT_TABLE:usize=228;
const LOG_WINDOW:usize=229;
const DATASET:usize=230;
const CLOSE_DATASET:usize=231;
const OPEN_PROJECT:usize=232;
const SAVE_PROJECT:usize=233;
const ACQUISITION_SETTINGS:usize=234;
const SAVE_CONFIGURATION:usize=235;
const ARM:usize=236;
const IMPACT_HISTORY:usize=237;
const OVERLAY_UPPER:usize=238;
const OVERLAY_LOWER:usize=239;
const OVERLAY_ENABLED:usize=240;
const OVERLAY_CLEAR:usize=241;
const LOAD_REPORT: usize = 242;
const SINGLE_PLOT: usize = 243;
const APPLY_VNA_DISPLAY: usize = 244;
const EDIT_README: usize = 245;
const IMPORT_DASP: usize = 246;
const OPEN_RECORDING_DIRECTORY: usize = 247;
const ACQUISITION_QUALITY: usize = 248;
const CLEAR_USB_DC_BASELINES: usize = 249;
const SAVE_ACQUISITION_DEFAULT: usize = 295;
const RESTORE_ACQUISITION_DEFAULT: usize = 296;
const IMPORT_LEGACY_ACQUISITION_DEFAULT: usize = 297;
const VC_BASE:usize=250;
const VC_WORKSPACE_BASE:usize=260;
const INTEGRATION_BASE:usize=270;
const HAC_GROUP_BASE:usize=280;
const VALUE_CHOICES: [(&str, Option<ValueMode>); 15] = [
    ("默认幅值", None), ("线性", Some(ValueMode::Linear)), ("dB", Some(ValueMode::Db)),
    ("实部", Some(ValueMode::Real)), ("虚部", Some(ValueMode::Imag)), ("相位", Some(ValueMode::Phase)),
    ("展开相位", Some(ValueMode::PhaseU)), ("功率", Some(ValueMode::Power)), ("峰值", Some(ValueMode::Pk)),
    ("峰峰值", Some(ValueMode::P2p)), ("线性 / √Hz", Some(ValueMode::LinearPerSqrtHz)),
    ("功率 / Hz", Some(ValueMode::PowerPerHz)), ("dB / √Hz", Some(ValueMode::DbPerSqrtHz)),
    ("幅值", Some(ValueMode::Mag)), ("Nyquist", Some(ValueMode::Nyquist)),
];
const PLOT_LABELS: [&str;14] = ["时域","PSD","幅值谱","FRF","相干性","FFT","互谱",
    "自相关","互相关","冲激响应","累积谱","1/3 倍频程","动刚度","XY"];
const COLORS: [u32;4] = [rgb(0,135,126),rgb(198,60,111),rgb(210,126,20),rgb(53,105,207)];
const STYLE_NAMES: [&str; 8] = ["青绿", "玫红", "橙色", "蓝色", "紫色", "红色", "绿色", "灰色"];
const STYLE_COLORS: [u32; 8] = [
    COLORS[0], COLORS[1], COLORS[2], COLORS[3], rgb(147, 86, 193),
    rgb(204, 64, 56), rgb(64, 142, 59), rgb(121, 133, 149),
];
const fn rgb(r:u32,g:u32,b:u32)->u32 { r | g<<8 | b<<16 }
fn overlay_color(index:usize,dark:bool)->u32{
    let colors=if dark{[rgb(225,155,232),rgb(126,213,169),rgb(151,190,245),rgb(241,197,127)]}
        else{[rgb(144,48,151),rgb(40,115,68),rgb(57,86,162),rgb(151,95,22)]};
    colors[index%colors.len()]
}
fn wide(s:&str)->Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
fn invalid(s:&str)->Error { Error::Invalid(s.into()) }
const THEME_PROPERTY:&str="PythonVNANativeDarkTheme";
fn theme_background(dark:bool)->u32{if dark{rgb(28,31,35)}else{rgb(245,247,249)}}
fn theme_ink(dark:bool)->u32{if dark{rgb(230,234,239)}else{rgb(31,43,54)}}

#[derive(Clone,Copy,PartialEq)]
enum Plot { Time, Psd, Power, Frf, Coherence, Fft, CrossSpectrum, AutoCorrelation,
    CrossCorrelation, ImpulseResponse, Cumulative, ThirdOctave, DynamicStiffness, Xy }
impl Plot {
    fn integrable(self) -> bool {
        matches!(self, Self::Psd | Self::Power | Self::Fft | Self::Frf | Self::CrossSpectrum)
    }
    fn title(self)->&'static str { match self {
        Self::Time=>"时域",Self::Psd=>"功率谱密度",Self::Power=>"幅值谱",
        Self::Frf=>"频率响应",Self::Coherence=>"相干性",Self::Fft=>"FFT",Self::CrossSpectrum=>"互谱",
        Self::AutoCorrelation=>"自相关",Self::CrossCorrelation=>"互相关",Self::ImpulseResponse=>"冲激响应",
        Self::Cumulative=>"累积谱 / 3σ",Self::ThirdOctave=>"1/3 倍频程速度 / um/s",Self::DynamicStiffness=>"动刚度",Self::Xy=>"XY" }}
    fn selected(index:isize)->Self { match index {
        1=>Self::Psd,2=>Self::Power,3=>Self::Frf,4=>Self::Coherence,5=>Self::Fft,
        6=>Self::CrossSpectrum,7=>Self::AutoCorrelation,8=>Self::CrossCorrelation,
        9=>Self::ImpulseResponse,10=>Self::Cumulative,11=>Self::ThirdOctave,12=>Self::DynamicStiffness,13=>Self::Xy,
        _=>Self::Time
    } }
    fn kind(self)->TraceKind { match self {
        Self::Time=>TraceKind::Time,Self::Psd=>TraceKind::Psd,Self::Power=>TraceKind::Autospectrum,
        Self::Frf=>TraceKind::Frf,Self::Coherence=>TraceKind::Coherence,Self::Fft=>TraceKind::Fft,
        Self::CrossSpectrum=>TraceKind::CrossSpectrum,Self::AutoCorrelation=>TraceKind::AutoCorrelation,
        Self::CrossCorrelation=>TraceKind::CrossCorrelation,Self::ImpulseResponse=>TraceKind::ImpulseResponse,
        Self::Cumulative=>TraceKind::Cumulative,Self::ThirdOctave=>TraceKind::ThirdOctave,Self::DynamicStiffness=>TraceKind::DynamicStiffness,Self::Xy=>TraceKind::Xy
    } }
    fn from_kind(kind:TraceKind)->Self{(0..14).map(Self::selected).find(|plot|plot.kind()==kind).unwrap_or(Self::Time)}
    fn index(self)->usize{(0..14).find(|index|Self::selected(*index).kind()==self.kind()).unwrap_or(0)as usize}
}
struct App {
    options: Options, runtime: Runtime, snapshot: Snapshot, entered: Instant,
    hwnd: HWND, panel: HWND, font: HFONT, plot_font: HFONT, heading_font: HFONT,
    controls: Vec<(usize,HWND,i32)>, dpi:i32, scroll:i32, dark:bool,
    plot_top: i32,
    single_plot: bool,
    top:Plot,bottom:Plot,visible:Vec<bool>,display_channels:Vec<String>,zoom:f64,
    display_channel_labels: Vec<String>,
    pending_channel_visibility: Option<Vec<String>>,
    back_dc:HDC,bitmap:HBITMAP,original:HGDIOBJ,back_size:(i32,i32),
    ready_ms:Option<f64>,paints:u64,paint_ms:f64,last_error:Option<String>,last_revision:u64,
    startup_default_pending: bool,
    pending_acquisition_session: Option<SessionConfig>,
    closing:bool,last_notes:String,notes_dirty:bool,
    shown_readme: Option<Arc<vna_formats::text::ConditionReadme>>,
    offline_options:AnalysisOptions,last_analysis:usize,display_mode:Option<ValueMode>,
    last_workspace_upper:Vec<u64>,last_workspace_lower:Vec<u64>,
    modal_draft:crate::modal_window::Draft,
    views:[View;2],plot_bounds:[Option<Bounds>;2],
    drag:Option<(usize,[i32;2],[i32;2],Bounds,bool)>,
    image_export:Option<(usize,PathBuf)>,
    last_log_plot:[usize;2],
    dataset_ids:Vec<u64>,selected_dataset:Option<u64>,
    overlays:vna_core::overlays::Store,vc_levels:Vec<vna_core::vc::Level>,
    integration_index: usize,
}
impl App {
    fn control(&self,id:usize)->HWND { self.controls.iter().find(|(key,_,_)|*key==id).map_or(0,|(_,h,_)|*h) }
    fn scale(&self,value:i32)->i32 { value*self.dpi/96 }
    fn background(&self)->u32 { theme_background(self.dark) }
    fn ink(&self)->u32 { theme_ink(self.dark) }
    fn muted(&self)->u32 { if self.dark {rgb(164,173,184)}else{rgb(102,115,128)} }
    unsafe fn report(&self) {
        if let Some(path)=&self.options.report {
            let (client_size, controls_fit) = measure_main_layout(self);
            let mut document=serde_json::json!({"native_version":vna_core::NATIVE_VERSION,
                "baseline":vna_core::BASELINE_VERSION,
                "product":if self.options.product==Product::Test {"PythonVNATest"}else{"VIanalysis"},
                "first_paint_after_entry_ms":self.ready_ms,"frames_painted":self.paints,
                "last_paint_ms":self.paint_ms,"last_dsp_ms":self.snapshot.dsp_ms,
                "samples_received":self.snapshot.samples,"average_count":self.snapshot.average_count,
                "status":self.snapshot.status,"error":self.snapshot.error,
                "workspace_curve_count":self.snapshot.workspace.curves.len(),
                "dataset_count":self.snapshot.datasets.len(),"active_dataset":self.snapshot.active_dataset,
                "readme_number":self.snapshot.readme.as_ref().and_then(|value|value.number.as_deref()),
                "readme_matched":self.snapshot.readme.as_ref().and_then(|value|value.condition.as_deref()).is_some(),
                "readme_loaded":self.snapshot.readme.as_ref().is_some_and(|value|value.path.is_some()),
                "readme_button_enabled":self.control(TOGGLE_README)!=0&&IsWindowEnabled(self.control(TOGGLE_README))!=0,
                "top_trace":self.top.kind(),"bottom_trace":self.bottom.kind(),
                "top_log_axes":self.views[0].log_axes,"bottom_log_axes":self.views[1].log_axes,
                "bottom_legacy_window_correction":self.views[1].legacy_window_correction,
                "top_curve_styles":self.views[0].curve_styles.len(),
                "display_mode":self.display_mode,"visible_channels":self.visible,
                "trigger":self.snapshot.trigger,"impact":self.snapshot.impact,"first_hit":self.snapshot.first_hit,
                "overlays":self.overlays.slots.iter().map(Vec::len).collect::<Vec<_>>(),
                "overlay_enabled":self.overlays.enabled,"vc_levels":self.vc_levels,
                "visible_overlays":[visible_overlays(self,self.top,0).count(),visible_overlays(self,self.bottom,1).count()],
                "integration_index":self.integration_index,
                "workspace_upper":self.snapshot.workspace_upper,"workspace_lower":self.snapshot.workspace_lower,
                "elapsed_seconds":self.entered.elapsed().as_secs_f64(),"dpi":self.dpi,
                "client_size_dip":client_size,"main_layout_fits":controls_fit});
            document["single_plot"] = self.single_plot.into();
            if self.options.product == Product::Test {
                document["acquisition_backend"] = self.snapshot.backend.clone().into();
                if let Ok(session) = session(self) {
                    document["acquisition_sample_rate"] = session.acquisition.sample_rate.into();
                    document["acquisition_frame_size"] = session.acquisition.frame_size.into();
                }
                document["acquisition_default_restored"] = self.snapshot.restored_acquisition_default.is_some().into();
            }
            if let Some(report) = &self.snapshot.acquisition_quality {
                document["acquisition_quality"] = serde_json::json!(report);
            }
            document["top_value_mode"] = serde_json::json!(self.views[0].value_mode);
            if self.top == Plot::Xy || fft_channel_plane(self, self.top, 0) {
                let curves = data_curves(self, self.top, 0);
                document["top_xy_channel"] = serde_json::json!(self.views[0].xy_channel);
                document["top_xy_x_mode"] = serde_json::json!(self.views[0].xy_x_mode);
                if let Some((name, _, curve)) = curves.first() {
                    document["top_xy_points"] = curve.x.len().into();
                    document["top_xy_curve"] = name.clone().into();
                    document["top_xy_preview"] = serde_json::json!([curve.x.iter().take(4).collect::<Vec<_>>(),
                        curve.y.iter().take(4).collect::<Vec<_>>()]);
                }
            }
            document["bottom_value_mode"] = serde_json::json!(self.views[1].value_mode);
            document["top_x_unit"] = serde_json::json!(x_axis_unit(self, self.top, 0));
            document["bottom_x_unit"] = serde_json::json!(x_axis_unit(self, self.bottom, 1));
            document["top_x_range"] = serde_json::json!(self.views[0].x.map(|range|
                range.map(|value| from_axis(value, plot_log_axes(self, 0)[0]))));
            document["top_y_range"] = serde_json::json!(self.views[0].y.map(|range|
                range.map(|value| from_axis(value, plot_log_axes(self, 0)[1]))));
            document["plot_history_counts"] = serde_json::json!(self.views.iter().map(|view|
                [view.history.previous.len(), view.history.next.len()]).collect::<Vec<_>>());
            document["top_measured_vna_curves"] = measured_vna_curves(self, self.top, 0).len().into();
            document["bottom_measured_vna_curves"] = measured_vna_curves(self, self.bottom, 1).len().into();
            document["vna_archive_display"] = serde_json::json!([
                uses_stored_vna(self, self.top, 0), uses_stored_vna(self, self.bottom, 1)
            ]);
            if uses_stored_vna(self, self.top, 0) {
                document["top_archive_rendered_curves"] = data_curves(self, self.top, 0).iter()
                    .filter(|(_, _, curve)| curve.y.iter().any(|value| value.is_finite())).count().into();
            }
            document["vna_display_references"] = serde_json::json!([
                self.views[0].vna_reference, self.views[1].vna_reference
            ]);
            let _=vna_formats::session::atomic_write(path,|file|{
                serde_json::to_writer_pretty(file,&document)?;Ok(())
            });
        }
    }
}

pub fn run(options:Options)->Result<()> {
    unsafe {
        SetProcessDPIAware();
        let screen=GetDC(0);let dpi=GetDeviceCaps(screen,LOGPIXELSX as i32).max(96);ReleaseDC(0,screen);
        let instance=GetModuleHandleW(std::ptr::null());
        let icon=LoadIconW(instance,1usize as *const u16);
        let class=wide("PythonVNANativeWindow");
        let wc=WNDCLASSW{style:CS_DBLCLKS,lpfnWndProc:Some(procedure),hInstance:instance,
            lpszClassName:class.as_ptr(),hCursor:LoadCursorW(0,IDC_ARROW),
            hIcon:if icon==0{LoadIconW(0,IDI_APPLICATION)}else{icon},
            ..std::mem::zeroed()};
        if RegisterClassW(&wc)==0 {return Err(std::io::Error::last_os_error().into());}
        let panel_class=wide("PythonVNANativePanel");
        let panel_wc=WNDCLASSW{lpfnWndProc:Some(panel_procedure),lpszClassName:panel_class.as_ptr(),
            ..wc};
        if RegisterClassW(&panel_wc)==0 {return Err(std::io::Error::last_os_error().into());}
        let font=make_font(15*dpi/96,400);let plot_font=make_font(15,400);let heading_font=make_font(18,600);
        let product=options.product;
        let startup_default_pending = product == Product::Test && options.smoke_ms.is_none()
            && options.startup_acquisition.is_none() && options.workspace_path.is_none() && options.startup_path.is_none();
        let app=Box::new(RefCell::new(App{options,runtime:Runtime::start(product),snapshot:Snapshot::default(),entered:Instant::now(),
            hwnd:0,panel:0,font,plot_font,heading_font,dpi,scroll:0,dark:false,controls:vec![],plot_top:156,single_plot:false,
            top:Plot::Time,bottom:Plot::Psd,visible:vec![true;4],display_channels:vec![],zoom:1.0,back_dc:0,bitmap:0,original:0,back_size:(0,0),
            display_channel_labels: Vec::new(), pending_channel_visibility: None,
            ready_ms:None,paints:0,paint_ms:0.0,last_error:None,last_revision:u64::MAX,startup_default_pending,
            pending_acquisition_session: None,
            closing:false,last_notes:String::new(),notes_dirty:false,
            shown_readme: None,
            offline_options:AnalysisOptions::default(),last_analysis:0,display_mode:None,
            last_workspace_upper:vec![],last_workspace_lower:vec![],modal_draft:crate::modal_window::Draft::default(),
            views:Default::default(),plot_bounds:[None;2],drag:None,image_export:None,last_log_plot:[0;2],
            dataset_ids:vec![],selected_dataset:None,overlays:Default::default(),vc_levels:vec![],integration_index:1}));
        let title=if product==Product::Test {"PythonVNATest · Rust 预览"}else{"VIanalysis · Rust 预览"};
        let (width,height)=app.borrow().options.window_size.unwrap_or((1360,820));
        let work = work_area();
        let width = (width * dpi / 96).min(work.right - work.left);
        let height = (height * dpi / 96).min(work.bottom - work.top);
        let hwnd=CreateWindowExW(0,class.as_ptr(),wide(title).as_ptr(),
            WS_OVERLAPPEDWINDOW|WS_CLIPCHILDREN,work.left + (work.right - work.left - width) / 2,
            work.top + (work.bottom - work.top - height) / 2, width, height,
            0,0,instance,app.as_ref() as *const RefCell<App> as *const c_void);
        if hwnd==0 {DeleteObject(font);DeleteObject(plot_font);DeleteObject(heading_font);
            return Err(std::io::Error::last_os_error().into());}
        ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
        let mut message:MSG=std::mem::zeroed();
        loop {
            let status=GetMessageW(&mut message,0,0,0);
            if status==0 {break;}
            if status==-1 {DestroyWindow(hwnd);return Err(std::io::Error::last_os_error().into());}
            if IsDialogMessageW(hwnd,&message)==0 {TranslateMessage(&message);DispatchMessageW(&message);}
        }
        let app=app.borrow();
        if app.back_dc!=0 {SelectObject(app.back_dc,app.original);DeleteObject(app.bitmap);DeleteDC(app.back_dc);}
        DeleteObject(app.font);DeleteObject(app.plot_font);DeleteObject(app.heading_font);
        Ok(())
    }
}

unsafe fn work_area() -> RECT {
    let mut rect = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN),
        bottom: GetSystemMetrics(SM_CYSCREEN) };
    SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut rect as *mut RECT).cast(), 0);
    rect
}

unsafe fn make_font(size:i32,weight:i32)->HFONT {
    CreateFontW(-size,0,0,0,weight,0,0,0,DEFAULT_CHARSET as u32,0,0,CLEARTYPE_QUALITY as u32,0,
        wide("Microsoft YaHei UI").as_ptr())
}
unsafe fn cell(hwnd:HWND)->Option<&'static RefCell<App>> {
    (GetWindowLongPtrW(hwnd,GWLP_USERDATA) as *const RefCell<App>).as_ref()
}
unsafe extern "system" fn procedure(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    if msg==WM_NCCREATE {
        let create=&*(lp as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd,GWLP_USERDATA,create.lpCreateParams as _);
        return DefWindowProcW(hwnd,msg,wp,lp);
    }
    if msg==WM_NCDESTROY {RemovePropW(hwnd,wide(THEME_PROPERTY).as_ptr());SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,msg,wp,lp);}
    // DestroyWindow also sends this while a command/timer still borrows App.
    if msg==WM_DESTROY {PostQuitMessage(0);return 0;}
    let Some(cell)=cell(hwnd) else{return DefWindowProcW(hwnd,msg,wp,lp)};
    if matches!(msg,WM_CTLCOLORSTATIC|WM_CTLCOLORBTN|WM_CTLCOLOREDIT|WM_CTLCOLORLISTBOX) {
        // SetWindowText can repaint a child while App is mutably borrowed.
        // Keep the theme readable independently of that reentrant borrow.
        let dark=GetPropW(hwnd,wide(THEME_PROPERTY).as_ptr())!=0;
        SetTextColor(wp as HDC,theme_ink(dark));SetBkColor(wp as HDC,theme_background(dark));
        SetDCBrushColor(wp as HDC,theme_background(dark));return GetStockObject(DC_BRUSH) as isize;
    }
    if msg==WM_ERASEBKGND {return 1;}
    let Ok(mut app)=cell.try_borrow_mut() else {
        if msg==WM_PAINT {let mut ps=std::mem::zeroed();BeginPaint(hwnd,&mut ps);EndPaint(hwnd,&ps);return 0;}
        return DefWindowProcW(hwnd,msg,wp,lp)
    };
    match msg {
        WM_CREATE=>{
            app.hwnd=hwnd;
            app.panel=CreateWindowExW(WS_EX_CONTROLPARENT,wide("PythonVNANativePanel").as_ptr(),wide("").as_ptr(),
                WS_CHILD|WS_VISIBLE|WS_VSCROLL|WS_CLIPCHILDREN,0,app.scale(64),app.scale(264),app.scale(700),
                hwnd,0,GetModuleHandleW(std::ptr::null()),cell as *const _ as _);
            build_controls(&mut app);
            build_menu(&app);
            SetTimer(hwnd,1,30,None);
            if let Some(start)=app.options.startup_acquisition.clone(){
                app.runtime.request(Request::Start{session:start.session,backend:if start.replay.is_some(){"replay"}else{"simulated"}.into(),
                    device:None,profile:start.replay.map(|v|v.to_string_lossy().into_owned()),mode:Mode::Average,record_directory:None});
            }
            else if let Some(path)=app.options.workspace_path.clone(){app.runtime.request(Request::Workspace(WorkspaceRequest::Open{path}));}
            else if let Some(path)=app.options.startup_path.clone(){app.runtime.request(Request::Load{path});}
            else if app.options.smoke_ms.is_some() && app.options.product==Product::Test {
                let mut session=SessionConfig::default();session.acquisition.sample_rate=4096.0;session.acquisition.frame_size=1024;
                session.acquisition.averaging.count=3;
                app.runtime.request(Request::Start{session,backend:"simulated".into(),device:None,profile:None,
                    mode:Mode::Average,record_directory:None});
            }
            0
        }
        WM_GETMINMAXINFO=>{
            let size=&mut*(lp as *mut MINMAXINFO);
            let work = work_area();
            size.ptMinTrackSize = POINT {
                x: app.scale(960).min(work.right - work.left),
                y: app.scale(600).min(work.bottom - work.top),
            };
            0
        }
        WM_SIZE=>{layout(&mut app);InvalidateRect(hwnd,std::ptr::null(),0);0}
        WM_COMMAND=>{
            let id=wp&0xffff;let notification=(wp>>16)&0xffff;
            let result=command(&mut app,id,notification);
            if let Err(error)=result {app.last_error=Some(error.to_string());show_error(hwnd,&error.to_string());}
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_INITMENUPOPUP=>{update_display_menu(&app);0}
        WM_TIMER=>{
            if app.startup_default_pending && app.ready_ms.is_some() {
                app.startup_default_pending = false;
                if let Ok(directory) = crate::acquisition_defaults::directory() {
                    app.runtime.request(Request::LoadAcquisitionDefault { directory, backend: None, quiet: true });
                }
            }
            let snapshot=app.runtime.snapshot();
            let restored_default = snapshot.restored_acquisition_default.as_ref()
                .filter(|current| !app.snapshot.restored_acquisition_default.as_ref()
                    .is_some_and(|previous| Arc::ptr_eq(current, previous))).cloned();
            let restored_display=if snapshot.project_display.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize)
                !=app.snapshot.project_display.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize){
                snapshot.project_display.clone()
            }else{None};
            let session_changed=app.snapshot.session!=snapshot.session;
            let backend_changed=app.snapshot.backend!=snapshot.backend;
            let dataset_changed=app.snapshot.active_dataset!=snapshot.active_dataset;
            let source_changed=app.snapshot.dataset.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize)!=snapshot.dataset.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize)
                ||app.snapshot.imported.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize)!=snapshot.imported.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
            if source_changed && (app.options.product == Product::Analysis || snapshot.dataset.is_some() || snapshot.imported.is_some()) {
                app.views=Default::default();app.plot_bounds=[None;2];
            }
            app.snapshot=snapshot;
            if dataset_changed&&app.snapshot.active_dataset.is_some(){
                app.top=Plot::Time;app.bottom=Plot::Psd;
                SendMessageW(app.control(PLOT_TOP),CB_SETCURSEL,0,0);
                SendMessageW(app.control(PLOT_BOTTOM),CB_SETCURSEL,1,0);
            }
            for slot in [PlotSlot::Upper,PlotSlot::Lower]{
                let ids=if slot==PlotSlot::Upper{&app.snapshot.workspace_upper}else{&app.snapshot.workspace_lower};
                let previous=if slot==PlotSlot::Upper{&app.last_workspace_upper}else{&app.last_workspace_lower};
                if ids!=previous{
                    let kind=ids.first().and_then(|id|app.snapshot.workspace.curves.iter().find(|curve|curve.id==*id)).map(|curve|curve.trace);
                    let ids=ids.clone();
                    let index = usize::from(slot == PlotSlot::Lower);
                    if !ids.is_empty() || !app.views[index].show_vna_spectra {
                        app.views[index] = View::default();
                    }
                    if let Some(kind)=kind{
                        let plot=Plot::from_kind(kind);
                        if slot==PlotSlot::Upper{app.top=plot;}else{app.bottom=plot;}
                        SendMessageW(app.control(if slot==PlotSlot::Upper{PLOT_TOP}else{PLOT_BOTTOM}),CB_SETCURSEL,plot.index(),0);
                    }
                    if slot==PlotSlot::Upper{app.last_workspace_upper=ids;}else{app.last_workspace_lower=ids;}
                }
            }
            for slot in 0..2{
                let log=if slot==0{&app.snapshot.log_upper}else{&app.snapshot.log_lower};
                let identity=log.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
                if identity!=app.last_log_plot[slot]{
                    app.last_log_plot[slot]=identity;app.views[slot]=View::default();
                    if identity!=0{
                        if slot==0{app.top=Plot::Time;}else{app.bottom=Plot::Time;}
                        SendMessageW(app.control(if slot==0{PLOT_TOP}else{PLOT_BOTTOM}),CB_SETCURSEL,0,0);
                    }
                }
            }
            let identity=app.snapshot.analysis.as_ref().map_or(0,|analysis|std::sync::Arc::as_ptr(analysis)as usize);
            if identity!=app.last_analysis {
                if identity != 0 && !source_changed && restored_display.is_none() {
                    for view in app.views.iter_mut().filter(|view| !view.show_vna_spectra) {
                        view.markers = [None, None];
                    }
                }
                app.last_analysis=identity;
                if let Some(analysis)=&app.snapshot.analysis{app.offline_options=analysis.options.clone();}
            }
            if backend_changed || restored_default.is_some() {
                let backend = crate::acquisition_defaults::BACKENDS.iter()
                    .position(|backend| *backend == app.snapshot.backend).unwrap_or(0);
                SendMessageW(app.control(BACKEND), CB_SETCURSEL, backend, 0);
                set_device_controls(&app, backend as isize);
            }
            if session_changed || (app.snapshot.busy && !app.snapshot.running && app.snapshot.status == "正在连接设备…") {
                app.pending_acquisition_session = None;
                set_session_controls(&app, &app.snapshot.session);
            }
            if restored_display.is_some(){app.dataset_ids.clear();app.notes_dirty=false;}
            if app.last_revision!=app.snapshot.revision {
                app.last_revision=app.snapshot.revision;update_controls(&mut app);InvalidateRect(hwnd,std::ptr::null(),0);
            }
            if let Some(display)=restored_display{
                app.modal_draft=app.snapshot.project_modal_draft.as_deref()
                    .map(crate::modal_window::Draft::from_project).unwrap_or_default();
                restore_project_display(&mut app,&display);
            } else if source_changed && app.options.product == Product::Test {
                let _ = restore_legacy_display(&mut app);
            }
            if let Some(settings) = restored_default {
                SetWindowTextW(app.control(DEVICE), wide(&settings.device).as_ptr());
                set_session_controls(&app, &settings.session);
                app.pending_acquisition_session = Some(settings.session.clone());
                app.pending_channel_visibility = Some(settings.display.visible_channels.clone());
                restore_project_display(&mut app, &settings.display);
                if !app.snapshot.acquisition_import_notices.is_empty() {
                    let details = app.snapshot.acquisition_import_notices.join("\r\n");
                    MessageBoxW(hwnd, wide(&details).as_ptr(), wide("旧版采集配置").as_ptr(), MB_OK | MB_ICONINFORMATION);
                }
                app.report();
            }
            if app.snapshot.error!=app.last_error {
                app.last_error=app.snapshot.error.clone();
                if let Some(error)=&app.last_error {show_error(hwnd,error);}
            }
            if app.options.smoke_ms.map_or(false,|ms|app.entered.elapsed().as_millis()>=ms as u128) && !app.closing {
                app.closing=true;app.runtime.request(Request::Stop);
            }
            if app.closing && !app.snapshot.running && !app.snapshot.busy {
                app.report();KillTimer(hwnd,1);DestroyWindow(hwnd);
            }
            0
        }
        WM_MOUSEWHEEL=>{
            let delta=((wp>>16) as u16) as i16;
            let mut point=std::mem::zeroed();GetCursorPos(&mut point);ScreenToClient(hwnd,&mut point);
            let point=[point.x*96/app.dpi,point.y*96/app.dpi];
            if let Some((slot,area))=hit_plot(&app,point){
                if let Some(bounds)=app.plot_bounds[slot]{
                    app.views[slot].zoom(bounds,bounds.coordinate(area,point),if delta>0{0.8}else{1.25});
                }
            }
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_LBUTTONDBLCLK=>{
            if let Some((slot,_))=hit_plot(&app,mouse_point(lp,app.dpi)){app.views[slot].reset_view();}
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_LBUTTONDOWN|WM_MBUTTONDOWN=>{
            let point=mouse_point(lp,app.dpi);
            if let Some((slot,_))=hit_plot(&app,point){
                if let Some(bounds)=app.plot_bounds[slot]{
                    let pan = msg == WM_MBUTTONDOWN;
                    if pan { app.views[slot].begin_pan(); }
                    app.drag=Some((slot,point,point,bounds,pan));SetCapture(hwnd);
                }
            }0
        }
        WM_MOUSEMOVE=>{
            let point=mouse_point(lp,app.dpi);
            let mut changed=false;
            if let Some((slot,start,_,bounds,pan))=app.drag{
                app.drag=Some((slot,start,point,bounds,pan));
                if pan{let area=plot_areas(&app)[slot];app.views[slot].pan(bounds,area,start,point);}
                changed=true;
            }else if let Some((slot,area))=hit_plot(&app,point){
                if app.views[slot].tracking{
                    if let Some(bounds)=app.plot_bounds[slot]{
                        let axes = plot_log_axes(&app, slot);
                        app.views[slot].track(bounds.coordinate(area,point), axes);
                    }
                    changed=true;
                }
            }
            if changed{InvalidateRect(hwnd,std::ptr::null(),0);}0
        }
        WM_LBUTTONUP|WM_MBUTTONUP=>{
            let point=mouse_point(lp,app.dpi);
            if let Some((slot,start,_,bounds,pan))=app.drag.take(){
                ReleaseCapture();let area=plot_areas(&app)[slot];
                if pan {
                    app.views[slot].pan(bounds, area, start, point);
                    app.views[slot].finish_pan();
                } else {
                    if (point[0]-start[0]).abs()>=5&&(point[1]-start[1]).abs()>=5{app.views[slot].select(bounds,area,start,point);}
                    else if app.views[slot].tracking{
                        let axes = plot_log_axes(&app, slot);
                        app.views[slot].track(bounds.coordinate(area,point), axes);
                    }
                }
                InvalidateRect(hwnd,std::ptr::null(),0);
            }0
        }
        WM_CAPTURECHANGED|WM_CANCELMODE=>{
            if let Some((slot, _, _, _, true)) = app.drag.take() { app.views[slot].finish_pan(); }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            0
        }
        WM_CONTEXTMENU|WM_RBUTTONUP=>{
            // DefWindowProc sends WM_CONTEXTMENU synchronously during RButtonUp.
            // Handle the release directly while this procedure owns App.
            if let Some((slot, _, _, _, true)) = app.drag.take() { app.views[slot].finish_pan(); }
            ReleaseCapture();
            let result=plot_menu(&mut app,if msg==WM_RBUTTONUP{-1}else{lp});
            if let Err(error)=result{show_error(hwnd,&error.to_string());}
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_PAINT=>{paint(&mut app);0}
        WM_CLOSE=>{
            if app.snapshot.running || app.snapshot.busy {
                let choice=MessageBoxW(hwnd,wide("停止当前任务并退出？").as_ptr(),wide("退出").as_ptr(),MB_YESNO|MB_ICONQUESTION);
                if choice==IDYES {app.closing=true;app.runtime.request(Request::Stop);}
            }else{app.report();KillTimer(hwnd,1);DestroyWindow(hwnd);}
            0
        }
        _=>DefWindowProcW(hwnd,msg,wp,lp),
    }
}

unsafe extern "system" fn panel_procedure(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    if msg==WM_NCCREATE {
        SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as _);
        return DefWindowProcW(hwnd,msg,wp,lp);
    }
    if msg==WM_COMMAND {return SendMessageW(GetParent(hwnd),msg,wp,lp);}
    if matches!(msg,WM_CTLCOLORSTATIC|WM_CTLCOLORBTN|WM_CTLCOLOREDIT|WM_CTLCOLORLISTBOX) {
        return SendMessageW(GetParent(hwnd),msg,wp,lp);
    }
    let Some(cell)=cell(hwnd) else{return DefWindowProcW(hwnd,msg,wp,lp)};
    if msg==WM_ERASEBKGND {
        if let Ok(app)=cell.try_borrow(){let mut rect=std::mem::zeroed();GetClientRect(hwnd,&mut rect);fill(wp as HDC,&rect,app.background());return 1;}
    }
    if msg==WM_VSCROLL || msg==WM_MOUSEWHEEL {
        if let Ok(mut app)=cell.try_borrow_mut(){
            let mut info = scroll_info(SIF_PAGE | SIF_TRACKPOS | SIF_RANGE);
            GetScrollInfo(hwnd, SB_VERT, &mut info);
            let delta=if msg==WM_MOUSEWHEEL {if (((wp>>16) as u16) as i16)>0{-44}else{44}}
                else{match (wp&0xffff) as i32 {
                    SB_LINEUP=>-28,SB_LINEDOWN=>28,
                    SB_PAGEUP=>-(info.nPage.max(28) as i32),SB_PAGEDOWN=>info.nPage.max(28) as i32,
                    SB_THUMBTRACK=>info.nTrackPos-app.scroll,
                    SB_TOP=>-app.scroll, SB_BOTTOM=>info.nMax-app.scroll, _=>0,
                }};
            let maximum = (info.nMax + 1 - info.nPage as i32).max(0);
            let position = (app.scroll + delta).clamp(0, maximum);
            scroll_panel(&mut app, position);
            SetScrollPos(hwnd,SB_VERT,position,1);
        }
        return 0;
    }
    DefWindowProcW(hwnd,msg,wp,lp)
}

unsafe fn add(app:&mut App,parent:HWND,class:&str,text:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND {
    let hwnd=CreateWindowExW(if class=="EDIT"{WS_EX_CLIENTEDGE}else{0},wide(class).as_ptr(),wide(text).as_ptr(),
        WS_CHILD|WS_VISIBLE|style,app.scale(x),app.scale(y),app.scale(w),app.scale(h),
        parent,id as HMENU,GetModuleHandleW(std::ptr::null()),std::ptr::null());
    SendMessageW(hwnd,WM_SETFONT,app.font as usize,1);app.controls.push((id,hwnd,y));hwnd
}
unsafe fn combo(app:&mut App,parent:HWND,id:usize,x:i32,y:i32,w:i32,items:&[&str],selected:usize,editable:bool)->HWND {
    let hwnd=add(app,parent,"COMBOBOX","",id,WS_TABSTOP|WS_VSCROLL|if editable{CBS_DROPDOWN as u32}else{CBS_DROPDOWNLIST as u32},
        x,y,w,220);
    for text in items{SendMessageW(hwnd,CB_ADDSTRING,0,wide(text).as_ptr() as isize);}
    SendMessageW(hwnd,CB_SETCURSEL,selected,0);hwnd
}
unsafe fn label(app:&mut App,text:&str,y:i32){
    add(app,app.panel,"STATIC",text,0,0,16,y,222,22);
}
unsafe fn build_controls(app:&mut App) {
    let parent=app.hwnd;let panel=app.panel;
    let mut x=284;
    let buttons:Vec<_>=if app.options.product==Product::Test {
        vec![(INST,"瞬时"),(AVG,"平均"),(RECORD,"连续记录"),(STOP,"停止"),(ARM,"Arm"),(OPEN,"打开"),(SAVE,"保存")]
    }else{vec![(OPEN,"打开数据"),(SAVE,"导出原始"),(FIT,"自动范围"),(STOP,"取消")]};
    for(id,text)in buttons {
        let width=if text.chars().count()>2{94}else{68};
        add(app,parent,"BUTTON",text,id,WS_TABSTOP|BS_PUSHBUTTON as u32,x,16,width,30);x+=width+8;
    }
    add(app,parent,"BUTTON","深色",DARK,WS_TABSTOP|BS_AUTOCHECKBOX as u32,x+14,18,76,28);
    if app.options.product==Product::Test {
        add(app, panel, "STATIC", "采集设置", 0, 0, 16, 16, 104, 22);
        add(app, panel, "BUTTON", "采集参数", ACQUISITION_SETTINGS,
            WS_TABSTOP | BS_PUSHBUTTON as u32, 140, 8, 100, 30);
        combo(app,panel,BACKEND,16,44,224,&["模拟信号","NI USB-4431","世敖 USB2404","离线回放","NetDAQ TCP"],0,false);
        add(app,panel,"STATIC","设备",DEVICE_LABEL,0,16,84,224,22);
        add(app,panel,"EDIT","",DEVICE,WS_TABSTOP|ES_AUTOHSCROLL as u32,16,108,132,28);
        add(app,panel,"BUTTON","查询",PROBE,WS_TABSTOP|BS_PUSHBUTTON as u32,156,108,84,28);
        label(app,"采样率 / Hz",150);
        combo(app,panel,RATE,16,174,224,&["1000","2560","4096","6400","12800","25600","51200","64000"],1,true);
        label(app,"帧长 / 点",216);
        combo(app,panel,SIZE,16,240,224,&["128","256","512","1024","2048","4096","8192","16384","32768","65536"],5,true);
        label(app,"处理窗",282);
        combo(app,panel,WINDOW,16,306,224,&["矩形窗","Hann"],0,false);
        label(app,"平均次数",348);
        combo(app,panel,AVERAGES,16,372,224,&["3","5","10","20","50","100","1000"],3,true);
        label(app,"通道       耦合        灵敏度",420);
        for channel in 0..4 {
            let y=450+channel as i32*36;
            let check=add(app,panel,"BUTTON",&format!("CH{}",channel+1),ENABLED+channel,WS_TABSTOP|BS_AUTOCHECKBOX as u32,16,y,64,28);
            SendMessageW(check,BM_SETCHECK,BST_CHECKED as usize,0);
            combo(app,panel,COUPLING+channel,82,y,76,&["AC","DC","IEPE"],0,false);
            add(app,panel,"EDIT","1",SENSITIVITY+channel,WS_TABSTOP|ES_AUTOHSCROLL as u32,168,y,72,28);
        }
        label(app,"显示通道",608);
        add_notes(app, panel, 826, 104);
    } else {
        label(app, "数据与工作区", 16);
        combo(app,panel,DATASET,16,44,224,&[],0,false);
        add(app,panel,"EDIT","",WORKSPACE,ES_READONLY as u32|ES_MULTILINE as u32,16,80,224,34);
        add(app,panel,"BUTTON","处理参数…",ANALYSIS_SETTINGS,WS_TABSTOP|BS_PUSHBUTTON as u32,16,124,224,30);
        add(app,panel,"BUTTON","重新计算",RECALCULATE,WS_TABSTOP|BS_PUSHBUTTON as u32,16,164,224,30);
        add(app,panel,"BUTTON","曲线工作区…",WORKSPACE_WINDOW,WS_TABSTOP|BS_PUSHBUTTON as u32,16,204,224,30);
        add(app,panel,"BUTTON","三轴耦合…",MIMO_WINDOW,WS_TABSTOP|BS_PUSHBUTTON as u32,16,244,224,30);
        add(app,panel,"BUTTON","连续记录区间…",RECORDING_RANGE,WS_TABSTOP|BS_PUSHBUTTON as u32,16,284,224,30);
        add(app,panel,"BUTTON","模态识别…",MODAL_WINDOW,WS_TABSTOP|BS_PUSHBUTTON as u32,16,324,224,30);
        add(app,panel,"BUTTON","日志分组与绘图…",LOG_WINDOW,WS_TABSTOP|BS_PUSHBUTTON as u32,16,364,224,30);
        add_notes(app, panel, 410, 142);
        label(app,"显示通道",604);
    }
    let channel_y=if app.options.product==Product::Test{638}else{634};
    add(app,panel,"LISTBOX","",CHANNEL,WS_TABSTOP|WS_BORDER|WS_VSCROLL|LBS_MULTIPLESEL as u32|
        LBS_NOTIFY as u32|LBS_NOINTEGRALHEIGHT as u32,16,channel_y,224,148);
    add(app,panel,"BUTTON","全选",ALL_CHANNELS,WS_TABSTOP|BS_PUSHBUTTON as u32,16,channel_y+156,108,28);
    add(app,panel,"BUTTON","清空",NO_CHANNELS,WS_TABSTOP|BS_PUSHBUTTON as u32,132,channel_y+156,108,28);
    combo(app,parent,PLOT_TOP,284,76,150,&PLOT_LABELS,0,false);
    combo(app,parent,PLOT_BOTTOM,448,76,150,&PLOT_LABELS,1,false);
    combo(app,parent,VALUE_MODE,612,76,150,&VALUE_CHOICES.map(|(label, _)| label),0,false);
    layout(app);
}
unsafe fn add_notes(app: &mut App, panel: HWND, y: i32, height: i32) {
    add(app, panel, "STATIC", "工况说明", 0, 0, 16, y, 94, 22);
    add(app, panel, "BUTTON", "查看 readme", TOGGLE_README, WS_TABSTOP | BS_PUSHBUTTON as u32,
        124, y - 7, 116, 28);
    let notes = add(app, panel, "EDIT", "", NOTES,
        WS_TABSTOP | ES_MULTILINE as u32 | ES_AUTOVSCROLL as u32 | ES_WANTRETURN as u32 | WS_VSCROLL,
        16, y + 28, 224, height);
    SendMessageW(notes, EM_SETLIMITTEXT, 1024 * 1024, 0);
    let preview = add(app, panel, "EDIT", "", README_TEXT,
        WS_TABSTOP | ES_MULTILINE as u32 | ES_READONLY as u32 | WS_VSCROLL, 16, y + 28, 224, height);
    ShowWindow(preview, SW_HIDE);
    EnableWindow(app.control(TOGGLE_README), 0);
}
unsafe fn build_menu(app:&App) {
    let menu=CreateMenu();let file=CreatePopupMenu();let device=CreatePopupMenu();
    let view=CreatePopupMenu();let vc=CreatePopupMenu();let vc_workspace=CreatePopupMenu();
    let integration = CreatePopupMenu();
    AppendMenuW(file,MF_STRING,OPEN,wide("打开数据…").as_ptr());
    AppendMenuW(file, MF_STRING, OPEN_RECORDING_DIRECTORY, wide("打开记录目录…").as_ptr());
    if app.options.product==Product::Analysis{
        AppendMenuW(file,MF_STRING,LOAD_REPORT,wide("批量导入结果…").as_ptr());
        AppendMenuW(file,MF_STRING,OPEN_PROJECT,wide("打开分析工程…").as_ptr());
        AppendMenuW(file,MF_STRING,SAVE_PROJECT,wide("保存分析工程…").as_ptr());
        AppendMenuW(file,MF_SEPARATOR,0,std::ptr::null());
    }
    AppendMenuW(file,MF_STRING,CLOSE_DATASET,wide("关闭当前数据集").as_ptr());
    AppendMenuW(file,MF_STRING,IMPORT_TABLE,wide("导入表格 / PSD / FRF…").as_ptr());
    AppendMenuW(file,MF_STRING,REIMPORT_TABLE,wide("当前表格导入设置…").as_ptr());
    AppendMenuW(file,MF_STRING,EXPORT_TABLE,wide("导出原始表格 Excel…").as_ptr());
    AppendMenuW(file,MF_STRING,CONFIG,wide("读取会话配置…").as_ptr());
    AppendMenuW(file,MF_STRING,APPLY_VNA_DISPLAY,wide("应用 VNA 图形设置").as_ptr());
    if app.options.product == Product::Test {
        AppendMenuW(file, MF_STRING, EDIT_README, wide("编辑工况 readme.txt…").as_ptr());
        AppendMenuW(file, MF_STRING, IMPORT_DASP, wide("导入 DASP 通道参数…").as_ptr());
        AppendMenuW(file, MF_STRING, ACQUISITION_QUALITY, wide("采集质量报告…").as_ptr());
        AppendMenuW(file, MF_STRING, SAVE_ACQUISITION_DEFAULT, wide("保存为默认").as_ptr());
        AppendMenuW(file, MF_STRING, RESTORE_ACQUISITION_DEFAULT, wide("恢复当前后端默认配置").as_ptr());
        AppendMenuW(file, MF_STRING, IMPORT_LEGACY_ACQUISITION_DEFAULT, wide("导入旧版 VNA 采集配置…").as_ptr());
    }
    AppendMenuW(file,MF_STRING,SAVE,wide("保存 / 导出…").as_ptr());
    AppendMenuW(file,MF_STRING,ANALYSIS_SETTINGS,wide("离线处理参数…").as_ptr());
    AppendMenuW(file,MF_STRING,WORKSPACE_WINDOW,wide("曲线工作区…").as_ptr());
    AppendMenuW(file,MF_STRING,MIMO_WINDOW,wide("三轴耦合 / MIMO…").as_ptr());
    AppendMenuW(file,MF_STRING,RECORDING_RANGE,wide("连续记录区间…").as_ptr());
    AppendMenuW(file,MF_STRING,MODAL_WINDOW,wide("模态识别与振型…").as_ptr());
    AppendMenuW(file,MF_STRING,LOG_WINDOW,wide("日志分组与绘图…").as_ptr());
    AppendMenuW(device,MF_STRING,PROBE,wide("查询设备").as_ptr());
    if app.options.product==Product::Test{
        AppendMenuW(device,MF_STRING,ACQUISITION_SETTINGS,wide("采集参数…").as_ptr());
        AppendMenuW(device,MF_STRING,SAVE_CONFIGURATION,wide("保存采集参数…").as_ptr());
        AppendMenuW(device,MF_STRING,ARM,wide("手动 Arm").as_ptr());
        AppendMenuW(device,MF_STRING,IMPACT_HISTORY,wide("选锤记录…").as_ptr());
        AppendMenuW(device, MF_STRING, CLEAR_USB_DC_BASELINES, wide("清除 USB 去直流记忆基线").as_ptr());
    }
    AppendMenuW(menu,MF_POPUP,file as usize,wide("文件").as_ptr());
    AppendMenuW(menu,MF_POPUP,device as usize,wide("设备").as_ptr());
    for (id,label) in [(OVERLAY_UPPER,"叠加上图曲线…"),(OVERLAY_LOWER,"叠加下图曲线…"),
        (OVERLAY_ENABLED,"显示叠加"),(OVERLAY_CLEAR,"清除全部叠加")]{
        AppendMenuW(view,MF_STRING,id,wide(label).as_ptr());
    }
    for (index,level) in vna_core::vc::LEVELS.iter().enumerate(){
        AppendMenuW(vc,MF_STRING,VC_BASE+index,wide(level.name()).as_ptr());
        AppendMenuW(vc_workspace,MF_STRING,VC_WORKSPACE_BASE+index,wide(level.name()).as_ptr());
    }
    AppendMenuW(view,MF_SEPARATOR,0,std::ptr::null());
    AppendMenuW(view,MF_POPUP,vc as usize,wide("VC 参考线").as_ptr());
    AppendMenuW(view,MF_POPUP,vc_workspace as usize,wide("VC 加速度 PSD 加入工作区").as_ptr());
    for (index, label) in ["关闭", "一次积分", "二次积分", "一次微分", "二次微分"].into_iter().enumerate() {
        AppendMenuW(integration, MF_STRING, INTEGRATION_BASE + index, wide(label).as_ptr());
    }
    AppendMenuW(view, MF_POPUP, integration as usize, wide("频域积分与微分").as_ptr());
    if app.options.product == Product::Analysis {
        let groups = CreatePopupMenu();
        for (index, label) in vna_formats::HAC_GROUPS.into_iter().enumerate() {
            AppendMenuW(groups, MF_STRING, HAC_GROUP_BASE + index, wide(label).as_ptr());
        }
        AppendMenuW(groups, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(groups, MF_STRING, ALL_CHANNELS, wide("全部通道").as_ptr());
        AppendMenuW(view, MF_POPUP, groups as usize, wide("HAC Trace 通道分组").as_ptr());
    }
    AppendMenuW(view, MF_STRING, SINGLE_PLOT, wide("仅显示上图").as_ptr());
    AppendMenuW(menu,MF_POPUP,view as usize,wide("显示").as_ptr());SetMenu(app.hwnd,menu);
}
fn scroll_info(flags: u32) -> SCROLLINFO {
    SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: flags,
        nMin: 0, nMax: 0, nPage: 0, nPos: 0, nTrackPos: 0 }
}

unsafe fn scroll_panel(app: &mut App, position: i32) {
    if app.scroll == position { return; }
    app.scroll = position;
    for (_, child, y) in &app.controls {
        if GetParent(*child) != app.panel { continue; }
        let mut rect = std::mem::zeroed();
        GetWindowRect(*child, &mut rect);
        let mut point = POINT { x: rect.left, y: rect.top };
        ScreenToClient(app.panel, &mut point);
        SetWindowPos(*child, 0, point.x, app.scale(*y - position), 0, 0, SWP_NOSIZE | SWP_NOZORDER);
    }
    InvalidateRect(app.panel, std::ptr::null(), 1);
}

unsafe fn layout(app:&mut App) {
    if app.panel==0{return;}
    let mut rect=std::mem::zeroed();GetClientRect(app.hwnd,&mut rect);
    let width = rect.right * 96 / app.dpi;
    let right = width - 16;
    let mut x = 284;
    let mut y = 16;
    for (id, child, _) in &app.controls {
        if GetParent(*child) != app.hwnd || !matches!(*id, INST | AVG | RECORD | STOP | ARM | OPEN | SAVE | FIT | DARK) {
            continue;
        }
        let mut bounds = std::mem::zeroed();
        GetWindowRect(*child, &mut bounds);
        let size = (bounds.right - bounds.left) * 96 / app.dpi;
        if x > 284 && x + size > right { x = 284; y += 36; }
        SetWindowPos(*child, 0, app.scale(x), app.scale(y), 0, 0, SWP_NOSIZE | SWP_NOZORDER);
        x += size + 8;
    }
    let combo_width = ((right - 284 - 28) / 3).clamp(64, 150);
    for (index, id) in [PLOT_TOP, PLOT_BOTTOM, VALUE_MODE].into_iter().enumerate() {
        SetWindowPos(app.control(id), 0, app.scale(284 + index as i32 * (combo_width + 14)), app.scale(y + 60),
            app.scale(combo_width), app.scale(220), SWP_NOZORDER);
    }
    app.plot_top = y + 140;
    let height=(rect.bottom-app.scale(64)-app.scale(34)).max(1);
    MoveWindow(app.panel,0,app.scale(64),app.scale(264),height,1);
    let mut info = scroll_info(SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL);
    info.nMax = panel_height(app.options.product) - 1;
    info.nPage = (height * 96 / app.dpi).max(1) as u32;
    info.nPos = app.scroll.min((info.nMax + 1 - info.nPage as i32).max(0));
    scroll_panel(app, info.nPos);
    SetScrollInfo(app.panel, SB_VERT, &info, 1);
}
fn panel_height(product: Product) -> i32 {
    if product == Product::Test { 974 } else { 846 }
}

unsafe fn measure_main_layout(app: &App) -> ([i32; 2], bool) {
    let mut client = std::mem::zeroed();
    GetClientRect(app.hwnd, &mut client);
    let size = [client.right * 96 / app.dpi, client.bottom * 96 / app.dpi];
    let [upper, lower] = plot_rectangles(size[0], size[1], app.plot_top, app.single_plot);
    let plots_fit = upper[2] > upper[0] && upper[3] > upper[1] &&
        if app.single_plot { upper[3] + 34 <= size[1] - 34 }
        else { lower[1] > upper[3] && lower[3] + 34 <= size[1] - 34 && lower[3] > lower[1] };
    let mut panel = std::mem::zeroed();
    GetClientRect(app.panel, &mut panel);
    let mut info = scroll_info(SIF_RANGE | SIF_PAGE | SIF_POS);
    let scrollbar_ok = GetScrollInfo(app.panel, SB_VERT, &mut info) != 0 && info.nPos == app.scroll;
    let panel_max = (info.nMax + 1 - info.nPage as i32).max(0);
    let controls_fit = app.controls.iter().all(|(_, child, original_y)| {
        if IsWindowVisible(*child) == 0 { return true; }
        let parent = GetParent(*child);
        let mut bounds = std::mem::zeroed();
        if GetWindowRect(*child, &mut bounds) == 0 { return false; }
        let mut top_left = POINT { x: bounds.left, y: bounds.top };
        let mut bottom_right = POINT { x: bounds.right, y: bounds.bottom };
        ScreenToClient(parent, &mut top_left);
        ScreenToClient(parent, &mut bottom_right);
        if parent == app.panel {
            top_left.x >= 0 && bottom_right.x <= panel.right
                && top_left.y == app.scale(original_y - app.scroll)
                && bottom_right.y <= panel.bottom + app.scale(panel_max - app.scroll)
        } else {
            top_left.x >= 0 && bottom_right.x <= client.right
                && top_left.y >= 0 && bottom_right.y <= app.scale(app.plot_top - 44)
        }
    });
    (size, plots_fit && controls_fit && scrollbar_ok)
}
unsafe fn content(hwnd:HWND)->String {
    let mut buffer=vec![0u16;GetWindowTextLengthW(hwnd).max(0) as usize+1];
    let n=GetWindowTextW(hwnd,buffer.as_mut_ptr(),buffer.len() as i32).max(0) as usize;
    String::from_utf16_lossy(&buffer[..n])
}
unsafe fn session(app:&App)->Result<SessionConfig> {
    let mut session=app.pending_acquisition_session.as_ref().unwrap_or(&app.snapshot.session).clone();
    session.notes = content(app.control(NOTES)).replace("\r\n", "\n");
    session.acquisition.overlay_enabled=app.overlays.enabled;
    session.acquisition.sample_rate=content(app.control(RATE)).parse().map_err(|_|invalid("采样率格式错误"))?;
    session.acquisition.frame_size=content(app.control(SIZE)).parse().map_err(|_|invalid("帧长格式错误"))?;
    session.acquisition.averaging.count=content(app.control(AVERAGES)).parse().map_err(|_|invalid("平均次数格式错误"))?;
    if session.acquisition.averaging.count==0{return Err(invalid("平均次数必须大于零"));}
    session.acquisition.processing_window=if SendMessageW(app.control(WINDOW),CB_GETCURSEL,0,0)==1{"hann"}else{"boxcar"}.into();
    session.ai_channels.truncate(4);
    while session.ai_channels.len()<4 {
        let index=session.ai_channels.len();
        session.ai_channels.push(vna_core::ChannelConfig{name:format!("ai{index}"),physical_name:format!("ai{index}"),
            ..vna_core::ChannelConfig::default()});
    }
    for index in 0..4 {
        let channel=&mut session.ai_channels[index];
        channel.name=format!("ai{index}");channel.physical_name=format!("ai{index}");
        channel.enabled=SendMessageW(app.control(ENABLED+index),BM_GETCHECK,0,0)==BST_CHECKED as isize;
        channel.sensitivity=content(app.control(SENSITIVITY+index)).parse().map_err(|_|invalid("灵敏度格式错误"))?;
        channel.coupling=match SendMessageW(app.control(COUPLING+index),CB_GETCURSEL,0,0){1=>"dc",2=>"bias",_=>"ac"}.into();
        channel.iepe_enabled=channel.coupling=="bias";
    }
    if !session.ai_channels.iter().any(|c|c.enabled&&c.name==session.acquisition.reference_channel){
        if let Some(channel)=session.ai_channels.iter().find(|c|c.enabled){session.acquisition.reference_channel=channel.name.clone();}
    }
    session.validate()?;Ok(session)
}
unsafe fn selected_backend(app: &App) -> &'static str {
    let selection = SendMessageW(app.control(BACKEND), CB_GETCURSEL, 0, 0) as usize;
    crate::acquisition_defaults::BACKENDS.get(selection).copied().unwrap_or("simulated")
}
unsafe fn command(app:&mut App,id:usize,notification:usize)->Result<()> {
    if id!=NOTES{flush_notes(app);}
    match id {
        OPEN=>{
            if app.options.product == Product::Analysis {
                let mut paths = data_dialog(app.hwnd, false, true)?;
                if paths.len() == 1 {
                    app.runtime.request(Request::Load { path: paths.pop().unwrap() });
                } else if !paths.is_empty() {
                    app.runtime.request(Request::LoadMany { paths });
                }
            } else if let Some(path) = file_dialog(app.hwnd, false)? {
                app.runtime.request(Request::Load { path });
            }
        }
        OPEN_RECORDING_DIRECTORY => {
            if app.snapshot.running || app.snapshot.busy { return Err(invalid("请先停止当前任务")); }
            if let Some(path) = directory_dialog(app.hwnd, "打开连续记录或 DASP 目录")? {
                app.runtime.request(Request::Load { path });
            }
        }
        LOAD_REPORT=>crate::load_report::show(app.hwnd, app.font, app.dpi, app.runtime.client())?,
        APPLY_VNA_DISPLAY=>restore_legacy_display(app)?,
        EDIT_README=>{
            let snapshot = app.runtime.snapshot();
            if snapshot.running || snapshot.busy {
                return Err(invalid("请先停止当前任务"));
            }
            let vna = snapshot.test_condition_file.ok_or_else(|| invalid("请先打开或保存带编号的 VNA 文件"))?;
            if let Some(readme) = crate::readme_editor::show(app.hwnd, app.font, app.dpi, &vna)? {
                app.runtime.request(Request::ApplyTestReadme { vna, readme });
            }
        }
        SINGLE_PLOT=>set_single_plot(app, !app.single_plot),
        OPEN_PROJECT|SAVE_PROJECT=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            let save=id==SAVE_PROJECT;
            if let Some(path)=crate::controls::choose_file(app.hwnd,save,
                if save{"保存分析工程"}else{"打开分析工程"},"原生分析工程\0*.vnaproject\0\0",
                if save{"analysis.vnaproject"}else{""},"vnaproject")?{
                if save{app.runtime.request(Request::SaveProject{path,display:project_display(app),
                    modal_draft:Some(std::sync::Arc::new(app.modal_draft.for_project(&app.snapshot)))});}
                else{app.runtime.request(Request::Load{path});}
            }
        }
        NOTES if notification==EN_CHANGE as usize=>{app.notes_dirty=true;}
        NOTES if notification==EN_KILLFOCUS as usize=>{flush_notes(app);}
        TOGGLE_README=>{
            let readme = if app.shown_readme.is_some() { None } else { app.snapshot.readme.clone() };
            show_readme(app, readme.filter(|readme| readme.path.is_some()));
        }
        DATASET if notification==CBN_SELCHANGE as usize=>{
            let index=SendMessageW(app.control(DATASET),CB_GETCURSEL,0,0);
            if let Some(id)=app.dataset_ids.get(index as usize){app.runtime.request(Request::SelectDataset{id:*id});}
        }
        CLOSE_DATASET=>{
            let id=app.snapshot.active_dataset.ok_or_else(||invalid("当前没有选中的时域数据集"))?;
            app.runtime.request(Request::RemoveDataset{id});
        }
        IMPORT_TABLE|REIMPORT_TABLE=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            let path=if id==REIMPORT_TABLE{Some(PathBuf::from(&app.snapshot.imported.as_ref()
                .ok_or_else(||invalid("请先打开表格文件"))?.source))}else{file_dialog(app.hwnd,false)?};
            if let Some(path)=path{
                let current_sdm = app.snapshot.imported.as_ref().filter(|imported| id == REIMPORT_TABLE &&
                    vna_formats::sdm::automatic_sampling(&imported.table).is_some()).cloned();
                if let Some(options)=crate::import_window::show(app.hwnd,app.font,app.dpi,app.runtime.client(),path.clone(),current_sdm)?{
                    if let (REIMPORT_TABLE, Some(sampling), Some(id)) = (id, options.sdm_sampling, app.snapshot.active_dataset) {
                        app.runtime.request(Request::AdjustSdm { id, sampling });
                    } else {
                        app.runtime.request(Request::Import{path,options});
                    }
                }
                app.last_error=app.runtime.snapshot().error;
            }
        }
        EXPORT_TABLE=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            if app.snapshot.imported.is_none(){return Err(invalid("请先导入表格"));}
            if let Some(path)=crate::controls::choose_file(app.hwnd,true,"导出原始表格","Excel 工作簿\0*.xlsx\0\0","source-table.xlsx","xlsx")?{
                app.runtime.request(Request::ExportImportedTable{path});
            }
        }
        SAVE=>{
            if app.options.product == Product::Test && (app.snapshot.running || app.snapshot.busy) {
                return Err(invalid("请停止采集后再保存测量"));
            }
            if app.snapshot.dataset.is_none()&&app.snapshot.imported.is_some(){
                if let Some(path)=crate::controls::choose_file(app.hwnd,true,"导出原始表格","Excel 工作簿\0*.xlsx\0\0","source-table.xlsx","xlsx")?{
                    app.runtime.request(Request::ExportImportedTable{path});
                }
            } else if let Some(path) = file_dialog(app.hwnd, true)? {
                let vna_display = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("vna"))
                    .then(|| capture_vna_display(app));
                app.runtime.request(Request::Save { path, vna_display });
            }
        }
        PROBE=>{
            let backend = SendMessageW(app.control(BACKEND), CB_GETCURSEL, 0, 0);
            if backend == 3 {
                if let Some(path) = directory_dialog(app.hwnd, "选择回放记录目录")? {
                    SetWindowTextW(app.control(DEVICE), wide(&path.to_string_lossy()).as_ptr());
                }
                return Ok(());
            }
            let request = if backend == 4 {
                Request::ProbeNetDaq { device: content(app.control(DEVICE)) }
            } else { Request::Probe };
            app.runtime.request(request);
        }
        CONFIG=>{
            if let Some(path)=file_dialog(app.hwnd,false)? {
                app.pending_acquisition_session = None;
                app.runtime.request(Request::LoadSession{path});
            }
        }
        ACQUISITION_SETTINGS=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            let mut current=session(app)?;
            if SendMessageW(app.control(BACKEND), CB_GETCURSEL, 0, 0) == 2 {
                vna_core::dc_baselines::apply_usb_defaults(&mut current);
            }
            if let Some(session)=crate::acquisition_settings::show(app.hwnd,app.font,app.dpi,current)?{
                app.pending_acquisition_session = None;
                app.runtime.request(Request::ConfigureSession{session});
            }
        }
        CLEAR_USB_DC_BASELINES if app.options.product == Product::Test => {
            app.runtime.request(Request::ClearUsbDcBaselines);
        }
        IMPORT_DASP if app.options.product == Product::Test => {
            if app.snapshot.running || app.snapshot.busy { return Err(invalid("请先停止当前任务")); }
            if let Some(path) = crate::controls::choose_file(app.hwnd, false, "导入 DASP 通道参数",
                "DASP 参数\0*.ini;*.par\0\0", "", "ini")? {
                let current = session(app)?;
                if let Some(session) = crate::dasp_import::show(app.hwnd, app.font, app.dpi, &path, &current)? {
                    app.pending_acquisition_session = None;
                    app.runtime.request(Request::ConfigureSession { session });
                }
            }
        }
        SAVE_CONFIGURATION=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            let session=session(app)?;
            if let Some(path)=crate::controls::choose_file(app.hwnd,true,"保存采集参数","采集会话配置\0*.json\0\0","acquisition.json","json")?{
                app.runtime.request(Request::SaveConfiguration{path,session});
            }
        }
        SAVE_ACQUISITION_DEFAULT if app.options.product == Product::Test => {
            if app.snapshot.running || app.snapshot.busy { return Err(invalid("请先停止当前任务")); }
            let session = session(app)?;
            let mut display = project_display(app);
            if app.display_channels.is_empty() {
                display.visible_channels = session.ai_channels.iter().filter(|channel| channel.enabled)
                    .map(|channel| channel.name.clone()).collect();
            }
            let settings = crate::acquisition_defaults::Settings {
                backend: selected_backend(app).into(), device: content(app.control(DEVICE)).trim().into(), session, display,
            };
            app.runtime.request(Request::SaveAcquisitionDefault { directory: crate::acquisition_defaults::directory()?, settings });
        }
        RESTORE_ACQUISITION_DEFAULT if app.options.product == Product::Test => {
            if app.snapshot.running || app.snapshot.busy { return Err(invalid("请先停止当前任务")); }
            app.runtime.request(Request::LoadAcquisitionDefault {
                directory: crate::acquisition_defaults::directory()?,
                backend: Some(selected_backend(app).into()), quiet: false,
            });
        }
        IMPORT_LEGACY_ACQUISITION_DEFAULT if app.options.product == Product::Test => {
            if app.snapshot.running || app.snapshot.busy { return Err(invalid("请先停止当前任务")); }
            if let Some(path) = crate::controls::choose_file(app.hwnd, false, "导入旧版 VNA 采集配置",
                "旧版 VNA\0*.vna\0\0", "", "vna")? {
                app.runtime.request(Request::ImportLegacyAcquisitionDefault {
                    path, backend: selected_backend(app).into(), device: content(app.control(DEVICE)).trim().into(),
                });
            }
        }
        ARM=>app.runtime.request(Request::Arm),
        IMPACT_HISTORY=>{
            crate::impact_window::show(app.hwnd,app.font,app.dpi,app.runtime.client())?;
            app.last_error=app.runtime.snapshot().error;
        }
        ACQUISITION_QUALITY if app.options.product == Product::Test => {
            if app.snapshot.running || app.snapshot.busy { return Err(invalid("请先停止当前任务")); }
            let report = app.snapshot.acquisition_quality.clone()
                .ok_or_else(|| invalid("尚无采集统计，请先完成一次采集或离线回放"))?;
            crate::load_report::show_acquisition(app.hwnd, app.font, app.dpi, report)?;
        }
        INST|AVG|RECORD=>{
            let session=session(app)?;
            let backend = selected_backend(app).to_owned();
            let mut profile=None;
            if backend=="usb" {
                let path=std::env::current_exe()?.parent().unwrap().join("profiles").join("USB2404_DASP_modes.json");
                profile=Some(path.to_string_lossy().into_owned());
            }
            let mut device = content(app.control(DEVICE));
            if backend == "replay" {
                profile = if device.trim().is_empty() {
                    file_dialog(app.hwnd, false)?.map(|path| path.to_string_lossy().into_owned())
                } else {
                    Some(device.trim().to_owned())
                };
                if profile.is_none() { return Ok(()); }
                device.clear();
            }
            if backend == "netdaq" {
                profile = crate::controls::choose_file(app.hwnd, false, "打开 NetDAQ TCP 已核实配置",
                    "NetDAQ 配置\0*.json\0\0", "", "json")?.map(|path| path.to_string_lossy().into_owned());
                if profile.is_none() { return Ok(()); }
            }
            let mode=if id==AVG{Mode::Average}else if id==RECORD{Mode::Record}else{Mode::Instant};
            let record_directory=if mode==Mode::Record {
                match directory_dialog(app.hwnd,"选择记录保存目录")?{Some(base)=>Some(base.join(format!("recording_{}",vna_formats::recording::unix_ns()))),None=>return Ok(())}
            }else{None};
            if !app.display_channels.is_empty() && app.pending_channel_visibility.is_none() {
                app.pending_channel_visibility = Some(app.display_channels.iter().zip(&app.visible)
                    .filter(|(_, visible)| **visible).map(|(name, _)| name.clone()).collect());
            }
            for view in &mut app.views {
                view.annotations.clear();
                view.markers = [None, None];
                view.cursor = None;
                view.show_vna_spectra = false;
                view.vna_reference = None;
                view.clear_history();
            }
            app.plot_bounds = [None; 2];
            app.runtime.request(Request::Start{session,backend,device:if device.trim().is_empty(){None}else{Some(device)},
                profile,mode,record_directory});
        }
        STOP=>app.runtime.request(Request::Stop),
        OVERLAY_UPPER|OVERLAY_LOWER=>choose_overlay(app,usize::from(id==OVERLAY_LOWER))?,
        OVERLAY_ENABLED=>app.overlays.enabled=!app.overlays.enabled,
        OVERLAY_CLEAR=>app.overlays.clear(),
        id if (INTEGRATION_BASE..INTEGRATION_BASE + 5).contains(&id) => {
            app.integration_index = id - INTEGRATION_BASE + 1;
            for (kind, view) in [app.top, app.bottom].into_iter().zip(&mut app.views) {
                if kind.integrable() {
                    view.y = None;
                    view.clear_history();
                    view.annotations.clear();
                    view.markers = [None, None];
                    view.integration_index = None;
                }
            }
        }
        id if (VC_BASE..VC_BASE+6).contains(&id)=>{
            let level=vna_core::vc::LEVELS[id-VC_BASE];
            if let Some(index)=app.vc_levels.iter().position(|v|*v==level){app.vc_levels.remove(index);}
            else{app.vc_levels.push(level);}
        }
        id if (VC_WORKSPACE_BASE..VC_WORKSPACE_BASE+6).contains(&id)=>{
            let level=vna_core::vc::LEVELS[id-VC_WORKSPACE_BASE];
            let curve=level.acceleration_psd();
            if app.snapshot.busy||app.snapshot.running{return Err(invalid("请先停止当前任务"));}
            let name=format!("{} · 加速度 PSD",level.name());
            let mut candidate=name.clone();let mut suffix=2;
            while app.snapshot.workspace.curves.iter().any(|c|c.name==candidate){
                candidate=format!("{name} ({suffix})");suffix+=1;
            }
            app.runtime.request(Request::Workspace(WorkspaceRequest::Execute(vna_core::workspace::Command::Add{
                curve:vna_core::workspace::WorkspaceCurve{id:0,name:candidate,trace:TraceKind::Psd,unit:"(m/s^2)^2/Hz".into(),
                    data:vna_core::workspace::CurveData::Real{x:curve.x,y:curve.y.into_iter().map(Some).collect()},
                    provenance:vna_core::workspace::Provenance{description:format!("{} · Python 3.2.41 参考线",level.name()),..Default::default()},
                    nonpositive_clipped:false},
            })));
        }
        FIT=>{
            app.zoom=1.0;
            for view in &mut app.views { view.reset_view(); }
        },
        DARK=>{
            app.dark=SendMessageW(app.control(DARK),BM_GETCHECK,0,0)==BST_CHECKED as isize;
            refresh_theme(app);
            for(_,child,_)in &app.controls{InvalidateRect(*child,std::ptr::null(),1);}
        }
        PLOT_TOP|PLOT_BOTTOM if notification==CBN_SELCHANGE as usize=>{
            let slot = usize::from(id == PLOT_BOTTOM);
            app.views[slot] = View { show_vna_spectra: app.views[slot].show_vna_spectra, ..Default::default() };
            let plot=Plot::selected(SendMessageW(app.control(id),CB_GETCURSEL,0,0));
            if id==PLOT_TOP{app.top=plot;}else{app.bottom=plot;}
            app.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot{slot:if id==PLOT_TOP{PlotSlot::Upper}else{PlotSlot::Lower}}));
        }
        VALUE_MODE if notification==CBN_SELCHANGE as usize=>{
            let index = SendMessageW(app.control(id), CB_GETCURSEL, 0, 0);
            let mode = VALUE_CHOICES.get(index as usize).and_then(|(_, value)| *value);
            for (slot, kind) in [app.top, app.bottom].into_iter().enumerate() {
                let coordinate_changed = (display(app, kind, slot).mode == ValueMode::Nyquist)
                    != (mode == Some(ValueMode::Nyquist));
                let view = &mut app.views[slot];
                if coordinate_changed {
                    view.reset_view();
                    view.annotations.clear();
                }
                view.y = None;
                view.clear_history();
                view.value_mode = None;
                view.markers = [None, None];
            }
            app.display_mode = mode;
        }
        ANALYSIS_SETTINGS=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            let dataset=app.snapshot.dataset.as_ref().ok_or_else(||invalid("请先打开离线数据"))?;
            use crate::analysis_settings::Selection;
            match crate::analysis_settings::show(app.hwnd,app.font,app.dpi,&app.offline_options,dataset,&app.snapshot)? {
                Some(Selection::Analyze(options)) => app.runtime.request(Request::Analyze { options }),
                Some(Selection::Batch { ids, factors }) => app.runtime.request(Request::ApplyIdeFactors { ids, factors }),
                None => {}
            }
        }
        RECALCULATE=>app.runtime.request(Request::Analyze { options: app.offline_options.clone() }),
        WORKSPACE_WINDOW=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            crate::workspace_window::show(app.hwnd,app.font,app.dpi,app.runtime.client())?;
            app.last_error=app.runtime.snapshot().error;
        }
        MIMO_WINDOW=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            if crate::mimo_window::show(app.hwnd,app.font,app.dpi,app.runtime.client())? {
                crate::workspace_window::show(app.hwnd,app.font,app.dpi,app.runtime.client())?;
            }
            app.last_error=app.runtime.snapshot().error;
        }
        RECORDING_RANGE=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            let dataset=app.snapshot.dataset.as_ref().ok_or_else(||invalid("请先打开连续记录或 DASP 原始记录"))?;
            let metadata=&dataset.metadata;
            let source=metadata.get("recording_source").and_then(serde_json::Value::as_str)
                .ok_or_else(||invalid("请先打开连续记录或 DASP 原始记录"))?;
            let start=metadata.get("recording_sample_start").and_then(serde_json::Value::as_u64).unwrap_or(0);
            let total=metadata.get("total_samples").and_then(serde_json::Value::as_u64).unwrap_or(0);
            if let Some(request)=crate::recording_window::show(app.hwnd,app.font,app.dpi,PathBuf::from(source),
                dataset.sample_rate,total,start,start+dataset.values[0].len()as u64)? {app.runtime.request(request);}
        }
        MODAL_WINDOW=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            crate::modal_window::show(app.hwnd,app.font,app.dpi,app.runtime.client(),&mut app.modal_draft)?;
            app.last_error=app.runtime.snapshot().error;
        }
        LOG_WINDOW=>{
            if app.snapshot.running||app.snapshot.busy{return Err(invalid("请先停止当前任务"));}
            crate::log_window::show(app.hwnd,app.font,app.dpi,app.runtime.client())?;
            app.last_error=app.runtime.snapshot().error;
        }
        BACKEND if notification==CBN_SELCHANGE as usize=>{
            let backend = SendMessageW(app.control(BACKEND), CB_GETCURSEL, 0, 0);
            set_device_controls(app, backend);
            if backend==2 {
                SetWindowTextW(app.control(DEVICE),wide("0").as_ptr());
                for channel in 0..4 {SendMessageW(app.control(COUPLING+channel),CB_SETCURSEL,1,0);}
            }else{SetWindowTextW(app.control(DEVICE),wide("").as_ptr());}
        }
        CHANNEL if notification==LBN_SELCHANGE as usize=>{
            app.pending_channel_visibility = None;
            for view in &mut app.views { view.channel_selection = None; }
            app.visible=(0..app.snapshot.channels.len()).map(|i|
                SendMessageW(app.control(CHANNEL),LB_GETSEL,i,0)>0).collect();
        }
        ALL_CHANNELS|NO_CHANNELS=>{
            app.pending_channel_visibility = None;
            for view in &mut app.views { view.channel_selection = None; }
            let selected=id==ALL_CHANNELS;
            app.visible=vec![selected;app.snapshot.channels.len()];
            SendMessageW(app.control(CHANNEL),LB_SETSEL,usize::from(selected),-1);
        }
        id if (HAC_GROUP_BASE..HAC_GROUP_BASE + vna_formats::HAC_GROUPS.len()).contains(&id) => {
            let group = vna_formats::HAC_GROUPS[id - HAC_GROUP_BASE];
            let channels = vna_formats::hac_group_indices(&app.snapshot.channels, group);
            if !is_hac_trace(app) || channels.is_empty() {
                return Err(invalid("当前 HAC Trace 里没有该分组"));
            }
            for view in &mut app.views { view.channel_selection = None; }
            app.visible = vec![false; app.snapshot.channels.len()];
            let control = app.control(CHANNEL);
            SendMessageW(control, LB_SETSEL, 0, -1);
            for index in channels {
                app.visible[index] = true;
                SendMessageW(control, LB_SETSEL, 1, index as isize);
            }
        }
        _=>{}
    }
    if matches!(id, PLOT_TOP | PLOT_BOTTOM) && notification == CBN_SELCHANGE as usize {
        prepare_display_correlation(app, usize::from(id == PLOT_BOTTOM));
    }
    Ok(())
}

fn prepare_display_correlation(app: &mut App, slot: usize) {
    let kind = if slot == 0 { app.top } else { app.bottom };
    if app.snapshot.dataset.is_some() && !app.snapshot.busy && !app.snapshot.running
        && !app.offline_options.correlations && !uses_stored_vna(app, kind, slot)
        && matches!(kind, Plot::AutoCorrelation | Plot::CrossCorrelation) {
        app.offline_options.correlations=true;
        app.runtime.request(Request::Analyze{options:app.offline_options.clone()});
    }
}
unsafe fn set_session_controls(app:&App, session:&SessionConfig) {
    if app.options.product!=Product::Test{return;}
    for(id,value)in [(RATE,session.acquisition.sample_rate.to_string()),(SIZE,session.acquisition.frame_size.to_string()),
        (AVERAGES,session.acquisition.averaging.count.to_string())]{SetWindowTextW(app.control(id),wide(&value).as_ptr());}
    SendMessageW(app.control(WINDOW),CB_SETCURSEL,usize::from(session.acquisition.processing_window=="hann"),0);
    for(index,channel)in session.ai_channels.iter().take(4).enumerate(){
        SendMessageW(app.control(ENABLED+index),BM_SETCHECK,if channel.enabled{BST_CHECKED}else{BST_UNCHECKED} as usize,0);
        SendMessageW(app.control(COUPLING+index),CB_SETCURSEL,match channel.coupling.as_str(){"dc"=>1,"bias"=>2,_=>0},0);
        SetWindowTextW(app.control(SENSITIVITY+index),wide(&channel.sensitivity.to_string()).as_ptr());
    }
}
unsafe fn set_device_controls(app: &App, backend: isize) {
    let (label, button, menu) = match backend {
        3 => ("回放文件或目录", "选目录", "选择回放目录…"),
        4 => ("地址 / 可选端口", "只读查询", "查询设备"),
        _ => ("设备", "查询", "查询设备"),
    };
    SetWindowTextW(app.control(DEVICE_LABEL), wide(label).as_ptr());
    SetWindowTextW(app.control(PROBE), wide(button).as_ptr());
    ModifyMenuW(GetMenu(app.hwnd), PROBE as u32, MF_BYCOMMAND | MF_STRING, PROBE, wide(menu).as_ptr());
}
fn is_hac_trace(app: &App) -> bool {
    app.snapshot.imported.as_ref().is_some_and(|imported| imported.dataset.is_some()
        && imported.table.metadata.get("import_kind").map(String::as_str) == Some("hac_trace"))
}
unsafe fn update_display_menu(app:&App) {
    CheckMenuItem(GetMenu(app.hwnd), SINGLE_PLOT as u32, MF_BYCOMMAND |
        if app.single_plot { MF_CHECKED } else { MF_UNCHECKED });
    let menu=GetMenu(app.hwnd);
    for index in 0..5 {
        CheckMenuItem(menu, (INTEGRATION_BASE + index) as u32, MF_BYCOMMAND |
            if app.integration_index == index + 1 { MF_CHECKED } else { MF_UNCHECKED });
    }
    CheckMenuItem(menu,OVERLAY_ENABLED as u32,MF_BYCOMMAND|if app.overlays.enabled{MF_CHECKED}else{MF_UNCHECKED});
    for (index,level) in vna_core::vc::LEVELS.iter().enumerate(){
        CheckMenuItem(menu,(VC_BASE+index)as u32,MF_BYCOMMAND|if app.vc_levels.contains(level){MF_CHECKED}else{MF_UNCHECKED});
        EnableMenuItem(menu,(VC_WORKSPACE_BASE+index)as u32,MF_BYCOMMAND|
            if app.snapshot.busy||app.snapshot.running{MF_GRAYED}else{MF_ENABLED});
    }
    if app.options.product == Product::Analysis {
        let hac = is_hac_trace(app);
        for (index, group) in vna_formats::HAC_GROUPS.into_iter().enumerate() {
            let enabled = hac && !vna_formats::hac_group_indices(&app.snapshot.channels, group).is_empty();
            EnableMenuItem(menu, (HAC_GROUP_BASE + index) as u32, MF_BYCOMMAND | if enabled { MF_ENABLED } else { MF_GRAYED });
        }
    }
}
fn channel_display_name<'a>(session: &'a SessionConfig, name: &'a str) -> &'a str {
    session.ai_channels.iter().find(|channel| channel.name == name)
        .map_or(name, |channel| channel.display_name())
}

unsafe fn update_controls(app:&mut App) {
    update_display_menu(app);
    if app.options.product==Product::Analysis{
        let ids=app.snapshot.datasets.iter().map(|entry|entry.id).collect::<Vec<_>>();
        let selected=app.snapshot.active_dataset.and_then(|id|ids.iter().position(|v|*v==id));
        if ids!=app.dataset_ids{
            let labels=app.snapshot.datasets.iter().map(|entry|format!("{} · {} 点",entry.dataset.title,entry.analysis.source_samples)).collect::<Vec<_>>();
            crate::controls::combo_items(app.control(DATASET),&labels,selected.unwrap_or(0));
            app.dataset_ids=ids;
            if selected.is_none(){SendMessageW(app.control(DATASET),CB_SETCURSEL,usize::MAX,0);}
        }else if app.selected_dataset!=app.snapshot.active_dataset{
            SendMessageW(app.control(DATASET),CB_SETCURSEL,selected.unwrap_or(usize::MAX),0);
        }
        app.selected_dataset=app.snapshot.active_dataset;
    }
    let labels = app.snapshot.channels.iter()
        .map(|name| channel_display_name(&app.snapshot.session, name));
    if app.display_channels != app.snapshot.channels
        || !labels.clone().eq(app.display_channel_labels.iter().map(String::as_str)) {
        let previous=app.display_channels.clone();
        let visibility=app.visible.clone();
        let desired = if app.snapshot.channels.is_empty() { None } else { app.pending_channel_visibility.take() };
        app.visible=app.snapshot.channels.iter().enumerate().map(|(i,name)| {
            desired.as_ref().map_or_else(|| previous.iter().position(|old|old==name)
                .and_then(|index|visibility.get(index).copied()).unwrap_or(i<4), |desired| desired.contains(name))
        }).collect();
        app.display_channels=app.snapshot.channels.clone();
        app.display_channel_labels = labels.map(str::to_owned).collect();
        let list=app.control(CHANNEL);
        SendMessageW(list,WM_SETREDRAW,0,0);
        SendMessageW(list,LB_RESETCONTENT,0,0);
        for (index,name) in app.display_channel_labels.iter().enumerate() {
            SendMessageW(list,LB_ADDSTRING,0,wide(name).as_ptr()as isize);
            SendMessageW(list,LB_SETSEL,usize::from(app.visible[index]),index as isize);
        }
        SendMessageW(list,WM_SETREDRAW,1,0);
        InvalidateRect(list,std::ptr::null(),1);
    }
    let active=app.snapshot.running||app.snapshot.busy;
    for(id,child,_)in &app.controls{
        if matches!(*id,INST|AVG|RECORD|PROBE|BACKEND|DEVICE|RATE|SIZE|WINDOW|AVERAGES|CONFIG|ANALYSIS_SETTINGS|RECALCULATE|OPEN|SAVE|WORKSPACE_WINDOW|MIMO_WINDOW|RECORDING_RANGE|MODAL_WINDOW|LOG_WINDOW|DATASET|NOTES|ACQUISITION_SETTINGS)
            ||(COUPLING..COUPLING+4).contains(id)||(SENSITIVITY..SENSITIVITY+4).contains(id)
            ||(ENABLED..ENABLED+4).contains(id){EnableWindow(*child,i32::from(!active));}
    }
    EnableWindow(app.control(STOP),i32::from(active));
    EnableWindow(app.control(ARM),i32::from(app.snapshot.running&&!app.snapshot.busy&&app.snapshot.trigger.as_ref().map_or(false,|v|v.can_arm)));
    EnableWindow(app.control(SAVE),i32::from(!app.snapshot.busy&&
        !(app.options.product==Product::Test && app.snapshot.running)&&
        (app.snapshot.dataset.is_some()||app.snapshot.frame.is_some()||app.snapshot.imported.is_some())));
    if app.options.product==Product::Analysis{
        SetWindowTextW(app.control(SAVE),wide(if app.snapshot.dataset.is_none()&&app.snapshot.imported.is_some(){"导出表格"}else{"导出原始"}).as_ptr());
    }
    if app.last_notes!=app.snapshot.notes&&!app.notes_dirty {
        app.last_notes=app.snapshot.notes.clone();
        SetWindowTextW(app.control(NOTES), wide(&edit_lines(&app.last_notes)).as_ptr());
        app.notes_dirty = false;
    }
    let available = app.snapshot.readme.as_ref().filter(|readme| readme.path.is_some());
    EnableWindow(app.control(TOGGLE_README), i32::from(available.is_some()));
    if app.shown_readme.as_ref().is_some_and(|shown| !available.is_some_and(|current| Arc::ptr_eq(shown, current))) {
        show_readme(app, None);
    }
    if app.options.product==Product::Analysis {
        let detail=if let Some(imported)=app.snapshot.imported.as_ref().filter(|v|v.dataset.is_none()){
            let kind=match imported.kind{
                vna_formats::external_import::Kind::Frf=>"FRF",vna_formats::external_import::Kind::Psd=>"PSD",
                vna_formats::external_import::Kind::Log=>"日志",vna_formats::external_import::Kind::Time=>"时域曲线",_=>"XY",
            };
            format!("{kind} · {} 条曲线",imported.curves.len())
        }else{format!("{} 通道 · {} Hz",app.snapshot.channels.len(),app.snapshot.session.acquisition.sample_rate)};
        SetWindowTextW(app.control(WORKSPACE),wide(&format!("{}\r\n{detail}",app.snapshot.session.title)).as_ptr());
    }
}
fn edit_lines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n").replace('\0', "\u{fffd}")
}

unsafe fn show_readme(app: &mut App, readme: Option<Arc<vna_formats::text::ConditionReadme>>) {
    let preview = app.control(README_TEXT);
    let (preview_visibility, notes_visibility, caption) = if let Some(readme) = &readme {
        let summary = match (&readme.number, &readme.condition) {
            (Some(number), Some(condition)) if !condition.is_empty() => format!("编号 {number} · {condition}"),
            (Some(number), _) => format!("编号 {number} · 未匹配工况"),
            (None, _) => "无测量编号".into(),
        };
        let text = format!("{summary}\n\n{}", &readme.text);
        SetWindowTextW(preview, wide(&edit_lines(&text)).as_ptr());
        SendMessageW(preview, EM_SETSEL, 0, 0);
        (SW_SHOW, SW_HIDE, "返回工况说明")
    } else {
        SetWindowTextW(preview, wide("").as_ptr());
        (SW_HIDE, SW_SHOW, "查看 readme")
    };
    ShowWindow(preview, preview_visibility);
    ShowWindow(app.control(NOTES), notes_visibility);
    SetWindowTextW(app.control(TOGGLE_README), wide(caption).as_ptr());
    app.shown_readme = readme;
}

unsafe fn flush_notes(app:&mut App){
    if app.notes_dirty{
        let notes=content(app.control(NOTES)).replace("\r\n", "\n");
        app.notes_dirty=false;
        app.runtime.request(Request::SetNotes{notes});
    }
}
fn project_display(app:&App)->vna_formats::project::Display{
    vna_formats::project::Display{
        top:app.top.kind(),bottom:app.bottom.kind(),value_mode:app.display_mode,dark:app.dark,
        overlays:app.overlays.clone(),vc_levels:app.vc_levels.clone(),
        integration_index:app.integration_index,single_plot:app.single_plot,
        visible_channels:app.display_channels.iter().zip(&app.visible).filter(|(_,visible)|**visible).map(|(name,_)|name.clone()).collect(),
        views:std::array::from_fn(|i|{
            let view=&app.views[i];
            vna_formats::project::PlotView{x:view.x,y:view.y,cursor:view.cursor,tracking:view.tracking,log_axes:view.log_axes,
                x_unit:view.x_unit,history:view.history.clone(),
                xy_channel:view.xy_channel.clone(),xy_x_mode:view.xy_x_mode,fft_channel_plane:view.fft_channel_plane,
                curve_styles:view.curve_styles.clone(),curve_presentation:view.presentation.clone(),value_mode:view.value_mode,
                channel_selection:view.channel_selection.clone(),integration_index:view.integration_index,
                show_vna_spectra:view.show_vna_spectra,vna_reference:view.vna_reference.clone(),
                annotations:view.annotations.clone(),markers:view.markers.clone(),
                legacy_window_correction:view.legacy_window_correction, legacy_display_units:view.legacy_display_units}
        }),
    }
}
unsafe fn restore_project_display(app:&mut App,display:&vna_formats::project::Display){
    app.top=Plot::from_kind(display.top);app.bottom=Plot::from_kind(display.bottom);
    app.display_mode=display.value_mode;app.dark=display.dark;app.zoom=1.;
    app.overlays=display.overlays.clone();app.vc_levels=display.vc_levels.clone();
    app.integration_index=display.integration_index;
    set_single_plot(app, display.single_plot);
    app.views=std::array::from_fn(|i|{
        let view=&display.views[i];
        View{x:view.x,y:view.y,cursor:view.cursor,tracking:view.tracking,log_axes:view.log_axes,x_unit:view.x_unit,
            history:view.history.clone(),xy_channel:view.xy_channel.clone(),xy_x_mode:view.xy_x_mode,
            fft_channel_plane:view.fft_channel_plane,
            curve_styles:view.curve_styles.clone(),presentation:view.curve_presentation.clone(),value_mode:view.value_mode,
            channel_selection:view.channel_selection.clone(),integration_index:view.integration_index,
            show_vna_spectra:view.show_vna_spectra,vna_reference:view.vna_reference.clone(),
            annotations:view.annotations.clone(),markers:view.markers.clone(),
            legacy_window_correction:view.legacy_window_correction,
            legacy_display_units:view.legacy_display_units,
            ..Default::default()}
    });
    SendMessageW(app.control(PLOT_TOP),CB_SETCURSEL,app.top.index(),0);
    SendMessageW(app.control(PLOT_BOTTOM),CB_SETCURSEL,app.bottom.index(),0);
    let mode = VALUE_CHOICES.iter().position(|(_, value)| *value == app.display_mode).unwrap_or(0);
    SendMessageW(app.control(VALUE_MODE),CB_SETCURSEL,mode,0);
    SendMessageW(app.control(DARK),BM_SETCHECK,if app.dark{BST_CHECKED}else{BST_UNCHECKED}as usize,0);
    app.visible=app.display_channels.iter().map(|name|display.visible_channels.contains(name)).collect();
    SendMessageW(app.control(CHANNEL),LB_SETSEL,0,-1);
    for (index,visible) in app.visible.iter().enumerate(){SendMessageW(app.control(CHANNEL),LB_SETSEL,usize::from(*visible),index as isize);}
    refresh_theme(app);
}

unsafe fn set_single_plot(app: &mut App, enabled: bool) {
    app.single_plot = enabled;
    app.drag = None;
    app.plot_bounds = [None; 2];
    ShowWindow(app.control(PLOT_BOTTOM), if enabled { SW_HIDE } else { SW_SHOW });
    update_display_menu(app);
}

unsafe fn restore_legacy_display(app: &mut App) -> Result<()> {
    let profile = app.snapshot.dataset.as_ref().and_then(|dataset| dataset.metadata.get("legacy_display"))
        .ok_or_else(|| invalid("当前数据未保存旧版 VNA 图形设置"))?;
    let profile: vna_formats::legacy_vna::LegacyDisplay = serde_json::from_value(profile.clone())?;
    set_single_plot(app, profile.single);
    app.display_mode = None;
    SendMessageW(app.control(VALUE_MODE), CB_SETCURSEL, 0, 0);
    for (slot, panel) in profile.panels.into_iter().enumerate() {
        let Some(panel) = panel else { continue; };
        let plot = Plot::from_kind(panel.trace);
        let control = if slot == 0 { app.top = plot; PLOT_TOP } else { app.bottom = plot; PLOT_BOTTOM };
        SendMessageW(app.control(control), CB_SETCURSEL, plot.index(), 0);
        let fft_channel_plane = panel.trace == TraceKind::Fft && panel.xy_x_mode.is_some();
        let log_axes = if fft_channel_plane || vna_core::traces::is_xy_plane(panel.trace, panel.value_mode.unwrap_or_default()) { [false; 2] } else { panel.log_axes };
        let convert = |ranges| crate::plot_interactions::map_axis_ranges(ranges, log_axes, to_axis);
        let [x, y] = convert([panel.x, panel.y]).unwrap_or_default();
        app.views[slot] = View {
            x, y,
            history: panel.history.map(convert),
            log_axes,
            x_unit: panel.x_unit,
            xy_channel: panel.xy_channel,
            xy_x_mode: panel.xy_x_mode.unwrap_or(ValueMode::Real),
            fft_channel_plane,
            value_mode: panel.value_mode,
            channel_selection: panel.channels,
            integration_index: Some(panel.integration_index),
            show_vna_spectra: true,
            vna_reference: panel.reference,
            legacy_window_correction: panel.window_correction,
            legacy_display_units: panel.original_display_units,
            ..Default::default()
        };
    }
    Ok(())
}

fn capture_vna_display(app: &App) -> vna_formats::legacy_vna::LegacyDisplay {
    use vna_formats::legacy_vna::{LegacyDisplay, LegacyPanel};
    let plots = [app.top, app.bottom];
    let panels = std::array::from_fn(|slot| {
        let plot = plots[slot];
        let view = &app.views[slot];
        let display = display(app, plot, slot);
        let log_axes = plot_log_axes(app, slot);
        let convert = |ranges| crate::plot_interactions::map_axis_ranges(ranges, log_axes, from_axis);
        let [x, y] = convert([view.x, view.y]).unwrap_or_default();
        let channels = view.channel_selection.clone().unwrap_or_else(|| {
            app.display_channels.iter().zip(&app.visible).filter_map(|(name, visible)| visible.then(|| name.clone())).collect()
        });
        Some(LegacyPanel {
            trace: plot.kind(),
            value_mode: Some(display.mode),
            log_axes,
            x_unit: view.x_unit.effective(XAxisUnit::choices(plot.kind())),
            xy_channel: channel_plane(app, plot, slot).then(|| view.xy_channel.clone()).flatten(),
            xy_x_mode: channel_plane(app, plot, slot).then_some(view.xy_x_mode),
            x, y,
            history: view.history.map(convert),
            original_display_units: view.legacy_display_units,
            channels: Some(channels),
            reference: if uses_stored_vna(app, plot, slot) {
                view.vna_reference.clone()
            } else {
                Some(app.snapshot.session.acquisition.reference_channel.clone())
            },
            integration_index: display.integration_index,
            window_correction: view.legacy_window_correction,
        })
    });
    LegacyDisplay { panels, single: app.single_plot }
}

unsafe fn refresh_theme(app:&App){
    if app.dark{SetPropW(app.hwnd,wide(THEME_PROPERTY).as_ptr(),1);}
    else{RemovePropW(app.hwnd,wide(THEME_PROPERTY).as_ptr());}
    RedrawWindow(app.hwnd,std::ptr::null(),0,RDW_INVALIDATE|RDW_ERASE|RDW_ALLCHILDREN);
}
unsafe fn file_dialog(hwnd:HWND,save:bool)->Result<Option<PathBuf>> {
    Ok(data_dialog(hwnd, save, false)?.into_iter().next())
}

fn paths_from_file_picker(buffer: &[u16]) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut parts = buffer.split(|&unit| unit == 0).take_while(|part| !part.is_empty())
        .map(|part| PathBuf::from(std::ffi::OsString::from_wide(part)));
    let Some(first) = parts.next() else { return Vec::new(); };
    let paths: Vec<_> = parts.map(|part| first.join(part)).collect();
    if paths.is_empty() { vec![first] } else { paths }
}

unsafe fn data_dialog(hwnd: HWND, save: bool, multi: bool) -> Result<Vec<PathBuf>> {
    let mut buffer=vec![0u16;32768];
    if save {buffer[..12].copy_from_slice(&wide("measurement")[..12]);}
    let filter=wide(if save{"VNA 测量存档\0*.vna\0HDF5 测量存档\0*.h5;*.hdf5\0CSV 数据\0*.csv\0NumPy 数据\0*.npz\0MAT 原始电压快照\0*.mat\0会话配置\0*.json\0\0"}
        else{"数据文件\0*.vna;*.h5;*.hdf5;*.mat;*.csv;*.txt;*.dat;*.dat.gz;*.zip;*.rpt;*.para;*.par;*.sts;*.sdm;*.npz;*.json;*.vnamodal;*.vnaproject;*.xlsx;*.xls;*.xlsb;*.ods\0所有文件\0*.*\0\0"});
    let mut config:OPENFILENAMEW=std::mem::zeroed();
    config.lStructSize=std::mem::size_of::<OPENFILENAMEW>() as u32;config.hwndOwner=hwnd;
    config.lpstrFilter=filter.as_ptr();config.lpstrFile=buffer.as_mut_ptr();config.nMaxFile=buffer.len() as u32;
    config.Flags=OFN_EXPLORER|OFN_PATHMUSTEXIST|OFN_NOCHANGEDIR|if save{OFN_OVERWRITEPROMPT}else{OFN_FILEMUSTEXIST};
    if multi { config.Flags |= OFN_ALLOWMULTISELECT; }
    let default_extension=wide("vna");config.lpstrDefExt=if save{default_extension.as_ptr()}else{std::ptr::null()};
    let selected=if save{GetSaveFileNameW(&mut config)}else{GetOpenFileNameW(&mut config)};
    if selected==0 {
        let error=CommDlgExtendedError();
        return if error==0{Ok(Vec::new())}else{Err(invalid(&format!("文件对话框错误：{error}")))};
    }
    Ok(paths_from_file_picker(&buffer))
}
pub(crate) unsafe fn directory_dialog(hwnd:HWND, title: &str)->Result<Option<PathBuf>> {
    use windows_sys::Win32::UI::Shell::*;
    use windows_sys::Win32::System::Com::{CoInitializeEx,CoUninitialize,CoTaskMemFree,COINIT_APARTMENTTHREADED};
    // windows-sys 0.52 gates these declarations behind a missing Cargo feature.
    #[repr(C)]
    struct BrowseInfo {
        owner:HWND,root:*const c_void,display:*mut u16,title:*const u16,flags:u32,
        callback:Option<unsafe extern "system" fn(HWND,u32,LPARAM,LPARAM)->i32>,
        parameter:LPARAM,image:i32,
    }
    #[link(name="shell32")]
    extern "system" {
        fn SHBrowseForFolderW(info:*const BrowseInfo)->*mut c_void;
        fn SHGetPathFromIDListW(item:*const c_void,path:*mut u16)->i32;
    }
    let initialized=CoInitializeEx(std::ptr::null_mut(),COINIT_APARTMENTTHREADED as u32)>=0;
    let title=wide(title);
    let info=BrowseInfo{owner:hwnd,title:title.as_ptr(),flags:BIF_RETURNONLYFSDIRS|BIF_NEWDIALOGSTYLE,
        ..std::mem::zeroed()};
    let item=SHBrowseForFolderW(&info);
    if item.is_null(){if initialized{CoUninitialize();}return Ok(None);}
    let mut path=[0u16;260];let result=SHGetPathFromIDListW(item,path.as_mut_ptr());CoTaskMemFree(item as _);
    if initialized{CoUninitialize();}
    if result==0{return Err(invalid("所选目录不是文件系统目录"));}
    let length=path.iter().position(|v|*v==0).unwrap_or(path.len());
    Ok(Some(PathBuf::from(String::from_utf16_lossy(&path[..length]))))
}
unsafe fn show_error(hwnd:HWND,message:&str){
    MessageBoxW(hwnd,wide(message).as_ptr(),wide("PythonVNA").as_ptr(),MB_ICONERROR|MB_OK);
}
unsafe fn fill(dc:HDC,rect:&RECT,color:u32){
    SetDCBrushColor(dc,color);FillRect(dc,rect,GetStockObject(DC_BRUSH) as _);
}
unsafe fn text(dc:HDC,x:i32,y:i32,value:&str,color:u32){
    let words:Vec<_>=value.encode_utf16().collect();SetTextColor(dc,color);
    TextOutW(dc,x,y,words.as_ptr(),words.len() as i32);
}
unsafe fn line(dc:HDC,x:i32,y:i32,right:i32,bottom:i32,color:u32){
    let pen=CreatePen(PS_SOLID,0,color);let old=SelectObject(dc,pen);
    MoveToEx(dc,x,y,std::ptr::null_mut());LineTo(dc,right,bottom);
    SelectObject(dc,old);DeleteObject(pen);
}
fn display(app:&App,kind:Plot,slot:usize)->PowerDisplay{
    let default = match kind {
        Plot::Psd=>ValueMode::Db,Plot::Time|Plot::Coherence|Plot::AutoCorrelation|
        Plot::CrossCorrelation|Plot::ImpulseResponse|Plot::Xy=>ValueMode::Raw,_=>ValueMode::Linear,
    };
    let mode = app.views[slot].value_mode.or(app.display_mode)
        .filter(|mode| *mode != ValueMode::Nyquist || vna_core::traces::is_nyquist(kind.kind(), *mode))
        .unwrap_or(default);
    PowerDisplay{mode,
        integration_index: if kind.integrable() { app.views[slot].integration_index.unwrap_or(app.integration_index) } else { 1 },
        ..Default::default()}
}

fn plot_log_axes(app: &App, slot: usize) -> [bool; 2] {
    let kind = if slot == 0 { app.top } else { app.bottom };
    if fixed_linear_plot(app, kind, slot) { [false; 2] }
    else { app.views[slot].log_axes }
}

fn x_axis_choices(app: &App, kind: Plot, slot: usize) -> &'static [(XAxisUnit, &'static str)] {
    if display(app, kind, slot).mode == ValueMode::Nyquist || fft_channel_plane(app, kind, slot) { return &[]; }
    let log = if slot == 0 { &app.snapshot.log_upper } else { &app.snapshot.log_lower };
    if let Some(source) = log.as_ref().and_then(|plot| app.snapshot.workspace.log_sources.get(&plot.source)) {
        return if source.sample_axis { &[] } else { XAxisUnit::choices(TraceKind::Time) };
    }
    XAxisUnit::choices(kind.kind())
}

fn x_axis_unit(app: &App, kind: Plot, slot: usize) -> XAxisUnit {
    app.views[slot].x_unit.effective(x_axis_choices(app, kind, slot))
}
fn live_curve(app:&App,channel:usize,kind:Plot,slot:usize)->RealCurve{
    let empty=||RealCurve{x:vec![],y:vec![]};
    let rate=app.snapshot.session.acquisition.sample_rate;
    let factor=|index|app.snapshot.session.ai_channels.iter()
        .find(|c|app.snapshot.channels.get(index)==Some(&c.name)).map_or(1.0,|c|c.eu_per_volt());
    let eu=factor(channel);
    let mut config=display(app,kind,slot);
    let mode = config.mode;
    let real_value = |value| vna_core::traces::real_display_value(kind.kind(), mode, value);
    if kind==Plot::Time{
        let Some(values)=app.snapshot.time.get(channel)else{return empty()};
        return RealCurve{x:(0..values.len()).map(|i|i as f64/rate).collect(),y:values.iter().map(|v|real_value(v*eu)).collect()};
    }
    let Some(measurement)=&app.snapshot.measurement else{return empty()};
    let Some(raw)=measurement.time_data.get(channel)else{return empty()};
    let reference=measurement.channel_names.iter().position(|name|name==&app.snapshot.session.acquisition.reference_channel).unwrap_or(0);
    let ref_eu=factor(reference);
    let rbw=measurement.sample_rate/raw.len()as f64;
    config.rbw_hz=rbw;
    config.db_reference=app.snapshot.session.ai_channels.iter().find(|c|app.snapshot.channels.get(channel)==Some(&c.name))
        .map_or(1.,|c|c.db_reference);
    let complex=|values:&[num_complex::Complex64],scale:f64|vna_core::traces::spectral_curve(
        kind.kind(), &measurement.frequencies, &values.iter().map(|v|v*scale).collect::<Vec<_>>(), &config);
    match kind{
        Plot::Time=>unreachable!(),
        Plot::Psd|Plot::Power=>{
            let Some(power)=measurement.autospectrum.get(channel)else{return empty()};
            config.engineering_factor=eu;
            if kind==Plot::Psd{config.mode=match config.mode{
                ValueMode::Db=>ValueMode::DbPerSqrtHz,ValueMode::Linear=>ValueMode::LinearPerSqrtHz,
                ValueMode::Power=>ValueMode::PowerPerHz,mode=>mode};}
            RealCurve{x:measurement.frequencies.clone(),y:vna_core::traces::power_display(&measurement.frequencies,power,&config)}
        }
        Plot::Fft=>measurement.fft.get(channel).map_or_else(empty,|v|complex(v,eu)),
        Plot::Frf=>measurement.frf.get(channel).map_or_else(empty,|v|complex(v,if ref_eu!=0.0{eu/ref_eu}else{f64::NAN})),
        Plot::Coherence=>measurement.coherence.get(channel).map_or_else(empty,|v|RealCurve{x:measurement.frequencies.clone(),y:v.clone()}),
        Plot::CrossSpectrum if measurement.average_count>0=>measurement.cross_spectrum.get(channel).map_or_else(empty,|v|complex(v,eu*ref_eu)),
        Plot::AutoCorrelation|Plot::CrossCorrelation if measurement.average_count>0=>{
            let ref_values=if kind==Plot::AutoCorrelation{raw}else{&measurement.time_data[reference]};
            let mut values=vna_core::traces::correlation(raw,ref_values).unwrap_or_default();
            let scale=if kind==Plot::AutoCorrelation{eu*eu}else{eu*ref_eu};
            for value in &mut values{*value=real_value(*value*scale);}
            RealCurve{x:(0..values.len()).map(|i|(i as f64-(ref_values.len()-1)as f64)/rate).collect(),y:values}
        }
        Plot::ImpulseResponse=>{
            let Some(frf)=measurement.frf.get(channel)else{return empty()};
            let mut values=vna_core::dsp::inverse_real(frf,2*(frf.len()-1)).unwrap_or_default();
            let scale=if ref_eu!=0.0{eu/ref_eu}else{f64::NAN};
            for value in &mut values{*value=real_value(*value*scale);}
            RealCurve{x:(0..values.len()).map(|i|i as f64/rate).collect(),y:values}
        }
        Plot::Cumulative|Plot::ThirdOctave=>{
            let Some(power)=measurement.psd.get(channel)else{return empty()};
            let power:Vec<_>=power.iter().map(|v|v*eu*eu).collect();
            if kind==Plot::Cumulative{vna_core::ground::cumulative(&measurement.frequencies,&power)}
            else{
                let unit=app.snapshot.session.ai_channels.iter().find(|c|app.snapshot.channels.get(channel)==Some(&c.name))
                    .map(|c|vna_core::units::physical(&c.engineering_unit)).unwrap_or_else(||vna_core::units::physical("V"));
                if unit.kind==vna_core::units::Kind::Force{return empty();}
                let si:Vec<_>=power.iter().map(|v|v*unit.scale.powi(2)).collect();
                let acceleration=vna_core::units::acceleration_psd(&unit,&measurement.frequencies,&si);
                vna_core::ground::third_octave_velocity(&measurement.frequencies,&acceleration,rbw)
            }
        }
        Plot::DynamicStiffness=>measurement.frf.get(channel).map_or_else(empty,
            |frf|vna_core::ground::dynamic_stiffness(&measurement.frequencies,frf,eu,ref_eu)),
        _=>empty(),
    }
}
fn curve_name(name:&str,unit:&str)->String{
    if unit.is_empty()||name.ends_with(&format!("[{unit}]"))||name.ends_with(&format!("({unit})")){name.into()}
    else{format!("{name} [{unit}]")}
}

fn active_vna_dataset(app: &App) -> Option<&crate::runtime::DatasetEntry> {
    app.snapshot.datasets.iter().find(|entry| Some(entry.id) == app.snapshot.active_dataset
        && (entry.recorded_vna.is_some() || !entry.vna_curves.is_empty()))
}

fn vna_curves_for_kind(app: &App, kind: Plot) -> impl Iterator<Item = &vna_core::workspace::WorkspaceCurve> {
    let entry = active_vna_dataset(app);
    app.snapshot.workspace.curves.iter().filter(move |curve| {
        entry.is_some_and(|entry| curve.trace == kind.kind() && entry.vna_curves.contains(&curve.id))
    })
}

fn can_select_vna_source(app: &App, kind: Plot, slot: usize) -> bool {
    matches!(kind, Plot::Psd | Plot::Power | Plot::Frf | Plot::Coherence | Plot::Fft | Plot::CrossSpectrum
        | Plot::AutoCorrelation | Plot::CrossCorrelation | Plot::ImpulseResponse)
        && (if slot == 0 { app.snapshot.log_upper.is_none() } else { app.snapshot.log_lower.is_none() })
        && active_vna_dataset(app).is_some()
}

fn uses_stored_vna(app: &App, kind: Plot, slot: usize) -> bool {
    app.views[slot].show_vna_spectra && can_select_vna_source(app, kind, slot)
}

fn set_vna_source(app: &mut App, slot: usize, archive: bool) {
    let view = &mut app.views[slot];
    view.show_vna_spectra = archive;
    view.reset_view();
    view.clear_history();
    view.annotations.clear();
    view.markers = [None, None];
    if !archive { view.channel_selection = None; }
    app.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot {
        slot: if slot == 0 { PlotSlot::Upper } else { PlotSlot::Lower },
    }));
    prepare_display_correlation(app, slot);
}

fn vna_display_references(app: &App, kind: Plot) -> Vec<String> {
    let refs: std::collections::BTreeSet<_> = vna_curves_for_kind(app, kind)
        .filter_map(|curve| curve.provenance.metadata.get("vna_reference").and_then(serde_json::Value::as_str))
        .collect();
    app.snapshot.channels.iter().filter(|channel| refs.contains(channel.as_str())).cloned().collect()
}

fn measured_vna_curves(app: &App, kind: Plot, slot: usize) -> Vec<(usize, &vna_core::workspace::WorkspaceCurve)> {
    use serde_json::Value;
    let view = &app.views[slot];
    if !uses_stored_vna(app, kind, slot) { return vec![]; }
    vna_curves_for_kind(app, kind).filter_map(|curve| {
        let metadata = &curve.provenance.metadata;
        let channel = metadata.get("vna_channel").and_then(Value::as_str)?;
        if let (Some(expected), Some(reference)) = (&view.vna_reference, metadata.get("vna_reference").and_then(Value::as_str)) {
            if expected != reference { return None; }
        }
        let index = app.snapshot.channels.iter().position(|name| name == channel)?;
        let selected = view.channel_selection.as_ref().map_or_else(
            || app.visible.get(index).copied().unwrap_or(false),
            |names| names.iter().any(|name| name == channel),
        );
        selected.then_some((index, curve))
    }).collect()
}

fn xy_channel(app: &App, slot: usize) -> Option<usize> {
    let channels = &app.snapshot.channels;
    let index = |name: &str| channels.iter().position(|channel| channel == name);
    match app.views[slot].xy_channel.as_deref() {
        Some(name) => index(name),
        None => index(&app.snapshot.session.acquisition.reference_channel)
            .or_else(|| (!channels.is_empty()).then_some(0)),
    }
}

fn uses_channel_xy(app: &App, slot: usize) -> bool {
    if (if slot == 0 { &app.snapshot.log_upper } else { &app.snapshot.log_lower }).is_some() { return false; }
    let ids = if slot == 0 { &app.snapshot.workspace_upper } else { &app.snapshot.workspace_lower };
    !ids.first().and_then(|id| app.snapshot.workspace.curves.iter().find(|curve| curve.id == *id))
        .is_some_and(|curve| curve.trace == TraceKind::Xy)
}

fn xy_overlay_axis(app: &App, kind: Plot, slot: usize) -> Option<(String, ValueMode)> {
    if !channel_plane(app, kind, slot) { return None; }
    let name = app.snapshot.channels.get(xy_channel(app, slot)?)?.clone();
    Some((name, app.views[slot].xy_x_mode))
}

fn fft_channel_plane(app: &App, kind: Plot, slot: usize) -> bool {
    kind == Plot::Fft && app.views[slot].fft_channel_plane
}

fn channel_plane(app: &App, kind: Plot, slot: usize) -> bool {
    fft_channel_plane(app, kind, slot) || (kind == Plot::Xy && uses_channel_xy(app, slot))
}

fn fixed_linear_plot(app: &App, kind: Plot, slot: usize) -> bool {
    channel_plane(app, kind, slot) || display(app, kind, slot).mode == ValueMode::Nyquist
}

fn channel_visible(app: &App, slot: usize, index: usize, name: &str) -> bool {
    app.views[slot].channel_selection.as_ref().map_or_else(
        || app.visible.get(index).copied().unwrap_or(false), |names| names.iter().any(|channel| channel == name))
}

fn channel_xy_curves(app: &App, slot: usize, y_mode: ValueMode) -> Vec<(String, usize, RealCurve)> {
    let Some(x_channel) = xy_channel(app, slot) else { return Vec::new(); };
    let signal = |index: usize| -> Option<(&[f64], f64, &str)> {
        if let Some(analysis) = &app.snapshot.analysis {
            let channel = analysis.channels.get(index)?;
            return Some((&channel.time, 1., &channel.unit));
        }
        let name = app.snapshot.channels.get(index)?;
        let settings = app.snapshot.session.ai_channels.iter().find(|channel| &channel.name == name);
        let factor = settings.map_or(1., |channel| channel.eu_per_volt());
        let unit = settings.map_or("V", |channel| channel.engineering_unit.as_str());
        Some((app.snapshot.time.get(index)?, factor, unit))
    };
    let Some((x_values, x_factor, x_unit)) = signal(x_channel) else { return Vec::new(); };
    let view = &app.views[slot];
    let x_name = channel_display_name(&app.snapshot.session, &app.snapshot.channels[x_channel]);
    app.snapshot.channels.iter().enumerate().filter_map(|(index, name)| {
        if !channel_visible(app, slot, index, name) || index == x_channel { return None; }
        let (y_values, y_factor, y_unit) = signal(index)?;
        let y_name = channel_display_name(&app.snapshot.session, name);
        let name = format!("{} → {}", curve_name(x_name, x_unit), curve_name(y_name, y_unit));
        let curve = vna_core::traces::paired_time_curve(x_values, y_values, x_factor, y_factor, view.xy_x_mode, y_mode);
        Some((name, index, curve))
    }).collect()
}

fn fft_plane_curves(app: &App, slot: usize, config: &PowerDisplay) -> Vec<(String, usize, RealCurve)> {
    use std::borrow::Cow;
    use num_complex::Complex64;
    use vna_core::workspace::CurveData;
    use crate::plot_data::{archived_fft_gain, archived_scale, archived_unit};

    let Some(x_index) = xy_channel(app, slot) else { return Vec::new(); };
    let view = &app.views[slot];
    let archived: std::collections::HashMap<_, _> = if uses_stored_vna(app, Plot::Fft, slot) {
        vna_curves_for_kind(app, Plot::Fft).filter_map(|curve| {
            let name = curve.provenance.metadata.get("vna_channel")?.as_str()?;
            Some((name, curve))
        }).collect()
    } else { Default::default() };
    let uses_archive = uses_stored_vna(app, Plot::Fft, slot);
    let signal = |index: usize| -> Option<(&[f64], Cow<'_, [Complex64]>, f64, f64, &str)> {
        let name = app.snapshot.channels.get(index)?;
        if uses_archive {
            let curve = *archived.get(name.as_str())?;
            let CurveData::Complex { x, y } = &curve.data else { return None; };
            let missing = Complex64::new(f64::NAN, f64::NAN);
            let samples = y.iter().map(|bin| bin.unwrap_or(missing)).collect();
            let scale = archived_scale(curve, view.legacy_display_units);
            return Some((x, Cow::Owned(samples), scale, scale * archived_fft_gain(curve,
                view.legacy_window_correction.unwrap_or(false)), archived_unit(curve, view.legacy_display_units)));
        }
        if let Some(analysis) = &app.snapshot.analysis {
            let channel = analysis.channels.get(index)?;
            return Some((&analysis.fft_frequencies, Cow::Borrowed(&channel.fft), 1., 1., &channel.unit));
        }
        let result = app.snapshot.measurement.as_ref()?;
        let index = result.channel_names.iter().position(|channel| channel == name)?;
        let settings = app.snapshot.session.ai_channels.iter().find(|channel| &channel.name == name);
        let scale = settings.map_or(1., |channel| channel.eu_per_volt());
        let unit = settings.map_or("V", |channel| channel.engineering_unit.as_str());
        Some((&result.frequencies, Cow::Borrowed(result.fft.get(index)?), scale, scale, unit))
    };
    let Some((x_grid, x_bins, x_factor, _, x_unit)) = signal(x_index) else { return Vec::new(); };
    let x_name = channel_display_name(&app.snapshot.session, &app.snapshot.channels[x_index]);
    app.snapshot.channels.iter().enumerate().filter_map(|(index, name)| {
        if !channel_visible(app, slot, index, name) { return None; }
        let (y_grid, y_bins, _, y_factor, y_unit) = signal(index)?;
        let count = x_grid.len().min(y_grid.len());
        // A stored FFT can end earlier than another channel on the same grid.
        if x_grid[..count] != y_grid[..count] { return None; }
        let y_name = channel_display_name(&app.snapshot.session, name);
        let name = format!("{} → {}", curve_name(x_name, x_unit), curve_name(y_name, y_unit));
        let curve = vna_core::traces::paired_fft_curve(&x_bins, &y_bins, &x_grid[..count],
            x_factor, y_factor, view.xy_x_mode, config);
        Some((name, index, curve))
    }).collect()
}

fn data_curves(app:&App,kind:Plot,slot:usize)->Vec<(String,usize,RealCurve)>{
    let config = display(app, kind, slot);
    if let Some(plot)=if slot==0{&app.snapshot.log_upper}else{&app.snapshot.log_lower}{
        return plot.curves.iter().enumerate().map(|(index,curve)|
            (curve_name(&curve.name,&curve.unit),index,crate::plot_data::workspace_curve(curve,&config))).collect();
    }
    if kind == Plot::Xy && uses_channel_xy(app, slot) {
        return channel_xy_curves(app, slot, config.mode);
    }
    if fft_channel_plane(app, kind, slot) {
        return fft_plane_curves(app, slot, &config);
    }
    if uses_stored_vna(app, kind, slot) {
        let measured = measured_vna_curves(app, kind, slot);
        let correction = app.views[slot].legacy_window_correction;
        let original_units = app.views[slot].legacy_display_units;
        return measured.into_iter().map(|(index, curve)| {
            let unit = crate::plot_data::archived_unit(curve, original_units);
            (curve_name(&curve.name, unit), index, crate::plot_data::stored_curve(curve, &config, correction, original_units))
        }).collect();
    }
    let ids: &[u64] = if app.views[slot].show_vna_spectra { &[] }
        else if slot == 0 { &app.snapshot.workspace_upper } else { &app.snapshot.workspace_lower };
    if ids.first().and_then(|id| app.snapshot.workspace.curves.iter().find(|curve| curve.id == *id))
        .is_some_and(|curve| curve.trace == kind.kind()) {
        ids.iter().enumerate().filter_map(|(index,id)|app.snapshot.workspace.curves.iter().find(|curve|curve.id==*id)
            .map(|curve|(curve_name(&curve.name,&curve.unit),index,crate::plot_data::workspace_curve(curve,&config)))).collect()
    }else{
        let selected = app.views[slot].channel_selection.as_ref().map(|names| {
            app.snapshot.channels.iter().map(|name| names.contains(name)).collect::<Vec<_>>()
        });
        let visible = selected.as_deref().unwrap_or(&app.visible);
        crate::plot_data::visible_indices(visible,app.snapshot.channels.len()).into_iter().map(|channel|{
            let mut curve=if let Some(analysis)=&app.snapshot.analysis{
                analysis.curve(channel,kind.kind(),&config).unwrap_or_else(|_|RealCurve{x:vec![],y:vec![]})
            }else{live_curve(app,channel,kind,slot)};
            let count=curve.x.len().min(curve.y.len());curve.x.truncate(count);curve.y.truncate(count);
            let unit=if let Some(analysis)=&app.snapshot.analysis{
                let source=&analysis.channels[channel];let reference=&analysis.channels[analysis.options.reference_channel];
                match kind{
                    Plot::Psd=>vna_core::units::density(&source.unit),Plot::Power=>vna_core::units::squared(&source.unit),
                    Plot::Frf|Plot::ImpulseResponse=>format!("{}/{}",source.source_unit,reference.source_unit),
                    Plot::CrossSpectrum=>format!("{}*{}/Hz",source.source_unit,reference.source_unit),
                    Plot::AutoCorrelation=>vna_core::units::squared(&source.source_unit),
                    Plot::CrossCorrelation=>format!("{}*{}",source.source_unit,reference.source_unit),
                    Plot::Coherence=>String::new(),Plot::ThirdOctave=>"um/s".into(),Plot::DynamicStiffness=>"N/m".into(),
                    _=>source.unit.clone(),
                }
            }else{app.snapshot.session.ai_channels.iter().find(|v|v.name==app.snapshot.channels[channel])
                .map_or_else(String::new,|v|v.engineering_unit.clone())};
            let name = channel_display_name(&app.snapshot.session, &app.snapshot.channels[channel]);
            (curve_name(name, &unit), channel, curve)
        }).collect()
    }
}
fn visible_overlays(app: &App, kind: Plot, slot: usize) -> impl Iterator<Item = &vna_core::overlays::Capture> {
    let xy_axis = xy_overlay_axis(app, kind, slot);
    app.overlays.visible_display(slot,kind.kind(),&display(app,kind,slot)).into_iter()
        .filter(move |capture| capture.xy_axis == xy_axis)
}

fn reference_curves(app:&App,kind:Plot,slot:usize)->Vec<(String,usize,RealCurve)>{
    let mut curves:Vec<_>=visible_overlays(app,kind,slot).enumerate()
        .map(|(index,capture)|(format!("叠加 {} · {}",index+1,capture.name),capture.color,capture.curve())).collect();
    // VC velocity is a third-octave RMS quantity, not a PSD or a raw voltage.
    let is_live=if slot==0{app.snapshot.log_upper.is_none()&&app.snapshot.workspace_upper.is_empty()}
        else{app.snapshot.log_lower.is_none()&&app.snapshot.workspace_lower.is_empty()};
    if kind==Plot::ThirdOctave&&is_live{
        curves.extend(app.vc_levels.iter().map(|level|{
            let color=vna_core::vc::LEVELS.iter().position(|v|v==level).unwrap_or(0);
            (format!("{} [um/s]",level.name()),color,level.velocity())
        }));
    }
    curves
}
unsafe fn capture_overlay(app:&mut App,slot:usize,index:usize)->Result<()>{
    let kind=if slot==0{app.top}else{app.bottom};
    let curves=data_curves(app,kind,slot);
    let (name,color,curve)=curves.get(index).ok_or_else(||invalid("没有可叠加的曲线"))?;
    let label = curve_label(&app.views[slot].presentation, name);
    let axis = xy_overlay_axis(app, kind, slot);
    app.overlays.capture_in_view(slot,kind.kind(),&display(app,kind,slot),label.to_owned(),*color,curve,axis)?;
    Ok(())
}
unsafe fn choose_overlay(app:&mut App,slot:usize)->Result<()>{
    let kind=if slot==0{app.top}else{app.bottom};
    let curves=data_curves(app,kind,slot);
    let presentation = &app.views[slot].presentation;
    if curves.iter().all(|(name, _, _)| !curve_visible(presentation, name)) {
        return Err(invalid("请先显示数据曲线"));
    }
    let menu=CreatePopupMenu();
    if menu==0{return Err(std::io::Error::last_os_error().into());}
    for (index,(name,_,_)) in curves.iter().enumerate(){
        if curve_visible(presentation, name) {
            AppendMenuW(menu,MF_STRING,index+1,wide(&curve_label(presentation, name).replace('&', "&&")).as_ptr());
        }
    }
    let mut point=std::mem::zeroed();GetCursorPos(&mut point);
    let selected=TrackPopupMenu(menu,TPM_RETURNCMD|TPM_RIGHTBUTTON,point.x,point.y,0,app.hwnd,std::ptr::null());
    DestroyMenu(menu);
    if selected>0{capture_overlay(app,slot,selected as usize-1)?;}
    Ok(())
}
fn mouse_point(value:LPARAM,dpi:i32)->[i32;2]{
    [((value as u32&0xffff)as i16)as i32*96/dpi,(((value as u32>>16)&0xffff)as i16)as i32*96/dpi]
}
unsafe fn plot_areas(app:&App)->[[i32;4];2]{
    let mut bounds=std::mem::zeroed();GetClientRect(app.hwnd,&mut bounds);
    plot_rectangles(bounds.right*96/app.dpi, bounds.bottom*96/app.dpi, app.plot_top, app.single_plot)
}

fn plot_rectangles(width: i32, height: i32, top: i32, single: bool) -> [[i32; 4]; 2] {
    if single { return [[342, top, width - 28, (height - 74).max(top + 1)], [0; 4]]; }
    let plot_height = ((height - top - 154) / 2).max(1);
    let lower_top = top + plot_height + 80;
    [[342, top, width - 28, top + plot_height], [342, lower_top, width - 28, lower_top + plot_height]]
}
unsafe fn hit_plot(app:&App,point:[i32;2])->Option<(usize,[i32;4])>{
    plot_areas(app).into_iter().enumerate().take(if app.single_plot { 1 } else { 2 })
        .find(|(_,r)|point[0]>=r[0]&&point[0]<=r[2]&&point[1]>=r[1]&&point[1]<=r[3])
}
const STYLE_BASE: usize = 4096;
const STYLE_STRIDE: usize = 16;
const VNA_REFERENCE_BASE: usize = 2048;
const X_UNIT_BASE: usize = 20;
const XY_X_MODE_BASE: usize = 24;
const FFT_CHANNEL_PLANE: usize = 27;
const XY_CHANNEL_BASE: usize = 3072;
const XY_X_MODES: [(ValueMode, &str); 3] = [(ValueMode::Real, "实部"), (ValueMode::Mag, "幅值"), (ValueMode::Imag, "虚部")];

unsafe fn append_xy_menu(app: &App, menu: HMENU, slot: usize) {
    let channels = CreatePopupMenu();
    if channels == 0 { return; }
    let selected = app.views[slot].xy_channel.as_deref();
    let flag = |checked| MF_STRING | if checked { MF_CHECKED } else { MF_UNCHECKED };
    AppendMenuW(channels, flag(selected.is_none()), XY_CHANNEL_BASE, wide("当前参考通道").as_ptr());
    for (index, name) in app.snapshot.channels.iter().enumerate() {
        let label = channel_display_name(&app.snapshot.session, name).replace('&', "&&");
        AppendMenuW(channels, flag(selected == Some(name)), XY_CHANNEL_BASE + 1 + index, wide(&label).as_ptr());
    }
    AppendMenuW(menu, MF_POPUP, channels as usize, wide("XY 横轴通道").as_ptr());
    let modes = CreatePopupMenu();
    if modes != 0 {
        for (index, (mode, label)) in XY_X_MODES.iter().enumerate() {
            AppendMenuW(modes, flag(app.views[slot].xy_x_mode == *mode), XY_X_MODE_BASE + index, wide(label).as_ptr());
        }
        AppendMenuW(menu, MF_POPUP, modes as usize, wide("XY 横轴幅值").as_ptr());
    }
}

unsafe fn append_x_unit_menu(menu: HMENU, choices: &[(XAxisUnit, &str)], selected: XAxisUnit) {
    if choices.is_empty() { return; }
    let units = CreatePopupMenu();
    if units == 0 { return; }
    for (index, &(unit, label)) in choices.iter().enumerate() {
        let flags = if unit == selected { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(units, MF_STRING | flags, X_UNIT_BASE + index, wide(label).as_ptr());
    }
    AppendMenuW(menu, MF_POPUP, units as usize, wide("横轴单位").as_ptr());
}

fn default_curve_style(index: usize, reference: bool) -> CurveStyle {
    CurveStyle {
        palette_index: (index % COLORS.len()) as u8,
        width: if reference { 1 } else { 2 },
        pattern: if reference { StrokePattern::Dash } else { StrokePattern::Solid },
    }
}

unsafe fn style_menu(parent: HMENU, index: usize, name: &str, style: CurveStyle) {
    let menu = CreatePopupMenu();
    let colors = CreatePopupMenu();
    let patterns = CreatePopupMenu();
    let widths = CreatePopupMenu();
    let base = STYLE_BASE + STYLE_STRIDE * index;
    let checked = |selected| MF_STRING | if selected { MF_CHECKED } else { MF_UNCHECKED };
    for (i, label) in STYLE_NAMES.iter().enumerate() {
        AppendMenuW(colors, checked(i == style.palette_index as usize), base + i, wide(label).as_ptr());
    }
    for (i, (label, pattern)) in [("实线", StrokePattern::Solid), ("虚线", StrokePattern::Dash),
        ("点线", StrokePattern::Dot)].iter().enumerate() {
        AppendMenuW(patterns, checked(*pattern == style.pattern), base + 8 + i, wide(label).as_ptr());
    }
    for width in 1..=4 {
        AppendMenuW(widths, checked(width == style.width as usize), base + 10 + width, wide(&width.to_string()).as_ptr());
    }
    AppendMenuW(menu, MF_POPUP, colors as usize, wide("颜色").as_ptr());
    AppendMenuW(menu, MF_POPUP, patterns as usize, wide("线型").as_ptr());
    AppendMenuW(menu, MF_POPUP, widths as usize, wide("线宽").as_ptr());
    AppendMenuW(menu, MF_STRING, base + 15, wide("恢复默认").as_ptr());
    AppendMenuW(parent, MF_POPUP, menu as usize, wide(name).as_ptr());
}

unsafe fn plot_menu(app:&mut App,position:LPARAM)->Result<()>{
    let mut screen=POINT{x:(position as u32&0xffff)as i16 as i32,y:((position as u32>>16)&0xffff)as i16 as i32};
    if position==-1{GetCursorPos(&mut screen);}
    let mut point=screen;ScreenToClient(app.hwnd,&mut point);
    let point=[point.x*96/app.dpi,point.y*96/app.dpi];
    let Some((slot,area))=hit_plot(app,point)else{return Ok(())};
    let Some(bounds)=app.plot_bounds[slot]else{return Ok(())};
    let location=bounds.coordinate(area,point);
    let menu=CreatePopupMenu();
    if menu==0{return Err(std::io::Error::last_os_error().into());}
    let previous = if app.views[slot].has_previous_view() { MF_ENABLED } else { MF_GRAYED };
    AppendMenuW(menu, MF_STRING | previous, 15, wide("返回上一视图").as_ptr());
    let next = if app.views[slot].history.next.is_empty() { MF_GRAYED } else { MF_ENABLED };
    AppendMenuW(menu, MF_STRING | next, 19, wide("前往下一视图").as_ptr());
    for (id,label) in [(1,"自动范围"),(2,"添加数据标注"),(3,"清除数据标注"),
        (4,if app.views[slot].tracking{"隐藏游标"}else{"显示游标"}),(5,"导出完整曲线 CSV…"),(6,"导出当前绘图 BMP…")]{
        AppendMenuW(menu,MF_STRING,id,wide(label).as_ptr());
    }
    let capture=CreatePopupMenu();
    let kind=if slot==0{app.top}else{app.bottom};
    let mut curves = data_curves(app, kind, slot);
    let primary_count = curves.len();
    let presentation = &app.views[slot].presentation;
    for (index,(name,_,_)) in curves.iter().enumerate(){
        if curve_visible(presentation, name) {
            AppendMenuW(capture,MF_STRING,index+100,wide(&curve_label(presentation, name).replace('&', "&&")).as_ptr());
        }
    }
    AppendMenuW(menu,MF_POPUP,capture as usize,wide("叠加曲线").as_ptr());
    AppendMenuW(menu,MF_STRING|if app.overlays.enabled{MF_CHECKED}else{MF_UNCHECKED},7,wide("显示叠加").as_ptr());
    AppendMenuW(menu,MF_STRING,8,wide("清除此图叠加").as_ptr());
    AppendMenuW(menu, MF_STRING, 11, wide("在独立窗口打开…").as_ptr());
    let channel_xy = channel_plane(app, kind, slot);
    let planar = channel_xy || vna_core::traces::is_xy_plane(kind.kind(), display(app, kind, slot).mode);
    let fixed_linear = fixed_linear_plot(app, kind, slot);
    if kind == Plot::Fft && !app.snapshot.channels.is_empty() {
        let checked = if channel_xy { MF_CHECKED } else { MF_UNCHECKED };
        AppendMenuW(menu, MF_STRING | checked, FFT_CHANNEL_PLANE, wide("FFT 通道平面").as_ptr());
    }
    if channel_xy { append_xy_menu(app, menu, slot); }
    let log_axes = plot_log_axes(app, slot);
    let x_choices = x_axis_choices(app, kind, slot);
    let x_unit = x_axis_unit(app, kind, slot);
    append_x_unit_menu(menu, x_choices, x_unit);
    AppendMenuW(menu, MF_STRING, 16, wide("设置坐标轴范围…").as_ptr());
    let markers = CreatePopupMenu();
    if markers != 0 {
        AppendMenuW(markers, MF_STRING, 12, wide("设置标记 A").as_ptr());
        AppendMenuW(markers, MF_STRING, 13, wide("设置标记 B").as_ptr());
        AppendMenuW(markers, MF_STRING, 14, wide("清除 A/B 标记").as_ptr());
        AppendMenuW(menu, MF_POPUP, markers as usize, wide("A/B 标记").as_ptr());
    }
    for (axis, label) in ["横轴对数", "纵轴对数"].iter().enumerate() {
        AppendMenuW(menu, MF_STRING | if fixed_linear { MF_GRAYED } else if log_axes[axis] { MF_CHECKED } else { MF_UNCHECKED },
            9 + axis, wide(label).as_ptr());
    }
    curves.extend(reference_curves(app, kind, slot));
    AppendMenuW(menu, MF_STRING | if curves.is_empty() { MF_GRAYED } else { MF_ENABLED },
        17, wide("管理当前图窗曲线…").as_ptr());
    let archive = uses_stored_vna(app, kind, slot);
    let archive_refs = if archive { vna_display_references(app, kind) } else { Vec::new() };
    if can_select_vna_source(app, kind, slot) {
        AppendMenuW(menu, MF_STRING | if archive { MF_CHECKED } else { MF_UNCHECKED },
            18, wide("显示 VNA 存档曲线").as_ptr());
    }
    if !archive_refs.is_empty() {
        let references = CreatePopupMenu();
        if references != 0 {
            let selected = app.views[slot].vna_reference.as_deref();
            AppendMenuW(references, MF_STRING | if selected.is_none() { MF_CHECKED } else { MF_UNCHECKED },
                VNA_REFERENCE_BASE, wide("全部参考通道").as_ptr());
            for (index, reference) in archive_refs.iter().enumerate() {
                let flags = if selected == Some(reference.as_str()) { MF_CHECKED } else { MF_UNCHECKED };
                AppendMenuW(references, MF_STRING | flags, VNA_REFERENCE_BASE + 1 + index,
                    wide(&reference.replace('&', "&&")).as_ptr());
            }
            AppendMenuW(menu, MF_POPUP, references as usize, wide("存档参考通道").as_ptr());
        }
    }
    let styles = CreatePopupMenu();
    for (index, (name, color, _)) in curves.iter().enumerate() {
        if !curve_visible(presentation, name) { continue; }
        let style = app.views[slot].curve_styles.get(name).copied()
            .unwrap_or_else(|| default_curve_style(*color, index >= primary_count));
        style_menu(styles, index, &curve_label(presentation, name).replace('&', "&&"), style);
    }
    AppendMenuW(menu, MF_POPUP, styles as usize, wide("曲线样式").as_ptr());
    let command=TrackPopupMenu(menu,TPM_RETURNCMD|TPM_RIGHTBUTTON,screen.x,screen.y,0,app.hwnd,std::ptr::null());
    DestroyMenu(menu);
    match command{
        1=>app.views[slot].reset_view(),
        2|12|13=>{
            curves.retain(|(name, _, _)| curve_visible(presentation, name));
            if let Some(point) = crate::plot_interactions::pick_point(&mut curves, location, bounds, log_axes, planar) {
                let view = &mut app.views[slot];
                if command == 2 {
                    if view.annotations.len() >= 64 { return Err(invalid("每幅图最多保留 64 个标注")); }
                    view.annotations.push(point);
                } else {
                    view.markers[command as usize - 12] = Some(point);
                }
            }
        }
        3=>app.views[slot].annotations.clear(),
        4=>{app.views[slot].tracking=!app.views[slot].tracking;app.views[slot].cursor=None;},
        5=>{
            if let Some(path)=crate::controls::choose_file(app.hwnd,true,"导出完整显示曲线",
                "曲线 CSV\0*.csv\0\0","display-curves.csv","csv")?{
                crate::plot_interactions::export(&path,&curves,presentation,x_unit)?;
            }
        }
        6=>{
            if let Some(path)=crate::controls::choose_file(app.hwnd,true,"导出绘图",
                "位图\0*.bmp\0\0","plot.bmp","bmp")?{app.image_export=Some((slot,path));}
        }
        7=>app.overlays.enabled=!app.overlays.enabled,
        8=>app.overlays.slots[slot].clear(),
        9|10 if !fixed_linear=>app.views[slot].set_log(command as usize - 9),
        11 => {
            detached_plot::show(app.hwnd, app.dpi, app.plot_font, app.heading_font,
                plot_title(app, kind, slot), curves, primary_count, app.views[slot].clone(),
                app.dark, kind, display(app, kind, slot).mode, x_choices, fixed_linear)?;
        }
        14 => app.views[slot].markers = [None, None],
        15 => app.views[slot].restore_view(),
        16 => crate::plot_range::show(app.hwnd, app.font, app.dpi, bounds, &mut app.views[slot], log_axes, x_unit)?,
        17 => {
            let names: Vec<_> = curves.into_iter().map(|(name, _, _)| name).collect();
            crate::curve_presentation::show(app.hwnd, app.font, app.dpi, &names, &mut app.views[slot].presentation)?;
        }
        18 if can_select_vna_source(app, kind, slot) => set_vna_source(app, slot, !archive),
        19 => app.views[slot].restore_next_view(),
        id if id as usize == FFT_CHANNEL_PLANE && kind == Plot::Fft => {
            let view = &mut app.views[slot];
            view.fft_channel_plane = !view.fft_channel_plane;
            view.clear_xy_view();
        }
        id if channel_xy && (XY_X_MODE_BASE..XY_X_MODE_BASE + XY_X_MODES.len()).contains(&(id as usize)) => {
            let view = &mut app.views[slot];
            view.xy_x_mode = XY_X_MODES[id as usize - XY_X_MODE_BASE].0;
            view.clear_xy_view();
        }
        id if channel_xy && (XY_CHANNEL_BASE..=XY_CHANNEL_BASE + app.snapshot.channels.len()).contains(&(id as usize)) => {
            let view = &mut app.views[slot];
            view.xy_channel = (id as usize - XY_CHANNEL_BASE).checked_sub(1).map(|index| app.snapshot.channels[index].clone());
            view.clear_xy_view();
        }
        id if (X_UNIT_BASE..X_UNIT_BASE + x_choices.len()).contains(&(id as usize)) => {
            app.views[slot].x_unit = x_choices[id as usize - X_UNIT_BASE].0;
        }
        id if (VNA_REFERENCE_BASE..=VNA_REFERENCE_BASE + archive_refs.len()).contains(&(id as usize))
            && !archive_refs.is_empty() => {
            let choice = id as usize - VNA_REFERENCE_BASE;
            let view = &mut app.views[slot];
            view.vna_reference = choice.checked_sub(1).map(|index| archive_refs[index].clone());
            view.reset_view();
            view.clear_history();
            view.annotations.clear();
            view.markers = [None, None];
        }
        id if id as usize >= STYLE_BASE => {
            let choice = id as usize - STYLE_BASE;
            let index = choice / STYLE_STRIDE;
            if let Some((name, color, _)) = curves.get(index) {
                let styles = &mut app.views[slot].curve_styles;
                if choice % STYLE_STRIDE == 15 { styles.remove(name); }
                else if styles.contains_key(name) || styles.len() < 1024 {
                    let style = styles.entry(name.clone()).or_insert_with(|| default_curve_style(*color, index >= primary_count));
                    match choice % STYLE_STRIDE {
                        i @ 0..=7 => style.palette_index = i as u8,
                        8 => style.pattern = StrokePattern::Solid,
                        9 => style.pattern = StrokePattern::Dash,
                        10 => style.pattern = StrokePattern::Dot,
                        width @ 11..=14 => style.width = (width - 10) as u8,
                        _ => {}
                    }
                }
            }
        }
        index if index>=100=>capture_overlay(app,slot,index as usize-100)?,
        _=>{}
    }Ok(())
}
fn cursor_timestamp(app: &App, slot: usize, cursor: f64) -> Option<&str> {
    let log=if slot==0{&app.snapshot.log_upper}else{&app.snapshot.log_lower};
    let log = log.as_ref()?;
    let source = app.snapshot.workspace.log_sources.get(&log.source)?;
    if source.rows == 0 { return None; }
    let index = if source.sample_axis {
        (cursor.round().max(1.) as usize - 1).min(source.rows - 1)
    } else {
        let axis = log.curves.first()?.data.axis();
        axis.partition_point(|x| *x < cursor).min(axis.len().saturating_sub(1)) + log.options.start.saturating_sub(1)
    };
    source.raw_time_text.get(index).map(String::as_str)
}

fn plot_title(app: &App, kind: Plot, slot: usize) -> String {
    let log = if slot == 0 { app.snapshot.log_upper.as_ref() } else { app.snapshot.log_lower.as_ref() };
    let sample_axis = log.and_then(|plot| app.snapshot.workspace.log_sources.get(&plot.source))
        .is_some_and(|source| source.sample_axis);
    let title = if sample_axis { "日志 · 样本序号" } else { kind.title() };
    let transform = match display(app,kind,slot).integration_index {
        2 => " · 一次积分", 3 => " · 二次积分", 4 => " · 一次微分", 5 => " · 二次微分", _ => "",
    };
    let plane = if fft_channel_plane(app, kind, slot) { " · 通道平面" }
        else if display(app, kind, slot).mode == ValueMode::Nyquist { " · Nyquist（实部 / 虚部）" } else { "" };
    let source = if uses_stored_vna(app, kind, slot) {
        match kind {
            Plot::AutoCorrelation | Plot::CrossCorrelation => " · VNA 实测（滞后）",
            Plot::ImpulseResponse => " · VNA 实测",
            _ => " · VNA 实测",
        }
    } else { "" };
    format!("{title}{plane}{transform}{source}")
}

struct PlotPaint<'a> {
    title: &'a str,
    dark: bool,
    kind: Plot,
    value_mode: ValueMode,
    font: HFONT,
    heading: HFONT,
    view: &'a View,
    zoom: f64,
    primary_count: usize,
    drag: Option<([i32; 2], [i32; 2])>,
    cursor_time: Option<&'a str>,
    stored_vna: bool,
    x_unit: XAxisUnit,
    fixed_linear: bool,
}

unsafe fn plot(app:&mut App,dc:HDC,rect:RECT,kind:Plot,slot:usize){
    let mut curves = data_curves(app, kind, slot);
    let primary_count = curves.len();
    curves.extend(reference_curves(app, kind, slot));
    let title = plot_title(app, kind, slot);
    let view = &app.views[slot];
    let bounds = paint_plot(dc, rect, &curves, PlotPaint {
        title: &title, dark: app.dark, kind, value_mode: display(app, kind, slot).mode,
        font: app.plot_font, heading: app.heading_font, view, zoom: app.zoom, primary_count,
        drag: app.drag.filter(|drag| drag.0 == slot && !drag.4).map(|drag| (drag.1, drag.2)),
        cursor_time: view.cursor.filter(|_| display(app, kind, slot).mode != ValueMode::Nyquist)
            .and_then(|cursor| cursor_timestamp(app, slot, cursor)),
        stored_vna: uses_stored_vna(app, kind, slot),
        x_unit: x_axis_unit(app, kind, slot),
        fixed_linear: fixed_linear_plot(app, kind, slot),
    });
    app.plot_bounds[slot] = Some(bounds);
}

unsafe fn paint_plot(dc: HDC, rect: RECT, curves: &[(String,usize,RealCurve)], options: PlotPaint<'_>) -> Bounds {
    let PlotPaint { title, dark, kind, value_mode, font, heading, view, zoom, primary_count, drag, cursor_time,
        stored_vna, x_unit, fixed_linear } = options;
    let background = if dark { rgb(20,23,27) } else { rgb(255,255,255) };
    let grid = if dark { rgb(54,60,67) } else { rgb(226,232,237) };
    let ink = theme_ink(dark);
    let muted = if dark { rgb(164,173,184) } else { rgb(102,115,128) };
    fill(dc, &rect, background);
    SelectObject(dc, heading);
    let caption;
    let title = match x_unit.symbol() {
        Some(unit) => { caption = format!("{title} · X / {unit}"); &caption }
        None => title,
    };
    text(dc, rect.left, rect.top - 44, title, ink);
    SelectObject(dc, font);
    let planar = fixed_linear || vna_core::traces::is_xy_plane(kind.kind(), value_mode);
    let log_axes = if fixed_linear { [false; 2] } else { view.log_axes };
    let presentation = &view.presentation;
    let visible = |name: &str| curve_visible(presentation, name);
    let primary_count = curves[..primary_count].iter().filter(|(name, _, _)| visible(name)).count();
    let mut curves: Vec<_> = curves.iter().filter(|(name, _, _)| visible(name)).collect();
    let mut scaled;
    if log_axes.into_iter().any(|log| log) {
        scaled = curves.iter().map(|curve| (*curve).clone()).collect::<Vec<_>>();
        scaled_curves(&mut scaled, log_axes, planar);
        curves = scaled.iter().collect();
    }
    let legends=crate::plot_data::legend_indices(primary_count,curves.len());
    let (xmin, xmax) = if planar {
        let (low, high) = curves.iter().flat_map(|(_, _, curve)| curve.x.iter().copied())
            .filter(|x| x.is_finite()).fold((f64::INFINITY, f64::NEG_INFINITY),
                |(low, high), x| (low.min(x), high.max(x)));
        if low.is_finite() && high.is_finite() && (high - low).is_finite() {
            let pad = ((high - low) * 0.05).max(low.abs().max(high.abs()).max(1.) * 1e-9);
            ((low - pad).max(-f64::MAX), (high + pad).min(f64::MAX))
        } else { (-1., 1.) }
    } else {
        let low = curves.iter().flat_map(|(_, _, v)| v.x.first()).copied().fold(f64::INFINITY, f64::min);
        let high = curves.iter().flat_map(|(_, _, v)| v.x.last()).copied().fold(f64::NEG_INFINITY, f64::max);
        if low.is_finite() && high > low { (low, high) } else { (0., 1.) }
    };
    let yrange=crate::plot_data::visible_y_extent(curves.iter().copied(),view.x.unwrap_or([xmin,xmax]));
    let extent=yrange.map_or(0.001,|v|v[0].abs().max(v[1].abs()).max(0.001));
    let signed=matches!(kind,Plot::Time|Plot::Xy|Plot::AutoCorrelation|Plot::CrossCorrelation|Plot::ImpulseResponse)||
        matches!(value_mode,ValueMode::Real|ValueMode::Imag|ValueMode::Phase|ValueMode::PhaseU|ValueMode::Nyquist);
    let is_db=matches!(value_mode,ValueMode::Db|ValueMode::DbPerSqrtHz);
    let (minimum,maximum)=if log_axes[1] {
        let [low, high] = yrange.unwrap_or([-2., 0.]);
        let padding = ((high - low) * 0.08).max(0.1) * zoom;
        (low - padding, high + padding)
    }else if kind==Plot::Coherence{(0.0,1.05)}
        else if is_db&&kind==Plot::Psd{
            let range=yrange.unwrap_or([-140.,20.]);let padding=(range[1]-range[0]).max(1.)*0.08;
            ((range[0]-padding).min(-140.)*zoom,(range[1]+padding).max(20.)*zoom)
        }
        else if is_db{(-extent.max(80.0)*1.15*zoom,extent.min(40.0)*zoom)}
        else if signed{(-extent*1.15*zoom,extent*1.15*zoom)}
        else{(0.0,extent*1.15*zoom)};
    let bounds=view.bounds(Bounds{x:[xmin,xmax],y:[minimum,maximum]});
    let [xmin,xmax]=bounds.x;let [minimum,maximum]=bounds.y;
    for tick in 0..=4{
        let y=rect.top+(rect.bottom-rect.top)*tick/4;line(dc,rect.left,y,rect.right,y,grid);
        let value=maximum-(maximum-minimum)*tick as f64/4.0;
        let label = if log_axes[1] { format!("{:.2e}", from_axis(value, true)) } else { format!("{value:.2}") };
        text(dc,rect.left-68,y-9,&label,muted);
    }
    for tick in 0..=5{
        let x=rect.left+(rect.right-rect.left)*tick/5;line(dc,x,rect.top,x,rect.bottom,grid);
        let step=x_unit.display((xmax-xmin)/5.0);
        let precision=if step>0.0{(1.0-step.log10().floor()).clamp(2.0,6.0)as usize}else{2};
        let value = xmin + (xmax - xmin) * tick as f64 / 5.0;
        let value = x_unit.display(from_axis(value, log_axes[0]));
        let label = if log_axes[0] { format!("{value:.2e}") } else { format!("{value:.precision$}") };
        let words:Vec<_>=label.encode_utf16().collect();
        let mut extent:SIZE=std::mem::zeroed();
        GetTextExtentPoint32W(dc,words.as_ptr(),words.len()as i32,&mut extent);
        let left=(x-extent.cx/2).clamp(rect.left,(rect.right-extent.cx).max(rect.left));
        text(dc,left,rect.bottom+7,&label,muted);
    }
    for(index,(name,color_index,curve))in curves.iter().enumerate(){
        if curve.y.is_empty(){continue;}
        let reference=index>=primary_count;
        let customized = view.curve_styles.get(name);
        let style = customized.copied().unwrap_or_else(|| default_curve_style(*color_index, reference));
        let color = if customized.is_none() && reference { overlay_color(*color_index, dark) }
            else { STYLE_COLORS[style.palette_index as usize] };
        let pattern = match style.pattern { StrokePattern::Solid => PS_SOLID, StrokePattern::Dash => PS_DASH, StrokePattern::Dot => PS_DOT };
        let brush = LOGBRUSH { lbStyle: BS_SOLID, lbColor: color, lbHatch: 0 };
        let pen = ExtCreatePen((PS_GEOMETRIC | pattern | PS_ENDCAP_ROUND) as u32, style.width as u32, &brush, 0, std::ptr::null());
        let pen = if pen != 0 { pen } else { CreatePen(PS_SOLID, 1, color) };
        let old=SelectObject(dc,pen);
        let clip=SaveDC(dc);IntersectClipRect(dc,rect.left,rect.top,rect.right+1,rect.bottom+1);
        for run in crate::plot_data::finite_runs(curve) {
            if planar {
                let point = |i: usize| POINT {
                    x: rect.left + ((rect.right - rect.left) as f64 * (curve.x[i] - xmin) / (xmax - xmin)).clamp(-1e6, 1e6).round() as i32,
                    y: rect.top + ((rect.bottom - rect.top) as f64 * (maximum - curve.y[i]) / (maximum - minimum)).clamp(-1e6, 1e6).round() as i32,
                };
                if run.len() == 1 {
                    let point = point(run.start);
                    SetPixelV(dc, point.x, point.y, color);
                } else {
                    for start in (run.start..run.end - 1).step_by(2047) {
                        let points: Vec<_> = (start..(start + 2048).min(run.end)).map(point).collect();
                        Polyline(dc, points.as_ptr(), points.len() as i32);
                    }
                }
                continue;
            }
            let start=curve.x.partition_point(|x|*x<xmin).saturating_sub(1).max(run.start);
            let end=curve.x.partition_point(|x|*x<=xmax).saturating_add(1).min(run.end);
            if end<=start{continue;}let run=start..end;
            let width=(rect.right-rect.left).max(1)as usize;
            let span=curve.x[run.end-1]-curve.x[run.start];
            let pixels=((width as f64*span/(xmax-xmin)).ceil()as usize).clamp(1,width);
            let envelope=min_max_envelope(&curve.y[run.clone()],pixels);
            let points:Vec<_>=envelope.iter().map(|(i,value)|POINT{
                x:rect.left+((rect.right-rect.left)as f64*(curve.x[run.start+*i]-xmin)/(xmax-xmin)).round()as i32,
                y:rect.top+((rect.bottom-rect.top)as f64*((maximum-value)/(maximum-minimum))).clamp(-1e6,1e6).round()as i32,
            }).collect();
            if points.len()==1{
                let brush=CreateSolidBrush(color);let previous=SelectObject(dc,brush);let point=points[0];
                Ellipse(dc,point.x-3,point.y-3,point.x+4,point.y+4);SelectObject(dc,previous);DeleteObject(brush);
            }else{Polyline(dc,points.as_ptr(),points.len()as i32);}
        }
        RestoreDC(dc,clip);
        SelectObject(dc,old);DeleteObject(pen);
        if let Some(legend_index)=legends.iter().position(|v|*v==index) {
            let width=(rect.right-rect.left)/3;
            let legend_x=rect.left+legend_index as i32*width;
            let legend_pen=CreatePen(pattern,1,color);
            let previous=SelectObject(dc,legend_pen);
            MoveToEx(dc,legend_x,rect.top-9,std::ptr::null_mut());LineTo(dc,legend_x+15,rect.top-9);
            SelectObject(dc,previous);DeleteObject(legend_pen);
            let mut bounds=RECT{left:legend_x+21,top:rect.top-20,right:legend_x+width-8,bottom:rect.top};
            let label=wide(curve_label(presentation, name));
            DrawTextW(dc,label.as_ptr(),-1,&mut bounds,DT_SINGLELINE|DT_END_ELLIPSIS|DT_NOPREFIX);
        }
    }
    if curves.len()>3{text(dc,rect.right-100,rect.top-44,&format!("共 {} 条",curves.len()),muted);}
    if stored_vna && primary_count == 0 {
        text(dc, rect.left + 20, rect.top + 20, "所选通道没有可显示的 VNA 存档曲线", muted);
    } else if curves.iter().all(|(_,_,curve)|curve.y.is_empty()) {
        text(dc, rect.left + 20, rect.top + 20, "暂无数据", muted);
    }
    let clip=SaveDC(dc);IntersectClipRect(dc,rect.left,rect.top,rect.right+1,rect.bottom+1);
    let project=|x:f64,y:f64|POINT{
        x:rect.left+((x-xmin)/(xmax-xmin)*(rect.right-rect.left)as f64).clamp(-1e6,1e6).round()as i32,
        y:rect.bottom-((y-minimum)/(maximum-minimum)*(rect.bottom-rect.top)as f64).clamp(-1e6,1e6).round()as i32,
    };
    if let Some(cursor)=view.cursor.map(|x| to_axis(x, log_axes[0])).filter(|x|*x>=xmin&&*x<=xmax){
        let p=project(cursor,minimum);line(dc,p.x,rect.top,p.x,rect.bottom,muted);
        let mut labels:Vec<_>=curves.iter().take(3).filter_map(|(name,_,curve)| {
            let point = if planar {
                if let Some(cursor_y) = view.cursor_y {
                    crate::plot_interactions::nearest_xy(curve, [cursor, cursor_y], bounds)
                } else { crate::plot_interactions::nearest_by(curve, |x, _| (x - cursor).abs()) }
            }
                else { crate::plot_interactions::nearest(curve, cursor) };
            let name = curve_label(presentation, name);
            point.map(|(_,x,y)|
                format!("{name}: x={:.6}, y={:.6e}", x_unit.display(from_axis(x, log_axes[0])), from_axis(y, log_axes[1])))
        }).collect();
        if let Some(timestamp) = cursor_time { labels.insert(0, timestamp.into()); }
        if !labels.is_empty(){
            let mut label_rect=RECT{left:rect.left+8,top:rect.top+5,right:rect.right-8,bottom:rect.top+27};
            fill(dc,&label_rect,background);SetTextColor(dc,ink);
            DrawTextW(dc,wide(&labels.join("   ")).as_ptr(),-1,&mut label_rect,DT_SINGLELINE|DT_END_ELLIPSIS|DT_NOPREFIX);
        }
    }
    for annotation in &view.annotations{
        if !visible(&annotation.name) { continue; }
        let x = to_axis(annotation.x, log_axes[0]);
        let y = to_axis(annotation.y, log_axes[1]);
        if !(xmin..=xmax).contains(&x) || !(minimum..=maximum).contains(&y){continue;}
        let p=project(x,y);
        line(dc,p.x-5,p.y,p.x+6,p.y,rgb(198,60,111));line(dc,p.x,p.y-5,p.x,p.y+6,rgb(198,60,111));
        let mut label=RECT{left:(p.x+8).min(rect.right-200).max(rect.left+4),
            top:(p.y-26).max(rect.top+30),right:rect.right-4,bottom:(p.y-4).max(rect.top+52)};
        SetTextColor(dc,ink);
        DrawTextW(dc,wide(&format!("{} ({:.5}, {:.5e})",curve_label(presentation, &annotation.name),x_unit.display(annotation.x),annotation.y)).as_ptr(),
            -1,&mut label,DT_SINGLELINE|DT_END_ELLIPSIS|DT_NOPREFIX);
    }
    let mut marker_values = Vec::new();
    for (index, marker) in view.markers.iter().enumerate() {
        let Some(marker) = marker.as_ref().filter(|marker| visible(&marker.name)) else { continue };
        let label = if index == 0 { "A" } else { "B" };
        let color = if index == 0 { rgb(210, 117, 30) } else { rgb(35, 155, 155) };
        let x = to_axis(marker.x, log_axes[0]);
        let y = to_axis(marker.y, log_axes[1]);
        if (xmin..=xmax).contains(&x) {
            let point = project(x, if y.is_finite() { y } else { minimum });
            line(dc, point.x, rect.top, point.x, rect.bottom, color);
            if (minimum..=maximum).contains(&y) {
                line(dc, point.x - 4, point.y, point.x + 5, point.y, color);
            }
        }
        marker_values.push(format!("{label} ({:.5e}, {:.5e})", x_unit.display(marker.x), marker.y));
    }
    if marker_values.len() == 2 {
        if let Some([dx, dy]) = crate::plot_interactions::marker_delta(&view.markers) {
            marker_values.push(format!("ΔX {:.5e}, ΔY {dy:.5e}", x_unit.display(dx)));
        } else {
            marker_values.push("不同曲线".into());
        }
    }
    if !marker_values.is_empty() {
        let mut label = RECT { left: rect.left + 8, top: 0, right: rect.right - 8, bottom: 0 };
        let words = wide(&marker_values.join("\r\n"));
        DrawTextW(dc, words.as_ptr(), -1, &mut label, DT_CALCRECT | DT_NOPREFIX);
        let width = label.right - label.left;
        let height = label.bottom - label.top;
        label.top = (rect.bottom - height - 6).max(rect.top + 4);
        label.bottom = label.top + height;
        label.right = (label.left + width).min(rect.right - 4);
        let backing = RECT { left: label.left - 3, top: label.top - 2,
            right: label.right + 3, bottom: label.bottom + 2 };
        fill(dc, &backing, background);
        SetTextColor(dc, ink);
        DrawTextW(dc, words.as_ptr(), -1, &mut label, DT_NOPREFIX);
    }
    if let Some((start,end)) = drag {
        let pen=CreatePen(PS_DOT,1,rgb(198,60,111));let old=SelectObject(dc,pen);
        let brush=SelectObject(dc,GetStockObject(NULL_BRUSH));
        Rectangle(dc,start[0].min(end[0]),start[1].min(end[1]),start[0].max(end[0]),start[1].max(end[1]));
        SelectObject(dc,brush);SelectObject(dc,old);DeleteObject(pen);
    }
    RestoreDC(dc,clip);
    bounds
}
unsafe fn paint(app:&mut App){
    let started=Instant::now();let mut ps=std::mem::zeroed();let target=BeginPaint(app.hwnd,&mut ps);
    let mut physical:RECT=std::mem::zeroed();GetClientRect(app.hwnd,&mut physical);
    if physical.right<=0||physical.bottom<=0{EndPaint(app.hwnd,&ps);return;}
    if app.back_dc==0{app.back_dc=CreateCompatibleDC(target);}
    if app.back_dc==0{EndPaint(app.hwnd,&ps);return;}
    let dc=app.back_dc;
    if app.back_size!=(physical.right,physical.bottom){
        let bitmap=CreateCompatibleBitmap(target,physical.right,physical.bottom);
        if bitmap==0{EndPaint(app.hwnd,&ps);return;}
        let old=SelectObject(dc,bitmap);if app.original==0{app.original=old;}
        if app.bitmap!=0{DeleteObject(app.bitmap);}app.bitmap=bitmap;app.back_size=(physical.right,physical.bottom);
    }
    SetMapMode(dc,MM_ANISOTROPIC);SetWindowExtEx(dc,96,96,std::ptr::null_mut());SetViewportExtEx(dc,app.dpi,app.dpi,std::ptr::null_mut());
    let rect=RECT{left:0,top:0,right:physical.right*96/app.dpi,bottom:physical.bottom*96/app.dpi};
    SetBkMode(dc,TRANSPARENT as i32);let old_font=SelectObject(dc,app.plot_font);
    fill(dc,&rect,app.background());
    SelectObject(dc,app.heading_font);
    text(dc,18,20,if app.options.product==Product::Test{"PythonVNA Test"}else{"VIanalysis"},app.ink());
    SelectObject(dc,app.plot_font);
    line(dc,0,63,rect.right,63,if app.dark{rgb(65,70,78)}else{rgb(219,225,231)});
    line(dc,264,64,264,rect.bottom-34,if app.dark{rgb(65,70,78)}else{rgb(219,225,231)});
    let [top, bottom] = plot_rectangles(rect.right, rect.bottom, app.plot_top, app.single_plot)
        .map(|[left, top, right, bottom]| RECT { left, top, right, bottom });
    plot(app,dc,top,app.top,0);
    if !app.single_plot { plot(app,dc,bottom,app.bottom,1); }
    let footer=rect.bottom-28;
    fill(dc,&RECT{left:0,top:footer-6,right:rect.right,bottom:rect.bottom},app.background());
    line(dc,0,footer-6,rect.right,footer-6,if app.dark{rgb(65,70,78)}else{rgb(219,225,231)});
    let status=app.snapshot.status.chars().take(if rect.right<1200{24}else{48}).collect::<String>();
    let summary=if app.options.product==Product::Analysis{
        if let Some(imported)=app.snapshot.imported.as_ref().filter(|v|v.dataset.is_none()){
            format!("{status}    {} 条曲线    绘制 {:.2} ms",imported.curves.len(),app.paint_ms)
        }else{format!("{status}    {:.0} Hz    数据 {} 点",app.snapshot.session.acquisition.sample_rate,app.snapshot.samples)}
    }else{format!("{status}    {:.0} Hz    平均 {} / {}    数据 {} 点    DSP {:.2} ms",
        app.snapshot.session.acquisition.sample_rate,app.snapshot.average_count,app.snapshot.session.acquisition.averaging.count,
        app.snapshot.samples,app.snapshot.dsp_ms)};
    text(dc,16,footer,&summary,app.muted());
    SetMapMode(dc,MM_TEXT);BitBlt(target,0,0,physical.right,physical.bottom,dc,0,0,SRCCOPY);
    if let Some((slot,path))=app.image_export.take(){
        let source=if slot==0{top}else{bottom};
        let source=RECT{left:app.scale(source.left-74).max(0),top:app.scale(source.top-50).max(0),
            right:app.scale(source.right+8).min(physical.right),bottom:app.scale(source.bottom+28).min(physical.bottom)};
        if let Err(error)=crate::image_export::save_region(dc,source,&path){show_error(app.hwnd,&error.to_string());}
    }
    SelectObject(dc,old_font);EndPaint(app.hwnd,&ps);app.paints+=1;app.paint_ms=started.elapsed().as_secs_f64()*1000.0;
    if app.ready_ms.is_none(){
        app.ready_ms=Some(app.entered.elapsed().as_secs_f64()*1000.0);app.report();
        let product=if app.options.product==Product::Test{"PythonVNATest"}else{"VIanalysis"};
        SetWindowTextW(app.hwnd,wide(&format!("{product} · Rust 预览 {} · 基线 {}",
            vna_core::NATIVE_VERSION,vna_core::BASELINE_VERSION)).as_ptr());
    }
}
