use crate::{controls::{self,wide},runtime::{Client,MimoRequest,MimoTarget,Request}};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::{coupling::{Direction, MatrixGroup},mimo::EstimateOptions,traces::TraceKind,Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Controls::*,Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

const OPEN:usize=101;
const SAVE:usize=102;
const EXPORT:usize=103;
const ASSEMBLE:usize=104;
const INPUT:usize=110;
const OUTPUT:usize=120;
const BLOCK:usize=130;
const OVERLAP:usize=131;
const FLOOR:usize=132;
const OPERATION:usize=133;
const EXECUTE:usize=134;
const CANCEL:usize=135;
const CLOSE:usize=136;
const WORKSPACE:usize=137;
const INFO:usize=138;
const STATUS:usize=139;
const PROGRESS:usize=140;
const SOURCE:usize=141;
const INPUT_PSD:usize=160;
const OUTPUT_PSD:usize=170;
const COUNT:usize=180;
const RATE:usize=181;
const SEED:usize=182;
const MATRIX_GROUP:usize=183;

struct State {
    client:Client,font:HFONT,dpi:i32,hwnd:HWND,toolbar:HWND,
    last_analysis:usize,channels:Vec<String>,last_error:Option<String>,
    psd_curves:Vec<(u64,String)>,
    last_operation:isize,
    synthesis_choices: Option<(bool, bool)>,
    closing:bool,workspace:bool,
}
struct Context { state:RefCell<State>,closed:Cell<bool> }
impl State {
    unsafe fn control(&self,id:usize)->HWND {GetDlgItem(self.hwnd,id as i32)}
    unsafe fn text(&self,id:usize)->String {controls::content(self.control(id))}
    unsafe fn add(&self,class:&str,text:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND {
        controls::add(self.hwnd,self.font,self.dpi,class,text,id,style,x,y,w,h)
    }
    unsafe fn channels(&self,base:usize)->Vec<usize> {
        (0..3).filter_map(|i|{
            let selected=SendMessageW(self.control(base+i),CB_GETCURSEL,0,0);
            (selected>0).then_some((selected-1)as usize)
        }).collect()
    }
    unsafe fn psd_target(&self, base: usize) -> Result<Vec<u64>> {
        let mut ids = Vec::new();
        let mut empty_axis = false;
        for i in 0..3 {
            let selected = SendMessageW(self.control(base + i), CB_GETCURSEL, 0, 0);
            if selected <= 0 {
                empty_axis = true;
            } else {
                if empty_axis {
                    return Err(Error::Invalid("PSD 请按轴顺序从第一行开始连续选择".into()));
                }
                let (id, _) = self.psd_curves.get((selected - 1) as usize)
                    .ok_or_else(|| Error::Invalid("目标 PSD 曲线已不存在".into()))?;
                ids.push(*id);
            }
        }
        Ok(ids)
    }
    unsafe fn number<T:std::str::FromStr>(&self,id:usize,label:&str)->Result<T> {
        self.text(id).trim().parse().map_err(|_|Error::Invalid(format!("{label}格式错误")))
    }
    unsafe fn refresh(&mut self) {
        let snapshot=self.client.snapshot();
        let identity=snapshot.analysis.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
        if identity!=self.last_analysis {
            let previous=self.channels.clone();
            self.channels=snapshot.analysis.as_ref().map_or_else(Vec::new,|v|v.channels.iter().map(|c|c.name.clone()).collect());
            let mut labels=vec!["(无)".into()];
            if let Some(analysis)=&snapshot.analysis {
                labels.extend(analysis.channels.iter().map(|c|format!("{} [{}]",c.name,c.unit)));
            }
            for base in [INPUT,OUTPUT] {
                for i in 0..3 {
                    let old=SendMessageW(self.control(base+i),CB_GETCURSEL,0,0);
                    let previous_name=if old>0{previous.get((old-1)as usize)}else{None};
                    let selection=previous_name.and_then(|name|self.channels.iter().position(|v|v==name)).map(|v|v+1)
                        .unwrap_or_else(||{
                            let index=if base==INPUT{i}else{i+3};
                            if index<self.channels.len(){index+1}else{0}
                        });
                    controls::combo_items(self.control(base+i),&labels,selection);
                }
            }
            self.last_analysis=identity;
        }
        let psd_curves: Vec<_> = snapshot.workspace.curves.iter()
            .filter(|curve| curve.trace == TraceKind::Psd)
            .map(|curve| (curve.id, format!("{} [{}]", curve.name, curve.unit))).collect();
        if self.psd_curves != psd_curves {
            let labels: Vec<_> = std::iter::once("(无)".to_owned())
                .chain(psd_curves.iter().map(|(_, label)| label.clone())).collect();
            for base in [INPUT_PSD, OUTPUT_PSD] {
                for i in 0..3 {
                    let combo = self.control(base + i);
                    let previous = SendMessageW(combo, CB_GETCURSEL, 0, 0);
                    let selection = previous.checked_sub(1).and_then(|index| self.psd_curves.get(index as usize))
                        .and_then(|(id, _)| psd_curves.iter().position(|entry| entry.0 == *id))
                        .map_or(0, |index| index + 1);
                    controls::combo_items(combo, &labels, selection);
                }
            }
            self.psd_curves = psd_curves;
        }
        let active=snapshot.busy||snapshot.running;
        let operation = SendMessageW(self.control(OPERATION), CB_GETCURSEL, 0, 0);
        let synthesis = operation == 4;
        if operation != self.last_operation {
            let choices = match operation {
                1 | 2 => vec!["时域通道".into(), "工作区 PSD".into()],
                3 => vec!["时域通道".into(), "存档实测互谱".into()],
                _ => vec!["时域通道".into()],
            };
            controls::combo_items(self.control(SOURCE), &choices, 0);
            if synthesis {
                if let Some(result) = &snapshot.mimo_result {
                    let rate = (2.1 * result.spectrum.frequencies.last().unwrap()).ceil();
                    SetWindowTextW(self.control(RATE), wide(&rate.to_string()).as_ptr());
                }
            }
            self.last_operation = operation;
        }
        let allow_psd = matches!(operation, 1 | 2);
        let alternate_source = SendMessageW(self.control(SOURCE), CB_GETCURSEL, 0, 0) == 1;
        let use_psd = allow_psd && alternate_source;
        let use_archive = operation == 3 && alternate_source;
        let has_inverse = snapshot.mimo_result.as_ref().is_some_and(|result| result.verification.is_some());
        let can_synthesize = |group| snapshot.mimo_result.as_ref().zip(snapshot.mimo_model.as_ref())
            .is_some_and(|(result, model)| result.can_synthesize(model, group));
        let can_synthesize_response = can_synthesize(MatrixGroup::Reconstructed);
        let synthesis_choices = (has_inverse, can_synthesize_response);
        if self.synthesis_choices != Some(synthesis_choices) {
            let mut labels = vec![if has_inverse { "反推输入".into() } else { "输出".into() }];
            if can_synthesize_response { labels.push("重建响应".into()); }
            controls::combo_items(self.control(MATRIX_GROUP), &labels, 0);
            self.synthesis_choices = Some(synthesis_choices);
        }
        for (id, visible) in [(SOURCE, !synthesis), (MATRIX_GROUP, synthesis)] {
            let control = self.control(id);
            if (GetWindowLongPtrW(control, GWL_STYLE) & WS_VISIBLE as isize != 0) != visible {
                ShowWindow(control, if visible { SW_SHOWNA } else { SW_HIDE });
            }
        }
        EnableWindow(self.control(MATRIX_GROUP), i32::from(!active && synthesis && can_synthesize_response));
        for id in [OPEN,SAVE,EXPORT] {
            let enabled=!active&&match id{SAVE=>snapshot.mimo_model.is_some(),EXPORT=>snapshot.mimo_result.is_some(),_=>true};
            SendMessageW(self.toolbar,TB_ENABLEBUTTON,id,isize::from(enabled));
        }
        EnableWindow(self.control(ASSEMBLE), i32::from(!active && !synthesis && snapshot.workspace.curves.iter()
            .any(|curve| curve.trace == TraceKind::Frf)));
        for (time_base, psd_base) in [(INPUT, INPUT_PSD), (OUTPUT, OUTPUT_PSD)] {
            let relevant = !synthesis && (operation == 0 || (operation == 1) == (time_base == INPUT));
            for i in 0..3 {
                let time_combo = self.control(time_base + i);
                let psd_combo = self.control(psd_base + i);
                for (combo, visible) in [(time_combo, !use_psd), (psd_combo, use_psd)] {
                    if (GetWindowLongPtrW(combo, GWL_STYLE) & WS_VISIBLE as isize != 0) != visible {
                        ShowWindow(combo, if visible { SW_SHOWNA } else { SW_HIDE });
                    }
                }
                EnableWindow(time_combo, i32::from(!active && relevant && !use_psd));
                EnableWindow(psd_combo, i32::from(!active && relevant && use_psd));
            }
        }
        for id in [BLOCK,OVERLAP,FLOOR,OPERATION,EXECUTE,WORKSPACE] {EnableWindow(self.control(id),i32::from(!active));}
        for id in [BLOCK, OVERLAP, FLOOR, COUNT, RATE, SEED] {
            let visible = synthesis == matches!(id, COUNT | RATE | SEED);
            for control in [self.control(id), self.control(id + 100)] {
                if (GetWindowLongPtrW(control, GWL_STYLE) & WS_VISIBLE as isize != 0) != visible {
                    ShowWindow(control, if visible { SW_SHOWNA } else { SW_HIDE });
                }
            }
            EnableWindow(self.control(id), i32::from(visible && !active));
        }
        EnableWindow(self.control(SOURCE), i32::from(!active && (allow_psd || operation == 3)));
        let has_target = if use_psd { !self.psd_curves.is_empty() } else if use_archive {
            snapshot.datasets.iter().any(|entry| Some(entry.id) == snapshot.active_dataset && !entry.archived_spectra.is_empty())
        } else { snapshot.analysis.is_some() };
        let executable = if synthesis {
            can_synthesize(MatrixGroup::Primary) || can_synthesize_response
        } else {
            has_target && (operation == 0 || snapshot.mimo_model.as_ref().is_some_and(|model| {
                model.has_complete_phase() || operation == 2 || (operation == 1 && use_psd)
            }))
        };
        EnableWindow(self.control(EXECUTE), i32::from(!active && executable));
        EnableWindow(self.control(CANCEL),i32::from(active));
        SendMessageW(self.control(PROGRESS),PBM_SETMARQUEE,usize::from(active),80);
        let info=if let Some(model)=&snapshot.mimo_model {
            let source = model.estimate.as_ref().map_or_else(|| format!("FRF 组装 / {} 条", model.transfer_sources.len()),
                |estimate| format!("{} 点 / {} 段", estimate.block_size, estimate.segments));
            let phase = if model.has_complete_phase() { "" } else { " · 含仅幅值 FRF，仅支持独立 PSD" };
            format!("{}：{} → {}；{}{phase}\r\n输入 [{}]   输出 [{}]",model.title,
                model.input_names.join(", "),model.output_names.join(", "),source,
                model.input_units.join(", "),model.output_units.join(", "))
        }else{"尚未建立耦合模型".into()};
        SetWindowTextW(self.control(INFO),wide(&info).as_ptr());
        SetWindowTextW(self.control(STATUS),wide(&snapshot.status).as_ptr());
        if snapshot.error!=self.last_error {
            self.last_error=snapshot.error.clone();
            if let Some(error)=&self.last_error {MessageBoxW(self.hwnd,wide(error).as_ptr(),wide("三轴耦合").as_ptr(),MB_OK|MB_ICONERROR);}
        }
        if self.closing&&!active {KillTimer(self.hwnd,1);DestroyWindow(self.hwnd);}
    }
    unsafe fn command(&mut self,id:usize)->Result<()> {
        match id {
            ASSEMBLE => {
                let workspace = self.client.snapshot().workspace;
                let options = EstimateOptions { block_size: self.number(BLOCK,"分段点数")?,
                    overlap_percent: self.number(OVERLAP,"重叠率")?, regularization_floor: self.number(FLOOR,"正则化")? };
                if let Some(request) = crate::mimo_transfer::show(self.hwnd, self.font, self.dpi, &workspace, options)? {
                    self.client.request(Request::Mimo(request));
                }
            }
            OPEN|SAVE|EXPORT=>{
                if let Some(path)=controls::choose_file(self.hwnd,id!=OPEN,
                    match id{OPEN=>"打开耦合模型",SAVE=>"保存耦合模型",_=>"导出矩阵和校核结果"},
                    "耦合模型 / 矩阵\0*.json\0所有文件\0*.*\0\0",
                    match id{SAVE=>"coupling.json",EXPORT=>"mimo-matrix.json",_=>""},"json")? {
                    let request=match id{OPEN=>MimoRequest::Open{path},SAVE=>MimoRequest::Save{path},_=>MimoRequest::SaveResult{path}};
                    self.client.request(Request::Mimo(request));
                }
            }
            EXECUTE=>{
                let operation=SendMessageW(self.control(OPERATION),CB_GETCURSEL,0,0);
                if operation == 4 {
                    self.client.request(Request::Mimo(MimoRequest::Synthesize {
                        group: if SendMessageW(self.control(MATRIX_GROUP), CB_GETCURSEL, 0, 0) == 1 {
                            MatrixGroup::Reconstructed
                        } else {
                            MatrixGroup::Primary
                        },
                        sample_rate: self.number(RATE, "采样率")?,
                        count: self.number(COUNT, "点数")?,
                        seed: self.number(SEED, "随机种子")?,
                    }));
                    return Ok(());
                }
                let floor=self.number(FLOOR,"正则化")?;
                let request=if operation==0 {
                    MimoRequest::Estimate{inputs:self.channels(INPUT),outputs:self.channels(OUTPUT),
                        options:EstimateOptions{block_size:self.number(BLOCK,"分段点数")?,
                            overlap_percent:self.number(OVERLAP,"重叠率")?,regularization_floor:floor}}
                }else {
                    let alternate = SendMessageW(self.control(SOURCE), CB_GETCURSEL, 0, 0) == 1;
                    let target = if operation == 3 && alternate {
                        MimoTarget::ArchivedChannels(self.channels(OUTPUT))
                    } else if matches!(operation, 1 | 2) && alternate {
                        MimoTarget::workspace_psd(self.psd_target(if operation == 1 { INPUT_PSD } else { OUTPUT_PSD })?)
                    } else {
                        MimoTarget::Channels(self.channels(if operation == 1 { INPUT } else { OUTPUT }))
                    };
                    MimoRequest::Evaluate{target,
                        direction:match operation{1=>Direction::Forward,2=>Direction::InverseIndependent,_=>Direction::Inverse},floor}
                };
                self.client.request(Request::Mimo(request));
            }
            CANCEL=>self.client.request(Request::Stop),
            WORKSPACE=>{self.workspace=true;self.closing=true;self.refresh();}
            CLOSE=>{self.closing=true;if self.client.snapshot().busy{self.client.request(Request::Stop);}self.refresh();}
            _=>{}
        }
        Ok(())
    }
    unsafe fn build(&mut self) {
        self.toolbar=controls::toolbar(self.hwnd,self.font,self.dpi,150,&[
            (OPEN,STD_FILEOPEN,"打开耦合模型"),(SAVE,STD_FILESAVE,"保存耦合模型"),(EXPORT,STD_COPY,"导出矩阵和校核结果")]);
        self.add("BUTTON","从 FRF 建立模型…",ASSEMBLE,WS_TABSTOP|BS_PUSHBUTTON as u32,524,43,176,30);
        self.add("STATIC","输入 / 基底",0,0,16,48,300,24);
        self.add("STATIC","输出 / 顶部",0,0,368,48,148,24);
        for base in [INPUT,OUTPUT] {
            let x=if base==INPUT{16}else{368};
            for i in 0..3 {
                self.add("STATIC",["X","Y","Z"][i],0,0,x,84+i as i32*38,24,24);
                self.add("COMBOBOX","",base+i,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,x+32,78+i as i32*38,300,240);
                let psd_base = if base == INPUT { INPUT_PSD } else { OUTPUT_PSD };
                let combo = self.add("COMBOBOX", "", psd_base + i, WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                    x + 32, 78 + i as i32 * 38, 300, 240);
                controls::combo_items(combo, &["(无)".into()], 0);
            }
        }
        for (label,id,x,value) in [("分段点数",BLOCK,16,"2048"),("重叠率 / %",OVERLAP,252,"50"),
            ("正则化",FLOOR,488,"0.000000001"),("采样率 / Hz",RATE,16,"4096"),
            ("点数",COUNT,252,"16384"),("随机种子",SEED,488,"0")] {
            self.add("STATIC",label,id+100,0,x,210,160,24);
            self.add("EDIT",value,id,WS_TABSTOP|ES_AUTOHSCROLL as u32,x,238,210,28);
        }
        let combo=self.add("COMBOBOX","",OPERATION,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,16,282,322,220);
        controls::combo_items(combo,&["估计联合传递矩阵","输入 PSD → 输出 PSD","目标 PSD → 输入 PSD（独立输入）",
            "目标 PSD → 输入 PSD（完整相关矩阵）","PSD 矩阵 → 合成时程"].map(String::from),0);
        let source = self.add("COMBOBOX", "", SOURCE, WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            350, 282, 118, 120);
        SendMessageW(source, CB_SETDROPPEDWIDTH, (150 * self.dpi / 96) as usize, 0);
        self.add("COMBOBOX", "", MATRIX_GROUP, WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
            350, 282, 118, 120);
        self.add("BUTTON","计算",EXECUTE,WS_TABSTOP|BS_DEFPUSHBUTTON as u32,488,282,100,30);
        self.add("BUTTON","取消计算",CANCEL,WS_TABSTOP|BS_PUSHBUTTON as u32,600,282,100,30);
        self.add("STATIC","",INFO,0,16,328,684,56);
        self.add("msctls_progress32","",PROGRESS,PBS_MARQUEE,16,394,684,12);
        self.add("STATIC","",STATUS,0x00004000,16,420,440,28);
        self.add("BUTTON","查看曲线",WORKSPACE,WS_TABSTOP|BS_PUSHBUTTON as u32,488,420,100,30);
        self.add("BUTTON","关闭",CLOSE,WS_TABSTOP|BS_PUSHBUTTON as u32,600,420,100,30);
        self.refresh();SetTimer(self.hwnd,1,80,None);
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
    let Ok(mut state)=context.state.try_borrow_mut() else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message {
        WM_CREATE=>{state.hwnd=hwnd;state.build();0}
        WM_TIMER=>{state.refresh();0}
        WM_COMMAND=>{
            let id = wp & 0xffff;
            if matches!(id, OPERATION | SOURCE) && (wp >> 16) as u32 == CBN_SELCHANGE {
                state.refresh();
            } else if let Err(error)=state.command(id) {
                MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("三轴耦合").as_ptr(),MB_OK|MB_ICONERROR);
            }
            0
        }
        WM_CLOSE=>{let _=state.command(CLOSE);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,client:Client)->Result<bool> {
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeMimo");
    let window_class=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&window_class)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS {return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{client,font,dpi,hwnd:0,toolbar:0,
        last_analysis:usize::MAX,channels:vec![],last_error:None,psd_curves:vec![],last_operation:-1,synthesis_choices:None,
        closing:false,workspace:false}),closed:Cell::new(false)});
    let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let width=738*dpi/96;let height=506*dpi/96;
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("三轴耦合 / MIMO").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU,((bounds.left+bounds.right-width)/2).max(0),
        ((bounds.top+bounds.bottom-height)/2).max(0),width,height,owner,0,instance,context.as_ref()as *const Context as *const c_void);
    if hwnd==0 {return Err(std::io::Error::last_os_error().into());}
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
    let mut message=std::mem::zeroed();
    while !context.closed.get() {
        let result=GetMessageW(&mut message,0,0,0);
        if result<=0 {
            DestroyWindow(hwnd);EnableWindow(owner,1);
            if result==0 {PostQuitMessage(message.wParam as i32);} else{return Err(std::io::Error::last_os_error().into());}
            break;
        }
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner,1);SetForegroundWindow(owner);
    let workspace=context.state.borrow().workspace;Ok(workspace)
}
