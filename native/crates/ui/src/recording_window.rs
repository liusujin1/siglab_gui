use crate::{controls::{self,wide},runtime::Request};
use std::{cell::{Cell,RefCell},ffi::c_void,path::PathBuf};
use vna_core::{Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

struct State {
    font:HFONT,dpi:i32,hwnd:HWND,source:PathBuf,rate:f64,total:u64,
    start:u64,end:u64,request:Option<Request>,
}
struct Context {state:RefCell<State>,closed:Cell<bool>}
impl State {
    unsafe fn add(&self,class:&str,label:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND {
        controls::add(self.hwnd,self.font,self.dpi,class,label,id,style,x,y,w,h)
    }
    unsafe fn command(&mut self,id:usize)->Result<()> {
        match id {
            1=>{
                let read=|id|->Result<u64>{
                    let value:f64=controls::content(GetDlgItem(self.hwnd,id)).trim().parse()
                        .map_err(|_|Error::Invalid("时间格式错误".into()))?;
                    if !value.is_finite()||value<0.||value>self.total as f64/self.rate+1e-9 {
                        return Err(Error::Invalid("时间超出记录范围".into()));
                    }
                    Ok((value*self.rate).round()as u64)
                };
                let start=read(10)?;let end=read(11)?;
                if end<=start+1||end-start>1_048_576 {return Err(Error::Invalid("单次分析区间需包含 2 到 1,048,576 点".into()));}
                self.request=Some(Request::LoadRecordingRange{path:self.source.clone(),start,end});DestroyWindow(self.hwnd);
            }
            3=>{
                if let Some(target)=controls::choose_file(self.hwnd,true,"导出完整原始记录","CSV 数据\0*.csv\0\0","recording.csv","csv")? {
                    self.request=Some(Request::ExportRecording{source:self.source.clone(),target,range:None});DestroyWindow(self.hwnd);
                }
            }
            2=>{DestroyWindow(self.hwnd);}
            _=>{}
        }
        Ok(())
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
    if message==WM_DESTROY {context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message {
        WM_CREATE=>{
            state.hwnd=hwnd;
            state.add("STATIC",&format!("{} 点 · {:.9} Hz · {:.6} 秒",state.total,state.rate,state.total as f64/state.rate),
                0,0,16,16,560,28);
            for (id,label,value,y) in [(10,"起始时间 / 秒",state.start,62),(11,"结束时间 / 秒",state.end,108)] {
                state.add("STATIC",label,0,0,16,y+5,148,28);
                state.add("EDIT",&format!("{:.10}",value as f64/state.rate),id,WS_TABSTOP|ES_AUTOHSCROLL as u32,168,y,400,28);
            }
            state.add("BUTTON","读取区间",1,WS_TABSTOP|BS_DEFPUSHBUTTON as u32,168,162,120,32);
            state.add("BUTTON","导出全记录",3,WS_TABSTOP|BS_PUSHBUTTON as u32,308,162,120,32);
            state.add("BUTTON","取消",2,WS_TABSTOP|BS_PUSHBUTTON as u32,448,162,120,32);0
        }
        WM_COMMAND=>{
            if let Err(error)=state.command(wp&0xffff) {
                MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("连续记录").as_ptr(),MB_OK|MB_ICONERROR);
            }0
        }
        WM_CLOSE=>{DestroyWindow(hwnd);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,source:PathBuf,rate:f64,total:u64,start:u64,end:u64)->Result<Option<Request>> {
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeRecordingRange");
    let window_class=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&window_class)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{font,dpi,hwnd:0,source,rate,total,start,end,request:None}),closed:Cell::new(false)});
    let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let width=610*dpi/96;let height=252*dpi/96;
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("连续记录区间").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU,((bounds.left+bounds.right-width)/2).max(0),
        ((bounds.top+bounds.bottom-height)/2).max(0),width,height,owner,0,instance,context.as_ref()as *const Context as *const c_void);
    if hwnd==0{return Err(std::io::Error::last_os_error().into());}
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
    let mut message=std::mem::zeroed();
    while !context.closed.get() {
        let status=GetMessageW(&mut message,0,0,0);
        if status<=0 {
            DestroyWindow(hwnd);EnableWindow(owner,1);
            if status==0{PostQuitMessage(message.wParam as i32);}else{return Err(std::io::Error::last_os_error().into());}
            break;
        }
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner,1);SetForegroundWindow(owner);
    let request=context.state.borrow_mut().request.take();Ok(request)
}
