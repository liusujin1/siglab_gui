use crate::controls::{self,wide};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::{modal::candidates::{Method,Settings},Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

struct State {hwnd:HWND,font:HFONT,dpi:i32,settings:Settings,result:Option<Settings>}
struct Context {state:RefCell<State>,closed:Cell<bool>}
impl State {
    unsafe fn read(&self)->Result<Settings>{
        let read=|id|->Result<f64>{controls::content(GetDlgItem(self.hwnd,id)).trim().parse()
            .map_err(|_|Error::Invalid("候选参数格式错误".into()))};
        let integer=|id|->Result<usize>{controls::content(GetDlgItem(self.hwnd,id)).trim().parse()
            .map_err(|_|Error::Invalid("数量和阶次必须为非负整数".into()))};
        let mut value=self.settings.clone();
        value.method=match SendMessageW(GetDlgItem(self.hwnd,10),CB_GETCURSEL,0,0){
            1=>Method::Prominence,2=>Method::Segmented,3=>Method::Consensus,_=>Method::Cmif};
        value.prominence_db=read(11)?;value.minimum_spacing_hz=read(12)?;value.relative_spacing=read(13)?/100.;
        value.maximum_candidates=integer(14)?;value.band_width_hz=read(15)?;value.band_overlap=read(16)?/100.;
        value.maximum_order=integer(17)?;value.stable_orders=integer(18)?;
        value.frequency_tolerance=read(19)?/100.;value.damping_tolerance=read(20)?/100.;
        value.validate()?;Ok(value)
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE{SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd,message,wp,lp);}
    if message==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()
        else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message {
        WM_CREATE=>{
            state.hwnd=hwnd;
            controls::add(hwnd,state.font,state.dpi,"STATIC","搜索方法",0,0,16,16,290,24);
            let combo=controls::add(hwnd,state.font,state.dpi,"COMBOBOX","",10,WS_TABSTOP|CBS_DROPDOWNLIST as u32,16,42,612,190);
            controls::combo_items(combo,&["CMIF","突出度","分频段极点","共识：谱峰与稳定极点"].map(String::from),
                match state.settings.method{Method::Cmif=>0,Method::Prominence=>1,Method::Segmented=>2,Method::Consensus=>3});
            let fields=[
                ("突出度 / dB",state.settings.prominence_db),("最小间距 / Hz",state.settings.minimum_spacing_hz),
                ("相对间距 / %",state.settings.relative_spacing*100.),("最大候选数",state.settings.maximum_candidates as f64),
                ("频段宽度 / Hz（0 自动）",state.settings.band_width_hz),("频段重叠 / %",state.settings.band_overlap*100.),
                ("最大阶次",state.settings.maximum_order as f64),("连续稳定阶次",state.settings.stable_orders as f64),
                ("频率容差 / %",state.settings.frequency_tolerance*100.),("阻尼容差 / %",state.settings.damping_tolerance*100.),
            ];
            for (i,(label,value)) in fields.iter().enumerate(){
                let x=16+(i%2)as i32*322;let y=82+(i/2)as i32*62;
                controls::add(hwnd,state.font,state.dpi,"STATIC",label,0,0,x,y,290,24);
                controls::add(hwnd,state.font,state.dpi,"EDIT",&value.to_string(),11+i,WS_TABSTOP|ES_AUTOHSCROLL as u32,x,y+26,290,28);
            }
            controls::add(hwnd,state.font,state.dpi,"BUTTON","应用",1,WS_TABSTOP|BS_DEFPUSHBUTTON as u32,416,402,100,30);
            controls::add(hwnd,state.font,state.dpi,"BUTTON","取消",2,WS_TABSTOP|BS_PUSHBUTTON as u32,528,402,100,30);0
        }
        WM_COMMAND=>{match wp&0xffff{
            1=>match state.read(){Ok(value)=>{state.result=Some(value);DestroyWindow(hwnd);}
                Err(error)=>{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("候选搜索参数").as_ptr(),MB_OK|MB_ICONERROR);}},
            2=>{DestroyWindow(hwnd);}_=>{}
        }0}
        WM_CLOSE=>{DestroyWindow(hwnd);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,settings:&Settings)->Result<Option<Settings>>{
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeCandidateSettings");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,settings:settings.clone(),result:None}),closed:Cell::new(false)});
    let width=662*dpi/96;let height=480*dpi/96;let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("模态候选搜索参数").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU,((bounds.left+bounds.right-width)/2).max(0),
        ((bounds.top+bounds.bottom-height)/2).max(0),width,height,owner,0,instance,context.as_ref()as *const Context as *const c_void);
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
