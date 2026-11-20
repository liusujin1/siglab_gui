use crate::controls::{self,wide};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::{excitation, Error, ExcitationConfig, Frame, Result, SessionConfig};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow,InvalidateRect},
    System::LibraryLoader::GetModuleHandleW,UI::{Controls::*,Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

const TABS:usize=10;
const MODE:usize=100;const SOURCE:usize=101;const THRESHOLD_MODE:usize=102;const LEVEL:usize=103;
const DELAY:usize=104;const TIMEOUT:usize=105;const REFERENCE:usize=106;const RESPONSES:usize=107;const OVERLAP:usize=108;
const AVG_MODE:usize=120;const COUNT:usize=121;const ALPHA:usize=122;const MODAL:usize=123;
const ZERO_PADDING: usize = 132;
const FORCE_WINDOW:usize=124;const FORCE_FRACTION:usize=125;const EXP_WINDOW:usize=126;const EXP_DECAY:usize=127;
const DOUBLE:usize=128;const DOUBLE_THRESHOLD:usize=129;const DOUBLE_DELAY:usize=130;const OVERLOAD:usize=131;
const SMART:usize=140;const AUTO_RANGE:usize=141;const INITIAL_LEVEL:usize=142;const TOLERANCE:usize=143;
const MIN_FREQ:usize=144;const MAX_FREQ:usize=145;const FORCE_LIMIT:usize=146;const FORCE_MIN:usize=147;
const FORCE_MAX:usize=148;const CRITERIA:usize=149;
const UNIT:usize=200;const FACTOR:usize=210;const PER_EU:usize=220;const RANGE:usize=230;const DB_REF:usize=240;
const CHANNEL_LABEL: usize = 250;
const EXCITATION_ENABLE: usize = 300;
const EXCITATION_MODE: usize = 301;
const EXCITATION_AMPLITUDE: usize = 302;
const EXCITATION_OFFSET: usize = 303;
const EXCITATION_TONE: usize = 304;
const EXCITATION_START: usize = 305;
const EXCITATION_STOP: usize = 306;
const EXCITATION_SEED: usize = 307;
const EXCITATION_EXPORT: usize = 308;
const RECORD_FORMAT: usize = 320;
const RECORD_SECONDS: usize = 321;
const DC_ENABLE: usize = 330;
const DC_CUTOFF: usize = 340;
const RESET:usize=3;
const TRIGGER_MODES:[&str;5]=["Off (Free Run)","Every Frame","First Frame","Manual Arm","1st-Manual Arm"];
const AVG_MODES:[&str;4]=["linear","exponential","peak","off"];
const PER_MODES:[&str;5]=["/Volt","/mV","/uV","/kV","off"];

struct State{
    session:SessionConfig,result:Option<SessionConfig>,hwnd:HWND,font:HFONT,dpi:i32,
    controls:Vec<(usize,HWND)>,page:usize,
}
struct Context{state:RefCell<State>,closed:Cell<bool>}
impl State{
    unsafe fn control(&self,id:usize)->HWND{GetDlgItem(self.hwnd,id as i32)}
    unsafe fn add(&mut self,page:usize,class:&str,text:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND{
        let control=controls::add(self.hwnd,self.font,self.dpi,class,text,id,style,x,y,w,h);
        self.controls.push((page,control));control
    }
    unsafe fn entry(&mut self,page:usize,label:&str,id:usize,x:i32,y:i32){
        self.add(page,"STATIC",label,0,0,x,y+4,156,24);
        self.add(page,"EDIT","",id,WS_TABSTOP|ES_AUTOHSCROLL as u32,x+158,y,176,28);
    }
    unsafe fn combo(&mut self,page:usize,label:&str,id:usize,x:i32,y:i32,items:&[&str]){
        self.add(page,"STATIC",label,0,0,x,y+4,156,24);
        let control=self.add(page,"COMBOBOX","",id,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,x+158,y,176,220);
        controls::combo_items(control,&items.iter().map(|v|v.to_string()).collect::<Vec<_>>(),0);
    }
    unsafe fn check(&mut self,page:usize,label:&str,id:usize,x:i32,y:i32){
        self.add(page,"BUTTON",label,id,WS_TABSTOP|BS_AUTOCHECKBOX as u32,x,y,334,28);
    }
    unsafe fn text(&self,id:usize)->String{controls::content(self.control(id))}
    unsafe fn number(&self,id:usize,label:&str)->Result<f64>{
        let value=self.text(id).trim().parse::<f64>().map_err(|_|Error::Invalid(format!("{label}格式错误")))?;
        if !value.is_finite(){return Err(Error::Invalid(format!("{label}必须是有限数值")));}
        Ok(value)
    }
    unsafe fn checked(&self,id:usize)->bool{SendMessageW(self.control(id),BM_GETCHECK,0,0)==BST_CHECKED as isize}
    unsafe fn selected(&self,id:usize)->usize{SendMessageW(self.control(id),CB_GETCURSEL,0,0).max(0)as usize}
    unsafe fn select(&self,id:usize,index:usize){SendMessageW(self.control(id),CB_SETCURSEL,index,0);}
    unsafe fn set_text(&self,id:usize,text:&str){SetWindowTextW(self.control(id),wide(text).as_ptr());}
    unsafe fn set(&mut self){
        let config=&self.session.acquisition;
        let enabled=config.trigger.enabled;
        self.select(MODE,if enabled{TRIGGER_MODES.iter().position(|v|v.eq_ignore_ascii_case(&config.trigger.mode)
            ||(*v=="First Frame"&&config.trigger.mode.eq_ignore_ascii_case("1st frame"))).unwrap_or(0)}else{0});
        let names=self.session.ai_channels.iter().map(|c|c.name.as_str()).collect::<Vec<_>>();
        self.select(SOURCE,names.iter().position(|v|Some(*v)==config.trigger.source.rsplit('/').next()).unwrap_or(0));
        self.select(REFERENCE,names.iter().position(|v|**v==config.reference_channel).unwrap_or(0));
        self.select(THRESHOLD_MODE,usize::from(config.trigger.level_percent.is_some()));
        self.set_text(LEVEL,&config.trigger.level_percent.unwrap_or(config.trigger.level.abs()).to_string());
        self.set_text(DELAY,&config.trigger.pretrigger_samples.to_string());self.set_text(TIMEOUT,&config.trigger.timeout_seconds.to_string());
        self.set_text(RESPONSES,&config.response_channels.join(", "));self.set_text(OVERLAP,&config.overlap_percent.to_string());
        self.select(AVG_MODE,AVG_MODES.iter().position(|v|*v==config.averaging.mode).unwrap_or(0));
        for (id,value) in [(COUNT,config.averaging.count as f64),(ALPHA,config.averaging.exponential_alpha),
            (FORCE_FRACTION,config.modal.force_window_fraction*100.),(EXP_DECAY,config.modal.exponential_decay_fraction*100.),
            (DOUBLE_THRESHOLD,if config.modal.double_hit_threshold<=1.{config.modal.double_hit_threshold*100.}else{config.modal.double_hit_threshold}),
            (DOUBLE_DELAY,config.modal.double_hit_delay_fraction*100.),(INITIAL_LEVEL,config.modal.smart_hit_initial_trigger_v),
            (TOLERANCE,config.modal.smart_hit_tolerance*100.),(MIN_FREQ,config.modal.smart_hit_min_hz),(MAX_FREQ,config.modal.smart_hit_max_hz),
            (FORCE_MIN,config.modal.smart_hit_force_min),(FORCE_MAX,config.modal.smart_hit_force_max)]{self.set_text(id,&value.to_string());}
        for (id,on) in [(ZERO_PADDING, config.zero_padding),(MODAL,config.modal.enabled),(FORCE_WINDOW,config.modal.force_window_enabled),
            (EXP_WINDOW,config.modal.exponential_window_enabled),(DOUBLE,config.modal.reject_double_hit),(OVERLOAD,config.modal.reject_overload),
            (SMART,config.modal.smart_hit_enabled),(AUTO_RANGE,config.modal.smart_hit_auto_range_enabled),(FORCE_LIMIT,config.modal.smart_hit_force_limits)]{
            SendMessageW(self.control(id),BM_SETCHECK,if on{BST_CHECKED}else{BST_UNCHECKED}as usize,0);
        }
        SendMessageW(self.control(CRITERIA),LB_RESETCONTENT,0,0);
        for (index,channel) in self.session.ai_channels.iter().enumerate(){
            SendMessageW(self.control(CRITERIA),LB_ADDSTRING,0,wide(&channel.name).as_ptr()as isize);
            let selected=channel.enabled&&channel.name!=config.reference_channel
                &&(config.response_channels.is_empty()||config.response_channels.contains(&channel.name))
                &&config.modal.smart_hit_response_channels.as_ref().map_or(true,|v|v.contains(&channel.name));
            SendMessageW(self.control(CRITERIA),LB_SETSEL,usize::from(selected),index as isize);
            self.set_text(UNIT+index,&channel.engineering_unit);self.set_text(FACTOR+index,&channel.sensitivity.to_string());
            self.select(PER_EU+index,PER_MODES.iter().position(|v|v.eq_ignore_ascii_case(&channel.per_eu_mode)).unwrap_or(0));
            self.set_text(RANGE+index,&channel.full_scale.to_string());self.set_text(DB_REF+index,&channel.db_reference.to_string());
            self.set_text(CHANNEL_LABEL + index, &channel.label);
            SendMessageW(self.control(DC_ENABLE + index), BM_SETCHECK,
                if channel.dc_removal_enabled { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
            self.set_text(DC_CUTOFF + index, &channel.dc_removal_cutoff_hz.to_string());
        }
        let signal = &config.excitation;
        SendMessageW(self.control(EXCITATION_ENABLE), BM_SETCHECK,
            if signal.enabled { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
        self.select(EXCITATION_MODE, excitation::MODES.iter().position(|mode| *mode == signal.mode).unwrap_or(0));
        for (id, value) in [(EXCITATION_AMPLITUDE, signal.amplitude), (EXCITATION_OFFSET, signal.offset),
            (EXCITATION_TONE, signal.tone_hz), (EXCITATION_START, signal.chirp_start_hz),
            (EXCITATION_STOP, signal.chirp_stop_hz)] {
            self.set_text(id, &value.to_string());
        }
        self.set_text(EXCITATION_SEED, &signal.random_seed.to_string());
        self.select(RECORD_FORMAT, usize::from(config.recording.format == vna_core::RecordingFormat::Text));
        self.set_text(RECORD_SECONDS, &config.recording.segment_seconds.to_string());
        self.enable_fields();
    }
    unsafe fn enable_fields(&self){
        let triggered=self.selected(MODE)>0;
        for id in [SOURCE,THRESHOLD_MODE,LEVEL,DELAY,TIMEOUT]{EnableWindow(self.control(id),i32::from(triggered));}
        EnableWindow(self.control(ALPHA),i32::from(self.selected(AVG_MODE)==1));
        for (toggle,fields) in [(MODAL,&[FORCE_WINDOW,EXP_WINDOW][..]),(FORCE_WINDOW,&[FORCE_FRACTION][..]),
            (EXP_WINDOW,&[EXP_DECAY][..]),(DOUBLE,&[DOUBLE_THRESHOLD,DOUBLE_DELAY][..]),
            (SMART,&[AUTO_RANGE,INITIAL_LEVEL,TOLERANCE,MIN_FREQ,MAX_FREQ,FORCE_LIMIT,FORCE_MIN,FORCE_MAX,CRITERIA][..]) ]{
            for id in fields{EnableWindow(self.control(*id),i32::from(self.checked(toggle)));}
        }
        for id in [FORCE_MIN,FORCE_MAX]{EnableWindow(self.control(id),i32::from(self.checked(SMART)&&self.checked(FORCE_LIMIT)));}
        EnableWindow(self.control(INITIAL_LEVEL),i32::from(self.checked(SMART)&&self.checked(AUTO_RANGE)));
        EnableWindow(self.control(FORCE_FRACTION),i32::from(self.checked(MODAL)&&self.checked(FORCE_WINDOW)));
        EnableWindow(self.control(EXP_DECAY),i32::from(self.checked(MODAL)&&self.checked(EXP_WINDOW)));
        let mode = self.selected(EXCITATION_MODE);
        for (id, enabled) in [(EXCITATION_AMPLITUDE, mode != 0), (EXCITATION_TONE, mode == 1),
            (EXCITATION_START, mode == 2), (EXCITATION_STOP, mode == 2), (EXCITATION_SEED, mode == 3)] {
            EnableWindow(self.control(id), i32::from(enabled));
        }
        for index in 0..self.session.ai_channels.len() {
            EnableWindow(self.control(DC_CUTOFF + index), i32::from(self.checked(DC_ENABLE + index)));
        }
    }
    unsafe fn excitation(&self) -> Result<ExcitationConfig> {
        let mut signal = self.session.acquisition.excitation.clone();
        signal.enabled = self.checked(EXCITATION_ENABLE);
        signal.mode = excitation::MODES[self.selected(EXCITATION_MODE)].into();
        signal.offset = self.number(EXCITATION_OFFSET, "偏置")?;
        if signal.mode != "external" {
            signal.amplitude = self.number(EXCITATION_AMPLITUDE, "幅值")?;
        }
        match signal.mode.as_str() {
            "tone" => signal.tone_hz = self.number(EXCITATION_TONE, "正弦频率")?,
            "chirp" => {
                signal.chirp_start_hz = self.number(EXCITATION_START, "扫频起点")?;
                signal.chirp_stop_hz = self.number(EXCITATION_STOP, "扫频终点")?;
            }
            "random" => {
                signal.random_seed = self.text(EXCITATION_SEED).trim().parse()
                    .map_err(|_| Error::Invalid("随机种子必须是 0 到 18446744073709551615 的整数".into()))?;
            }
            _ => {}
        }
        Ok(signal)
    }
    unsafe fn export_excitation(&self) -> Result<()> {
        let config = &self.session.acquisition;
        let signal = self.excitation()?;
        let values = excitation::generate(&signal, config.sample_rate, config.frame_size)?;
        if let Some(path) = controls::choose_file(self.hwnd, true, "导出激励波形",
            "CSV\0*.csv\0\0", "excitation.csv", "csv")? {
            let frame = Frame {
                sample_rate: config.sample_rate, channel_names: vec!["excitation [V]".into()],
                volts: vec![values], frame_index: 0, start_unix_ns: 0, metadata: Default::default(),
            };
            vna_formats::text::write_csv(&path, &frame)?;
        }
        Ok(())
    }
    unsafe fn read(&self)->Result<SessionConfig>{
        let mut session=self.session.clone();
        let names=session.ai_channels.iter().map(|c|c.name.clone()).collect::<Vec<_>>();
        let config=&mut session.acquisition;
        config.recording.format = if self.selected(RECORD_FORMAT) == 1 {
            vna_core::RecordingFormat::Text
        } else { vna_core::RecordingFormat::Binary };
        config.recording.segment_seconds = self.number(RECORD_SECONDS, "分段时长")?;
        let mode=self.selected(MODE);config.trigger.enabled=mode!=0;config.trigger.mode=TRIGGER_MODES[mode].into();
        config.trigger.source=names[self.selected(SOURCE)].clone();config.reference_channel=names[self.selected(REFERENCE)].clone();
        let level=self.number(LEVEL,"触发阈值")?;
        config.trigger.level=level.abs();config.trigger.level_percent=(self.selected(THRESHOLD_MODE)==1).then_some(level);
        let delay=self.number(DELAY,"Delay")?;
        if delay.fract()!=0.||!(-99. ..=100.).contains(&delay){return Err(Error::Invalid("Delay 必须是 -99 到 100 的整数百分比".into()));}
        config.trigger.pretrigger_samples=delay as i64;config.trigger.timeout_seconds=self.number(TIMEOUT,"触发超时")?;
        config.response_channels=self.text(RESPONSES).split([',','，',';','；']).map(str::trim).filter(|v|!v.is_empty()).map(String::from).collect();
        if config.response_channels.iter().any(|v|!names.contains(v)||*v==config.reference_channel){
            return Err(Error::Invalid("响应通道需为已有通道名，且不能包含参考通道".into()));
        }
        let overlap=self.number(OVERLAP,"重叠")?;
        if overlap.fract()!=0.||!(0. ..=100.).contains(&overlap){return Err(Error::Invalid("重叠需为 0 到 100 的整数百分比（100 为最大重叠档）".into()));}
        config.overlap_percent=overlap as u32;
        config.excitation = self.excitation()?;
        if config.excitation.enabled {
            excitation::validate(&config.excitation, config.sample_rate, config.frame_size)?;
        }
        config.averaging.mode=AVG_MODES[self.selected(AVG_MODE)].into();
        config.zero_padding = self.checked(ZERO_PADDING);
        let count=self.number(COUNT,"平均次数")?;
        if count.fract()!=0.||!(1. ..=1_000_000.).contains(&count){return Err(Error::Invalid("平均次数需为 1 到 1000000 的整数".into()));}
        config.averaging.count=count as usize;config.averaging.exponential_alpha=self.number(ALPHA,"指数平均 α")?;
        if !(0. ..=1.).contains(&config.averaging.exponential_alpha){return Err(Error::Invalid("指数平均 α 必须在 0 到 1 之间".into()));}
        config.modal.enabled=self.checked(MODAL);config.modal.force_window_enabled=self.checked(FORCE_WINDOW);
        config.modal.force_window_fraction=self.number(FORCE_FRACTION,"力窗长度")?/100.;
        config.modal.exponential_window_enabled=self.checked(EXP_WINDOW);config.modal.exponential_decay_fraction=self.number(EXP_DECAY,"指数窗末值")?/100.;
        config.modal.reject_double_hit=self.checked(DOUBLE);config.modal.double_hit_threshold=self.number(DOUBLE_THRESHOLD,"双击阈值")?/100.;
        config.modal.double_hit_delay_fraction=self.number(DOUBLE_DELAY,"双击间隔")?/100.;config.modal.reject_overload=self.checked(OVERLOAD);
        config.modal.smart_hit_enabled=self.checked(SMART);config.modal.smart_hit_auto_range_enabled=self.checked(AUTO_RANGE);
        config.modal.smart_hit_initial_trigger_v=self.number(INITIAL_LEVEL,"首锤捕获阈值")?;
        config.modal.smart_hit_tolerance=self.number(TOLERANCE,"一致性容差")?/100.;
        config.modal.smart_hit_min_hz=self.number(MIN_FREQ,"判定下限")?;config.modal.smart_hit_max_hz=self.number(MAX_FREQ,"判定上限")?;
        config.modal.smart_hit_force_limits=self.checked(FORCE_LIMIT);config.modal.smart_hit_force_min=self.number(FORCE_MIN,"力峰值下限")?;
        config.modal.smart_hit_force_max=self.number(FORCE_MAX,"力峰值上限")?;
        config.modal.smart_hit_response_channels=Some((0..names.len()).filter(|i|SendMessageW(self.control(CRITERIA),LB_GETSEL,*i,0)>0)
            .map(|i|names[i].clone()).collect());
        for (index,channel) in session.ai_channels.iter_mut().enumerate(){
            channel.engineering_unit=self.text(UNIT+index).trim().into();channel.sensitivity=self.number(FACTOR+index,"通道灵敏度")?;
            channel.per_eu_mode=PER_MODES[self.selected(PER_EU+index)].into();channel.full_scale=self.number(RANGE+index,"通道量程")?;
            if channel.full_scale<=0.{return Err(Error::Invalid("通道量程必须大于 0 V".into()));}
            channel.db_reference=self.number(DB_REF+index,"dB 参考")?;
            if channel.db_reference<=0.{return Err(Error::Invalid("dB 参考必须大于零".into()));}
            channel.label = self.text(CHANNEL_LABEL + index).trim().to_owned();
            if channel.label.starts_with('~') || channel.label.ends_with('~') {
                return Err(Error::Invalid("通道显示名称不能以 ~ 开头或结尾".into()));
            }
            let dc_enabled = self.checked(DC_ENABLE + index);
            let cutoff = if dc_enabled { self.number(DC_CUTOFF + index, "去直流截止频率")? }
                else { channel.dc_removal_cutoff_hz };
            if dc_enabled && (cutoff <= 0.0 || cutoff >= config.sample_rate / 2.0) {
                return Err(Error::Invalid(format!("{} 去直流截止频率必须介于 0 和采样率的一半之间", channel.name)));
            }
            if dc_enabled != channel.dc_removal_enabled || cutoff != channel.dc_removal_cutoff_hz {
                channel.dc_removal_configured = true;
            }
            channel.dc_removal_enabled = dc_enabled;
            channel.dc_removal_cutoff_hz = cutoff;
        }
        let mut labels = std::collections::HashSet::new();
        for channel in session.ai_channels.iter().filter(|channel| channel.enabled) {
            if !labels.insert(channel.display_name()) {
                return Err(Error::Invalid("启用通道的显示名称不能重复".into()));
            }
        }
        // Validate with the same normalization as the actual Average start, but
        // retain the user's percentage/bootstrap settings until acquisition.
        vna_core::impact::prepare_session(session.clone(),true)?;
        Ok(session)
    }
    unsafe fn page(&mut self,page:usize){
        self.page=page;
        for (index,control) in &self.controls{ShowWindow(*control,if *index==page{SW_SHOW}else{SW_HIDE});}
        self.enable_fields();InvalidateRect(self.hwnd,std::ptr::null(),1);
    }
    unsafe fn build(&mut self){
        let init=INITCOMMONCONTROLSEX{dwSize:std::mem::size_of::<INITCOMMONCONTROLSEX>()as u32,dwICC:ICC_TAB_CLASSES};
        InitCommonControlsEx(&init);
        let tabs=controls::add(self.hwnd,self.font,self.dpi,"SysTabControl32","",TABS,WS_TABSTOP|WS_CLIPSIBLINGS,12,12,728,432);
        for (index,label) in ["触发与通道选择","平均与模态窗","智能选锤","通道校准","模拟激励","连续记录","自动去直流"].iter().enumerate(){
            let mut label=wide(label);let mut item:TCITEMW=std::mem::zeroed();item.mask=TCIF_TEXT;item.pszText=label.as_mut_ptr();
            SendMessageW(tabs,TCM_INSERTITEMW,index,&item as *const TCITEMW as isize);
        }
        let names=self.session.ai_channels.iter().map(|c|c.name.clone()).collect::<Vec<_>>();
        self.combo(0,"触发模式",MODE,24,66,&["自由运行","每帧触发","首帧触发","手动 Arm","首帧手动 Arm"]);
        self.combo(0,"触发通道",SOURCE,390,66,&names.iter().map(String::as_str).collect::<Vec<_>>());
        self.combo(0,"阈值类型",THRESHOLD_MODE,24,120,&["电压 / V","量程百分比 / %"]);
        self.entry(0,"触发绝对阈值",LEVEL,390,120);
        self.entry(0,"Delay / 帧长 %",DELAY,24,174);self.entry(0,"等待间隔 / 秒",TIMEOUT,390,174);
        self.combo(0,"参考通道",REFERENCE,24,228,&names.iter().map(String::as_str).collect::<Vec<_>>());
        self.entry(0,"响应通道",RESPONSES,390,228);self.entry(0,"自由运行重叠 / %",OVERLAP,24,282);
        self.combo(1,"平均方式",AVG_MODE,24,66,&["线性平均","指数平均","峰值保持","关闭"]);
        self.entry(1,"平均次数",COUNT,390,66);self.entry(1,"指数平均 α",ALPHA,24,120);
        self.check(1,"模态窗",MODAL,390,120);
        self.check(1,"力窗",FORCE_WINDOW,24,174);self.entry(1,"力窗长度 / %",FORCE_FRACTION,390,174);
        self.check(1,"响应指数窗",EXP_WINDOW,24,228);self.entry(1,"指数窗末值 / %",EXP_DECAY,390,228);
        self.check(1,"剔除双击",DOUBLE,24,282);self.entry(1,"双击阈值 / %",DOUBLE_THRESHOLD,390,282);
        self.entry(1,"双击忽略间隔 / %",DOUBLE_DELAY,24,336);self.check(1,"剔除过载",OVERLOAD,390,336);
        self.check(1, "相关补零（计算时后半帧置零）", ZERO_PADDING, 24, 390);
        self.check(2,"智能选锤",SMART,24,66);self.check(2,"首锤自动量程",AUTO_RANGE,390,66);
        self.entry(2,"一致性容差 / %",TOLERANCE,24,120);self.entry(2,"首锤捕获阈值 / V",INITIAL_LEVEL,390,120);
        self.entry(2,"判定下限 / Hz",MIN_FREQ,24,174);self.entry(2,"判定上限 / Hz",MAX_FREQ,390,174);
        self.check(2,"限制力峰值",FORCE_LIMIT,24,228);
        self.entry(2,"力峰值下限",FORCE_MIN,24,282);self.entry(2,"力峰值上限",FORCE_MAX,390,282);
        self.add(2,"STATIC","判定响应通道",0,0,24,336,156,24);
        self.add(2,"LISTBOX","",CRITERIA,WS_TABSTOP|WS_BORDER|WS_VSCROLL|LBS_MULTIPLESEL as u32|LBS_NOINTEGRALHEIGHT as u32,182,336,542,92);
        for (label,x,w) in [("通道",24,48),("显示名称",76,128),("工程单位",214,88),
            ("灵敏度",312,90),("每电压",412,88),("量程 / V",510,98),("dB 参考",618,106)]{
            self.add(3,"STATIC",label,0,0,x,68,w,24);
        }
        for (index,name) in names.iter().enumerate(){
            let y=112+index as i32*64;
            self.add(3,"STATIC",name,0,0,24,y+4,48,24);
            for (id,x,w) in [(CHANNEL_LABEL+index,76,128),(UNIT+index,214,88),
                (FACTOR+index,312,90),(RANGE+index,510,98),(DB_REF+index,618,106)]{
                self.add(3,"EDIT","",id,WS_TABSTOP|ES_AUTOHSCROLL as u32,x,y,w,28);
            }
            let combo=self.add(3,"COMBOBOX","",PER_EU+index,WS_TABSTOP|CBS_DROPDOWNLIST as u32,412,y,88,180);
            controls::combo_items(combo,&PER_MODES.iter().map(|v|v.to_string()).collect::<Vec<_>>(),0);
        }
        self.check(4, "在模拟采集中启用激励", EXCITATION_ENABLE, 24, 66);
        self.combo(4, "激励类型", EXCITATION_MODE, 390, 66, &["外部 / 仅偏置", "正弦", "对数扫频", "高斯随机"]);
        self.entry(4, "幅值 / V", EXCITATION_AMPLITUDE, 24, 120);
        self.entry(4, "偏置 / V", EXCITATION_OFFSET, 390, 120);
        self.entry(4, "正弦频率 / Hz", EXCITATION_TONE, 24, 174);
        self.entry(4, "随机种子", EXCITATION_SEED, 390, 174);
        self.entry(4, "扫频起点 / Hz", EXCITATION_START, 24, 228);
        self.entry(4, "扫频终点 / Hz", EXCITATION_STOP, 390, 228);
        self.add(4, "BUTTON", "导出波形 CSV…", EXCITATION_EXPORT, WS_TABSTOP | BS_PUSHBUTTON as u32,
            24, 282, 172, 32);
        self.combo(5, "存储格式", RECORD_FORMAT, 24, 66, &["二进制", "文本 DAT"]);
        self.entry(5, "分段时长 / 秒", RECORD_SECONDS, 24, 120);
        self.add(6, "STATIC", "通道", 0, 0, 24, 66, 140, 24);
        self.add(6, "STATIC", "启用一阶高通", 0, 0, 180, 66, 148, 24);
        self.add(6, "STATIC", "截止频率 / Hz", 0, 0, 360, 66, 152, 24);
        for (index, name) in names.iter().enumerate() {
            let y = 106 + index as i32 * 56;
            self.add(6, "STATIC", name, 0, 0, 24, y + 4, 140, 24);
            self.add(6, "BUTTON", "启用", DC_ENABLE + index, WS_TABSTOP | BS_AUTOCHECKBOX as u32, 180, y, 148, 28);
            self.add(6, "EDIT", "", DC_CUTOFF + index, WS_TABSTOP | ES_AUTOHSCROLL as u32, 360, y, 152, 28);
        }
        self.add(6, "STATIC", "连续记录保存原始电压。采集质量报告可比较处理前后的电压。", 0,
            0, 24, 352, 670, 48);
        controls::add(self.hwnd,self.font,self.dpi,"BUTTON","恢复默认",RESET,WS_TABSTOP|BS_PUSHBUTTON as u32,24,460,124,32);
        controls::add(self.hwnd,self.font,self.dpi,"BUTTON","确定",IDOK as usize,WS_TABSTOP|BS_DEFPUSHBUTTON as u32,458,460,124,32);
        controls::add(self.hwnd,self.font,self.dpi,"BUTTON","取消",IDCANCEL as usize,WS_TABSTOP|BS_PUSHBUTTON as u32,600,460,124,32);
        self.set();self.page(0);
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
        WM_NOTIFY=>{
            let header=&*(lp as *const NMHDR);
            if header.idFrom==TABS&&header.code==TCN_SELCHANGE{
                let page=SendMessageW(state.control(TABS),TCM_GETCURSEL,0,0).max(0)as usize;state.page(page);
            }0
        }
        WM_COMMAND=>{match (wp&0xffff)as i32{
            IDOK=>match state.read(){Ok(session)=>{state.result=Some(session);DestroyWindow(hwnd);}
                Err(error)=>{MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("采集参数").as_ptr(),MB_OK|MB_ICONERROR);}},
            IDCANCEL=>{DestroyWindow(hwnd);}
            3=>{state.session.acquisition=Default::default();state.set();}
            id if id == EXCITATION_EXPORT as i32 => {
                if let Err(error) = state.export_excitation() {
                    MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("模拟激励").as_ptr(), MB_OK | MB_ICONERROR);
                }
            }
            _=>{state.enable_fields();}
        }0}
        WM_CLOSE=>{DestroyWindow(hwnd);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,session:SessionConfig)->Result<Option<SessionConfig>>{
    if session.ai_channels.is_empty()||session.ai_channels.len()>4{return Err(Error::Invalid("当前采集参数窗口支持一到四通道".into()));}
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeAcquisitionSettings");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{session,result:None,hwnd:0,font,dpi,controls:vec![],page:0}),closed:Cell::new(false)});
    let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);let width=772*dpi/96;let height=540*dpi/96;
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("采集参数").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU,((bounds.left+bounds.right-width)/2).max(0),((bounds.top+bounds.bottom-height)/2).max(0),
        width,height,owner,0,instance,context.as_ref()as *const Context as *const c_void);
    if hwnd==0{return Err(std::io::Error::last_os_error().into());}
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
    let mut message=std::mem::zeroed();
    while !context.closed.get(){
        let status=GetMessageW(&mut message,0,0,0);
        if status<=0{DestroyWindow(hwnd);EnableWindow(owner,1);if status==0{PostQuitMessage(message.wParam as i32);}
            else{return Err(std::io::Error::last_os_error().into());}break;}
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner,1);SetForegroundWindow(owner);let result=context.state.borrow_mut().result.take();Ok(result)
}
