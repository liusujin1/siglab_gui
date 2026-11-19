use crate::controls::{self,wide};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::{modal::Settings,Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

struct State {hwnd:HWND,font:HFONT,dpi:i32,settings:Settings,result:Option<Settings>}
struct Context {state:RefCell<State>,closed:Cell<bool>}
impl State {
    unsafe fn read(&self)->Result<Settings> {
        let read=|id|->Result<f64>{
            let value:f64=controls::content(GetDlgItem(self.hwnd,id)).trim().parse()
                .map_err(|_|Error::Invalid("稳定性参数格式错误".into()))?;
            if !value.is_finite(){return Err(Error::Invalid("稳定性参数必须为有限数值".into()));}Ok(value)
        };
        let mut settings=self.settings.clone();
        settings.frequency_tolerance=read(10)?/100.;
        settings.damping_tolerance=read(11)?/100.;
        settings.mac_tolerance=read(12)?;
        let orders=read(13)?;
        if orders.fract()!=0.||!(3.0..=40.0).contains(&orders){return Err(Error::Invalid("连续稳定阶次需为 3 到 40 的整数".into()));}
        settings.stable_orders=orders as usize;
        settings.maximum_fit_error=read(14)?/100.;
        settings.maximum_complexity=read(15)?/100.;
        settings.validate()?;Ok(settings)
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    if message==WM_NCCREATE {
        SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd,message,wp,lp);
    }
    if message==WM_NCDESTROY {SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()
        else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message {
        WM_CREATE=>{
            state.hwnd=hwnd;
            let fields=[
                ("频率容差 / %",state.settings.frequency_tolerance*100.),
                ("阻尼相对容差 / %",state.settings.damping_tolerance*100.),
                ("振型 MAC 下限",state.settings.mac_tolerance),
                ("连续稳定阶次",state.settings.stable_orders as f64),
                ("最大拟合误差 / %",state.settings.maximum_fit_error*100.),
                ("最大复模态程度 / %",state.settings.maximum_complexity*100.),
            ];
            for (i,(name,value)) in fields.iter().enumerate() {
                let x=16+(i%2)as i32*322;let y=20+(i/2)as i32*64;
                controls::add(hwnd,state.font,state.dpi,"STATIC",name,0,0,x,y,290,24);
                controls::add(hwnd,state.font,state.dpi,"EDIT",&value.to_string(),10+i,WS_TABSTOP|ES_AUTOHSCROLL as u32,x,y+26,290,28);
            }
            controls::add(hwnd,state.font,state.dpi,"BUTTON","应用",1,WS_TABSTOP|BS_DEFPUSHBUTTON as u32,416,224,100,30);
            controls::add(hwnd,state.font,state.dpi,"BUTTON","取消",2,WS_TABSTOP|BS_PUSHBUTTON as u32,528,224,100,30);0
        }
        WM_COMMAND=>{
            match wp&0xffff {
                1=>match state.read(){Ok(settings)=>{state.result=Some(settings);DestroyWindow(hwnd);}
                    Err(error)=>{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("稳定性与质量校核").as_ptr(),MB_OK|MB_ICONERROR);}},
                2=>{DestroyWindow(hwnd);}
                _=>{}
            }0
        }
        WM_CLOSE=>{DestroyWindow(hwnd);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,settings:&Settings)->Result<Option<Settings>> {
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeModalSettings");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,settings:settings.clone(),result:None}),closed:Cell::new(false)});
    let width=662*dpi/96;let height=302*dpi/96;let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("稳定性与质量校核").as_ptr(),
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
    EnableWindow(owner,1);SetForegroundWindow(owner);
    let result=context.state.borrow_mut().result.take();Ok(result)
}
