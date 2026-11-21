use crate::{controls::{self,wide},runtime::{Client,Request}};
use std::{cell::{Cell,RefCell},ffi::c_void,path::PathBuf};
use vna_core::{Error,Result};
use vna_formats::external_import::{FrfEncoding,Kind,Options};
use vna_formats::sdm::{self, Sampling};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

const KIND:usize=10;
const SHEET:usize=11;
const AXIS:usize=12;
const VALUES:usize=13;
const RATE:usize=14;
const UNIT:usize=15;
const ENCODING:usize=16;
const PHASE:usize=17;
const STATUS:usize=18;
const ALL:usize=19;
const NONE:usize=20;
const SDM_FREQUENCY:usize=21;
const SDM_UPDATE:usize=22;
const SDM_AUTO:usize=23;
const SDM_LABEL:usize=24;
const SDM_EFFECTIVE:usize=25;
const APPLY:usize=1;
const CLOSE:usize=2;
const KINDS:[Kind;6]=[Kind::Auto,Kind::Time,Kind::Psd,Kind::Frf,Kind::Xy,Kind::Log];
struct State{
    hwnd:HWND,font:HFONT,dpi:i32,client:Client,path:PathBuf,last_table:usize,waiting:bool,
    closing:bool,last_error:Option<String>,result:Option<Options>,
    valid:bool,
    current_sdm:Option<std::sync::Arc<vna_formats::external_import::Imported>>,
}
struct Context{state:RefCell<State>,closed:Cell<bool>}
impl State{
    unsafe fn control(&self,id:usize)->HWND{GetDlgItem(self.hwnd,id as i32)}
    unsafe fn add(&self,class:&str,text:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND{
        controls::add(self.hwnd,self.font,self.dpi,class,text,id,style,x,y,w,h)
    }
    unsafe fn axis_column(&self)->Option<usize>{
        match SendMessageW(self.control(AXIS),CB_GETCURSEL,0,0){
            0=>self.client.snapshot().import_preview.as_ref().and_then(|table|vna_formats::external_import::inferred_axis(table)),
            1=>None,index if index>=2=>Some(index as usize-2),_=>None,
        }
    }
    unsafe fn select_values(&self,all:bool){
        SendMessageW(self.control(VALUES),LB_SETSEL,usize::from(all),-1);
        if let Some(axis)=self.axis_column(){SendMessageW(self.control(VALUES),LB_SETSEL,0,axis as isize);}
    }
    unsafe fn inspect(&mut self,sheet:Option<String>){
        self.waiting=true;self.valid=false;self.client.request(Request::InspectImport{path:self.path.clone(),sheet});
    }
    unsafe fn set_sampling(&self, sampling: Sampling) {
        SetWindowTextW(self.control(SDM_FREQUENCY), wide(&sampling.sample_frequency_hz.to_string()).as_ptr());
        SetWindowTextW(self.control(SDM_UPDATE), wide(&sampling.update_rate.to_string()).as_ptr());
    }
    unsafe fn sampling(&self) -> Result<Sampling> {
        let sample_frequency_hz = controls::content(self.control(SDM_FREQUENCY)).trim().parse()
            .map_err(|_| Error::Invalid("SDM 采样频率格式错误".into()))?;
        let update_rate = controls::content(self.control(SDM_UPDATE)).trim().parse()
            .map_err(|_| Error::Invalid("SDM 更新倍率须为正整数".into()))?;
        let sampling = Sampling { sample_frequency_hz, update_rate };
        sampling.effective_rate()?;
        Ok(sampling)
    }
    unsafe fn refresh(&mut self){
        let snapshot=self.client.snapshot();
        let table = self.current_sdm.as_ref().map(|imported| &imported.table).or_else(|| {
            (snapshot.import_preview_source.as_ref() == Some(&self.path))
                .then(|| snapshot.import_preview.as_deref()).flatten()
        });
        let identity = table.map_or(0, |table| table as *const _ as usize);
        if identity != self.last_table && table.is_some() {
            self.last_table=identity;self.waiting=false;self.valid=true;
            if let Some(table)=table{
                let sheet=if self.current_sdm.is_some() || snapshot.import_sheets.is_empty(){vec!["默认".into()]}else{snapshot.import_sheets.clone()};
                controls::combo_items(self.control(SHEET),&sheet,sheet.iter().position(|name|*name==table.name).unwrap_or(0));
                let mut axes=vec!["自动识别".into(),"无横轴，使用采样率".into()];axes.extend(table.headers.clone());
                controls::combo_items(self.control(AXIS),&axes,0);
                SendMessageW(self.control(VALUES),LB_RESETCONTENT,0,0);
                for header in &table.headers{SendMessageW(self.control(VALUES),LB_ADDSTRING,0,wide(header).as_ptr()as isize);}
                self.select_values(true);
                if let Some(rate)=table.metadata.get("sample_rate"){SetWindowTextW(self.control(RATE),wide(rate).as_ptr());}
                if let Some(automatic) = sdm::automatic_sampling(table) {
                    let current = snapshot.imported.as_ref()
                        .filter(|imported| std::path::Path::new(&imported.source) == self.path)
                        .and_then(|imported| imported.table.metadata.get("sdm_sampling"))
                        .or_else(|| table.metadata.get("sdm_sampling"))
                        .and_then(|encoded| serde_json::from_str(encoded).ok())
                        .unwrap_or(automatic);
                    self.set_sampling(current);
                }
            }
        }
        let active=snapshot.busy||self.waiting;
        let sdm = table.and_then(sdm::automatic_sampling).is_some();
        for id in [KIND,AXIS,VALUES,RATE,UNIT,ENCODING,PHASE,ALL,NONE,APPLY]{EnableWindow(self.control(id),i32::from(!active));}
        let selected=SendMessageW(self.control(KIND),CB_GETCURSEL,0,0);
        let automatic_frf=selected==0&&snapshot.import_preview.as_ref().map_or(false,|v|v.metadata.get("plot_kind").map(String::as_str)==Some("transfer"));
        let frf=selected==3||automatic_frf;
        EnableWindow(self.control(ENCODING),i32::from(!active&&frf));
        EnableWindow(self.control(PHASE),i32::from(!active&&frf));
        EnableWindow(self.control(RATE),i32::from(!active&&(selected==0||selected==1)));
        EnableWindow(self.control(APPLY),i32::from(!active&&self.valid));
        EnableWindow(self.control(SHEET),i32::from(!active&&self.current_sdm.is_none()&&!snapshot.import_sheets.is_empty()));
        EnableWindow(self.control(UNIT),i32::from(!active&&self.current_sdm.is_none()));
        if snapshot.import_preview.as_ref().map_or(false,|v|v.metadata.get("import_kind").map(String::as_str)==Some("hac_transfer")){
            for id in [KIND,AXIS,VALUES,RATE,ENCODING,PHASE,ALL,NONE]{EnableWindow(self.control(id),0);}
        }
        for id in [SDM_FREQUENCY, SDM_UPDATE, SDM_AUTO, SDM_LABEL, SDM_EFFECTIVE] {
            ShowWindow(self.control(id), if sdm { SW_SHOW } else { SW_HIDE });
            EnableWindow(self.control(id), i32::from(sdm && !active));
        }
        if sdm {
            for id in [KIND, AXIS, VALUES, RATE, ENCODING, PHASE, ALL, NONE] {
                EnableWindow(self.control(id), 0);
            }
            let text = self.sampling().and_then(Sampling::effective_rate).map_or_else(
                |_| "有效采样率：输入无效".into(), |rate| format!("有效采样率：{rate:.6} Hz"));
            SetWindowTextW(self.control(SDM_EFFECTIVE), wide(&text).as_ptr());
        }
        SetWindowTextW(self.control(STATUS),wide(&snapshot.status).as_ptr());
        if snapshot.error!=self.last_error{
            self.last_error=snapshot.error.clone();
            if let Some(error)=&self.last_error{
                self.waiting=false;MessageBoxW(self.hwnd,wide(error).as_ptr(),wide("表格导入").as_ptr(),MB_OK|MB_ICONERROR);
            }
        }
        if self.closing&&!snapshot.busy{KillTimer(self.hwnd,1);DestroyWindow(self.hwnd);}
    }
    unsafe fn read(&self)->Result<Options>{
        let snapshot=self.client.snapshot();
        if self.current_sdm.is_some() {
            return Ok(Options { sdm_sampling: Some(self.sampling()?), ..Default::default() });
        }
        if self.waiting||!self.valid||snapshot.busy||snapshot.import_preview_source.as_ref()!=Some(&self.path){return Err(Error::Invalid("请等待表格读取完成".into()));}
        let table=snapshot.import_preview.as_ref().ok_or_else(||Error::Invalid("尚无可导入表格".into()))?;
        if table.metadata.get("import_kind").map(String::as_str)==Some("hac_transfer"){
            return Ok(Options{unit:controls::content(self.control(UNIT)).trim().into(),..Default::default()});
        }
        if sdm::automatic_sampling(table).is_some() {
            return Ok(Options {
                sdm_sampling: Some(self.sampling()?),
                sheet: (!snapshot.import_sheets.is_empty()).then(|| table.name.clone()),
                unit: controls::content(self.control(UNIT)).trim().into(),
                ..Default::default()
            });
        }
        let kind=KINDS[SendMessageW(self.control(KIND),CB_GETCURSEL,0,0).clamp(0,5)as usize];
        let axis=SendMessageW(self.control(AXIS),CB_GETCURSEL,0,0);
        let columns=(0..table.headers.len()).filter(|i|SendMessageW(self.control(VALUES),LB_GETSEL,*i,0)>0)
            .filter(|i|Some(*i)!=self.axis_column()).collect::<Vec<_>>();
        if columns.is_empty(){return Err(Error::Invalid("请选择至少一列数据".into()));}
        let rate:f64=controls::content(self.control(RATE)).trim().parse().map_err(|_|Error::Invalid("采样率格式错误".into()))?;
        if !rate.is_finite()||rate<=0.{return Err(Error::Invalid("采样率须为正数".into()));}
        let encoding=match SendMessageW(self.control(ENCODING),CB_GETCURSEL,0,0){
            1=>FrfEncoding::MagnitudePhase,2=>FrfEncoding::DecibelsPhase,3=>FrfEncoding::MagnitudeOnlyDb,_=>FrfEncoding::RealImag};
        Ok(Options{kind,sample_rate:rate,sheet:if snapshot.import_sheets.is_empty(){None}else{Some(table.name.clone())},
            axis_column:if axis>=2{Some(axis as usize-2)}else{None},infer_axis:axis==0,value_columns:columns,
            unit:controls::content(self.control(UNIT)).trim().into(),frf_encoding:encoding,
            phase_degrees:SendMessageW(self.control(PHASE),CB_GETCURSEL,0,0)==0,sdm_sampling:None,host_analysis:false})
    }
    unsafe fn build(&mut self){
        self.add("STATIC",&self.path.file_name().unwrap_or_default().to_string_lossy(),0,0,16,14,700,24);
        for (name,id,x,w) in [("数据类型",KIND,16,220),("工作表",SHEET,252,220),("采样率 / Hz",RATE,488,220)]{
            self.add("STATIC",name,0,0,x,54,w,24);
            if id==RATE{self.add("EDIT","1000",id,WS_TABSTOP|ES_AUTOHSCROLL as u32,x,80,w,28);}
            else{self.add("COMBOBOX","",id,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,x,80,w,230);}
        }
        controls::combo_items(self.control(KIND),&["自动","时域","PSD 功率密度","复数 FRF","XY 曲线","日志"].map(String::from),0);
        self.add("STATIC","横轴列",0,0,16,122,330,24);
        self.add("COMBOBOX","",AXIS,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,16,148,330,260);
        self.add("STATIC","响应单位",0,0,378,122,330,24);
        self.add("EDIT","",UNIT,WS_TABSTOP|ES_AUTOHSCROLL as u32,378,148,330,28);
        self.add("STATIC","数据列",0,0,16,190,330,24);
        self.add("LISTBOX","",VALUES,WS_TABSTOP|WS_VSCROLL|WS_BORDER|LBS_EXTENDEDSEL as u32|LBS_NOINTEGRALHEIGHT as u32,16,216,330,192);
        self.add("BUTTON","全选",ALL,WS_TABSTOP|BS_PUSHBUTTON as u32,16,418,100,28);
        self.add("BUTTON","清空",NONE,WS_TABSTOP|BS_PUSHBUTTON as u32,128,418,100,28);
        self.add("STATIC","FRF 数据格式",0,0,378,190,330,24);
        self.add("COMBOBOX","",ENCODING,WS_TABSTOP|CBS_DROPDOWNLIST as u32,378,216,330,220);
        controls::combo_items(self.control(ENCODING),&["实部 / 虚部","线性幅值 / 相位","dB 幅值 / 相位","仅 dB 幅值（无实测相位）"].map(String::from),0);
        self.add("STATIC","相位单位",0,0,378,266,330,24);
        self.add("COMBOBOX","",PHASE,WS_TABSTOP|CBS_DROPDOWNLIST as u32,378,292,330,160);
        controls::combo_items(self.control(PHASE),&["度","弧度"].map(String::from),0);
        self.add("STATIC","SDM 采样频率 (Hz) ÷ 更新倍率",SDM_LABEL,0,378,332,330,24);
        self.add("EDIT","",SDM_FREQUENCY,WS_TABSTOP|ES_AUTOHSCROLL as u32,378,356,120,24);
        self.add("EDIT","",SDM_UPDATE,WS_TABSTOP|ES_NUMBER as u32,506,356,85,24);
        self.add("BUTTON","恢复自动",SDM_AUTO,WS_TABSTOP|BS_PUSHBUTTON as u32,604,356,104,26);
        self.add("STATIC","",SDM_EFFECTIVE,0,378,388,330,24);
        self.add("BUTTON","导入",APPLY,WS_TABSTOP|BS_DEFPUSHBUTTON as u32,488,418,104,30);
        self.add("BUTTON","取消",CLOSE,WS_TABSTOP|BS_PUSHBUTTON as u32,604,418,104,30);
        self.add("STATIC","",STATUS,0,16,464,692,30);
        if self.current_sdm.is_none() { self.inspect(None); }
        SetTimer(self.hwnd,1,80,None);self.refresh();
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE{SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);return DefWindowProcW(hwnd,message,wp,lp);}
    if message==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message{
        WM_CREATE=>{state.hwnd=hwnd;state.build();0}
        WM_TIMER=>{state.refresh();0}
        WM_COMMAND=>{match wp&0xffff{
            APPLY=>match state.read(){Ok(options)=>{state.result=Some(options);DestroyWindow(hwnd);}
                Err(error)=>{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("表格导入").as_ptr(),MB_OK|MB_ICONERROR);}},
            ALL|NONE=>state.select_values(wp&0xffff==ALL),
            AXIS if wp>>16==CBN_SELCHANGE as usize=>{if let Some(column)=state.axis_column(){SendMessageW(state.control(VALUES),LB_SETSEL,0,column as isize);}},
            SDM_AUTO => {
                let snapshot = state.client.snapshot();
                let table = state.current_sdm.as_ref().map(|imported| &imported.table).or(snapshot.import_preview.as_deref());
                if let Some(sampling) = table.and_then(sdm::automatic_sampling) {
                    state.set_sampling(sampling);
                }
            }
            SHEET if wp>>16==CBN_SELCHANGE as usize=>{
                let snapshot=state.client.snapshot();
                let index=SendMessageW(state.control(SHEET),CB_GETCURSEL,0,0).max(0)as usize;
                state.inspect(snapshot.import_sheets.get(index).cloned());
            }
            CLOSE=>{state.closing=true;if state.client.snapshot().busy{state.client.request(Request::Stop);}state.refresh();}
            _=>{}
        }0}
        WM_CLOSE=>{state.closing=true;if state.client.snapshot().busy{state.client.request(Request::Stop);}state.refresh();0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,client:Client,path:PathBuf,
    current_sdm:Option<std::sync::Arc<vna_formats::external_import::Imported>>)->Result<Option<Options>>{
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeImportSettings");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let snapshot=client.snapshot();
    let last_table=if current_sdm.is_some(){0}else{snapshot.import_preview.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize)};
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,client,path,last_table,waiting:true,closing:false,
        last_error:snapshot.error,valid:false,result:None,current_sdm}),closed:Cell::new(false)});
    let width=744*dpi/96;let height=540*dpi/96;let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("表格与频率数据导入").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU,((bounds.left+bounds.right-width)/2).max(0),((bounds.top+bounds.bottom-height)/2).max(0),
        width,height,owner,0,instance,context.as_ref()as *const Context as *const c_void);
    if hwnd==0{return Err(std::io::Error::last_os_error().into());}
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
    let mut message=std::mem::zeroed();
    while !context.closed.get(){
        let status=GetMessageW(&mut message,0,0,0);
        if status<=0{DestroyWindow(hwnd);EnableWindow(owner,1);
            if status==0{PostQuitMessage(message.wParam as i32);}else{return Err(std::io::Error::last_os_error().into());}break;}
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner,1);SetForegroundWindow(owner);let result=context.state.borrow_mut().result.take();Ok(result)
}
