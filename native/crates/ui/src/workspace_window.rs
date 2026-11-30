use crate::{controls::{self,wide},runtime::{Client,PlotSlot,Request,WorkspaceRequest}};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::{
    curves::{DerivationOptions,Direction},ground::RealCurve,traces::TraceKind,
    workspace::{BatchDerivation,Command,PsdResult},Error,Result,
};
use vna_formats::workspace::DerivationRecipe;
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Controls::*,Input::KeyboardAndMouse::EnableWindow,WindowsAndMessaging::*}};

const LIST:usize=100;
const TOOLBAR:usize=101;
const OPEN:usize=110;
const SAVE:usize=111;
const IMPORT:usize=112;
const EXPORT:usize=113;
const DELETE:usize=114;
const UNDO:usize=115;
const REDO:usize=116;
const OPEN_RECIPE:usize=117;
const SAVE_RECIPE:usize=118;
const EXPORT_DERIVED: usize = 119;
const NAME:usize=120;
const RENAME:usize=121;
const CHANNEL:usize=122;
const TRACE:usize=123;
const ADD:usize=124;
const UPPER:usize=125;
const LOWER:usize=126;
const LEFT:usize=130;
const RIGHT:usize=131;
const OPERATION:usize=132;
const SPLIT:usize=133;
const FLOOR:usize=134;
const EXECUTE:usize=135;
const POINTS:usize=136;
const OUTPUT_UNIT:usize=137;
const STATUS:usize=140;
const CANCEL:usize=141;
const CLOSE:usize=142;
const EDIT_POINTS:usize=143;
const SPLIT_LABEL:usize=144;
const FLOOR_LABEL:usize=145;
const POINT_LABEL:usize=146;
const INPUT_FACTOR:usize=150;
const TRANSFER_FACTOR:usize=151;
const FREQ_MIN:usize=152;
const FREQ_MAX:usize=153;
const COHERENCE:usize=154;
const BATCH:usize=155;
const RECIPE_OPTIONS:usize=156;
const PSD_RESULT: usize = 157;
const VERIFY_DERIVED: usize = 158;
const PSD_RATIO: isize = 10;
const MANUAL_TRANSFER: isize = 11;

struct State{
    client:Client,font:HFONT,dpi:i32,hwnd:HWND,toolbar:HWND,
    rows:Vec<u64>,last_document:usize,last_analysis:usize,last_error:Option<String>,
    coherence_ids: Vec<u64>,
    recipe_options: Option<(u64, Direction, DerivationOptions)>,
    interpolation: vna_core::resample::InterpolationDefaults,
    recipe_after_revision: Option<u64>,
    closing:bool,plot_after_revision:Option<u64>,
}
struct Context{state:RefCell<State>,closed:Cell<bool>}
impl State{
    unsafe fn control(&self,id:usize)->HWND{GetDlgItem(self.hwnd,id as i32)}
    unsafe fn text(&self,id:usize)->String{controls::content(self.control(id))}
    unsafe fn add(&self,class:&str,text:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND{
        controls::add(self.hwnd,self.font,self.dpi,class,text,id,style,x,y,w,h)
    }
    unsafe fn combo(&self,id:usize,x:i32,y:i32,width:i32,items:&[String]){
        let control=self.add("COMBOBOX","",id,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,x,y,width,240);
        controls::combo_items(control,items,0);
    }
    unsafe fn selected(&self)->Vec<u64>{
        let mut ids=vec![];let mut index=-1isize;
        loop{
            index=SendMessageW(self.control(LIST),LVM_GETNEXTITEM,index as usize,LVNI_SELECTED as isize);
            if index<0{break;}
            if let Some(id)=self.rows.get(index as usize){ids.push(*id);}
        }
        ids
    }
    unsafe fn single(&self)->Result<u64>{
        let ids=self.selected();
        if ids.len()!=1{return Err(Error::Invalid("请选择一条曲线".into()));}Ok(ids[0])
    }
    unsafe fn verification_curves<'a>(&self, snapshot: &'a crate::runtime::Snapshot) -> Vec<&'a vna_core::workspace::WorkspaceCurve> {
        let selected = self.selected();
        let checked = |ids: &[u64]| snapshot.workspace.curves.iter().filter(|curve|
            ids.contains(&curve.id) && vna_core::workspace::verification::has_metrics(curve)).collect::<Vec<_>>();
        let curves = checked(&selected);
        if curves.is_empty() { checked(&snapshot.last_derivation_ids) } else { curves }
    }
    unsafe fn input(&self,id:usize)->Result<u64>{
        let selected=SendMessageW(self.control(id),CB_GETCURSEL,0,0);
        self.rows.get(selected as usize).copied().ok_or_else(||Error::Invalid("请选择运算输入".into()))
    }
    fn send(&self,request:WorkspaceRequest){self.client.request(Request::Workspace(request));}
    unsafe fn number(&self,id:usize,label:&str)->Result<f64>{
        let value:f64=self.text(id).trim().parse().map_err(|_|Error::Invalid(format!("{label}格式错误")))?;
        if !value.is_finite(){return Err(Error::Invalid(format!("{label}必须为有限数值")));}Ok(value)
    }
    unsafe fn control_points(&self) -> Result<RealCurve> {
        vna_formats::curve_points::parse(&self.text(POINTS))
    }
    unsafe fn derivation_options(&self, operation: isize) -> Result<DerivationOptions> {
        let frequency = |id, label| {
            if self.text(id).trim().is_empty() { Ok(None) }
            else { self.number(id, label).map(Some) }
        };
        let mut options = DerivationOptions {
            direction: if matches!(operation, 3 | 8) { Direction::BaseToTop } else { Direction::TopToBase },
            regularization_floor: self.number(FLOOR, "正则化")?,
            input_factor: self.number(INPUT_FACTOR, "数据系数")?,
            transfer_factor: self.number(TRANSFER_FACTOR, "传递率系数")?,
            frequency_min_hz: frequency(FREQ_MIN, "频率下限")?,
            frequency_max_hz: frequency(FREQ_MAX, "频率上限")?,
            ..Default::default()
        };
        if SendMessageW(self.control(RECIPE_OPTIONS), BM_GETCHECK, 0, 0) == BST_CHECKED as isize {
            if let Some((transfer, direction, recipe)) = &self.recipe_options {
                if self.input(RIGHT)? != *transfer || options.direction != *direction {
                    return Err(Error::Invalid("配方附加参数与当前 FRF 或方向不同".into()));
                }
                options.transfer_profile = recipe.transfer_profile.clone();
                options.output_quantity = recipe.output_quantity.clone();
            }
        }
        options.validate()?;
        Ok(options)
    }
    unsafe fn coherence_id(&self) -> Option<u64> {
        let index = SendMessageW(self.control(COHERENCE), CB_GETCURSEL, 0, 0);
        self.coherence_ids.get((index - 1) as usize).copied()
    }
    unsafe fn set_field(&self, id: usize, value: &str) {
        SetWindowTextW(self.control(id), wide(value).as_ptr());
    }
    unsafe fn psd_result(&self, operation: isize) -> PsdResult {
        if !matches!(operation, 3 | 4) { return PsdResult::Psd; }
        match SendMessageW(self.control(PSD_RESULT), CB_GETCURSEL, 0, 0) {
            1 => PsdResult::Cumulative,
            2 => PsdResult::Foundation,
            3 => PsdResult::ApproximateTime,
            _ => PsdResult::Psd,
        }
    }
    unsafe fn recipe(&self) -> Result<DerivationRecipe> {
        let operation = SendMessageW(self.control(OPERATION), CB_GETCURSEL, 0, 0);
        let trace = match operation {
            3 | 4 => TraceKind::Psd,
            8 | 9 => TraceKind::Time,
            _ => return Err(Error::Invalid("请先选择 FRF 派生运算".into())),
        };
        let batch = SendMessageW(self.control(BATCH), BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
        let result = self.psd_result(operation);
        let targets = if batch { self.selected() } else { vec![self.input(LEFT)?] };
        let snapshot = self.client.snapshot();
        let reference = |id, kind| snapshot.workspace.curves.iter().find(|curve| curve.id == id && curve.trace == kind)
            .ok_or_else(|| Error::Invalid("所选曲线与配方类型不匹配".into()));
        let transfer = reference(self.input(RIGHT)?, TraceKind::Frf)?;
        let measured = transfer.has_transfer_phase();
        let targets = targets.into_iter().map(|id| {
            if result == PsdResult::ApproximateTime {
                if let Ok(target) = reference(id, TraceKind::Time) {
                    return snapshot.recipe_curve_reference(target, false);
                }
            }
            snapshot.recipe_curve_reference(reference(id, trace)?, measured)
        }).collect::<Result<_>>()?;
        let coherence = if trace == TraceKind::Psd {
            self.coherence_id().map(|id| snapshot.recipe_curve_reference(reference(id, TraceKind::Coherence)?, false)).transpose()?
        } else { None };
        Ok(DerivationRecipe { format: "pythonvna-native-derivation".into(), version: 1,
            trace, result, options: self.derivation_options(operation)?,
            transfer: snapshot.recipe_curve_reference(transfer, false)?, targets, coherence,
            name_template: self.text(NAME), export_name_template: None,
            interpolation: self.interpolation, output_unit: self.text(OUTPUT_UNIT), batch })
    }
    unsafe fn restore_recipe(&mut self, recipe: &DerivationRecipe, snapshot: &crate::runtime::Snapshot) -> Result<()> {
        let transfer = recipe.transfer.resolve(&snapshot.workspace, TraceKind::Frf)?;
        let targets = recipe.resolve_targets(&snapshot.workspace)?;
        let coherence = recipe.coherence.as_ref().map(|value| value.resolve(&snapshot.workspace, TraceKind::Coherence))
            .transpose()?;
        let row = |id| self.rows.iter().position(|&candidate| candidate == id)
            .ok_or_else(|| Error::Invalid("曲线列表已变化，请重新打开配方".into()));
        let right = row(transfer)?;
        let selected = targets.into_iter().map(row).collect::<Result<Vec<_>>>()?;
        let correction = coherence.map(|id| self.coherence_ids.iter().position(|&candidate| candidate == id)
            .map(|index| index + 1).ok_or_else(|| Error::Invalid("相干性曲线列表已变化".into())))
            .transpose()?.unwrap_or(0);
        let forward = recipe.options.direction == Direction::BaseToTop;
        let operation = (if recipe.trace == TraceKind::Psd { 3 } else { 8 }) + usize::from(!forward);
        self.interpolation.restore(recipe.interpolation);
        SendMessageW(self.control(OPERATION), CB_SETCURSEL, operation, 0);
        let result_index = match recipe.result {
            PsdResult::Psd => 0, PsdResult::Cumulative => 1, PsdResult::Foundation => 2, PsdResult::ApproximateTime => 3,
        };
        SendMessageW(self.control(PSD_RESULT), CB_SETCURSEL, result_index, 0);
        SendMessageW(self.control(RIGHT), CB_SETCURSEL, right, 0);
        SendMessageW(self.control(LEFT), CB_SETCURSEL, selected[0], 0);
        SendMessageW(self.control(COHERENCE), CB_SETCURSEL, correction, 0);
        SendMessageW(self.control(BATCH), BM_SETCHECK, if recipe.batch { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
        self.recipe_options = (recipe.options.transfer_profile.is_some() || recipe.options.output_quantity.is_some())
            .then(|| (transfer, recipe.options.direction, recipe.options.clone()));
        SendMessageW(self.control(RECIPE_OPTIONS), BM_SETCHECK,
            if self.recipe_options.is_some() { BST_CHECKED } else { BST_UNCHECKED } as usize, 0);
        let mut entry: LVITEMW = std::mem::zeroed();
        entry.stateMask = LVIS_SELECTED;
        SendMessageW(self.control(LIST), LVM_SETITEMSTATE, usize::MAX, &entry as *const _ as isize);
        entry.state = LVIS_SELECTED;
        for index in selected {
            SendMessageW(self.control(LIST), LVM_SETITEMSTATE, index, &entry as *const _ as isize);
        }
        self.set_field(NAME, &recipe.name_template);
        self.set_field(OUTPUT_UNIT, &recipe.output_unit);
        self.set_field(FLOOR, &recipe.options.regularization_floor.to_string());
        self.set_field(INPUT_FACTOR, &recipe.options.input_factor.to_string());
        self.set_field(TRANSFER_FACTOR, &recipe.options.transfer_factor.to_string());
        self.set_field(FREQ_MIN, &recipe.options.frequency_min_hz.map_or_else(String::new, |value| value.to_string()));
        self.set_field(FREQ_MAX, &recipe.options.frequency_max_hz.map_or_else(String::new, |value| value.to_string()));
        self.set_field(SPLIT_LABEL, "");
        self.set_field(FLOOR_LABEL, "正则化");
        Ok(())
    }
    unsafe fn show_parameter(&self, id: usize, visible: bool, enabled: bool) {
        let control = self.control(id);
        if (GetWindowLongPtrW(control, GWL_STYLE) & WS_VISIBLE as isize != 0) != visible {
            ShowWindow(control, if visible { SW_SHOWNA } else { SW_HIDE });
        }
        EnableWindow(control, i32::from(visible && enabled));
    }
    unsafe fn refresh(&mut self){
        let snapshot=self.client.snapshot();
        let identity=std::sync::Arc::as_ptr(&snapshot.workspace)as usize;
        if identity!=self.last_document{
            let selected=self.selected();
            let old_a=self.input(LEFT).ok();let old_b=self.input(RIGHT).ok();
            SendMessageW(self.control(LIST),WM_SETREDRAW,0,0);
            SendMessageW(self.control(LIST),LVM_DELETEALLITEMS,0,0);
            self.rows=snapshot.workspace.curves.iter().map(|v|v.id).collect();
            for (row,curve) in snapshot.workspace.curves.iter().enumerate(){
                let name=wide(&curve.name);
                let mut item:LVITEMW=std::mem::zeroed();
                item.mask=LVIF_TEXT|LVIF_PARAM;item.iItem=row as i32;item.pszText=name.as_ptr()as *mut u16;item.lParam=curve.id as isize;
                SendMessageW(self.control(LIST),LVM_INSERTITEMW,0,&item as *const _ as isize);
                for (column,text) in [
                    controls::trace_label(curve.trace).to_string(),curve.unit.clone(),curve.data.axis().len().to_string(),
                    if curve.nonpositive_clipped{"非正值已截断".into()}else{curve.provenance.description.clone()}
                ].iter().enumerate(){
                    let text=wide(text);
                    item.iSubItem=column as i32+1;item.pszText=text.as_ptr()as *mut u16;
                    SendMessageW(self.control(LIST),LVM_SETITEMTEXTW,row,&item as *const _ as isize);
                }
                if selected.contains(&curve.id){
                    item.stateMask=LVIS_SELECTED;item.state=LVIS_SELECTED;
                    SendMessageW(self.control(LIST),LVM_SETITEMSTATE,row,&item as *const _ as isize);
                }
            }
            SendMessageW(self.control(LIST),WM_SETREDRAW,1,0);
            let labels:Vec<_>=snapshot.workspace.curves.iter().map(|curve|curve.name.clone()).collect();
            controls::combo_items(self.control(LEFT),&labels,old_a.and_then(|id|self.rows.iter().position(|v|*v==id)).unwrap_or(0));
            controls::combo_items(self.control(RIGHT),&labels,old_b.and_then(|id|self.rows.iter().position(|v|*v==id)).unwrap_or(1));
            let previous = self.coherence_id();
            let coherence_curves: Vec<_> = snapshot.workspace.curves.iter()
                .filter(|curve| curve.trace == vna_core::traces::TraceKind::Coherence).collect();
            self.coherence_ids = coherence_curves.iter().map(|curve| curve.id).collect();
            let labels: Vec<_> = std::iter::once("不修正".to_owned())
                .chain(coherence_curves.iter().map(|curve| curve.name.clone())).collect();
            let index = previous.and_then(|id| self.coherence_ids.iter().position(|&current| current == id));
            controls::combo_items(self.control(COHERENCE), &labels, index.map_or(0, |i| i + 1));
            self.last_document=identity;
        }
        let analysis=snapshot.analysis.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
        if analysis!=self.last_analysis{
            let labels:Vec<_>=snapshot.analysis.as_ref().map_or_else(Vec::new,|result|result.channels.iter().map(|c|c.name.clone()).collect());
            controls::combo_items(self.control(CHANNEL),&labels,0);self.last_analysis=analysis;
        }
        let active=snapshot.busy||snapshot.running;
        if !active && self.recipe_after_revision.is_some_and(|revision| snapshot.revision > revision) {
            self.recipe_after_revision = None;
            if let Some(recipe) = snapshot.restored_derivation_recipe.as_deref().filter(|_| snapshot.error.is_none()) {
                if let Err(error) = self.restore_recipe(recipe, &snapshot) {
                    MessageBoxW(self.hwnd,wide(&error.to_string()).as_ptr(),wide("曲线工作区").as_ptr(),MB_ICONERROR|MB_OK);
                }
            }
        }
        for id in [OPEN,SAVE,IMPORT,EXPORT,DELETE,UNDO,REDO]{
            let available=!active&&match id{
                UNDO=>snapshot.workspace_can_undo,REDO=>snapshot.workspace_can_redo,
                EXPORT|DELETE=>!self.selected().is_empty(),_=>true};
            SendMessageW(self.toolbar,TB_ENABLEBUTTON,id,isize::from(available));
        }
        for id in [NAME,RENAME,CHANNEL,TRACE,ADD,LEFT,RIGHT,OPERATION,SPLIT,FLOOR,EXECUTE,POINTS,UPPER,LOWER,OUTPUT_UNIT]{
            EnableWindow(self.control(id),i32::from(!active));
        }
        let operation = SendMessageW(self.control(OPERATION), CB_GETCURSEL, 0, 0);
        SendMessageW(self.toolbar, TB_ENABLEBUTTON, OPEN_RECIPE, isize::from(!active));
        SendMessageW(self.toolbar, TB_ENABLEBUTTON, SAVE_RECIPE, isize::from(!active && matches!(operation, 3 | 4 | 8 | 9)));
        EnableWindow(self.control(EXPORT_DERIVED), i32::from(!active && !snapshot.last_derivation_ids.is_empty()));
        EnableWindow(self.control(VERIFY_DERIVED), i32::from(!active && !self.verification_curves(&snapshot).is_empty()));
        EnableWindow(self.control(LEFT), i32::from(!active && operation != MANUAL_TRANSFER));
        EnableWindow(self.control(RIGHT), i32::from(!active && matches!(operation, 0..=4 | 8 | 9 | PSD_RATIO)));
        EnableWindow(self.control(SPLIT), i32::from(!active && matches!(operation, 2 | 6 | 7)));
        EnableWindow(self.control(FLOOR), i32::from(!active && matches!(operation, 2..=4 | 7..=9)));
        self.show_parameter(POINT_LABEL, matches!(operation, 5 | MANUAL_TRANSFER), true);
        self.show_parameter(POINTS, matches!(operation, 5 | MANUAL_TRANSFER), !active);
        for id in [INPUT_FACTOR, TRANSFER_FACTOR, FREQ_MIN, FREQ_MAX, COHERENCE] {
            let visible = if id == COHERENCE { matches!(operation, 3 | 4) } else { matches!(operation, 3 | 4 | 8 | 9) };
            self.show_parameter(id, visible, !active);
            self.show_parameter(id + 100, visible, true);
        }
        self.show_parameter(BATCH, matches!(operation, 3 | 4 | 8 | 9), !active);
        self.show_parameter(PSD_RESULT, matches!(operation, 3 | 4), !active);
        self.show_parameter(PSD_RESULT + 100, matches!(operation, 3 | 4), true);
        self.show_parameter(RECIPE_OPTIONS, self.recipe_options.is_some() && matches!(operation, 3 | 4 | 8 | 9), !active);
        EnableWindow(self.control(OUTPUT_UNIT), i32::from(!active && matches!(operation, 3 | 4 | 8 | 9)));
        EnableWindow(self.control(ADD),i32::from(!active&&snapshot.analysis.is_some()));
        let editable = self.single().ok().and_then(|id| snapshot.workspace.curves.iter().find(|curve| curve.id == id))
            .map_or(false, |curve| matches!(curve.trace, vna_core::traces::TraceKind::Psd
                | vna_core::traces::TraceKind::Autospectrum | vna_core::traces::TraceKind::Frf));
        EnableWindow(self.control(EDIT_POINTS), i32::from(!active && editable));
        EnableWindow(self.control(CANCEL),i32::from(active));
        SetWindowTextW(self.control(STATUS),wide(&snapshot.status).as_ptr());
        if snapshot.error!=self.last_error{
            self.last_error=snapshot.error.clone();
            if let Some(message)=&self.last_error{
                MessageBoxW(self.hwnd,wide(message).as_ptr(),wide("曲线工作区").as_ptr(),MB_ICONERROR|MB_OK);
            }
        }
        let plot_ready=self.plot_after_revision.map_or(false,|revision|snapshot.revision>revision&&
            snapshot.status=="工作区曲线已绘制"&&snapshot.error.is_none());
        if self.plot_after_revision.is_some()&&!active&&snapshot.error.is_some(){self.plot_after_revision=None;}
        if (self.closing||plot_ready)&&!active{KillTimer(self.hwnd,1);DestroyWindow(self.hwnd);}
    }
    unsafe fn command(&mut self,id:usize,notification:usize)->Result<()>{
        match id{
            VERIFY_DERIVED => {
                let snapshot = self.client.snapshot();
                let curves = self.verification_curves(&snapshot);
                if curves.is_empty() { return Err(Error::Invalid("当前没有可校核的派生曲线".into())); }
                crate::load_report::show_derivation(self.hwnd, self.font, self.dpi, &curves)?;
            }
            EXPORT_DERIVED => {
                let ids = self.client.snapshot().last_derivation_ids;
                if ids.is_empty() { return Err(Error::Invalid("当前没有可导出的派生结果".into())); }
                if let Some(directory) = crate::window::directory_dialog(self.hwnd, "选择曲线导出目录")? {
                    self.send(WorkspaceRequest::ExportCurves { ids, directory });
                }
            }
            OPEN_RECIPE | SAVE_RECIPE => {
                let save = id == SAVE_RECIPE;
                let recipe = if save { Some(self.recipe()?) } else { None };
                if let Some(path) = controls::choose_file(self.hwnd, save,
                    if save { "保存派生配方" } else { "打开派生配方" },
                    "派生配方\0*.vnarecipe;*.json\0\0", if save { "derivation.vnarecipe" } else { "" }, "vnarecipe")? {
                    if let Some(recipe) = recipe { recipe.save(&path)?; }
                    else {
                        self.recipe_after_revision = Some(self.client.snapshot().revision);
                        self.send(WorkspaceRequest::OpenRecipe { path });
                    }
                }
            }
            OPEN|SAVE=>{
                if let Some(path)=controls::choose_file(self.hwnd,id==SAVE,if id==SAVE{"保存工作区"}else{"打开工作区"},
                    "曲线工作区\0*.vnawork;*.json\0所有文件\0*.*\0\0",if id==SAVE{"workspace.vnawork"}else{""},"vnawork")?{
                    self.send(if id==SAVE{WorkspaceRequest::Save{path}}else{WorkspaceRequest::Open{path}});
                }
            }
            IMPORT|EXPORT=>{
                if id == EXPORT {
                    let ids = self.selected();
                    if ids.len() > 1 {
                        if let Some(directory) = crate::window::directory_dialog(self.hwnd, "选择曲线导出目录")? {
                            self.send(WorkspaceRequest::ExportCurves { ids, directory });
                        }
                        return Ok(());
                    }
                }
                let curve=if id==EXPORT{Some(self.single()?)}else{None};
                if let Some(path)=controls::choose_file(self.hwnd,id==EXPORT,if id==EXPORT{"导出曲线"}else{"导入曲线"},
                      "原生曲线 CSV / Excel\0*.csv;*.xlsx\0所有文件\0*.*\0\0",if id==EXPORT{"curve.csv"}else{""},"csv")?{
                    self.send(if let Some(id)=curve{WorkspaceRequest::ExportCurve{id,path}}else{WorkspaceRequest::ImportCurve{path}});
                }
            }
            DELETE=>{
                let ids=self.selected();if ids.is_empty(){return Err(Error::Invalid("请选择曲线".into()));}
                self.send(WorkspaceRequest::Execute(Command::Delete{ids}));
            }
            UNDO=>self.send(WorkspaceRequest::Execute(Command::Undo)),
            REDO=>self.send(WorkspaceRequest::Execute(Command::Redo)),
            RENAME=>self.send(WorkspaceRequest::Execute(Command::Rename{id:self.single()?,name:self.text(NAME)})),
            EDIT_POINTS => {
                let id = self.single()?;
                let snapshot = self.client.snapshot();
                let curve = snapshot.workspace.curves.iter().find(|curve| curve.id == id)
                    .ok_or_else(|| Error::Invalid("所选曲线已不存在".into()))?;
                if let Some(control) = crate::curve_editor::show(self.hwnd, self.font, self.dpi, curve)? {
                    self.send(WorkspaceRequest::Execute(Command::ApplyDbProfile { id, control }));
                }
            }
            ADD=>{
                let channel=SendMessageW(self.control(CHANNEL),CB_GETCURSEL,0,0);
                if channel<0{return Err(Error::Invalid("请先打开离线数据".into()));}
                let trace=SendMessageW(self.control(TRACE),CB_GETCURSEL,0,0).max(0)as usize;
                self.send(WorkspaceRequest::AddAnalysis{channel:channel as usize,trace:controls::TRACES[trace.min(12)]});
            }
            UPPER|LOWER=>{
                let ids=self.selected();if ids.is_empty(){return Err(Error::Invalid("请选择曲线".into()));}
                self.plot_after_revision=Some(self.client.snapshot().revision);
                self.send(WorkspaceRequest::Plot{ids,slot:if id==UPPER{PlotSlot::Upper}else{PlotSlot::Lower}});
            }
            OPERATION|LEFT|RIGHT if notification==CBN_SELCHANGE as usize=>{
                let operation=SendMessageW(self.control(OPERATION),CB_GETCURSEL,0,0);
                if id == OPERATION {
                    let split = match operation { 2 => "分界 / Hz", 6 => "步长 / s 或 Hz", 7 => "采样率 / Hz", _ => "" };
                    let floor = match operation { 2 => "过渡 / Hz", 7 => "点数", _ => "正则化" };
                    SetWindowTextW(self.control(SPLIT_LABEL), wide(split).as_ptr());
                    SetWindowTextW(self.control(FLOOR_LABEL), wide(floor).as_ptr());
                    if matches!(operation, 2 | 6 | 7) {
                        let default = match operation { 6 => "1", 7 => "4096", _ => "100" };
                        SetWindowTextW(self.control(SPLIT), wide(default).as_ptr());
                    }
                    if matches!(operation, 2..=4 | 7..=9) {
                        SetWindowTextW(self.control(FLOOR), wide(if operation == 7 { "4096" } else { "0" }).as_ptr());
                    }
                    if operation == MANUAL_TRANSFER {
                        self.set_field(POINTS, "10, 0\r\n100, 0");
                    }
                }
                if matches!(operation, 3 | 4 | 8 | 9) {
                    if let (Ok(left),Ok(right))=(self.input(LEFT),self.input(RIGHT)){
                        let snapshot=self.client.snapshot();
                        let a=snapshot.workspace.curves.iter().find(|v|v.id==left);
                        let b=snapshot.workspace.curves.iter().find(|v|v.id==right);
                        if let (Some(a),Some(b))=(a,b){
                            let forward = matches!(operation, 3 | 8);
                            let unit = if let Some((reference, response)) = b.psd_ratio_units() {
                                let output = if forward { response } else { reference };
                                if matches!(operation, 3 | 4) { vna_core::units::density(output) } else { output.into() }
                            } else if matches!(b.unit.trim(), "" | "1" | "无量纲")
                                || b.unit.split_once('/').is_some_and(|(left, right)| !left.is_empty() && left == right) {
                                a.unit.clone()
                            } else {
                                let operator = if matches!(operation, 3 | 8) { "*" } else { "/" };
                                format!("({}){operator}({}){}", a.unit, b.unit,
                                    if matches!(operation, 3 | 4) { "^2" } else { "" })
                            };
                            SetWindowTextW(self.control(OUTPUT_UNIT),wide(&unit).as_ptr());
                        }
                    }
                }
                if SendMessageW(self.control(OPERATION),CB_GETCURSEL,0,0)==5{
                    if let Ok(id)=self.input(LEFT){
                        let snapshot=self.client.snapshot();
                        if let Some(curve)=snapshot.workspace.curves.iter().find(|v|v.id==id){
                            let x=curve.data.axis();let left=x.iter().copied().find(|v|*v>0.0).unwrap_or(1.0);
                            let right=x.last().copied().unwrap_or(1000.0);
                            SetWindowTextW(self.control(POINTS),wide(&format!("{left}, 0\r\n{right}, 0")).as_ptr());
                        }
                    }
                }
            }
            EXECUTE=>{
                let operation=SendMessageW(self.control(OPERATION),CB_GETCURSEL,0,0);
                if operation == MANUAL_TRANSFER {
                    self.send(WorkspaceRequest::Execute(Command::ManualTransfer {
                        name: self.text(NAME), control: self.control_points()?,
                    }));
                    return Ok(());
                }
                let result = self.psd_result(operation);
                let batch = SendMessageW(self.control(BATCH), BM_GETCHECK, 0, 0) == BST_CHECKED as isize;
                if matches!(operation, 3 | 4 | 8 | 9) && (batch || result != PsdResult::Psd) {
                    self.send(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
                        targets: if batch { self.selected() } else { vec![self.input(LEFT)?] }, transfer: self.input(RIGHT)?,
                        name_template: self.text(NAME), output_unit: self.text(OUTPUT_UNIT),
                        trace: if matches!(operation, 3 | 4) { TraceKind::Psd } else { TraceKind::Time },
                        result,
                        options: self.derivation_options(operation)?,
                        coherence_id: if matches!(operation, 3 | 4) { self.coherence_id() } else { None },
                    })));
                    return Ok(());
                }
                let left=self.input(LEFT)?;let name=self.text(NAME);
                let command=match operation{
                    0|1=>Command::AddPower{left,right:self.input(RIGHT)?,name,subtract:operation==1},
                    2=>{
                        let width = self.number(FLOOR, "过渡宽度")?;
                        Command::Stitch { left, right: self.input(RIGHT)?, name,
                            split_hz: self.number(SPLIT,"拼合频率")?, blend_width_hz: (width != 0.).then_some(width) }
                    }
                    3|4=>{
                        let unit=self.text(OUTPUT_UNIT);
                        if unit.trim().is_empty(){return Err(Error::Invalid("请设置派生结果单位".into()));}
                        Command::DerivePower{psd:left,transfer:self.input(RIGHT)?,name,output_unit:unit,
                            options:self.derivation_options(operation)?,coherence_id:self.coherence_id()}
                    }
                    5 => Command::ApplyDbProfile { id: left, control: self.control_points()? },
                    6 => Command::Interpolate { id: left, name, step: self.number(SPLIT, "插值步长")? },
                    7 => Command::Synthesize {
                        id: left, name, sample_rate: self.number(SPLIT, "采样率")?,
                        count: self.text(FLOOR).trim().parse().map_err(|_| Error::Invalid("点数必须为整数".into()))?,
                        seed: 0,
                    },
                    8 | 9 => {
                        let output_unit = self.text(OUTPUT_UNIT);
                        Command::DeriveTime { time: left, transfer: self.input(RIGHT)?, name, output_unit,
                            options: self.derivation_options(operation)?,
                        }
                    }
                    PSD_RATIO => Command::PsdTransfer { base: left, response: self.input(RIGHT)?, name },
                    _=>return Ok(()),
                };
                self.send(WorkspaceRequest::Execute(command));
            }
            BATCH => {
                if SendMessageW(self.control(BATCH), BM_GETCHECK, 0, 0) == BST_CHECKED as isize {
                    let selected_name = self.single().ok().and_then(|id| self.client.snapshot().workspace.curves.iter()
                        .find(|curve| curve.id == id).map(|curve| curve.name.clone()));
                    let name = self.text(NAME);
                    if name == "结果" || selected_name.as_deref() == Some(name.as_str()) {
                        self.set_field(NAME, "{name} · {mode}");
                    }
                }
            }
            CANCEL=>self.client.request(Request::Stop),
            CLOSE=>{self.closing=true;if self.client.snapshot().busy{self.client.request(Request::Stop);}else{DestroyWindow(self.hwnd);}}
            _=>{}
        }
        Ok(())
    }
    unsafe fn build(&mut self){
        self.toolbar=controls::toolbar(self.hwnd,self.font,self.dpi,TOOLBAR,&[
            (OPEN,STD_FILEOPEN,"打开工作区"),(SAVE,STD_FILESAVE,"保存工作区"),
            (IMPORT,STD_PASTE,"导入曲线"),(EXPORT,STD_COPY,"导出选中曲线"),
            (DELETE,STD_DELETE,"删除选中曲线"),(UNDO,STD_UNDO,"撤销"),(REDO,STD_REDOW,"重做"),
            (OPEN_RECIPE,STD_PROPERTIES,"打开派生配方"),(SAVE_RECIPE,STD_FILESAVE,"保存派生配方")]);
        let list=self.add("SysListView32","",LIST,WS_TABSTOP|WS_BORDER|LVS_REPORT|LVS_SHOWSELALWAYS,
            16,44,840,180);
        SendMessageW(list,LVM_SETEXTENDEDLISTVIEWSTYLE,0,(LVS_EX_FULLROWSELECT|LVS_EX_GRIDLINES|LVS_EX_DOUBLEBUFFER)as isize);
        for (index,(title,width)) in [("曲线",270),("类型",110),("单位",140),("点数",80),("来源 / 状态",220)].iter().enumerate(){
            let title=wide(title);let mut column:LVCOLUMNW=std::mem::zeroed();
            column.mask=LVCF_TEXT|LVCF_WIDTH|LVCF_SUBITEM;column.cx=*width*self.dpi/96;
            column.pszText=title.as_ptr()as *mut u16;column.iSubItem=index as i32;
            SendMessageW(list,LVM_INSERTCOLUMNW,index,&column as *const _ as isize);
        }
        self.add("STATIC","名称",0,0,16,240,48,24);
        self.add("EDIT","结果",NAME,WS_TABSTOP|ES_AUTOHSCROLL as u32,72,236,430,28);
        self.add("BUTTON","重命名",RENAME,WS_TABSTOP|BS_PUSHBUTTON as u32,516,236,104,28);
        self.add("BUTTON","编辑控制点…",EDIT_POINTS,WS_TABSTOP|BS_PUSHBUTTON as u32,636,236,220,28);
        self.combo(CHANNEL,16,280,260,&[]);
        self.combo(TRACE,290,280,180,&controls::TRACES.iter().map(|v|controls::trace_label(*v).to_string()).collect::<Vec<_>>());
        SendMessageW(self.control(TRACE),CB_SETCURSEL,1,0);
        self.add("BUTTON","添加分析曲线",ADD,WS_TABSTOP|BS_PUSHBUTTON as u32,484,280,136,28);
        self.add("BUTTON","绘制到上图",UPPER,WS_TABSTOP|BS_PUSHBUTTON as u32,636,280,104,28);
        self.add("BUTTON","绘制到下图",LOWER,WS_TABSTOP|BS_PUSHBUTTON as u32,752,280,104,28);
        self.add("STATIC","输入 A",0,0,16,327,56,24);self.combo(LEFT,72,322,330,&[]);
        self.add("STATIC","输入 B",0,0,420,327,56,24);self.combo(RIGHT,476,322,380,&[]);
        self.combo(OPERATION,16,366,180,&["PSD 相加","PSD 相减","PSD 拼合","FRF 正向派生","FRF 逆向派生",
            "dB 控制点","等步长插值","PSD 合成时程","FRF 正向派生时程","FRF 逆向派生时程",
            "PSD 比值传递率（B/A）","手工传递率（dB）"].map(String::from));
        self.add("STATIC","分界 / Hz",SPLIT_LABEL,0,212,371,108,22);
        self.add("EDIT","100",SPLIT,WS_TABSTOP|ES_AUTOHSCROLL as u32,324,366,72,28);
        self.add("STATIC","过渡 / Hz",FLOOR_LABEL,0,410,371,88,22);
        self.add("EDIT","0",FLOOR,WS_TABSTOP|ES_AUTOHSCROLL as u32,504,366,116,28);
        self.add("BUTTON","执行运算",EXECUTE,WS_TABSTOP|BS_PUSHBUTTON as u32,636,366,92,28);
        self.add("BUTTON","导出派生结果…",EXPORT_DERIVED,WS_TABSTOP|BS_PUSHBUTTON as u32,736,366,120,28);
        self.add("STATIC","控制点 / Hz, dB",POINT_LABEL,0,16,411,140,24);
        self.add("EDIT","",POINTS,WS_TABSTOP|ES_MULTILINE as u32|ES_AUTOVSCROLL as u32|WS_VSCROLL,160,408,460,66);
        for (id, label, value, x, y, label_width) in [
            (INPUT_FACTOR, "数据系数", "1", 16, 408, 80),
            (TRANSFER_FACTOR, "传递率系数", "1", 211, 408, 96),
            (FREQ_MIN, "低频 / Hz", "", 16, 444, 80),
            (FREQ_MAX, "高频 / Hz", "", 211, 444, 96),
        ] {
            self.add("STATIC", label, id + 100, 0, x, y + 4, label_width, 24);
            self.add("EDIT", value, id, WS_TABSTOP | ES_AUTOHSCROLL as u32, x + label_width, y, 92, 28);
        }
        self.add("STATIC", "相干性修正", COHERENCE + 100, 0, 410, 413, 210, 22);
        self.combo(COHERENCE, 410, 444, 210, &["不修正".into()]);
        self.add("STATIC", "结果类型", PSD_RESULT + 100, 0, 16, 482, 80, 24);
        self.combo(PSD_RESULT, 96, 478, 210, &["PSD".into(), "CumPSD".into(), "地基振动".into(), "近似时域".into()]);
        self.add("BUTTON", "批量处理选中曲线", BATCH, WS_TABSTOP | BS_AUTOCHECKBOX as u32, 410, 478, 210, 26);
        self.add("BUTTON", "使用配方换算和控制点", RECIPE_OPTIONS, WS_TABSTOP | BS_AUTOCHECKBOX as u32, 636, 478, 220, 26);
        self.add("BUTTON","取消任务",CANCEL,WS_TABSTOP|BS_PUSHBUTTON as u32,636,408,104,28);
        self.add("BUTTON","关闭",CLOSE,WS_TABSTOP|BS_PUSHBUTTON as u32,752,408,104,28);
        self.add("STATIC","结果单位",0,0,636,448,76,22);
        self.add("EDIT","",OUTPUT_UNIT,WS_TABSTOP|ES_AUTOHSCROLL as u32,712,444,144,28);
        self.add("STATIC","",STATUS,0x00004000,16,510,678,28);
        self.add("BUTTON","派生结果校核…",VERIFY_DERIVED,WS_TABSTOP|BS_PUSHBUTTON as u32,704,506,152,28);
        self.refresh();SetTimer(self.hwnd,1,80,None);
    }
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT{
    if message==WM_NCCREATE{
        SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd,message,wp,lp);
    }
    if message==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()
        else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message{
        WM_CREATE=>{state.hwnd=hwnd;state.build();0}
        WM_TIMER=>{state.refresh();0}
        WM_COMMAND=>{
            if let Err(error)=state.command(wp&0xffff,(wp>>16)&0xffff){
                MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("曲线工作区").as_ptr(),MB_OK|MB_ICONERROR);
            }0
        }
        WM_NOTIFY=>{
            let header=&*(lp as *const NMHDR);
            if header.idFrom==LIST&&header.code==LVN_ITEMCHANGED{
                if SendMessageW(state.control(BATCH), BM_GETCHECK, 0, 0) != BST_CHECKED as isize {
                    if let Ok(id)=state.single(){
                    let snapshot=state.client.snapshot();
                    if let Some(curve)=snapshot.workspace.curves.iter().find(|c|c.id==id){
                        SetWindowTextW(state.control(NAME),wide(&curve.name).as_ptr());
                    }
                    }
                }
            }0
        }
        WM_CLOSE=>{let _=state.command(CLOSE,0);0}
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,client:Client)->Result<()>{
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeWorkspace");
    let window_class=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&window_class)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let context=Box::new(Context{state:RefCell::new(State{client,font,dpi,hwnd:0,toolbar:0,rows:vec![],
        last_document:0,last_analysis:0,last_error:None,coherence_ids:vec![],recipe_options:None,recipe_after_revision:None,
        interpolation: Default::default(),
        closing:false,plot_after_revision:None}),closed:Cell::new(false)});
    let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let width=888*dpi/96;let height=580*dpi/96;
    let x=((bounds.left+bounds.right-width)/2).max(0);let y=((bounds.top+bounds.bottom-height)/2).max(0);
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("曲线工作区").as_ptr(),
        WS_OVERLAPPED|WS_CAPTION|WS_SYSMENU,x,y,width,height,owner,0,instance,context.as_ref()as *const Context as *const c_void);
    if hwnd==0{return Err(std::io::Error::last_os_error().into());}
    crate::dialog_layout::fit(hwnd, owner);
    EnableWindow(owner,0);ShowWindow(hwnd,SW_SHOW);UpdateWindow(hwnd);
    let mut message=std::mem::zeroed();
    while !context.closed.get(){
        let result=GetMessageW(&mut message,0,0,0);
        if result<=0{
            DestroyWindow(hwnd);EnableWindow(owner,1);
            if result==0{PostQuitMessage(message.wParam as i32);}else{return Err(std::io::Error::last_os_error().into());}
            break;
        }
        crate::dialog_layout::dispatch(hwnd, &message);
    }
    EnableWindow(owner,1);SetForegroundWindow(owner);Ok(())
}
