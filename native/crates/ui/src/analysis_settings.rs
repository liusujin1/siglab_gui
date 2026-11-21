use std::{cell::{Cell, RefCell}, ffi::c_void};
use vna_core::{
    analysis::{AnalysisOptions, Calibration, SpectralMethod, SpectralWindow},
    ground::Quantity, Error, Result,
};
use windows_sys::Win32::{
    Foundation::*, Graphics::Gdi::{HFONT, COLOR_BTNFACE, UpdateWindow}, System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*, Input::KeyboardAndMouse::EnableWindow, WindowsAndMessaging::*},
};

const START: usize = 10;
const END: usize = 11;
const METHOD: usize = 12;
const WINDOW: usize = 13;
const BLOCK: usize = 14;
const OVERLAP: usize = 15;
const REFERENCE: usize = 16;
const QUANTITY: usize = 17;
const HP: usize = 18;
const HP_FREQ: usize = 19;
const LP: usize = 20;
const LP_FREQ: usize = 21;
const ORDER: usize = 22;
const DETREND: usize = 23;
const TRIM: usize = 24;
const INTEGRATION_HP: usize = 25;
const CORRELATIONS: usize = 26;
const FACTORS: usize = 27;
const UNITS: usize = 28;
const SUFFIX: usize = 29;
const SUFFIX_FIRST: usize = 30;
const IDE_TARGETS: usize = 34;
const IDE_BATCH: usize = 35;
const RESET: usize = 3;

fn wide(value: &str) -> Vec<u16> { value.encode_utf16().chain(Some(0)).collect() }
pub enum Selection {
    Analyze(AnalysisOptions),
    Batch { ids: Vec<u64>, factors: [Option<f64>; 4] },
}

struct State {
    options: AnalysisOptions,
    defaults: AnalysisOptions,
    result: Option<Selection>,
    rate: f64,
    samples: usize,
    channels: Vec<String>,
    units: Vec<String>,
    ide_trace: bool,
    targets: Vec<(u64, String)>,
    active_id: Option<u64>,
    font: HFONT,
    dpi: i32,
    hwnd: HWND,
}
struct Context { state: RefCell<State>, closed: Cell<bool> }
impl State {
    fn scale(&self, value: i32) -> i32 { value * self.dpi / 96 }
    unsafe fn control(&self, id: usize) -> HWND { GetDlgItem(self.hwnd, id as i32) }
    unsafe fn content(&self, id: usize) -> String {
        let control = self.control(id);
        let mut buffer = vec![0u16; GetWindowTextLengthW(control).max(0) as usize + 1];
        let count = GetWindowTextW(control, buffer.as_mut_ptr(), buffer.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buffer[..count])
    }
    unsafe fn add(&self, class: &str, value: &str, id: usize, style: u32, x: i32, y: i32, w: i32, h: i32) -> HWND {
        let control = CreateWindowExW(if class == "EDIT" { WS_EX_CLIENTEDGE } else { 0 },
            wide(class).as_ptr(), wide(value).as_ptr(), WS_CHILD | WS_VISIBLE | style,
            self.scale(x), self.scale(y), self.scale(w), self.scale(h), self.hwnd,
            id as HMENU, GetModuleHandleW(std::ptr::null()), std::ptr::null());
        SendMessageW(control, WM_SETFONT, self.font as usize, 1);
        control
    }
    unsafe fn entry(&self, label: &str, id: usize, x: i32, y: i32) {
        self.add("STATIC", label, 0, 0, x, y + 5, 128, 24);
        self.add("EDIT", "", id, WS_TABSTOP | ES_AUTOHSCROLL as u32, x + 128, y, 164, 28);
    }
    unsafe fn combo(&self, label: &str, id: usize, x: i32, y: i32, items: &[String]) {
        self.add("STATIC", label, 0, 0, x, y + 5, 128, 24);
        let control = self.add("COMBOBOX", "", id, WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            x + 128, y, 164, 240);
        for item in items { SendMessageW(control, CB_ADDSTRING, 0, wide(item).as_ptr() as isize); }
    }
    unsafe fn checkbox(&self, label: &str, id: usize, x: i32, y: i32, width: i32) {
        self.add("BUTTON", label, id, WS_TABSTOP | BS_AUTOCHECKBOX as u32, x, y, width, 28);
    }
    unsafe fn set(&self) {
        let config = &self.options;
        for (id, value) in [
            (START, (config.sample_start as f64 / self.rate).to_string()),
            (END, config.sample_end.map(|v| (v as f64 / self.rate).to_string()).unwrap_or_default()),
            (BLOCK, config.block_size.to_string()), (OVERLAP, config.overlap_percent.to_string()),
            (HP_FREQ, config.filter.highpass_hz.to_string()), (LP_FREQ, config.filter.lowpass_hz.to_string()),
            (ORDER, config.filter.order.to_string()),
            (INTEGRATION_HP, config.integration_highpass_hz.map(|v| v.to_string()).unwrap_or_default()),
            (FACTORS, (0..self.channels.len()).map(|i| config.calibrations.get(i).map_or(1.0, |v|v.factor).to_string()).collect::<Vec<_>>().join(", ")),
            (UNITS, (0..self.channels.len()).map(|i| config.calibrations.get(i).map(|v|v.unit.clone())
                .or_else(||self.units.get(i).cloned()).unwrap_or_else(||"V".into())).collect::<Vec<_>>().join(", ")),
        ] { SetWindowTextW(self.control(id), wide(&value).as_ptr()); }
        for (id, value) in [
            (METHOD, match config.method { SpectralMethod::Welch => 0, SpectralMethod::Periodogram => 1,
                SpectralMethod::MatlabTfestimate => 2, SpectralMethod::Workbench => 3 }),
            (WINDOW, match config.window { SpectralWindow::HannPeriodic => 0, SpectralWindow::HannSymmetric => 1, SpectralWindow::Boxcar => 2 }),
            (REFERENCE, config.reference_channel),
            (QUANTITY, match config.quantity { Quantity::Original=>0,Quantity::Acceleration => 1, Quantity::Velocity => 2, Quantity::Displacement => 3, Quantity::Force => 4 }),
        ] { SendMessageW(self.control(id), CB_SETCURSEL, value, 0); }
        for (id, value) in [(HP, config.filter.highpass_enabled), (LP, config.filter.lowpass_enabled),
            (DETREND, config.filter.detrend_enabled), (TRIM, config.trim_filter_edges), (CORRELATIONS, config.correlations)] {
            SendMessageW(self.control(id), BM_SETCHECK, if value { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
        }
    }
    unsafe fn suffix_factors(&self) -> Result<[Option<f64>; 4]> {
        let mut suffix_factors = [None; 4];
        for (index, suffix) in vna_formats::external_import::IDE_SUFFIXES.iter().enumerate() {
            let input = self.content(SUFFIX_FIRST + index);
            let input = input.trim();
            if input.is_empty() || input.eq_ignore_ascii_case("mixed") { continue; }
            suffix_factors[index] = Some(input.parse::<f64>().ok().filter(|value| value.is_finite() && *value != 0.)
                .ok_or_else(|| Error::Invalid(format!("{suffix} 工程系数必须是有限且非零的数值")))?);
        }
        if suffix_factors.iter().all(Option::is_none) {
            return Err(Error::Invalid("请填写至少一个后缀工程系数".into()));
        }
        Ok(suffix_factors)
    }

    unsafe fn apply_suffix_factors(&self) -> Result<()> {
        let suffix_factors = self.suffix_factors()?;
        let factors = self.content(FACTORS).replace('，', ",");
        let mut factors: Vec<_> = factors.split(',').map(str::trim).map(str::to_owned).collect();
        if factors.len() != self.channels.len() {
            return Err(Error::Invalid("通道系数的数量必须与通道数量一致".into()));
        }
        let mut matched = false;
        for (name, factor) in self.channels.iter().zip(&mut factors) {
            if let Some(value) = vna_formats::external_import::ide_suffix(name).and_then(|index| suffix_factors[index]) {
                *factor = value.to_string();
                matched = true;
            }
        }
        if !matched { return Err(Error::Invalid("当前 IDE Trace 没有匹配所填后缀的通道".into())); }
        SetWindowTextW(self.control(FACTORS), wide(&factors.join(", ")).as_ptr());
        Ok(())
    }
    unsafe fn batch(&self) -> Result<Selection> {
        let factors = self.suffix_factors()?;
        let targets = self.control(IDE_TARGETS);
        let ids: Vec<_> = self.targets.iter().enumerate()
            .filter(|(index, _)| SendMessageW(targets, LB_GETSEL, *index, 0) > 0)
            .map(|(_, (id, _))| *id).collect();
        if ids.is_empty() {
            return Err(Error::Invalid("请至少选择一个 IDE Trace 数据集".into()));
        }
        Ok(Selection::Batch { ids, factors })
    }
    unsafe fn read(&self) -> Result<AnalysisOptions> {
        let mut result = self.options.clone();
        let number = |id, label: &str| -> Result<f64> {
            let value: f64 = self.content(id).trim().parse().map_err(|_|Error::Invalid(format!("{label}格式错误")))?;
            if !value.is_finite() { return Err(Error::Invalid(format!("{label}必须为有限数值"))); }
            Ok(value)
        };
        let start = number(START, "起始时间")?;
        let end = if self.content(END).trim().is_empty() { None } else { Some(number(END, "结束时间")?) };
        if start < 0.0 || start * self.rate >= self.samples as f64
            || end.map_or(false, |end| end <= start || end * self.rate > self.samples as f64 + 0.5) {
            return Err(Error::Invalid("时间范围必须位于当前数据内部".into()));
        }
        result.sample_start = (start * self.rate).round() as usize;
        result.sample_end = end.map(|v| (v * self.rate).round() as usize);
        let block = number(BLOCK, "分段长度")?;
        let order = number(ORDER, "滤波阶数")?;
        if block.fract() != 0.0 || !(2.0..=1_048_576.0).contains(&block) ||
            order.fract() != 0.0 || !(1.0..=12.0).contains(&order) {
            return Err(Error::Invalid("分段长度需为 2～1048576 的整数，滤波阶数需为 1～12 的整数".into()));
        }
        result.block_size = block as usize;
        result.overlap_percent = number(OVERLAP, "重叠比例")?;
        if !(0.0..100.0).contains(&result.overlap_percent) { return Err(Error::Invalid("重叠比例必须在 0～100% 之间".into())); }
        let selected = |id| SendMessageW(self.control(id), CB_GETCURSEL, 0, 0);
        result.method = match selected(METHOD) { 1 => SpectralMethod::Periodogram,
            2 => SpectralMethod::MatlabTfestimate, 3 => SpectralMethod::Workbench, _ => SpectralMethod::Welch };
        result.window = match selected(WINDOW) { 1 => SpectralWindow::HannSymmetric, 2 => SpectralWindow::Boxcar, _ => SpectralWindow::HannPeriodic };
        result.reference_channel = selected(REFERENCE).max(0) as usize;
        result.quantity = match selected(QUANTITY) { 1=>Quantity::Acceleration,2 => Quantity::Velocity, 3 => Quantity::Displacement, 4 => Quantity::Force, _ => Quantity::Original };
        let checked = |id| SendMessageW(self.control(id), BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
        result.filter.highpass_enabled = checked(HP); result.filter.lowpass_enabled = checked(LP);
        result.filter.highpass_hz = number(HP_FREQ, "高通频率")?;
        result.filter.lowpass_hz = number(LP_FREQ, "低通频率")?;
        result.filter.order = order as usize; result.filter.detrend_enabled = checked(DETREND);
        result.trim_filter_edges = checked(TRIM); result.correlations = checked(CORRELATIONS);
        result.integration_highpass_hz = if self.content(INTEGRATION_HP).trim().is_empty() { None }
            else { Some(number(INTEGRATION_HP, "积分截止频率")?) };
        if result.filter.highpass_enabled || result.filter.lowpass_enabled {
            vna_core::filter::butterworth(self.rate, result.filter.order,
                result.filter.lowpass_enabled.then_some(result.filter.lowpass_hz),
                result.filter.highpass_enabled.then_some(result.filter.highpass_hz))?;
        }
        let factors: Vec<f64> = self.content(FACTORS).replace('，', ",").split(',').map(|v| v.trim().parse::<f64>()
            .map_err(|_| Error::Invalid("通道系数格式错误".into()))).collect::<Result<_>>()?;
        let units: Vec<String> = self.content(UNITS).replace('，', ",").split(',').map(|v|v.trim().into()).collect();
        if factors.len() != self.channels.len() || units.len() != self.channels.len()
            || factors.iter().any(|v| !v.is_finite()) || units.iter().any(String::is_empty) {
            return Err(Error::Invalid("系数和单位的数量必须与通道数量一致".into()));
        }
        result.calibrations = factors.into_iter().zip(units).map(|(factor, unit)| Calibration { factor, unit }).collect();
        Ok(result)
    }
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if message == WM_NCCREATE {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd, message, wp, lp);
    }
    if message == WM_NCDESTROY { SetWindowLongPtrW(hwnd,GWLP_USERDATA,0); return DefWindowProcW(hwnd,message,wp,lp); }
    let Some(context) = (GetWindowLongPtrW(hwnd,GWLP_USERDATA) as *const Context).as_ref()
        else { return DefWindowProcW(hwnd,message,wp,lp); };
    if message == WM_DESTROY { context.closed.set(true); return 0; }
    let Ok(mut state) = context.state.try_borrow_mut() else { return DefWindowProcW(hwnd,message,wp,lp); };
    match message {
        WM_CREATE => {
            state.hwnd = hwnd;
            state.entry("起始时间 / s", START, 16, 20); state.entry("结束时间 / s", END, 342, 20);
            state.combo("谱估计", METHOD, 16, 72,
                &["Welch".into(), "周期图".into(), "Matlab tfestimate".into(), "主处理默认".into()]);
            state.combo("窗函数", WINDOW, 342, 72, &["Hann 周期".into(), "Hann 对称".into(), "矩形".into()]);
            state.entry("分段长度 / 点", BLOCK, 16, 124); state.entry("重叠 / %", OVERLAP, 342, 124);
            state.combo("参考通道", REFERENCE, 16, 176, &state.channels);
            state.combo("物理量", QUANTITY, 342, 176, &["原始物理量".into(),"加速度".into(), "速度 / um/s".into(), "位移 / um".into(), "力 / N".into()]);
            state.checkbox("高通 / Hz", HP, 16, 228, 128);
            state.add("EDIT", "", HP_FREQ, WS_TABSTOP|ES_AUTOHSCROLL as u32, 144, 228, 164, 28);
            state.checkbox("低通 / Hz", LP, 342, 228, 128);
            state.add("EDIT", "", LP_FREQ, WS_TABSTOP|ES_AUTOHSCROLL as u32, 470, 228, 164, 28);
            state.entry("滤波阶数", ORDER, 16, 280); state.checkbox("线性去趋势", DETREND, 342, 280, 260);
            state.entry("积分截止 / Hz", INTEGRATION_HP, 16, 332); state.checkbox("裁去滤波边缘", TRIM, 342, 332, 260);
            state.add("STATIC", "通道系数", 0, 0, 16, 389, 128, 24);
            state.add("EDIT", "", FACTORS, WS_TABSTOP|ES_AUTOHSCROLL as u32, 144, 384, 490, 28);
            state.add("STATIC", "通道单位", 0, 0, 16, 435, 128, 24);
            state.add("EDIT", "", UNITS, WS_TABSTOP|ES_AUTOHSCROLL as u32, 144, 430, 490, 28);
            state.checkbox("计算相关函数", CORRELATIONS, 16, 476, 260);
            for (id,label,x) in [(RESET,"默认值",342),(IDOK as usize,"计算",454),(IDCANCEL as usize,"取消",548)] {
                state.add("BUTTON",label,id,WS_TABSTOP|if id==IDOK as usize {BS_DEFPUSHBUTTON as u32}else{BS_PUSHBUTTON as u32},
                    x,476,86,30);
            }
            if state.ide_trace {
                for (index, label) in vna_formats::external_import::IDE_SUFFIXES.iter().enumerate() {
                    let x = 16 + index as i32 * 126;
                    state.add("STATIC", label, 0, 0, x, 520, 112, 24);
                    state.add("EDIT", "", SUFFIX_FIRST + index, WS_TABSTOP|ES_AUTOHSCROLL as u32, x, 544, 112, 28);
                }
                state.add("BUTTON","应用后缀系数",SUFFIX,WS_TABSTOP|BS_PUSHBUTTON as u32, 520,544,114,28);
                if state.targets.len() > 1 {
                    state.add("STATIC", "批量校准数据集", 0, 0, 16, 590, 420, 24);
                    let targets = state.add("LISTBOX", "", IDE_TARGETS,
                        WS_TABSTOP|WS_BORDER|WS_VSCROLL|(LBS_EXTENDEDSEL|LBS_NOINTEGRALHEIGHT) as u32,
                        16, 618, 488, 94);
                    for (index, (id, label)) in state.targets.iter().enumerate() {
                        SendMessageW(targets, LB_ADDSTRING, 0, wide(label).as_ptr() as isize);
                        if state.active_id == Some(*id) { SendMessageW(targets, LB_SETSEL, 1, index as isize); }
                    }
                    state.add("BUTTON", "校准选中数据集", IDE_BATCH, WS_TABSTOP|BS_PUSHBUTTON as u32, 520,618,114,28);
                }
            }
            state.set(); 0
        }
        WM_COMMAND => {
            match wp & 0xffff {
                id if id == IDOK as usize => match state.read() {
                    Ok(options) => { state.result = Some(Selection::Analyze(options)); DestroyWindow(hwnd); }
                    Err(error) => { MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("离线处理").as_ptr(),MB_OK|MB_ICONERROR); }
                },
                id if id == IDCANCEL as usize => { DestroyWindow(hwnd); }
                RESET => { state.options = state.defaults.clone(); state.set(); }
                SUFFIX => if let Err(error) = state.apply_suffix_factors() {
                    MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(),wide("IDE Trace 校准").as_ptr(),MB_OK|MB_ICONERROR);
                },
                IDE_BATCH => match state.batch() {
                    Ok(selection) => { state.result = Some(selection); DestroyWindow(hwnd); }
                    Err(error) => {
                        MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(),wide("IDE Trace 校准").as_ptr(),MB_OK|MB_ICONERROR);
                    }
                },
                _ => {}
            }
            0
        }
        WM_CLOSE => { DestroyWindow(hwnd); 0 }
        _ => DefWindowProcW(hwnd,message,wp,lp),
    }
}

pub unsafe fn show(owner: HWND, font: HFONT, dpi: i32, options: &AnalysisOptions,
    dataset: &vna_core::Dataset, snapshot: &crate::runtime::Snapshot) -> Result<Option<Selection>> {
    let instance = GetModuleHandleW(std::ptr::null());
    let class = wide("PythonVNANativeAnalysisSettings");
    let window_class = WNDCLASSW { lpfnWndProc: Some(procedure), hInstance: instance,
        hCursor: LoadCursorW(0, IDC_ARROW), hbrBackground: (COLOR_BTNFACE + 1) as _,
        lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
    if RegisterClassW(&window_class) == 0 && GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
        return Err(std::io::Error::last_os_error().into());
    }
    let ide_trace = vna_formats::external_import::is_ide_trace(dataset);
    let targets = if ide_trace {
        snapshot.datasets.iter().filter(|entry| vna_formats::external_import::is_ide_trace(&entry.dataset))
            .map(|entry| (entry.id, entry.source.to_string_lossy().into_owned())).collect::<Vec<_>>()
    } else { vec![] };
    let height = if targets.len() > 1 { 768 } else if ide_trace { 626 } else { 558 } * dpi / 96;
    let context = Box::new(Context { state: RefCell::new(State {
        options: options.clone(), defaults: AnalysisOptions::for_dataset(dataset)?, result: None,
        rate: dataset.sample_rate, samples: dataset.values.first().map_or(0, Vec::len),
        channels: dataset.channel_names.clone(), units: dataset.units.clone(),
        font, dpi, hwnd: 0, ide_trace, targets, active_id: snapshot.active_dataset }), closed: Cell::new(false) });
    let width = 676 * dpi / 96;
    let mut rectangle = std::mem::zeroed();
    GetWindowRect(owner, &mut rectangle);
    let x = ((rectangle.left + rectangle.right - width) / 2).max(0);
    let y = ((rectangle.top + rectangle.bottom - height) / 2).max(0);
    let hwnd = CreateWindowExW(WS_EX_DLGMODALFRAME | WS_EX_CONTROLPARENT, class.as_ptr(),
        wide("离线处理参数").as_ptr(), WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
        x,y,width,height,owner,0,instance,context.as_ref() as *const Context as *const c_void);
    if hwnd == 0 { return Err(std::io::Error::last_os_error().into()); }
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner,0); ShowWindow(hwnd,SW_SHOW); UpdateWindow(hwnd);
    let mut message = std::mem::zeroed();
    while !context.closed.get() {
        let status = GetMessageW(&mut message,0,0,0);
        if status <= 0 {
            DestroyWindow(hwnd); EnableWindow(owner,1);
            if status == 0 { PostQuitMessage(message.wParam as i32); }
            else { return Err(std::io::Error::last_os_error().into()); }
            break;
        }
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner,1); SetForegroundWindow(owner);
    let result = context.state.borrow_mut().result.take();
    Ok(result)
}
