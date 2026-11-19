use crate::{controls::{self,wide},runtime::{Client,Request,PlotSlot}};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::{logs::{Source,Options},Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::{LibraryLoader::GetModuleHandleW,SystemServices::SS_PATHELLIPSIS},
    UI::{Controls::*,Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

const SOURCE:usize=10;const GROUP:usize=11;const CHANNELS:usize=12;
const START:usize=13;const END:usize=14;const DEMEAN:usize=15;const ALL:usize=16;
const NONE:usize=17;const UPPER:usize=18;const LOWER:usize=19;const STATUS:usize=20;const CLOSE:usize=2;
struct State {
    hwnd:HWND,font:HFONT,dpi:i32,client:Client,sources:Vec<(String,Source)>,
    waiting:Option<u64>,last_error:Option<String>,
}
struct Context{state:RefCell<State>,closed:Cell<bool>}
impl State{
    unsafe fn control(&self,id:usize)->HWND{GetDlgItem(self.hwnd,id as i32)}
    unsafe fn add(&self,class:&str,label:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND{
        controls::add(self.hwnd,self.font,self.dpi,class,label,id,style,x,y,w,h)
    }
    unsafe fn selected_source(&self)->Result<&(String,Source)>{
        self.sources.get(SendMessageW(self.control(SOURCE),CB_GETCURSEL,0,0).max(0)as usize)
            .ok_or_else(||Error::Invalid("请先导入日志文件".into()))
    }
    unsafe fn refresh_channels(&self)->Result<()>{
        let source=&self.selected_source()?.1;
        let index=SendMessageW(self.control(GROUP),CB_GETCURSEL,0,0).max(0)as usize;
        let group=source.groups.get(index).ok_or_else(||Error::Invalid("日志分组无效".into()))?;
        SendMessageW(self.control(CHANNELS),LB_RESETCONTENT,0,0);
        for label in &group.labels{SendMessageW(self.control(CHANNELS),LB_ADDSTRING,0,wide(label).as_ptr()as isize);}
        SendMessageW(self.control(CHANNELS),LB_SETSEL,1,-1);Ok(())
    }
    unsafe fn refresh_source(&self)->Result<()>{
        let source=&self.selected_source()?.1;
        controls::combo_items(self.control(GROUP),&source.groups.iter().map(|v|v.name.clone()).collect::<Vec<_>>(),0);
        SetWindowTextW(self.control(START),wide("1").as_ptr());
        SetWindowTextW(self.control(END),wide(&source.rows.to_string()).as_ptr());
        SetWindowTextW(self.control(STATUS),wide(&format!("{} 通道 · {} 个样本 · {}",
            source.headers.len(),source.rows,source.file_name)).as_ptr());
        self.refresh_channels()
    }
    unsafe fn plot(&mut self,slot:PlotSlot)->Result<()>{
        let (key,source)=self.selected_source()?;
        let group_index=SendMessageW(self.control(GROUP),CB_GETCURSEL,0,0).max(0)as usize;
        let group=&source.groups[group_index];
        let channels=group.indices.iter().enumerate().filter(|(index,_)|
            SendMessageW(self.control(CHANNELS),LB_GETSEL,*index,0)>0).map(|(_,channel)|*channel).collect::<Vec<_>>();
        if channels.is_empty(){return Err(Error::Invalid("请选择至少一个日志通道".into()));}
        let read=|id:usize,default:usize|->Result<usize>{
            let text=controls::content(self.control(id));
            if text.trim().is_empty(){return Ok(default);}
            text.trim().parse().map_err(|_|Error::Invalid("日志样本范围必须为正整数".into()))
        };
        let mut start=read(START,1)?;let mut end=read(END,source.rows)?;
        if start>end{std::mem::swap(&mut start,&mut end);}
        if start==0||end>source.rows{return Err(Error::Invalid("日志样本范围超出记录".into()));}
        SetWindowTextW(self.control(START),wide(&start.to_string()).as_ptr());
        SetWindowTextW(self.control(END),wide(&end.to_string()).as_ptr());
        let options=Options{channels,group:group_index,start,end:Some(end),
            demean:SendMessageW(self.control(DEMEAN),BM_GETCHECK,0,0)==BST_CHECKED as isize};
        let revision=self.client.snapshot().revision;
        self.client.request(Request::PlotLog{source:key.clone(),options,slot});
        self.waiting=Some(revision);Ok(())
    }
    unsafe fn tick(&mut self){
        let snapshot=self.client.snapshot();
        if self.waiting.map_or(false,|revision|snapshot.revision>revision&&!snapshot.busy){
            self.waiting=None;
            if snapshot.error.is_none()&&snapshot.status=="日志曲线已绘制"{KillTimer(self.hwnd,1);DestroyWindow(self.hwnd);return;}
        }
        let active=self.waiting.is_some()||snapshot.busy;
        for id in [SOURCE,GROUP,CHANNELS,START,END,DEMEAN,ALL,NONE,UPPER,LOWER]{EnableWindow(self.control(id),i32::from(!active));}
        if snapshot.error!=self.last_error{
            self.last_error=snapshot.error.clone();
            if let Some(error)=&self.last_error{MessageBoxW(self.hwnd,wide(error).as_ptr(),wide("日志绘图").as_ptr(),MB_OK|MB_ICONERROR);}
        }
    }
    unsafe fn build(&self)->Result<()>{
        for (label,id,y) in [("日志文件",SOURCE,16),("通道分组",GROUP,84)]{
            self.add("STATIC",label,0,0,16,y,724,24);
            self.add("COMBOBOX","",id,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,16,y+26,724,220);
        }
        controls::combo_items(self.control(SOURCE),&self.sources.iter().map(|(_,s)|
            std::path::Path::new(&s.file_name).file_name().unwrap_or_default().to_string_lossy().to_string()).collect::<Vec<_>>(),self.sources.len().saturating_sub(1));
        self.add("STATIC","显示通道",0,0,16,156,350,24);
        self.add("LISTBOX","",CHANNELS,WS_TABSTOP|WS_BORDER|WS_VSCROLL|LBS_EXTENDEDSEL as u32|LBS_NOINTEGRALHEIGHT as u32,
            16,182,350,204);
        self.add("BUTTON","全选",ALL,WS_TABSTOP|BS_PUSHBUTTON as u32,16,396,100,30);
        self.add("BUTTON","清空",NONE,WS_TABSTOP|BS_PUSHBUTTON as u32,128,396,100,30);
        for (label,id,y) in [("起始样本（含）",START,156),("结束样本（含）",END,228)]{
            self.add("STATIC",label,0,0,402,y,338,24);
            self.add("EDIT","",id,WS_TABSTOP|ES_AUTOHSCROLL as u32,402,y+26,338,30);
        }
        self.add("BUTTON","去均值",DEMEAN,WS_TABSTOP|BS_AUTOCHECKBOX as u32,402,310,338,30);
        self.add("BUTTON","绘制到上图",UPPER,WS_TABSTOP|BS_DEFPUSHBUTTON as u32,402,356,160,32);
        self.add("BUTTON","绘制到下图",LOWER,WS_TABSTOP|BS_PUSHBUTTON as u32,580,356,160,32);
        self.add("BUTTON","关闭",CLOSE,WS_TABSTOP|BS_PUSHBUTTON as u32,580,400,160,30);
        self.add("STATIC","",STATUS,SS_PATHELLIPSIS as u32,16,448,724,24);
        self.refresh_source()
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE{SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);return DefWindowProcW(hwnd,message,wp,lp);}
    if message==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message{
        WM_CREATE=>{state.hwnd=hwnd;if let Err(error)=state.build(){MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("日志绘图").as_ptr(),MB_OK|MB_ICONERROR);}
            SetTimer(hwnd,1,80,None);0}
        WM_TIMER=>{state.tick();0}
        WM_COMMAND=>{
            let result=match wp&0xffff{
                SOURCE if wp>>16==CBN_SELCHANGE as usize=>state.refresh_source(),
                GROUP if wp>>16==CBN_SELCHANGE as usize=>state.refresh_channels(),
                UPPER=>state.plot(PlotSlot::Upper),LOWER=>state.plot(PlotSlot::Lower),
                ALL|NONE=>{SendMessageW(state.control(CHANNELS),LB_SETSEL,usize::from(wp&0xffff==ALL),-1);Ok(())}
                CLOSE=>{if !state.client.snapshot().busy{KillTimer(hwnd,1);DestroyWindow(hwnd);}Ok(())}
                _=>Ok(())
            };
            if let Err(error)=result{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("日志绘图").as_ptr(),MB_OK|MB_ICONERROR);}0
        }
        WM_CLOSE=>{if !state.client.snapshot().busy{KillTimer(hwnd,1);DestroyWindow(hwnd);}0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,client:Client)->Result<()>{
    let snapshot=client.snapshot();
    let sources=snapshot.workspace.log_sources.iter().map(|(key,source)|(key.clone(),source.clone())).collect::<Vec<_>>();
    if sources.is_empty(){return Err(Error::Invalid("请先导入传感器或时间戳日志".into()));}
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeLogViewer");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,client,sources,waiting:None,last_error:snapshot.error}),closed:Cell::new(false)});
    let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);let width=780*dpi/96;let height=530*dpi/96;
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("传感器与上位机日志").as_ptr(),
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
    EnableWindow(owner,1);SetForegroundWindow(owner);Ok(())
}
