use crate::{controls::{self,wide},runtime::{Client,Request}};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::Result;
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Controls::*,Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

const SUMMARY:usize=10;const FIRST:usize=11;const LIST:usize=12;const EXPORT:usize=13;const STOP:usize=14;const CLOSE:usize=2;
struct State{hwnd:HWND,font:HFONT,dpi:i32,client:Client,last_report:usize,last_error:Option<String>}
struct Context{state:RefCell<State>,closed:Cell<bool>}
impl State{
    unsafe fn control(&self,id:usize)->HWND{GetDlgItem(self.hwnd,id as i32)}
    unsafe fn tick(&mut self){
        let state=self.client.snapshot();
        let report=state.impact.as_ref();
        let identity=report.map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
        let attempts=report.map_or(0,|v|v.attempted);let accepted=report.map_or(0,|v|v.accepted);
        let timeouts=state.trigger.as_ref().map_or(0,|v|v.timeouts);
        SetWindowTextW(self.control(SUMMARY),wide(&format!("尝试 {attempts}    合格 {accepted} / {}    触发等待超时 {timeouts}",
            state.session.acquisition.averaging.count)).as_ptr());
        SetWindowTextW(self.control(FIRST),wide(&state.first_hit.as_ref().map_or_else(String::new,|v|
            format!("首锤 {}    峰值 {:.6} V    软件量程 {:.6} V    触发阈值 {:.6} V",
                v.channel,v.peak_v,v.full_scale_v,v.trigger_level_v))).as_ptr());
        if identity!=self.last_report{
            self.last_report=identity;let list=self.control(LIST);SendMessageW(list,WM_SETREDRAW,0,0);
            SendMessageW(list,LVM_DELETEALLITEMS,0,0);
            if let Some(report)=report{
                let mut label=wide(&format!("力峰值 / {}",report.force_unit));
                let mut column:LVCOLUMNW=std::mem::zeroed();column.mask=LVCF_TEXT;column.pszText=label.as_mut_ptr();
                SendMessageW(list,LVM_SETCOLUMNW,2,&column as *const LVCOLUMNW as isize);
                for (row,entry) in report.history.iter().enumerate(){
                    let values=[entry.number.to_string(),match entry.state.as_str(){"accepted"=>"合格","rejected"=>"剔除",_=>"待判定"}.into(),
                        format!("{:.6}",entry.force_peak),entry.deviation.map(|v|format!("{:.3}",v*100.)).unwrap_or_default(),
                        entry.channel.clone(),entry.reason.clone(),entry.warnings.join("；")];
                    for (column,value) in values.iter().enumerate(){
                        let mut text=wide(value);let mut item:LVITEMW=std::mem::zeroed();
                        item.mask=LVIF_TEXT;item.iItem=row as i32;item.iSubItem=column as i32;item.pszText=text.as_mut_ptr();
                        SendMessageW(list,if column==0{LVM_INSERTITEMW}else{LVM_SETITEMW},0,&item as *const LVITEMW as isize);
                    }
                }
                if !report.history.is_empty(){SendMessageW(list,LVM_ENSUREVISIBLE,report.history.len()-1,0);}
            }
            SendMessageW(list,WM_SETREDRAW,1,0);
            windows_sys::Win32::Graphics::Gdi::InvalidateRect(list,std::ptr::null(),1);
        }
        EnableWindow(self.control(EXPORT),i32::from(!state.busy&&report.map_or(false,|v|!v.history.is_empty())));
        EnableWindow(self.control(STOP),i32::from(state.running||state.busy));
        if self.last_error!=state.error{
            self.last_error=state.error;
            if let Some(error)=&self.last_error{MessageBoxW(self.hwnd,wide(error).as_ptr(),wide("选锤记录").as_ptr(),MB_OK|MB_ICONERROR);}
        }
    }
    unsafe fn build(&mut self){
        let init=INITCOMMONCONTROLSEX{dwSize:std::mem::size_of::<INITCOMMONCONTROLSEX>()as u32,dwICC:ICC_LISTVIEW_CLASSES};
        InitCommonControlsEx(&init);
        controls::add(self.hwnd,self.font,self.dpi,"STATIC","",SUMMARY,0,24,16,872,24);
        controls::add(self.hwnd,self.font,self.dpi,"STATIC","",FIRST,0,24,48,872,24);
        let list=controls::add(self.hwnd,self.font,self.dpi,"SysListView32","",LIST,
            WS_TABSTOP|WS_BORDER|LVS_REPORT|LVS_SHOWSELALWAYS,24,88,872,340);
        SendMessageW(list,LVM_SETEXTENDEDLISTVIEWSTYLE,0,(LVS_EX_FULLROWSELECT|LVS_EX_GRIDLINES|LVS_EX_DOUBLEBUFFER)as isize);
        for (index,(label,width)) in [("序号",52),("状态",70),("力峰值",96),("偏差 / %",84),("通道",78),("原因",210),("备注",280)].iter().enumerate(){
            let mut text=wide(label);let mut column:LVCOLUMNW=std::mem::zeroed();column.mask=LVCF_TEXT|LVCF_WIDTH;
            column.cx=width*self.dpi/96;column.pszText=text.as_mut_ptr();
            SendMessageW(list,LVM_INSERTCOLUMNW,index,&column as *const LVCOLUMNW as isize);
        }
        controls::add(self.hwnd,self.font,self.dpi,"BUTTON","关闭",CLOSE,WS_TABSTOP|BS_PUSHBUTTON as u32,24,478,132,32);
        controls::add(self.hwnd,self.font,self.dpi,"BUTTON","导出 CSV…",EXPORT,WS_TABSTOP|BS_PUSHBUTTON as u32,610,478,132,32);
        controls::add(self.hwnd,self.font,self.dpi,"BUTTON","停止",STOP,WS_TABSTOP|BS_PUSHBUTTON as u32,764,478,132,32);
        self.tick();SetTimer(self.hwnd,1,100,None);
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if msg==WM_NCCREATE{SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);return DefWindowProcW(hwnd,msg,wp,lp);}
    if msg==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,msg,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()else{return DefWindowProcW(hwnd,msg,wp,lp)};
    if msg==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,msg,wp,lp)};
    match msg{
        WM_CREATE=>{state.hwnd=hwnd;state.build();0}
        WM_TIMER=>{state.tick();0}
        WM_COMMAND=>{
            match wp&0xffff{
                STOP=>state.client.request(Request::Stop),
                EXPORT=>match controls::choose_file(hwnd,true,"导出选锤记录","CSV 记录\0*.csv\0\0","impact-history.csv","csv"){
                    Ok(Some(path))=>state.client.request(Request::ExportImpacts{path}),Ok(None)=>{},
                    Err(error)=>{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("选锤记录").as_ptr(),MB_OK|MB_ICONERROR);}
                }
                CLOSE=>{KillTimer(hwnd,1);DestroyWindow(hwnd);}
                _=>{}
            }0
        }
        WM_CLOSE=>{KillTimer(hwnd,1);DestroyWindow(hwnd);0}
        _=>DefWindowProcW(hwnd,msg,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,client:Client)->Result<()>{
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeImpactHistory");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let last_error=client.snapshot().error;
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,client,last_report:0,last_error}),closed:Cell::new(false)});
    let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);let width=940*dpi/96;let height=560*dpi/96;
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("选锤记录").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU,((bounds.left+bounds.right-width)/2).max(0),((bounds.top+bounds.bottom-height)/2).max(0),
        width,height,owner,0,instance,context.as_ref()as *const Context as *const c_void);
    if hwnd==0{return Err(std::io::Error::last_os_error().into());}
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);let mut message=std::mem::zeroed();
    while !context.closed.get(){
        let status=GetMessageW(&mut message,0,0,0);
        if status<=0{DestroyWindow(hwnd);EnableWindow(owner,1);if status==0{PostQuitMessage(message.wParam as i32);}
            else{return Err(std::io::Error::last_os_error().into());}break;}
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner,1);SetForegroundWindow(owner);Ok(())
}
