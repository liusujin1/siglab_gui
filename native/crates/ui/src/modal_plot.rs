use crate::controls::{self,wide};
use std::{cell::{Cell,RefCell},ffi::c_void,sync::Arc};
use vna_core::{modal::{Identification,Input},Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::*,System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*,Input::KeyboardAndMouse::*,WindowsAndMessaging::*}};

const CHANNEL:usize=10;
const QUANTITY:usize=11;
const RESET:usize=12;
const EXPORT:usize=13;
const EXPORT_IMAGE:usize=14;
struct State{
    hwnd:HWND,font:HFONT,dpi:i32,input:Arc<Input>,result:Arc<Identification>,
    channel:usize,quantity:usize,range:[f64;2],cursor:Option<f64>,drag:Option<i32>,
    export_image:Option<std::path::PathBuf>,
}
struct Context{state:RefCell<State>,closed:Cell<bool>}
fn rgb(r:u32,g:u32,b:u32)->u32{r|(g<<8)|(b<<16)}
unsafe fn text(dc:HDC,x:i32,y:i32,value:&str,color:u32){
    SetTextColor(dc,color);let value:Vec<_>=value.encode_utf16().collect();TextOutW(dc,x,y,value.as_ptr(),value.len()as i32);
}
impl State{
    fn scale(&self,v:i32)->i32{v*self.dpi/96}
    fn value(&self,index:usize,fit:bool)->num_complex::Complex64{
        let value=if fit{self.result.reconstructed.as_ref().unwrap()[index][self.channel]}else{self.result.measured[index][self.channel]};
        value*num_complex::Complex64::new(0.,2.*std::f64::consts::PI*self.result.frequency_hz[index]).powu(self.quantity as u32)
    }
    unsafe fn x_bounds(&self)->(i32,i32){
        let mut bounds=std::mem::zeroed();GetClientRect(self.hwnd,&mut bounds);(self.scale(92),bounds.right-self.scale(30))
    }
    unsafe fn frequency_at(&self,x:i32)->f64{
        let (left,right)=self.x_bounds();
        self.range[0]+(x-left)as f64/(right-left).max(1)as f64*(self.range[1]-self.range[0])
    }
    unsafe fn paint(&mut self){
        let mut ps=std::mem::zeroed();let target=BeginPaint(self.hwnd,&mut ps);
        let mut bounds=std::mem::zeroed();GetClientRect(self.hwnd,&mut bounds);
        let dc=CreateCompatibleDC(target);let bitmap=CreateCompatibleBitmap(target,bounds.right.max(1),bounds.bottom.max(1));
        if dc==0||bitmap==0{if bitmap!=0{DeleteObject(bitmap);}if dc!=0{DeleteDC(dc);}EndPaint(self.hwnd,&ps);return;}
        let old_bitmap=SelectObject(dc,bitmap);let old_font=SelectObject(dc,self.font);
        SetBkMode(dc,TRANSPARENT as i32);SetDCBrushColor(dc,rgb(250,251,253));FillRect(dc,&bounds,GetStockObject(DC_BRUSH)as _);
        let (left,right)=self.x_bounds();let top=self.scale(86);let bottom=bounds.bottom-self.scale(86);
        let middle=(top+bottom)/2;let plots=[(top,middle-self.scale(30)),(middle+self.scale(22),bottom)];
        let frequencies=&self.result.frequency_hz;
        let start=frequencies.partition_point(|f|*f<self.range[0]);let end=frequencies.partition_point(|f|*f<=self.range[1]);
        let grid=CreatePen(PS_SOLID,1,rgb(223,228,233));let old_pen=SelectObject(dc,grid);
        let unit=["m/N","m/s/N","m/s²/N"][self.quantity];
        for (plot,(y0,y1)) in plots.iter().copied().enumerate(){
            if right<=left||y1<=y0{continue;}
            let curves:Vec<Vec<f64>>=[false,true].iter().map(|fit|(start..end).map(|index|{
                let value=self.value(index,*fit);
                if plot==0 {let magnitude=value.norm();if magnitude>0.{magnitude.log10()}else{f64::NAN}}
                else{value.arg().to_degrees()}
            }).collect()).collect();
            let (mut low,mut high)=if plot==1{(-180.,180.)}else{
                curves.iter().flatten().filter(|v|v.is_finite()).fold((f64::INFINITY,f64::NEG_INFINITY),|(lo,hi),v|(lo.min(*v),hi.max(*v)))
            };
            if !low.is_finite()||!high.is_finite(){low=-1.;high=1.;}
            if high-low<1e-9{low-=1.;high+=1.;}
            if plot==0{let pad=(high-low)*0.06;low-=pad;high+=pad;}
            let area=RECT{left,top:y0,right,bottom:y1};SetDCBrushColor(dc,rgb(255,255,255));FillRect(dc,&area,GetStockObject(DC_BRUSH)as _);
            text(dc,left,y0-self.scale(26),&if plot==0{format!("幅值 / {unit} · 对数坐标")}else{"相位 / °".into()},rgb(40,52,64));
            SelectObject(dc,grid);
            for tick in 0..=4{
                let y=y1-(y1-y0)*tick/4;MoveToEx(dc,left,y,std::ptr::null_mut());LineTo(dc,right,y);
                let value=low+(high-low)*tick as f64/4.;
                text(dc,self.scale(8),y-self.scale(9),&if plot==0{format!("{:.1e}",10f64.powf(value))}else{format!("{value:.0}")},rgb(92,104,115));
                let x=left+(right-left)*tick/4;MoveToEx(dc,x,y0,std::ptr::null_mut());LineTo(dc,x,y1);
                let label=format!("{:.3}",self.range[0]+(self.range[1]-self.range[0])*tick as f64/4.);
                let mut extent=std::mem::zeroed();let wide_label=wide(&label);
                GetTextExtentPoint32W(dc,wide_label.as_ptr(),(wide_label.len()-1)as i32,&mut extent);
                text(dc,(x-extent.cx/2).clamp(0,bounds.right-extent.cx),y1+self.scale(5),&label,rgb(92,104,115));
            }
            let saved=SaveDC(dc);IntersectClipRect(dc,left,y0,right+1,y1+1);
            for (curve,color) in curves.iter().zip([rgb(12,120,176),rgb(205,64,105)]){
                let pen=CreatePen(PS_SOLID,self.scale(2).max(1),color);SelectObject(dc,pen);
                let mut previous=None;
                for (index,value) in vna_core::dsp::min_max_envelope(curve,(right-left).max(1)as usize){
                    if !value.is_finite(){previous=None;continue;}
                    let x=left+((frequencies[start+index]-self.range[0])/(self.range[1]-self.range[0])*(right-left)as f64).round()as i32;
                    let y=y1-((value-low)/(high-low)*(y1-y0)as f64).round()as i32;
                    if previous.map_or(true,|old:f64|plot==1&&(old-value).abs()>180.){MoveToEx(dc,x,y,std::ptr::null_mut());}
                    else{LineTo(dc,x,y);}
                    previous=Some(value);
                }
                SelectObject(dc,grid);DeleteObject(pen);
            }
            if let Some(frequency)=self.cursor.filter(|f|*f>=self.range[0]&&*f<=self.range[1]){
                let x=left+((frequency-self.range[0])/(self.range[1]-self.range[0])*(right-left)as f64).round()as i32;
                let pen=CreatePen(PS_DOT,1,rgb(82,98,105));SelectObject(dc,pen);MoveToEx(dc,x,y0,std::ptr::null_mut());LineTo(dc,x,y1);
                SelectObject(dc,grid);DeleteObject(pen);
            }
            RestoreDC(dc,saved);
        }
        text(dc,left+self.scale(360),top-self.scale(26),"实测",rgb(12,120,176));
        text(dc,left+self.scale(432),top-self.scale(26),"重构",rgb(205,64,105));
        let error=self.result.channel_errors.as_ref().and_then(|v|v.get(self.channel)).copied().unwrap_or(0.);
        let mut status=format!("{} · 通道拟合误差 {:.5}%",self.input.measurements[self.channel].label,error*100.);
        if let Some(frequency)=self.cursor{
            let index=frequencies.partition_point(|f|*f<frequency).min(frequencies.len()-1);
            let measured=self.value(index,false);let fit=self.value(index,true);
            status=format!("{:.6} Hz · 实测 {:.6e} ∠{:.3}° · 重构 {:.6e} ∠{:.3}°",
                frequencies[index],measured.norm(),measured.arg().to_degrees(),fit.norm(),fit.arg().to_degrees());
        }
        text(dc,self.scale(16),bounds.bottom-self.scale(36),&status,rgb(52,65,78));
        SelectObject(dc,old_pen);DeleteObject(grid);
        BitBlt(target,0,0,bounds.right,bounds.bottom,dc,0,0,SRCCOPY);
        SelectObject(dc,old_font);SelectObject(dc,old_bitmap);
        if let Some(path)=self.export_image.take(){
            if let Err(error)=crate::image_export::save_bitmap(dc,bitmap,bounds.right,bounds.bottom,&path){
                MessageBoxW(self.hwnd,wide(&error.to_string()).as_ptr(),wide("导出重构图像").as_ptr(),MB_OK|MB_ICONERROR);
            }
        }
        DeleteObject(bitmap);DeleteDC(dc);EndPaint(self.hwnd,&ps);
    }
    fn export(&self,path:&std::path::Path)->Result<()>{
        use std::io::Write;
        vna_formats::session::atomic_write(path,|file|{
            writeln!(file,"frequency_hz,measured_real,measured_imag,reconstructed_real,reconstructed_imag,response_unit")?;
            let unit=["m/N","m/s/N","m/s^2/N"][self.quantity];
            for (i,frequency) in self.result.frequency_hz.iter().enumerate(){
                let a=self.value(i,false);let b=self.value(i,true);
                writeln!(file,"{frequency:.17e},{:.17e},{:.17e},{:.17e},{:.17e},{unit}",a.re,a.im,b.re,b.im)?;
            }Ok(())
        })
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE{SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);return DefWindowProcW(hwnd,message,wp,lp);}
    if message==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message{
        WM_CREATE=>{
            state.hwnd=hwnd;
            let channels=controls::add(hwnd,state.font,state.dpi,"COMBOBOX","",CHANNEL,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,12,12,250,260);
            controls::combo_items(channels,&state.input.measurements.iter().map(|m|m.label.clone()).collect::<Vec<_>>(),0);
            let quantity=controls::add(hwnd,state.font,state.dpi,"COMBOBOX","",QUANTITY,WS_TABSTOP|CBS_DROPDOWNLIST as u32,274,12,200,180);
            controls::combo_items(quantity,&["位移 / 力","速度 / 力","加速度 / 力"].map(String::from),2);
            controls::add(hwnd,state.font,state.dpi,"BUTTON","自动范围",RESET,WS_TABSTOP|BS_PUSHBUTTON as u32,486,12,110,28);
            controls::positioned_toolbar(hwnd,state.font,state.dpi,150,608,10,86,&[
                (EXPORT,STD_FILESAVE,"导出完整复数 CSV"),(EXPORT_IMAGE,STD_PRINTPRE,"导出重构 BMP 图像")]);0
        }
        WM_COMMAND=>{
            let result:Result<()>=(||{
                match wp&0xffff{
                    CHANNEL=>state.channel=SendMessageW(GetDlgItem(hwnd,CHANNEL as i32),CB_GETCURSEL,0,0).max(0)as usize,
                    QUANTITY=>state.quantity=SendMessageW(GetDlgItem(hwnd,QUANTITY as i32),CB_GETCURSEL,0,0).clamp(0,2)as usize,
                    RESET=>{state.range=[state.result.frequency_hz[0],*state.result.frequency_hz.last().unwrap()];state.cursor=None;}
                    EXPORT=>{if let Some(path)=controls::choose_file(hwnd,true,"导出实测与重构 FRF","CSV\0*.csv\0\0","modal-comparison.csv","csv")?{state.export(&path)?;}}
                    EXPORT_IMAGE=>{state.export_image=controls::choose_file(hwnd,true,"导出重构图像","BMP 图像\0*.bmp\0\0","modal-comparison.bmp","bmp")?;}
                    _=>{}
                }Ok(())
            })();
            if let Err(error)=result{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("重构对比").as_ptr(),MB_OK|MB_ICONERROR);}
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_LBUTTONDOWN=>{let x=(lp as i16)as i32;let (left,right)=state.x_bounds();if x>=left&&x<=right{
            state.drag=Some(x);state.cursor=Some(state.frequency_at(x));SetCapture(hwnd);}InvalidateRect(hwnd,std::ptr::null(),0);0}
        WM_MOUSEMOVE=>{if state.drag.is_some(){state.cursor=Some(state.frequency_at((lp as i16)as i32));InvalidateRect(hwnd,std::ptr::null(),0);}0}
        WM_LBUTTONUP=>{
            if let Some(start)=state.drag.take(){ReleaseCapture();let end=(lp as i16)as i32;
                if (start-end).abs()>state.scale(8){
                    let minimum=state.result.frequency_hz[0];let maximum=*state.result.frequency_hz.last().unwrap();
                    let a=state.frequency_at(start).clamp(minimum,maximum);let b=state.frequency_at(end).clamp(minimum,maximum);
                    if (a-b).abs()>(maximum-minimum)*1e-6{state.range=[a.min(b),a.max(b)];}
                }InvalidateRect(hwnd,std::ptr::null(),0);
            }0
        }
        WM_CAPTURECHANGED=>{state.drag=None;0}
        WM_SIZE=>{InvalidateRect(hwnd,std::ptr::null(),0);0}
        WM_GETMINMAXINFO=>{let info=&mut*(lp as *mut MINMAXINFO);info.ptMinTrackSize=POINT{x:state.scale(820),y:state.scale(480)};0}
        WM_PAINT=>{state.paint();0}
        WM_ERASEBKGND=>1,
        WM_CLOSE=>{DestroyWindow(hwnd);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,input:Arc<Input>,result:Arc<Identification>)->Result<()>{
    input.validate()?;
    let n=result.frequency_hz.len();let channels=input.measurements.len();
    if result.fingerprint!=input.fingerprint||result.frequency_hz!=input.frequency_hz||result.measured.len()!=n
        ||result.measured.iter().any(|r|r.len()!=channels)
        ||result.reconstructed.as_ref().map_or(true,|m|m.len()!=n||m.iter().any(|r|r.len()!=channels)){
        return Err(Error::Invalid("没有与当前输入一致的完整重构结果".into()));
    }
    let range=[result.frequency_hz[0],*result.frequency_hz.last().unwrap()];
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeModalComparison");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_CROSS),lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,input,result,channel:0,quantity:2,range,cursor:None,drag:None,export_image:None}),closed:Cell::new(false)});
    let width=920*dpi/96;let height=560*dpi/96;let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let hwnd=CreateWindowExW(WS_EX_CONTROLPARENT,class.as_ptr(),wide("模态实测与重构对比").as_ptr(),WS_OVERLAPPEDWINDOW,
        ((bounds.left+bounds.right-width)/2).max(0),((bounds.top+bounds.bottom-height)/2).max(0),width,height,owner,0,instance,
        context.as_ref()as *const Context as *const c_void);
    if hwnd==0{return Err(std::io::Error::last_os_error().into());}
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
    let mut message=std::mem::zeroed();
    while !context.closed.get(){
        let status=GetMessageW(&mut message,0,0,0);
        if status<=0{DestroyWindow(hwnd);EnableWindow(owner,1);
            if status==0{PostQuitMessage(message.wParam as i32);}else{return Err(std::io::Error::last_os_error().into());}break;}
        if IsDialogMessageW(hwnd,&message)==0{TranslateMessage(&message);DispatchMessageW(&message);}
    }
    EnableWindow(owner,1);SetForegroundWindow(owner);Ok(())
}
