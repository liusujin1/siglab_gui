#![cfg_attr(not(feature = "legacy-win32-ui"), allow(dead_code))]
use std::path::PathBuf;
use vna_core::{Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::HFONT,System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*,Controls::Dialogs::*,WindowsAndMessaging::*}};

pub fn wide(text:&str)->Vec<u16>{text.encode_utf16().chain(Some(0)).collect()}
pub unsafe fn add(parent:HWND,font:HFONT,dpi:i32,class:&str,text:&str,id:usize,style:u32,
    x:i32,y:i32,width:i32,height:i32)->HWND{
    let control=CreateWindowExW(if class=="EDIT"{WS_EX_CLIENTEDGE}else{0},wide(class).as_ptr(),wide(text).as_ptr(),
        WS_CHILD|WS_VISIBLE|style,x*dpi/96,y*dpi/96,width*dpi/96,height*dpi/96,parent,id as HMENU,
        GetModuleHandleW(std::ptr::null()),std::ptr::null());
    SendMessageW(control,WM_SETFONT,font as usize,1);control
}
pub unsafe fn content(control:HWND)->String{
    let mut text=vec![0u16;GetWindowTextLengthW(control).max(0)as usize+1];
    let length=GetWindowTextW(control,text.as_mut_ptr(),text.len()as i32).max(0)as usize;
    String::from_utf16_lossy(&text[..length])
}
pub unsafe fn combo_items(control:HWND,items:&[String],selection:usize){
    SendMessageW(control,CB_RESETCONTENT,0,0);
    for text in items{SendMessageW(control,CB_ADDSTRING,0,wide(text).as_ptr()as isize);}
    if !items.is_empty(){SendMessageW(control,CB_SETCURSEL,selection.min(items.len()-1),0);}
}
pub unsafe fn choose_file(owner:HWND,save:bool,title:&str,filter:&str,default_name:&str,extension:&str)->Result<Option<PathBuf>>{
    let mut buffer=vec![0u16;32768];
    let initial=wide(default_name);
    if initial.len()>buffer.len(){return Err(Error::Invalid("Default filename is too long".into()));}
    buffer[..initial.len()].copy_from_slice(&initial);
    let filter=wide(filter);let title=wide(title);let extension=wide(extension);
    let mut config:OPENFILENAMEW=std::mem::zeroed();
    config.lStructSize=std::mem::size_of::<OPENFILENAMEW>()as u32;config.hwndOwner=owner;
    config.lpstrFilter=filter.as_ptr();config.lpstrFile=buffer.as_mut_ptr();config.nMaxFile=buffer.len()as u32;
    config.lpstrTitle=title.as_ptr();config.lpstrDefExt=extension.as_ptr();
    config.Flags=OFN_EXPLORER|OFN_NOCHANGEDIR|OFN_PATHMUSTEXIST|
        if save{OFN_OVERWRITEPROMPT}else{OFN_FILEMUSTEXIST};
    let result=if save{GetSaveFileNameW(&mut config)}else{GetOpenFileNameW(&mut config)};
    if result==0{
        let error=CommDlgExtendedError();
        return if error==0{Ok(None)}else{Err(Error::Invalid(format!("File dialog failed: {error}")))};
    }
    let count=buffer.iter().position(|v|*v==0).unwrap_or(buffer.len());
    Ok(Some(PathBuf::from(String::from_utf16_lossy(&buffer[..count]))))
}
pub unsafe fn toolbar(parent:HWND,font:HFONT,dpi:i32,id:usize,items:&[(usize,u32,&str)])->HWND{
    let init=INITCOMMONCONTROLSEX{dwSize:std::mem::size_of::<INITCOMMONCONTROLSEX>()as u32,
        dwICC:ICC_BAR_CLASSES|ICC_LISTVIEW_CLASSES};
    InitCommonControlsEx(&init);
    let toolbar=CreateWindowExW(0,wide("ToolbarWindow32").as_ptr(),std::ptr::null(),
        WS_CHILD|WS_VISIBLE|TBSTYLE_FLAT|TBSTYLE_TOOLTIPS|CCS_TOP as u32|CCS_NODIVIDER as u32,
        0,0,0,0,parent,id as HMENU,GetModuleHandleW(std::ptr::null()),std::ptr::null());
    SendMessageW(toolbar,WM_SETFONT,font as usize,0);
    SendMessageW(toolbar,TB_BUTTONSTRUCTSIZE,std::mem::size_of::<TBBUTTON>(),0);
    SendMessageW(toolbar,TB_SETMAXTEXTROWS,0,0);
    SendMessageW(toolbar,TB_LOADIMAGES,IDB_STD_SMALL_COLOR as usize,-1);
    SendMessageW(toolbar,TB_SETBUTTONSIZE,0,((32*dpi/96)as u32|((30*dpi/96)as u32)<<16)as isize);
    let mut buttons=vec![];
    for (command,icon,label) in items{
        let text=wide(&format!("{label}\0"));
        let index=SendMessageW(toolbar,TB_ADDSTRINGW,0,text.as_ptr()as isize);
        let mut button:TBBUTTON=std::mem::zeroed();
        button.iBitmap=*icon as i32;button.idCommand=*command as i32;
        button.fsState=TBSTATE_ENABLED as u8;button.fsStyle=BTNS_BUTTON as u8;button.iString=index;
        buttons.push(button);
    }
    SendMessageW(toolbar,TB_ADDBUTTONSW,buttons.len(),buttons.as_ptr()as isize);
    let width=(36*dpi/96)as u32;
    SendMessageW(toolbar,TB_SETBUTTONWIDTH,0,(width|(width<<16))as isize);
    SendMessageW(toolbar,TB_AUTOSIZE,0,0);toolbar
}
pub unsafe fn positioned_toolbar(parent:HWND,font:HFONT,dpi:i32,id:usize,x:i32,y:i32,width:i32,
    items:&[(usize,u32,&str)])->HWND{
    let control=toolbar(parent,font,dpi,id,items);
    let style=GetWindowLongPtrW(control,GWL_STYLE)as u32;
    SetWindowLongPtrW(control,GWL_STYLE,((style&!CCS_TOP as u32)|CCS_NOPARENTALIGN as u32|CCS_NORESIZE as u32)as isize);
    MoveWindow(control,x*dpi/96,y*dpi/96,width*dpi/96,32*dpi/96,1);control
}
pub fn trace_label(trace:vna_core::traces::TraceKind)->&'static str{
    use vna_core::traces::TraceKind::*;
    match trace{Time=>"时域",Fft=>"FFT",Autospectrum=>"幅值谱",Psd=>"PSD",CrossSpectrum=>"互谱",
        Frf=>"FRF",Coherence=>"相干性",AutoCorrelation=>"自相关",CrossCorrelation=>"互相关",
        ImpulseResponse=>"冲激响应",Cumulative=>"累积谱",ThirdOctave=>"1/3 倍频程",DynamicStiffness=>"动刚度",Xy=>"XY"}
}
pub const TRACES:[vna_core::traces::TraceKind;13]=[
    vna_core::traces::TraceKind::Time,vna_core::traces::TraceKind::Psd,vna_core::traces::TraceKind::Autospectrum,
    vna_core::traces::TraceKind::Frf,vna_core::traces::TraceKind::Coherence,vna_core::traces::TraceKind::Fft,
    vna_core::traces::TraceKind::CrossSpectrum,vna_core::traces::TraceKind::AutoCorrelation,
    vna_core::traces::TraceKind::CrossCorrelation,vna_core::traces::TraceKind::ImpulseResponse,
    vna_core::traces::TraceKind::Cumulative,vna_core::traces::TraceKind::ThirdOctave,vna_core::traces::TraceKind::DynamicStiffness];
