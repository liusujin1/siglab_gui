use crate::controls::{self,wide};
use std::{cell::{Cell,RefCell},collections::BTreeSet,ffi::c_void,sync::Arc};
use vna_core::{modal::{Identification,Pole},Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::*,System::LibraryLoader::GetModuleHandleW,
    UI::{Controls::*,Input::KeyboardAndMouse::*,WindowsAndMessaging::*}};

const VIEW:usize=10;
const FIT:usize=11;
const RESET:usize=12;
const EXPORT:usize=13;
struct State{
    hwnd:HWND,font:HFONT,dpi:i32,identification:Arc<Identification>,view:usize,
    range:[f64;2],selected:BTreeSet<usize>,hover:Option<usize>,cell:Option<(usize,usize)>,
    drag:Option<i32>,result:Option<Vec<usize>>,export:Option<std::path::PathBuf>,
}
struct Context{state:RefCell<State>,closed:Cell<bool>}
fn rgb(r:u32,g:u32,b:u32)->u32{r|(g<<8)|(b<<16)}
unsafe fn text(dc:HDC,x:i32,y:i32,value:&str,color:u32){
    SetTextColor(dc,color);let value:Vec<_>=value.encode_utf16().collect();TextOutW(dc,x,y,value.as_ptr(),value.len()as i32);
}
fn pole_position(pole:&Pole,range:[f64;2],order:usize,area:RECT)->[f64;2]{
    [area.left as f64+(pole.frequency_hz-range[0])/(range[1]-range[0])*(area.right-area.left)as f64,
        area.bottom as f64-pole.order as f64/order.max(2)as f64*(area.bottom-area.top)as f64]
}
fn nearest_pole(poles:&[Pole],range:[f64;2],order:usize,area:RECT,point:[i32;2],radius:f64)->Option<usize>{
    if point[0]<area.left||point[0]>area.right||point[1]<area.top||point[1]>area.bottom{return None;}
    poles.iter().enumerate().filter(|(_,p)|p.frequency_hz>=range[0]&&p.frequency_hz<=range[1])
        .filter_map(|(index,pole)|{let position=pole_position(pole,range,order,area);
            let distance=(position[0]-point[0]as f64).powi(2)+(position[1]-point[1]as f64).powi(2);
            (distance<=radius*radius).then_some((index,distance,pole.stable))
        }).min_by(|a,b|a.1.total_cmp(&b.1).then(b.2.cmp(&a.2))).map(|row|row.0)
}
impl State{
    fn scale(&self,value:i32)->i32{value*self.dpi/96}
    unsafe fn area(&self)->RECT{
        let mut bounds=std::mem::zeroed();GetClientRect(self.hwnd,&mut bounds);
        RECT{left:self.scale(76),top:self.scale(102),right:bounds.right-self.scale(30),bottom:bounds.bottom-self.scale(92)}
    }
    fn maximum_order(&self)->usize{
        self.identification.poles.iter().map(|p|p.order).max().unwrap_or(2).max(self.identification.settings.maximum_order)
    }
    unsafe fn frequency_at(&self,x:i32)->f64{
        let area=self.area();self.range[0]+(x-area.left)as f64/(area.right-area.left).max(1)as f64*(self.range[1]-self.range[0])
    }
    unsafe fn matrix_area(&self)->(i32,i32,i32){
        let area=self.area();let n=self.identification.modes.len().max(1)as i32;
        let side=((area.right-area.left).min(area.bottom-area.top)/n).max(1);
        (area.left+(area.right-area.left-side*n)/2,area.top,side)
    }
    unsafe fn hit_cell(&self,x:i32,y:i32)->Option<(usize,usize)>{
        let (left,top,side)=self.matrix_area();let n=self.identification.modes.len()as i32;
        if x<left||y<top||x>=left+n*side||y>=top+n*side{return None;}
        Some((((y-top)/side)as usize,((x-left)/side)as usize))
    }
    unsafe fn stability(&self,dc:HDC){
        let area=self.area();if area.right<=area.left||area.bottom<=area.top{return;}
        SetDCBrushColor(dc,rgb(255,255,255));FillRect(dc,&area,GetStockObject(DC_BRUSH)as _);
        let pen=CreatePen(PS_SOLID,1,rgb(223,228,233));let old_pen=SelectObject(dc,pen);
        let order=self.maximum_order();
        for tick in 0..=5{
            let x=area.left+(area.right-area.left)*tick/5;
            MoveToEx(dc,x,area.top,std::ptr::null_mut());LineTo(dc,x,area.bottom);
            let label=format!("{:.4}",self.range[0]+(self.range[1]-self.range[0])*tick as f64/5.);
            let wide_label=wide(&label);let mut extent=std::mem::zeroed();
            GetTextExtentPoint32W(dc,wide_label.as_ptr(),(wide_label.len()-1)as i32,&mut extent);
            text(dc,x-extent.cx/2,area.bottom+self.scale(8),&label,rgb(76,89,102));
        }
        let step=if order<=20{2}else{(order/10/2).max(1)*2};
        for value in (0..=order).step_by(step){
            let y=area.bottom-(area.bottom-area.top)*value as i32/order.max(2)as i32;
            MoveToEx(dc,area.left,y,std::ptr::null_mut());LineTo(dc,area.right,y);
            text(dc,self.scale(20),y-self.scale(9),&value.to_string(),rgb(76,89,102));
        }
        text(dc,area.left,area.top-self.scale(27),"模型阶次",rgb(43,55,68));
        text(dc,area.left+self.scale(112),area.top-self.scale(27),"未稳定",rgb(135,145,154));
        text(dc,area.left+self.scale(196),area.top-self.scale(27),"连续稳定",rgb(0,127,119));
        text(dc,area.left+self.scale(310),area.top-self.scale(27),"已选择",rgb(198,52,99));
        let saved=SaveDC(dc);IntersectClipRect(dc,area.left,area.top,area.right+1,area.bottom+1);
        let old_brush=SelectObject(dc,GetStockObject(DC_BRUSH));
        for (index,pole) in self.identification.poles.iter().enumerate().filter(|(_,p)|p.frequency_hz>=self.range[0]&&p.frequency_hz<=self.range[1]){
            let [x,y]=pole_position(pole,self.range,order,area);let x=x.round()as i32;let y=y.round()as i32;
            let selected=self.selected.contains(&index);
            SetDCBrushColor(dc,if selected{rgb(198,52,99)}else if pole.stable{rgb(0,127,119)}else{rgb(173,181,189)});
            let radius=self.scale(if selected{5}else{3}).max(2);
            Ellipse(dc,x-radius,y-radius,x+radius+1,y+radius+1);
        }
        SelectObject(dc,old_brush);RestoreDC(dc,saved);SelectObject(dc,old_pen);DeleteObject(pen);
        text(dc,area.right-self.scale(68),area.bottom+self.scale(32),"频率 / Hz",rgb(76,89,102));
    }
    unsafe fn automac(&self,dc:HDC){
        let n=self.identification.modes.len();
        if n==0{text(dc,self.scale(32),self.scale(120),"尚无已拟合模态",rgb(76,89,102));return;}
        let (left,top,side)=self.matrix_area();
        text(dc,self.scale(16),self.scale(54),"AutoMAC",rgb(43,55,68));
        text(dc,self.scale(140),self.scale(54),"0.000",rgb(118,133,148));
        text(dc,self.scale(230),self.scale(54),"1.000",rgb(0,127,119));
        text(dc,self.scale(330),self.scale(54),"非对角项 > 0.98",rgb(198,52,99));
        for (i,row) in self.identification.automac.iter().enumerate(){
            let label=(i+1).to_string();
            text(dc,left+side*i as i32+side/2-self.scale(4),top-self.scale(24),&label,rgb(76,89,102));
            text(dc,left-self.scale(28),top+side*i as i32+side/2-self.scale(9),&label,rgb(76,89,102));
            for (j,value) in row.iter().enumerate(){
                let value=value.clamp(0.,1.);
                let color=if i!=j&&value>0.98{rgb(198,52,99)}else{
                    rgb((240.*(1.-value))as u32,(246.-119.*value)as u32,(250.-131.*value)as u32)};
                SetDCBrushColor(dc,color);
                let area=RECT{left:left+j as i32*side,top:top+i as i32*side,right:left+(j+1)as i32*side-1,bottom:top+(i+1)as i32*side-1};
                FillRect(dc,&area,GetStockObject(DC_BRUSH)as _);
                if side>=self.scale(52){
                    text(dc,area.left+self.scale(8),area.top+side/2-self.scale(9),&format!("{value:.3}"),
                        if value>0.65{rgb(255,255,255)}else{rgb(43,55,68)});
                }
            }
        }
    }
    unsafe fn paint(&mut self){
        let mut ps=std::mem::zeroed();let target=BeginPaint(self.hwnd,&mut ps);
        let mut bounds=std::mem::zeroed();GetClientRect(self.hwnd,&mut bounds);
        let dc=CreateCompatibleDC(target);let bitmap=CreateCompatibleBitmap(target,bounds.right.max(1),bounds.bottom.max(1));
        if dc==0||bitmap==0{if bitmap!=0{DeleteObject(bitmap);}if dc!=0{DeleteDC(dc);}EndPaint(self.hwnd,&ps);return;}
        let old_bitmap=SelectObject(dc,bitmap);let old_font=SelectObject(dc,self.font);
        SetBkMode(dc,TRANSPARENT as i32);SetDCBrushColor(dc,rgb(250,251,253));FillRect(dc,&bounds,GetStockObject(DC_BRUSH)as _);
        if self.view==0{self.stability(dc);}else{self.automac(dc);}
        let status=if self.view==1{
            if let Some((i,j))=self.cell{
                format!("模态 {} ({:.6} Hz) / {} ({:.6} Hz) · MAC {:.6}",i+1,self.identification.modes[i].frequency_hz,
                    j+1,self.identification.modes[j].frequency_hz,self.identification.automac[i][j])
            }else{format!("{} 个模态 · AutoMAC 保留完整复数振型",self.identification.modes.len())}
        }else if let Some(index)=self.hover{
            let pole=&self.identification.poles[index];
            format!("{:.6} Hz · 阻尼 {:.4}% · {} 阶 · 连续 {} 阶 · {}",pole.frequency_hz,pole.damping_ratio*100.,
                pole.order,pole.stable_count,pole.stability_reason)
        }else{format!("{} 个极点 · 连续稳定 {} 个 · 已选择 {} 个",self.identification.poles.len(),
            self.identification.poles.iter().filter(|p|p.stable).count(),self.selected.len())};
        SetTextColor(dc,rgb(43,55,68));
        let mut footer=RECT{left:self.scale(16),top:bounds.bottom-self.scale(34),right:bounds.right-self.scale(16),bottom:bounds.bottom};
        DrawTextW(dc,wide(&status).as_ptr(),-1,&mut footer,DT_SINGLELINE|DT_END_ELLIPSIS|DT_NOPREFIX);
        BitBlt(target,0,0,bounds.right,bounds.bottom,dc,0,0,SRCCOPY);
        SelectObject(dc,old_font);SelectObject(dc,old_bitmap);
        if let Some(path)=self.export.take(){
            if let Err(error)=crate::image_export::save_bitmap(dc,bitmap,bounds.right,bounds.bottom,&path){
                MessageBoxW(self.hwnd,wide(&error.to_string()).as_ptr(),wide("导出校核图像").as_ptr(),MB_OK|MB_ICONERROR);
            }
        }
        DeleteObject(bitmap);DeleteDC(dc);EndPaint(self.hwnd,&ps);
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
            let view=controls::add(hwnd,state.font,state.dpi,"COMBOBOX","",VIEW,WS_TABSTOP|CBS_DROPDOWNLIST as u32,12,12,240,180);
            controls::combo_items(view,&["稳定图","AutoMAC"].map(String::from),0);
            controls::add(hwnd,state.font,state.dpi,"BUTTON","拟合所选极点",FIT,WS_TABSTOP|BS_PUSHBUTTON as u32,266,12,148,28);
            controls::positioned_toolbar(hwnd,state.font,state.dpi,150,432,10,86,&[
                (RESET,STD_UNDO,"恢复完整频段"),(EXPORT,STD_FILESAVE,"导出当前校核 BMP 图像")]);0
        }
        WM_COMMAND=>{
            let result:Result<()>=(||{
                match wp&0xffff{
                    VIEW=>{state.view=SendMessageW(GetDlgItem(hwnd,VIEW as i32),CB_GETCURSEL,0,0).clamp(0,1)as usize;
                        EnableWindow(GetDlgItem(hwnd,FIT as i32),i32::from(state.view==0));}
                    FIT=>{
                        if state.selected.is_empty(){return Err(Error::Invalid("请在稳定图选择要拟合的极点".into()));}
                        state.result=Some(state.selected.iter().copied().collect());DestroyWindow(hwnd);return Ok(());
                    }
                    RESET=>{state.range=[state.identification.frequency_hz[0],*state.identification.frequency_hz.last().unwrap()];}
                    EXPORT=>{state.export=controls::choose_file(hwnd,true,"导出校核图像","BMP 图像\0*.bmp\0\0",
                        if state.view==0{"modal-stability.bmp"}else{"modal-automac.bmp"},"bmp")?;}
                    _=>{}
                }Ok(())
            })();
            if let Err(error)=result{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("模态稳定性与相关性").as_ptr(),MB_OK|MB_ICONERROR);}
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_LBUTTONDOWN=>{
            let x=(lp as i16)as i32;let y=((lp>>16)as i16)as i32;
            if state.view==0{
                let area=state.area();let hit=nearest_pole(&state.identification.poles,state.range,state.maximum_order(),area,[x,y],state.scale(10)as f64);
                if let Some(index)=hit{
                    if GetKeyState(VK_CONTROL as i32)>=0{state.selected.clear();}
                    if !state.selected.insert(index){state.selected.remove(&index);}
                    state.hover=Some(index);
                }else if x>=area.left&&x<=area.right&&y>=area.top&&y<=area.bottom{state.drag=Some(x);SetCapture(hwnd);}
            }else{state.cell=state.hit_cell(x,y);}
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_MOUSEMOVE=>{
            let x=(lp as i16)as i32;let y=((lp>>16)as i16)as i32;
            if state.view==0{state.hover=nearest_pole(&state.identification.poles,state.range,state.maximum_order(),state.area(),[x,y],state.scale(10)as f64);}
            else{state.cell=state.hit_cell(x,y);}
            InvalidateRect(hwnd,std::ptr::null(),0);0
        }
        WM_LBUTTONUP=>{
            if let Some(start)=state.drag.take(){
                ReleaseCapture();let end=(lp as i16)as i32;
                let minimum=state.identification.frequency_hz[0];let maximum=*state.identification.frequency_hz.last().unwrap();
                let a=state.frequency_at(start).clamp(minimum,maximum);let b=state.frequency_at(end).clamp(minimum,maximum);
                if (start-end).abs()>state.scale(8)&&(a-b).abs()>(maximum-minimum)*1e-6{state.range=[a.min(b),a.max(b)];}
                InvalidateRect(hwnd,std::ptr::null(),0);
            }0
        }
        WM_CAPTURECHANGED=>{state.drag=None;0}
        WM_GETMINMAXINFO=>{let info=&mut*(lp as *mut MINMAXINFO);info.ptMinTrackSize=POINT{x:state.scale(820),y:state.scale(480)};0}
        WM_SIZE=>{InvalidateRect(hwnd,std::ptr::null(),0);0}
        WM_PAINT=>{state.paint();0}
        WM_ERASEBKGND=>1,
        WM_CLOSE=>{DestroyWindow(hwnd);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,identification:Arc<Identification>)->Result<Option<Vec<usize>>>{
    let n=identification.modes.len();
    if identification.frequency_hz.len()<2||identification.automac.len()!=n
        ||identification.automac.iter().any(|row|row.len()!=n||row.iter().any(|v|!v.is_finite()||*v<0.||*v>1.+1e-10)){
        return Err(Error::Invalid("稳定图或 AutoMAC 结果维度无效".into()));
    }
    let range=[identification.frequency_hz[0],*identification.frequency_hz.last().unwrap()];
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeModalQuality");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_CROSS),lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{hwnd:0,font,dpi,identification,view:0,range,selected:BTreeSet::new(),
        hover:None,cell:None,drag:None,result:None,export:None}),closed:Cell::new(false)});
    let width=920*dpi/96;let height=560*dpi/96;let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let hwnd=CreateWindowExW(WS_EX_CONTROLPARENT,class.as_ptr(),wide("模态稳定性与相关性校核").as_ptr(),WS_OVERLAPPEDWINDOW,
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
    EnableWindow(owner,1);SetForegroundWindow(owner);let result=context.state.borrow_mut().result.take();Ok(result)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn picking_stability_points_respects_zoom_order_and_closest_distance(){
        let pole=|frequency,order,stable|Pole{frequency_hz:frequency,damping_ratio:0.02,order,stable_count:3,stable,
            frequency_change:None,damping_change:None,shape_mac:None,stability_reason:String::new(),vector:vec![],relative_contribution:1.};
        let rows=vec![pole(10.,4,false),pole(10.,6,true),pole(30.,4,true)];
        let area=RECT{left:100,top:100,right:500,bottom:300};
        assert_eq!(nearest_pole(&rows,[0.,40.],8,area,[200,150],8.),Some(1));
        assert_eq!(nearest_pole(&rows,[0.,40.],8,area,[200,200],8.),Some(0));
        assert_eq!(nearest_pole(&rows,[0.,40.],8,area,[201,220],8.),None);
        assert_eq!(nearest_pole(&rows,[20.,40.],8,area,[300,200],8.),Some(2));
        assert_eq!(nearest_pole(&rows,[20.,40.],8,area,[50,200],8.),None);
    }
}
