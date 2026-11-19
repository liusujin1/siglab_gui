use crate::{controls::{self,wide},runtime::{Client,Request}};
use std::{cell::{Cell,RefCell},ffi::c_void};
use vna_core::{modal::{shape::{self, Shape},Measurement,Settings},workspace::CurveData,Error,Result};
use windows_sys::Win32::{Foundation::*,Graphics::Gdi::{HFONT,COLOR_BTNFACE,UpdateWindow},
    System::LibraryLoader::GetModuleHandleW,UI::{Controls::*,Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, VK_DELETE},WindowsAndMessaging::*}};

const MAPPING:usize=100;
const LOAD:usize=101;
const EXPORT:usize=102;
const POINT:usize=110;
const AXIS:usize=111;
const X:usize=112;
const Y:usize=113;
const Z:usize=114;
const RESPONSE_UNIT:usize=115;
const FORCE_UNIT:usize=116;
const RESPONSE_FACTOR:usize=117;
const FORCE_FACTOR:usize=118;
const APPLY:usize=119;
const DRIVER:usize=120;
const MINIMUM:usize=121;
const MAXIMUM:usize=122;
const ORDER:usize=123;
const IDENTIFY:usize=124;
const FIT:usize=125;
const PREVIEW:usize=126;
const STOP:usize=127;
const VIEW:usize=128;
const RESULTS:usize=130;
const DIAGNOSTICS:usize=131;
const STATUS:usize=132;
const LINES:usize=133;
const FORCE_AXIS:usize=134;
const RISK:usize=135;
const CLOSE:usize=136;
const SETTINGS:usize=137;
const SEARCH:usize=138;
const CANDIDATE_SETTINGS:usize=139;
const LOCAL:usize=140;
const COMPARE:usize=141;
const OPEN_SESSION:usize=142;
const SAVE_SESSION:usize=143;
const QUALITY:usize=144;
const SKELETON:usize=145;
const AUTO_LINES:usize=146;
const OPEN_MAPPING:usize=147;
const SAVE_MAPPING:usize=148;
const SAVE_MAPPING_XLSX:usize=149;
const LOCAL_FREQUENCY:usize=151;
const FIT_FREQUENCY:usize=152;
const SAVED_PREVIEW: usize = 153;
const RAW_PREVIEW: usize = 154;
const REMOVE_MODES: usize = 155;
const MAPPING_FILTER:&str="测点映射 CSV\0*.csv\0测点映射 Excel\0*.xlsx\0\0";

fn transfer_units(unit: &str) -> (&str, &str) {
    use vna_core::units::{physical, Kind};
    fn trim_unit(value: &str) -> &str { value.trim().trim_matches(['(', ')']) }
    if physical(unit).kind != Kind::Other {
        return (unit, "");
    }
    unit.match_indices('/').find_map(|(index, _)| {
        let response = trim_unit(&unit[..index]);
        let reference = trim_unit(&unit[index + 1..]);
        let response_kind = physical(response).kind;
        let reference_kind = physical(reference).kind;
        (reference_kind == Kind::Force || (matches!(response_kind, Kind::Motion(_))
            && matches!(reference_kind, Kind::Motion(_))) ||
            (!response.is_empty() && !reference.is_empty() && !response.contains('/') && !reference.contains('/')))
            .then_some((response, reference))
    }).unwrap_or((unit, ""))
}

#[cfg(test)]
#[test]
fn transfer_unit_parsing_preserves_slashes_in_motion_units() {
    assert_eq!(transfer_units("m/s^2/m/s^2"), ("m/s^2", "m/s^2"));
    assert_eq!(transfer_units("(mm/s)/N"), ("mm/s", "N"));
    assert_eq!(transfer_units("m/s^2"), ("m/s^2", ""));
    assert_eq!(transfer_units("V/V"), ("V", "V"));
}

fn line_text(lines: &[[String; 2]]) -> String {
    lines.iter().map(|[start, end]| format!("{start}\t{end}")).collect::<Vec<_>>().join("\r\n")
}

fn add_inferred_lines(mut lines: Vec<[String; 2]>, skeleton: &Shape) -> Result<Vec<[String; 2]>> {
    let key = |[start, end]: &[String; 2]| {
        let mut names = [start.trim().to_uppercase(), end.trim().to_uppercase()];
        names.sort();
        names
    };
    let mut existing: std::collections::BTreeSet<_> = lines.iter().map(key).collect();
    lines.extend(shape::infer_lines(skeleton)?.into_iter().filter(|line| existing.insert(key(line))));
    Ok(lines)
}
#[derive(Clone,Default)]
pub struct Draft {
    pub measurements:Vec<Measurement>,
    pub included:Vec<bool>,
    pub driving:usize,
    pub settings:Settings,
    pub lines:String,
    pub candidates:vna_core::modal::candidates::Settings,
    pub camera:Option<vna_core::modal::shape::Camera>,
    pub preview_views: vna_formats::modal::PreviewViews,
    pub local_frequency_hz: Option<f64>,
    pub geometry_points: Vec<vna_formats::point_map::Row>,
    document_identity:usize,
}
impl Draft {
    pub fn from_project(saved: &vna_formats::project::ModalDraft) -> Self {
        Self { measurements: saved.measurements.clone(), included: saved.included.clone(),
            driving: saved.driving, settings: saved.settings.clone(), lines: saved.lines.clone(),
            candidates: saved.candidate_settings.clone(), camera: saved.camera.clone(),
            preview_views: saved.preview_views.clone(),
            local_frequency_hz: saved.local_frequency_hz, geometry_points: saved.geometry_points.clone(),
            document_identity: 0 }
    }

    pub fn for_project(&self, snapshot: &crate::runtime::Snapshot) -> vna_formats::project::ModalDraft {
        if let Some(document) = &snapshot.modal_document {
            if self.document_identity != std::sync::Arc::as_ptr(document) as usize {
                return vna_formats::project::ModalDraft {
                    measurements: document.measurements.clone(), included: document.included.clone(),
                    driving: document.driving, settings: document.settings.clone(), camera: document.camera.clone(),
                    preview_views: document.preview_views.clone(),
                    candidate_settings: document.candidate_settings.clone(),
                    lines: line_text(&document.lines),
                    local_frequency_hz: document.local_frequency_hz,
                    geometry_points: document.geometry_points.clone(),
                };
            }
        }
        vna_formats::project::ModalDraft {
            measurements: self.measurements.clone(), included: self.included.clone(), driving: self.driving,
            settings: self.settings.clone(), candidate_settings: self.candidates.clone(), lines: self.lines.clone(),
            camera: self.camera.clone(),
            preview_views: self.preview_views.clone(),
            local_frequency_hz: self.local_frequency_hz,
            geometry_points: self.geometry_points.clone(),
        }
    }
}
struct State {
    draft:Draft,client:Client,font:HFONT,dpi:i32,hwnd:HWND,toolbar:HWND,
    last_result:usize,last_view:isize,last_error:Option<String>,closing:bool,selected:Option<usize>,
    pending_view:Option<(isize,usize)>,
    last_document:usize,
}
struct Context {state:RefCell<State>,closed:Cell<bool>}
impl State {
    unsafe fn control(&self,id:usize)->HWND{GetDlgItem(self.hwnd,id as i32)}
    unsafe fn text(&self,id:usize)->String{controls::content(self.control(id))}
    unsafe fn add(&self,class:&str,text:&str,id:usize,style:u32,x:i32,y:i32,w:i32,h:i32)->HWND {
        controls::add(self.hwnd,self.font,self.dpi,class,text,id,style,x,y,w,h)
    }
    unsafe fn selected_rows(&self,id:usize)->Vec<usize>{
        let mut selected=vec![];let mut row=-1isize;
        loop {row=SendMessageW(self.control(id),LVM_GETNEXTITEM,row as usize,LVNI_SELECTED as isize);
            if row<0{break;}selected.push(row as usize);}
        selected
    }
    unsafe fn columns(&self,id:usize,columns:&[(&str,i32)]) {
        SendMessageW(self.control(id),LVM_DELETEALLITEMS,0,0);
        while SendMessageW(self.control(id),LVM_DELETECOLUMN,0,0)!=0{}
        for (i,(name,width)) in columns.iter().enumerate() {
            let name=wide(name);let mut column:LVCOLUMNW=std::mem::zeroed();
            column.mask=LVCF_TEXT|LVCF_WIDTH;column.cx=width*self.dpi/96;column.pszText=name.as_ptr()as *mut u16;
            SendMessageW(self.control(id),LVM_INSERTCOLUMNW,i,&column as *const _ as isize);
        }
    }
    unsafe fn row(&self,id:usize,row:usize,values:&[String]) {
        let mut item:LVITEMW=std::mem::zeroed();
        item.mask=LVIF_TEXT;item.iItem=row as i32;
        for (column,value) in values.iter().enumerate() {
            let value=wide(value);item.iSubItem=column as i32;item.pszText=value.as_ptr()as *mut u16;
            SendMessageW(self.control(id),if column==0{LVM_INSERTITEMW}else{LVM_SETITEMTEXTW},row,&item as *const _ as isize);
        }
    }
    unsafe fn mappings(&mut self) {
        self.columns(MAPPING,&[("曲线",340),("测点",80),("方向",60),("坐标",190),("响应 / 力",180)]);
        for (i,m) in self.draft.measurements.iter().enumerate() {
            self.row(MAPPING,i,&[m.label.clone(),m.point.clone(),["X","Y","Z"][m.axis.min(2)].into(),
                format!("{:.4}, {:.4}, {:.4}",m.coordinates[0],m.coordinates[1],m.coordinates[2]),
                format!("{} / {}",m.response_unit,m.force_unit)]);
            let mut item:LVITEMW=std::mem::zeroed();item.stateMask=LVIS_STATEIMAGEMASK;
            item.state=if self.draft.included.get(i).copied().unwrap_or(true){2<<12}else{1<<12};
            SendMessageW(self.control(MAPPING),LVM_SETITEMSTATE,i,&item as *const _ as isize);
        }
        for (offset, point) in self.draft.geometry_points.iter().enumerate() {
            let index = self.draft.measurements.len() + offset;
            self.row(MAPPING, index, &["未绑定 FRF".into(), point.point.clone(), "—".into(),
                format!("{:.4}, {:.4}, {:.4}", point.coordinates[0], point.coordinates[1], point.coordinates[2]), String::new()]);
            let mut item: LVITEMW = std::mem::zeroed();
            item.stateMask = LVIS_STATEIMAGEMASK;
            item.state = if point.enabled { 2 << 12 } else { 1 << 12 };
            SendMessageW(self.control(MAPPING), LVM_SETITEMSTATE, index, &item as *const _ as isize);
        }
        controls::combo_items(self.control(DRIVER),&self.draft.measurements.iter().map(|m|m.label.clone()).collect::<Vec<_>>(),self.draft.driving);
        if !self.draft.measurements.is_empty() || !self.draft.geometry_points.is_empty() {
            let total = self.draft.measurements.len() + self.draft.geometry_points.len();
            let index = self.selected.unwrap_or(0).min(total - 1);
            self.selected = Some(index);
            let mut item: LVITEMW = std::mem::zeroed();
            item.stateMask = LVIS_SELECTED | LVIS_FOCUSED;
            item.state = item.stateMask;
            SendMessageW(self.control(MAPPING), LVM_SETITEMSTATE, index, &item as *const _ as isize);
            SendMessageW(self.control(MAPPING), LVM_ENSUREVISIBLE, index, 0);
            self.populate(index);
        } else { self.selected = None; }
    }
    fn workspace_measurements(&self) -> Vec<Measurement> {
        let snapshot=self.client.snapshot();
        let curves = &snapshot.workspace.curves;
        let mut coherence_by_source = std::collections::BTreeMap::new();
        for curve in curves.iter().filter(|curve| curve.trace == vna_core::traces::TraceKind::Coherence) {
            if let Some(identity) = measured_pair(curve) {
                coherence_by_source.entry(identity).and_modify(|entry| *entry = None).or_insert(Some(curve));
            }
        }
        curves.iter().filter(|curve| curve.has_transfer_phase()).enumerate().filter_map(|(index,curve)|{
            let CurveData::Complex{x,y}=&curve.data else{return None};
            let (response_unit,force_unit)=transfer_units(&curve.unit);
            let source_unit = |field: &str| curve.provenance.metadata.get(field).and_then(serde_json::Value::as_str)
                .filter(|value| !value.is_empty());
            let source_key = |field: &str, legacy: &str| pair_number(curve, field, legacy)
                .and_then(|value| value.checked_sub(1))
                .map(|index| format!("ai{index}"));
            let file_name = match curve.provenance.source_files.as_slice() {
                [file] => file.clone(),
                _ => String::new(),
            };
            let coherence = measured_pair(curve).and_then(|identity| coherence_by_source.get(&identity).copied().flatten())
                .and_then(|curve| match &curve.data {
                    CurveData::Real { x: frequencies, y: coherence } if frequencies == x && coherence.len() == y.len() => {
                        Some(coherence.iter().copied().map(|value| value.filter(|v| (-1e-12..=1. + 1e-12).contains(v))
                            .map(|v| v.clamp(0., 1.))).collect())
                    }
                    _ => None,
                }).unwrap_or_default();
            Some(Measurement{label:curve.name.clone(),file_name,
                force_key:source_key("source_reference_number", "vna_reference_number").unwrap_or_else(|| format!("workspace:{}:reference",curve.id)),
                response_key:source_key("source_response_number", "vna_channel_number").unwrap_or_else(|| format!("workspace:{}",curve.id)),
                point:format!("P{}",curve.id),axis:0,coordinates:[index as f64,0.,0.],frequency_hz:x.clone(),values:y.clone(),
                response_unit:source_unit("source_response_unit").or_else(|| source_unit("vna_response_unit")).unwrap_or(response_unit).into(),
                force_unit:source_unit("source_reference_unit").or_else(|| source_unit("vna_reference_unit")).unwrap_or(force_unit).into(),
                response_factor:1.,force_factor:1.,
                coherence,force_axis:None,
                mass_warning:source_unit("native_modal_amplitude_warning").unwrap_or_default().into()})
        }).collect()
    }
    unsafe fn from_workspace(&mut self) {
        self.draft.measurements=self.workspace_measurements();
        self.draft.camera=None;
        self.draft.preview_views = Default::default();
        self.draft.included=vec![true;self.draft.measurements.len()];self.draft.driving=0;self.selected=None;
        self.mappings();
    }
    unsafe fn populate(&self,index:usize) {
        let is_bound = index < self.draft.measurements.len();
        for id in [AXIS, RESPONSE_UNIT, FORCE_UNIT, RESPONSE_FACTOR, FORCE_FACTOR, RISK, FORCE_AXIS] {
            EnableWindow(self.control(id), i32::from(is_bound));
        }
        let Some(m)=self.draft.measurements.get(index) else {
            if let Some(point) = self.draft.geometry_points.get(index - self.draft.measurements.len()) {
                for (id, value) in [(POINT, point.point.clone()), (X, point.coordinates[0].to_string()),
                    (Y, point.coordinates[1].to_string()), (Z, point.coordinates[2].to_string())] {
                    SetWindowTextW(self.control(id), wide(&value).as_ptr());
                }
                for id in [RESPONSE_UNIT, FORCE_UNIT, RESPONSE_FACTOR, FORCE_FACTOR, RISK] {
                    SetWindowTextW(self.control(id), wide("").as_ptr());
                }
            }
            return;
        };
        for (id,value) in [(POINT,m.point.clone()),(X,m.coordinates[0].to_string()),(Y,m.coordinates[1].to_string()),
            (Z,m.coordinates[2].to_string()),(RESPONSE_UNIT,m.response_unit.clone()),(FORCE_UNIT,m.force_unit.clone()),
            (RESPONSE_FACTOR,m.response_factor.to_string()),(FORCE_FACTOR,m.force_factor.to_string()),(RISK,m.mass_warning.clone())] {
            SetWindowTextW(self.control(id),wide(&value).as_ptr());
        }
        SendMessageW(self.control(AXIS),CB_SETCURSEL,m.axis,0);
        SendMessageW(self.control(FORCE_AXIS),CB_SETCURSEL,m.force_axis.map_or(0,|v|v+1),0);
    }
    unsafe fn apply(&mut self)->Result<()> {
        let index=self.selected.ok_or_else(||Error::Invalid("请选择一条测点映射".into()))?;
        self.draft.included=(0..self.draft.measurements.len()).map(|i|
            SendMessageW(self.control(MAPPING),LVM_GETITEMSTATE,i,LVIS_STATEIMAGEMASK as isize)>>12==2).collect();
        let measurement_count = self.draft.measurements.len();
        let mapping = self.control(MAPPING);
        for (offset, point) in self.draft.geometry_points.iter_mut().enumerate() {
            point.enabled = SendMessageW(mapping, LVM_GETITEMSTATE, measurement_count + offset, LVIS_STATEIMAGEMASK as isize) >> 12 == 2;
        }
        self.draft.driving=SendMessageW(self.control(DRIVER),CB_GETCURSEL,0,0).max(0)as usize;
        let number=|id|->Result<f64>{
            let value:f64=self.text(id).trim().parse().map_err(|_|Error::Invalid("坐标或系数格式错误".into()))?;
            if !value.is_finite(){return Err(Error::Invalid("坐标和系数必须为有限数值".into()));}Ok(value)
        };
        let label = self.text(POINT).trim().to_owned();
        if label.is_empty() || label.contains(['\t', '\r', '\n']) {
            return Err(Error::Invalid("测点名称不能为空或包含换行、制表符".into()));
        }
        let coordinates = [number(X)?, number(Y)?, number(Z)?];
        if index >= measurement_count {
            let point = &mut self.draft.geometry_points[index - measurement_count];
            point.point = label;
            point.coordinates = coordinates;
            self.mappings();
            return Ok(());
        }
        let mut m=self.draft.measurements[index].clone();
        m.point=label;m.axis=SendMessageW(self.control(AXIS),CB_GETCURSEL,0,0).max(0)as usize;
        m.coordinates=coordinates;
        m.response_unit=self.text(RESPONSE_UNIT);m.force_unit=self.text(FORCE_UNIT);
        m.response_factor=number(RESPONSE_FACTOR)?;m.force_factor=number(FORCE_FACTOR)?;
        m.mass_warning=self.text(RISK);
        m.force_axis=match SendMessageW(self.control(FORCE_AXIS),CB_GETCURSEL,0,0){1=>Some(0),2=>Some(1),3=>Some(2),_=>None};
        if m.point.trim().is_empty()||m.response_factor==0.||m.force_factor<=0.{return Err(Error::Invalid("测点不能为空，响应系数须非零，力系数须为正".into()));}
        self.draft.measurements[index]=m;
        self.mappings();
        Ok(())
    }
    unsafe fn collect_draft(&mut self) -> Result<()> {
        if self.selected.is_some(){self.apply()?;}
        let read=|id|self.text(id).trim().parse::<f64>().map_err(|_|Error::Invalid("频段格式错误".into()));
        let minimum=read(MINIMUM)?;let maximum=read(MAXIMUM)?;
        self.draft.settings.minimum_hz=minimum;self.draft.settings.maximum_hz=maximum;
        self.draft.settings.maximum_order=self.text(ORDER).trim().parse().map_err(|_|Error::Invalid("模型阶次格式错误".into()))?;
        self.draft.settings.validate()?;
        self.draft.local_frequency_hz = self.text(LOCAL_FREQUENCY).trim().parse::<f64>().ok()
            .filter(|value| value.is_finite() && *value > 0.);
        self.draft.driving=SendMessageW(self.control(DRIVER),CB_GETCURSEL,0,0).max(0)as usize;
        self.draft.lines=self.text(LINES);
        self.draft.included=(0..self.draft.measurements.len()).map(|i|{
            SendMessageW(self.control(MAPPING),LVM_GETITEMSTATE,i,LVIS_STATEIMAGEMASK as isize)>>12==2
        }).collect();
        Ok(())
    }
    unsafe fn request(&mut self,manual:bool)->Result<vna_core::modal::Request> {
        self.collect_draft()?;
        let indices: Vec<_> = self.draft.included.iter().enumerate()
            .filter_map(|(index, included)| included.then_some(index)).collect();
        let driving=indices.iter().position(|i|*i==self.draft.driving).ok_or_else(||Error::Invalid("同点同向驱动点必须包含在勾选响应中".into()))?;
        let selected=if manual {
            let snapshot=self.client.snapshot();
            let result=snapshot.modal_result.as_ref().ok_or_else(||Error::Invalid("请先识别并选择极点".into()))?;
            if SendMessageW(self.control(VIEW),CB_GETCURSEL,0,0)!=1{return Err(Error::Invalid("请在极点表中选择极点".into()));}
            let poles:Vec<_>=self.selected_rows(RESULTS).iter().filter_map(|i|result.poles.get(*i).cloned()).collect();
            if poles.is_empty(){return Err(Error::Invalid("请选择要拟合的极点".into()));}Some(poles)
        }else{None};
        Ok(vna_core::modal::Request{measurements:indices.iter().map(|i|self.draft.measurements[*i].clone()).collect(),
            driving_index:driving,settings:self.draft.settings.clone(),selected_poles:selected})
    }
    unsafe fn confirm_measurement(&self, request: &vna_core::modal::Request) -> bool {
        let driving = &request.measurements[request.driving_index];
        let message = format!(
            "驱动点：{} / {}\r\n参考通道：{}\r\n\r\n请确认实际激励力已标定，各次测量的施力位置、方向及结构工况一致，所选驱动点为同点同向响应。",
            driving.point, ["X", "Y", "Z"][driving.axis], driving.force_key,
        );
        MessageBoxW(self.hwnd, wide(&message).as_ptr(), wide("确认模态识别输入").as_ptr(),
            MB_OKCANCEL | MB_ICONQUESTION | MB_DEFBUTTON2) == IDOK
    }
    unsafe fn candidate_request(&mut self)->Result<vna_core::modal::candidates::Request>{
        self.collect_draft()?;
        let mut settings=self.draft.candidates.clone();
        settings.minimum_hz=self.draft.settings.minimum_hz;settings.maximum_hz=self.draft.settings.maximum_hz;
        let curves=self.draft.measurements.iter().zip(&self.draft.included)
            .filter_map(|(measurement, enabled)| enabled.then_some(measurement))
            .map(|m|vna_core::modal::candidates::Curve{
            label:m.label.clone(),frequency_hz:m.frequency_hz.clone(),
            values:m.values.iter().map(|v|v.map(|v|v*m.response_factor/m.force_factor)).collect(),
        }).collect();
        Ok(vna_core::modal::candidates::Request{curves,settings})
    }
    unsafe fn fit_frequency(&mut self, frequency: f64) -> Result<()> {
        let request = self.request(false)?;
        let settings = &request.settings;
        if !frequency.is_finite() || frequency <= 0. || frequency < settings.minimum_hz
            || (settings.maximum_hz > 0. && frequency > settings.maximum_hz) {
            return Err(Error::Invalid("局部拟合频率须为识别频段内的正数".into()));
        }
        let old = self.client.snapshot().modal_local.as_ref().map_or(0, |result| std::sync::Arc::as_ptr(result) as usize);
        self.pending_view = Some((4, old));
        self.client.request(Request::ModalLocal { request, frequency });
        Ok(())
    }
    unsafe fn lines(&self)->Result<Vec<[String;2]>>{
        let mut lines=vec![];
        for line in self.text(LINES).lines().filter(|v|!v.trim().is_empty()){
            let fields: Vec<_> = if line.contains('\t') {
                line.split('\t').map(str::trim).collect()
            } else if line.contains([',', '，', ';']) {
                line.split([',', '，', ';']).map(str::trim).collect()
            } else {
                line.split_whitespace().collect()
            };
            let [start, end] = fields.as_slice() else {
                return Err(Error::Invalid("骨架线每行需包含两个测点名称".into()));
            };
            if start.is_empty() || end.is_empty() {
                return Err(Error::Invalid("骨架线端点不能为空".into()));
            }
            lines.push([(*start).into(), (*end).into()]);
        }Ok(lines)
    }
    unsafe fn skeleton(&mut self, lines: &[[String; 2]]) -> Result<Shape> {
        if self.selected.is_some() { self.apply()?; }
        make_skeleton(&self.draft.measurements, &self.draft.included, &self.draft.geometry_points, lines)
    }
    unsafe fn load_mapping(&mut self, path: &std::path::Path) -> Result<()> {
        let rows = vna_formats::point_map::load(path)?;
        let (geometry, bound): (Vec<_>, Vec<_>) = rows.into_iter().partition(vna_formats::point_map::Row::is_geometry_only);
        let reference = self.draft.measurements.get(self.draft.driving);
        let workspace = self.workspace_measurements();
        let candidates = if workspace.iter().any(|measurement| measurement.response_key.starts_with("ai")) {
            &workspace
        } else {
            &self.draft.measurements
        };
        let (measurements, included, _) = vna_formats::point_map::bind(&bound, candidates)?;
        let driving = measurements.iter().enumerate().position(|(index, measurement)| included[index] &&
            reference.is_some_and(|previous| previous.file_name == measurement.file_name &&
                previous.force_key == measurement.force_key && previous.response_key == measurement.response_key &&
                previous.axis == measurement.axis)).or_else(|| included.iter().position(|enabled| *enabled)).unwrap_or(0);
        let names: std::collections::BTreeSet<_> = measurements.iter().map(|measurement| measurement.point.to_uppercase())
            .chain(geometry.iter().map(|row| row.point.to_uppercase())).collect();
        let mut lines = self.lines()?;
        lines.retain(|line| line.iter().all(|point| names.contains(&point.to_uppercase())));
        if included.iter().any(|enabled| *enabled) || geometry.iter().any(|row| row.enabled) {
            let skeleton = make_skeleton(&measurements, &included, &geometry, &lines)?;
            lines = add_inferred_lines(lines, &skeleton)?;
        }
        self.draft.measurements = measurements;
        self.draft.geometry_points = geometry;
        self.draft.included = included;
        self.draft.driving = driving;
        self.draft.lines = line_text(&lines);
        self.draft.camera = None;
        self.draft.preview_views = Default::default();
        SetWindowTextW(self.control(LINES), wide(&self.draft.lines).as_ptr());
        self.selected = None;
        self.mappings();
        Ok(())
    }
    unsafe fn refresh(&mut self) {
        let snapshot=self.client.snapshot();let active=snapshot.busy||snapshot.running;
        let document_identity=snapshot.modal_document.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
        if document_identity!=self.last_document{
            self.last_document=document_identity;
            if let Some(document)=&snapshot.modal_document{
                self.draft=Draft{measurements:document.measurements.clone(),included:document.included.clone(),
                    driving:document.driving,settings:document.settings.clone(),candidates:document.candidate_settings.clone(),
                    lines:line_text(&document.lines),camera:document.camera.clone(),
                    preview_views: document.preview_views.clone(),
                    local_frequency_hz: document.local_frequency_hz,
                    geometry_points: document.geometry_points.clone(),
                    document_identity};
                for (id,value) in [(MINIMUM,self.draft.settings.minimum_hz.to_string()),(MAXIMUM,self.draft.settings.maximum_hz.to_string()),
                    (ORDER,self.draft.settings.maximum_order.to_string()),(LINES,self.draft.lines.clone()),
                    (LOCAL_FREQUENCY,self.draft.local_frequency_hz.map_or_else(String::new, |frequency| frequency.to_string()))]{
                    SetWindowTextW(self.control(id),wide(&value).as_ptr());
                }
                self.mappings();self.last_result=usize::MAX;
                if document.identified.is_none() && document.candidates.is_some() {
                    SendMessageW(self.control(VIEW), CB_SETCURSEL, 3, 0);
                }
            }
        }
        let candidate_identity=snapshot.modal_candidates.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
        let local_identity=snapshot.modal_local.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
        if let Some((view,old))=self.pending_view {
            let current=if view==3{candidate_identity}else{local_identity};
            if current!=old{SendMessageW(self.control(VIEW),CB_SETCURSEL,view as usize,0);self.pending_view=None;}
            else if snapshot.error.is_some()||snapshot.status=="已取消"{self.pending_view=None;}
        }
        let view=SendMessageW(self.control(VIEW),CB_GETCURSEL,0,0);
        let identity=match view{3=>candidate_identity,4=>local_identity,
            _=>snapshot.modal_result.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize)};
        if identity!=self.last_result||view!=self.last_view {
            self.last_result=identity;self.last_view=view;
            ShowWindow(self.control(RESULTS),if view==2{SW_HIDE}else{SW_SHOW});
            ShowWindow(self.control(DIAGNOSTICS),if view==2{SW_SHOW}else{SW_HIDE});
            self.columns(RESULTS,match view{
                1=>&[("频率 / Hz",120),("阻尼 / %",100),("阶次",60),("连续阶次",90),("状态",480)],
                3=>&[("频率 / Hz",120),("方法",220),("得分",90),("连续阶次",90),("证据",300)],
                4=>&[("通道",240),("拟合误差 / %",140),("状态",450)],
                _=>&[("频率 / Hz",120),("阻尼 / %",100),("质量 / kg",100),("拟合误差",100),("质量校核",430)],
            });
            if let Some(result)=&snapshot.modal_result {
                if view==1 {
                    for (i,pole) in result.poles.iter().enumerate(){self.row(RESULTS,i,&[
                        format!("{:.6}",pole.frequency_hz),format!("{:.5}",pole.damping_ratio*100.),pole.order.to_string(),
                        pole.stable_count.to_string(),pole.stability_reason.clone()]);}
                }else if view==0 {
                    for (i,mode) in result.modes.iter().enumerate(){self.row(RESULTS,i,&[
                        format!("{:.6}",mode.frequency_hz),format!("{:.5}",mode.damping_ratio*100.),
                        mode.mass_kg.map_or_else(||"—".into(),|v|format!("{v:.6}")),format!("{:.3}%",mode.fit_error*100.),mode.status.clone()]);}
                }
            }
            if view==3 {if let Some(result)=&snapshot.modal_candidates {
                for (i,row) in result.candidates.iter().enumerate(){self.row(RESULTS,i,&[
                    format!("{:.6}",row.frequency_hz),row.methods.join(" + "),format!("{:.4}",row.score),
                    row.stable_orders.to_string(), if result.stale { "历史候选，请重新搜索" }
                    else if row.confirmed { "谱峰与稳定极点共同支持" } else { "候选，尚未质量校核" }.into()]);}
            }}
            if view==4 {if let (Some(input),Some(result))=(&snapshot.modal_local_input,&snapshot.modal_local) {
                for (i,m) in input.measurements.iter().enumerate(){self.row(RESULTS,i,&[
                    m.label.clone(),format!("{:.4}",result.errors[i]*100.),
                    if result.accepted[i]{"局部拟合通过，仅供显示，无质量结果"}else{"拟合未通过，未纳入振型"}.into()]);}
            }}
            let mut messages=vec![];
            if let Some(result)=&snapshot.modal_result{messages.extend(result.diagnostics.clone());messages.extend(result.warnings.clone());}
            if let Some(result)=&snapshot.modal_candidates{messages.extend(result.warnings.clone());}
            if let Some(result)=&snapshot.modal_local{messages.extend(result.warnings.clone());}
            SetWindowTextW(self.control(DIAGNOSTICS),wide(&messages.join("\r\n")).as_ptr());
        }
        for id in [LOAD,EXPORT,SEARCH,CANDIDATE_SETTINGS,LOCAL,COMPARE,OPEN_SESSION,SAVE_SESSION,QUALITY] {
            let available = match id {
                EXPORT => snapshot.modal_result.as_ref().is_some_and(|result| !result.modes.is_empty()),
                COMPARE => snapshot.modal_result.as_ref().is_some_and(|result| result.reconstructed.is_some()),
                QUALITY => snapshot.modal_result.is_some(),
                _ => true,
            };
            SendMessageW(self.toolbar, TB_ENABLEBUTTON, id, isize::from(!active && available));
        }
        EnableWindow(self.control(REMOVE_MODES), i32::from(!active && view == 0
            && snapshot.modal_result.as_ref().is_some_and(|result| !result.modes.is_empty())
            && SendMessageW(self.control(RESULTS), LVM_GETSELECTEDCOUNT, 0, 0) > 0));
        for id in [MAPPING,POINT,X,Y,Z,APPLY,DRIVER,MINIMUM,
            MAXIMUM,ORDER,IDENTIFY,FIT,PREVIEW,LINES,SETTINGS,SKELETON,AUTO_LINES,OPEN_MAPPING,
            SAVE_MAPPING,SAVE_MAPPING_XLSX,LOCAL_FREQUENCY,FIT_FREQUENCY,RAW_PREVIEW]{EnableWindow(self.control(id),i32::from(!active));}
        EnableWindow(self.control(SAVED_PREVIEW), i32::from(!active && self.draft.preview_views.single_frequency.is_some()));
        let bound = self.selected.is_some_and(|index| index < self.draft.measurements.len());
        for id in [AXIS, RESPONSE_UNIT, FORCE_UNIT, RESPONSE_FACTOR, FORCE_FACTOR, RISK, FORCE_AXIS] {
            EnableWindow(self.control(id), i32::from(!active && bound));
        }
        EnableWindow(self.control(STOP),i32::from(active));
        SetWindowTextW(self.control(STATUS),wide(&snapshot.status).as_ptr());
        if snapshot.error!=self.last_error {
            self.last_error=snapshot.error.clone();
            if let Some(error)=&self.last_error{MessageBoxW(self.hwnd,wide(error).as_ptr(),wide("模态识别").as_ptr(),MB_OK|MB_ICONERROR);}
        }
        if self.closing&&!active{KillTimer(self.hwnd,1);DestroyWindow(self.hwnd);}
    }
    unsafe fn command(&mut self,id:usize)->Result<()> {
        match id {
            LOAD=>self.from_workspace(),
            OPEN_MAPPING => {
                if let Some(path) = controls::choose_file(self.hwnd, false, "导入测点映射", MAPPING_FILTER, "", "csv")? {
                    self.load_mapping(&path)?;
                }
            }
            SAVE_MAPPING | SAVE_MAPPING_XLSX => {
                if self.selected.is_some() { self.apply()?; }
                let mut rows = vna_formats::point_map::from_measurements(&self.draft.measurements, &self.draft.included)?;
                rows.extend(self.draft.geometry_points.iter().cloned());
                let (filter, name, extension) = if id == SAVE_MAPPING_XLSX {
                    ("测点映射 Excel\0*.xlsx\0\0", "point_mapping.xlsx", "xlsx")
                } else {
                    ("测点映射 CSV\0*.csv\0\0", "point_mapping.csv", "csv")
                };
                if let Some(path) = controls::choose_file(self.hwnd, true, "导出测点映射", filter, name, extension)? {
                    vna_formats::point_map::save(&path, &rows)?;
                }
            }
            OPEN_SESSION=>{
                if let Some(path)=controls::choose_file(self.hwnd,false,"恢复模态会话","模态会话\0*.vnamodal\0\0","","vnamodal")?{
                    self.client.request(Request::LoadModalSession{path});
                }
            }
            SAVE_SESSION=>{
                self.collect_draft()?;
                let snapshot=self.client.snapshot();
                let draft = self.draft.for_project(&snapshot);
                let results = snapshot.modal_results_for(&draft);
                let document=vna_formats::modal::Document{
                    measurements:self.draft.measurements.clone(),included:self.draft.included.clone(),driving:self.draft.driving,
                    settings:self.draft.settings.clone(),candidate_settings:self.draft.candidates.clone(),lines:self.lines()?,camera:self.draft.camera.clone(),
                    preview_views: self.draft.preview_views.clone(),
                    identified: results.identified, candidates: results.candidates, local: results.local,
                    local_frequency_hz: self.draft.local_frequency_hz, geometry_points: self.draft.geometry_points.clone(),
                    ..Default::default()
                };
                document.validate()?;
                if let Some(path)=controls::choose_file(self.hwnd,true,"保存模态会话","模态会话\0*.vnamodal\0\0","modal-session.vnamodal","vnamodal")?{
                    self.client.request(Request::SaveModalSession{path,document});
                }
            }
            APPLY=>self.apply()?,
            SETTINGS=>{
                let mut settings=self.draft.settings.clone();
                settings.minimum_hz=self.text(MINIMUM).trim().parse().map_err(|_|Error::Invalid("频段格式错误".into()))?;
                settings.maximum_hz=self.text(MAXIMUM).trim().parse().map_err(|_|Error::Invalid("频段格式错误".into()))?;
                settings.maximum_order=self.text(ORDER).trim().parse().map_err(|_|Error::Invalid("模型阶次格式错误".into()))?;
                settings.validate()?;
                if let Some(settings)=crate::modal_settings::show(self.hwnd,self.font,self.dpi,&settings)?{self.draft.settings=settings;}
            }
            CANDIDATE_SETTINGS=>{
                if let Some(settings)=crate::candidate_settings::show(self.hwnd,self.font,self.dpi,&self.draft.candidates)?{
                    self.draft.candidates=settings;
                }
            }
            SEARCH=>{
                let request=self.candidate_request()?;
                let old=self.client.snapshot().modal_candidates.as_ref().map_or(0,|v|std::sync::Arc::as_ptr(v)as usize);
                self.pending_view=Some((3,old));self.client.request(Request::ModalCandidates{request});
            }
            LOCAL=>{
                if SendMessageW(self.control(VIEW),CB_GETCURSEL,0,0)!=3{return Err(Error::Invalid("请在候选表中选择一个频率".into()));}
                let selected=self.selected_rows(RESULTS);
                if selected.len()!=1{return Err(Error::Invalid("请选择一个候选频率".into()));}
                let snapshot=self.client.snapshot();
                let result=snapshot.modal_candidates.ok_or_else(||Error::Invalid("请先搜索候选".into()))?;
                if result.stale { return Err(Error::Invalid("历史候选仅供比对，请先重新搜索".into())); }
                let request=self.candidate_request()?;
                let prepared=vna_core::modal::candidates::prepare(&request.curves,&request.settings)?;
                if prepared.fingerprint!=result.fingerprint{return Err(Error::Invalid("曲线、频段或候选参数已变化，请重新搜索".into()));}
                let frequency=result.candidates.get(selected[0]).ok_or_else(||Error::Invalid("候选已变化，请重新选择".into()))?.frequency_hz;
                SetWindowTextW(self.control(LOCAL_FREQUENCY), wide(&frequency.to_string()).as_ptr());
                self.fit_frequency(frequency)?;
            }
            FIT_FREQUENCY => {
                let frequency = self.text(LOCAL_FREQUENCY).trim().parse()
                    .map_err(|_| Error::Invalid("局部拟合频率格式错误".into()))?;
                self.fit_frequency(frequency)?;
            }
            RAW_PREVIEW => {
                self.collect_draft()?;
                let frequency = self.draft.local_frequency_hz
                    .ok_or_else(|| Error::Invalid("请输入有效的单频点预览频率".into()))?;
                let (shape, base_scale) = Shape::from_frequency(&self.draft.measurements, &self.draft.included,
                    frequency, self.draft.geometry_points.iter().map(|row| (row.point.as_str(), row.coordinates)),
                    &self.lines()?)?;
                let preview = vna_formats::modal::SingleFrequencyPreview {
                    shape, requested_frequency_hz: frequency, base_scale, historical_fit: None,
                };
                preview.validate()?;
                self.show_saved_preview(preview.clone())?;
                self.draft.preview_views.single_frequency = Some(preview);
            }
            SAVED_PREVIEW => {
                let preview = self.draft.preview_views.single_frequency.clone()
                    .ok_or_else(|| Error::Invalid("当前会话没有保存的振型预览".into()))?;
                self.show_saved_preview(preview)?;
            }
            IDENTIFY|FIT=>{
                let request=self.request(id==FIT)?;
                if self.confirm_measurement(&request) { self.client.request(Request::Modal{request}); }
            }
            REMOVE_MODES => {
                let snapshot = self.client.snapshot();
                if snapshot.busy || snapshot.running { return Err(Error::Invalid("请先停止当前任务".into())); }
                if SendMessageW(self.control(VIEW), CB_GETCURSEL, 0, 0) != 0 {
                    return Err(Error::Invalid("请在模态表中选择要删除的模态".into()));
                }
                let rows = self.selected_rows(RESULTS);
                if rows.is_empty() { return Err(Error::Invalid("请先选择要删除的模态".into())); }
                let expected = snapshot.modal_result.ok_or_else(|| Error::Invalid("没有可编辑的模态结果".into()))?;
                if self.last_result != std::sync::Arc::as_ptr(&expected) as usize {
                    return Err(Error::Invalid("模态结果已变化，请重新选择".into()));
                }
                let request = self.request(false)?;
                self.client.request(Request::RemoveModalModes { request, expected, rows });
            }
            SKELETON => {
                self.collect_draft()?;
                let shape = self.skeleton(&self.lines()?)?;
                if self.draft.preview_views.skeleton.is_none() {
                    self.draft.preview_views.skeleton = self.draft.camera.clone();
                }
                crate::shape_window::show_skeleton(self.hwnd, self.font, self.dpi, shape,
                    &mut self.draft.preview_views.skeleton)?;
                self.draft.preview_views.mode_selected = false;
            }
            AUTO_LINES => {
                let lines = self.lines()?;
                let skeleton = self.skeleton(&lines)?;
                self.draft.lines = line_text(&add_inferred_lines(lines, &skeleton)?);
                SetWindowTextW(self.control(LINES), wide(&self.draft.lines).as_ptr());
            }
            EXPORT=>{
                let request = self.request(false)?;
                let prepared = vna_core::modal::prepare(&request.measurements, request.driving_index, &request.settings)?;
                let snapshot = self.client.snapshot();
                let result = snapshot.modal_result.as_ref().filter(|result| !result.modes.is_empty())
                    .ok_or_else(|| Error::Invalid("没有可导出的拟合模态".into()))?;
                if prepared.fingerprint != result.fingerprint {
                    return Err(Error::Invalid("测点或处理参数已修改，请重新识别后再导出".into()));
                }
                if let Some(path)=controls::choose_file(self.hwnd,true,"导出模态识别结果",
                    "模态汇总 CSV\0*.csv\0完整识别 JSON\0*.json\0\0","modal-identification","csv")? {
                    self.client.request(Request::SaveModalResult{path});
                }
            }
            PREVIEW=>{
                let request=self.request(false)?;
                let configured_lines = self.lines()?;
                make_skeleton(&self.draft.measurements, &self.draft.included, &self.draft.geometry_points, &configured_lines)?;
                let enabled: std::collections::BTreeSet<_> = request.measurements.iter()
                    .map(|measurement| measurement.point.trim().to_uppercase()).collect();
                let lines = configured_lines.into_iter().filter(|line| line.iter()
                    .all(|point| enabled.contains(&point.trim().to_uppercase()))).collect();
                let prepared=vna_core::modal::prepare(&request.measurements,request.driving_index,&request.settings)?;
                let snapshot=self.client.snapshot();
                if SendMessageW(self.control(VIEW),CB_GETCURSEL,0,0)==4 {
                    let result=snapshot.modal_local.ok_or_else(||Error::Invalid("请先完成局部拟合".into()))?;
                    let input=snapshot.modal_local_input.ok_or_else(||Error::Invalid("没有局部拟合输入".into()))?;
                    if prepared.fingerprint!=result.fingerprint{return Err(Error::Invalid("测点或处理参数已修改，请重新拟合后预览".into()));}
                    if self.draft.preview_views.mode_shape.is_none() {
                        self.draft.preview_views.mode_shape = self.draft.camera.clone();
                    }
                    crate::shape_window::show_local(self.hwnd,self.font,self.dpi,input,result,lines,
                        &mut self.draft.preview_views.mode_shape, &mut self.draft.preview_views.playback)?;
                    self.draft.preview_views.mode_selected = true;
                    return Ok(());
                }
                let input=snapshot.modal_input.ok_or_else(||Error::Invalid("请先完成模态识别".into()))?;
                let result=snapshot.modal_result.ok_or_else(||Error::Invalid("没有识别结果".into()))?;
                if prepared.fingerprint!=result.fingerprint{return Err(Error::Invalid("测点或处理参数已修改，请重新识别后预览".into()));}
                if SendMessageW(self.control(VIEW),CB_GETCURSEL,0,0)!=0{return Err(Error::Invalid("请在模态表中选择振型".into()));}
                let selected=self.selected_rows(RESULTS);
                if selected.len()!=1{return Err(Error::Invalid("请选择一个已拟合模态".into()));}
                if self.draft.preview_views.mode_shape.is_none() {
                    self.draft.preview_views.mode_shape = self.draft.camera.clone();
                }
                crate::shape_window::show(self.hwnd,self.font,self.dpi,input,result,selected[0],lines,
                    &mut self.draft.preview_views.mode_shape, &mut self.draft.preview_views.playback)?;
                self.draft.preview_views.mode_selected = true;
            }
            COMPARE=>{
                let request=self.request(false)?;
                let prepared=vna_core::modal::prepare(&request.measurements,request.driving_index,&request.settings)?;
                let snapshot=self.client.snapshot();
                let result=snapshot.modal_result.ok_or_else(||Error::Invalid("请先完成模态识别".into()))?;
                let input=snapshot.modal_input.ok_or_else(||Error::Invalid("没有模态输入".into()))?;
                if prepared.fingerprint!=result.fingerprint{return Err(Error::Invalid("输入已变化，请重新识别后对比".into()));}
                crate::modal_plot::show(self.hwnd,self.font,self.dpi,input,result)?;
            }
            QUALITY=>{
                let mut request=self.request(false)?;
                let prepared=vna_core::modal::prepare(&request.measurements,request.driving_index,&request.settings)?;
                let snapshot=self.client.snapshot();
                let result=snapshot.modal_result.ok_or_else(||Error::Invalid("请先完成模态识别".into()))?;
                if prepared.fingerprint!=result.fingerprint{return Err(Error::Invalid("输入已变化，请重新识别后校核".into()));}
                if let Some(selected)=crate::modal_quality::show(self.hwnd,self.font,self.dpi,result.clone())?{
                    request.selected_poles=Some(selected.iter().map(|index|result.poles[*index].clone()).collect());
                    if self.confirm_measurement(&request) { self.client.request(Request::Modal{request}); }
                }
            }
            STOP=>self.client.request(Request::Stop),
            VIEW=>self.refresh(),
            CLOSE=>{self.collect_draft()?;self.closing=true;
                if self.client.snapshot().busy{self.client.request(Request::Stop);}self.refresh();}
            _=>{}
        }
        Ok(())
    }
    unsafe fn show_saved_preview(&mut self, preview: vna_formats::modal::SingleFrequencyPreview) -> Result<()> {
        if self.draft.preview_views.mode_shape.is_none() {
            self.draft.preview_views.mode_shape = self.draft.camera.clone();
        }
        crate::shape_window::show_single_frequency(self.hwnd, self.font, self.dpi, preview,
            &mut self.draft.preview_views.mode_shape, &mut self.draft.preview_views.playback)?;
        self.draft.preview_views.mode_selected = true;
        Ok(())
    }
    unsafe fn build(&mut self) {
        self.toolbar=controls::toolbar(self.hwnd,self.font,self.dpi,150,&[
            (LOAD,STD_PASTE,"载入工作区复数 FRF"),(EXPORT,STD_COPY,"导出识别结果"),
            (CANDIDATE_SETTINGS,STD_PROPERTIES,"候选搜索参数"),(SEARCH,STD_FIND,"搜索候选"),(LOCAL,STD_REDOW,"局部拟合预览"),
            (COMPARE,STD_PRINTPRE,"实测与重构对比"),(OPEN_SESSION,STD_FILEOPEN,"恢复模态会话"),(SAVE_SESSION,STD_FILESAVE,"保存模态会话"),
            (QUALITY,STD_PROPERTIES,"稳定图与 AutoMAC 校核")]);
        for (id, label, x, width) in [
            (OPEN_MAPPING, "导入测点映射…", 16, 142),
            (SAVE_MAPPING, "导出映射 CSV…", 166, 142),
            (SAVE_MAPPING_XLSX, "导出映射 Excel…", 316, 152),
            (AUTO_LINES, "补齐自动连线", 476, 136),
            (SKELETON, "测点骨架…", 620, 122),
        ] {
            self.add("BUTTON", label, id, WS_TABSTOP|BS_PUSHBUTTON as u32, x, 31, width, 28);
        }
        for (id,y,h) in [(MAPPING,69,77),(RESULTS,402,136)]{
            let style = WS_TABSTOP|WS_BORDER|LVS_REPORT|LVS_SHOWSELALWAYS
                | if id == MAPPING { LVS_SINGLESEL } else { 0 };
            let list=self.add("SysListView32","",id,style,16,y,870,h);
            SendMessageW(list,LVM_SETEXTENDEDLISTVIEWSTYLE,0,(LVS_EX_FULLROWSELECT|LVS_EX_GRIDLINES|LVS_EX_DOUBLEBUFFER|
                if id==MAPPING{LVS_EX_CHECKBOXES}else{0})as isize);
        }
        for (label,id,x,w) in [("测点",POINT,16,88),("方向",AXIS,116,54),("X",X,182,72),("Y",Y,266,72),("Z",Z,350,72),
            ("响应单位",RESPONSE_UNIT,434,140),("力单位",FORCE_UNIT,586,88)] {
            self.add("STATIC",label,0,0,x,150,w,22);
            if id==AXIS {
                let combo=self.add("COMBOBOX","",id,WS_TABSTOP|CBS_DROPDOWNLIST as u32,x,172,w,160);
                controls::combo_items(combo,&["X","Y","Z"].map(String::from),0);
            }else{self.add("EDIT","",id,WS_TABSTOP|ES_AUTOHSCROLL as u32,x,172,w,26);}
        }
        self.add("BUTTON","应用测点",APPLY,WS_TABSTOP|BS_PUSHBUTTON as u32,688,171,90,28);
        self.add("STATIC","力方向",0,0,790,150,90,22);
        let axis=self.add("COMBOBOX","",FORCE_AXIS,WS_TABSTOP|CBS_DROPDOWNLIST as u32,790,172,96,160);
        controls::combo_items(axis,&["未指定","X","Y","Z"].map(String::from),0);
        for (label,id,x,w) in [("响应系数",RESPONSE_FACTOR,16,106),("力系数",FORCE_FACTOR,134,106),("幅值风险",RISK,252,294),("骨架线",LINES,558,328)] {
            self.add("STATIC",label,0,0,x,202,w,22);
            self.add("EDIT","",id,WS_TABSTOP|if id==LINES{(ES_MULTILINE|ES_AUTOVSCROLL|ES_WANTRETURN) as u32|WS_VSCROLL}else{ES_AUTOHSCROLL as u32},x,224,w,30);
        }
        self.add("STATIC","同点同向驱动点",0,0,16,260,300,22);
        self.add("COMBOBOX","",DRIVER,WS_TABSTOP|WS_VSCROLL|CBS_DROPDOWNLIST as u32,16,282,340,240);
        for (label,id,value,x,w) in [("下限 / Hz",MINIMUM,self.draft.settings.minimum_hz.to_string(),368,130),
            ("上限 / Hz",MAXIMUM,self.draft.settings.maximum_hz.to_string(),510,130),
            ("最大阶次",ORDER,self.draft.settings.maximum_order.to_string(),652,126)] {
            self.add("STATIC",label,0,0,x,260,w,22);self.add("EDIT",&value,id,WS_TABSTOP|ES_AUTOHSCROLL as u32,x,282,w,28);
        }
        self.add("STATIC","稳定性与质量",0,0,790,260,96,22);
        self.add("BUTTON","校核参数…",SETTINGS,WS_TABSTOP|BS_PUSHBUTTON as u32,790,282,96,28);
        for (id,name,x,w) in [(IDENTIFY,"识别",16,88),(FIT,"拟合选中极点",116,138),(PREVIEW,"振型预览",266,126),(STOP,"取消计算",404,112)] {
            self.add("BUTTON",name,id,WS_TABSTOP|BS_PUSHBUTTON as u32,x,322,w,28);
        }
        let view=self.add("COMBOBOX","",VIEW,WS_TABSTOP|CBS_DROPDOWNLIST as u32,528,322,250,180);
        controls::combo_items(view,&["模态表","稳定极点表","诊断信息","候选表","局部拟合表"].map(String::from),0);
        self.add("BUTTON","关闭",CLOSE,WS_TABSTOP|BS_PUSHBUTTON as u32,790,322,96,28);
        self.add("STATIC","预览频率 / Hz",0,0,16,369,120,24);
        let frequency_text = self.draft.local_frequency_hz.map_or_else(String::new, |frequency| frequency.to_string());
        self.add("EDIT",&frequency_text,LOCAL_FREQUENCY,WS_TABSTOP|ES_AUTOHSCROLL as u32,140,362,126,28);
        self.add("BUTTON","拟合指定频率",FIT_FREQUENCY,WS_TABSTOP|BS_PUSHBUTTON as u32,278,362,126,28);
        self.add("BUTTON", "查看已存振型…", SAVED_PREVIEW, WS_TABSTOP | BS_PUSHBUTTON as u32, 416, 362, 144, 28);
        self.add("BUTTON", "单频点预览…", RAW_PREVIEW, WS_TABSTOP | BS_PUSHBUTTON as u32, 572, 362, 136, 28);
        self.add("BUTTON", "删除选中模态", REMOVE_MODES, WS_TABSTOP | BS_PUSHBUTTON as u32, 724, 362, 162, 28);
        self.add("EDIT","",DIAGNOSTICS,ES_READONLY as u32|ES_MULTILINE as u32|WS_VSCROLL,16,402,870,136);
        ShowWindow(self.control(DIAGNOSTICS),SW_HIDE);
        self.add("STATIC","",STATUS,0x00004000,16,550,870,26);
        SetWindowTextW(self.control(LINES),wide(&self.draft.lines).as_ptr());
        if self.draft.measurements.is_empty() && self.draft.geometry_points.is_empty(){self.from_workspace();}else{self.mappings();}
        self.refresh();SetTimer(self.hwnd,1,80,None);
    }
}
fn measured_pair(curve: &vna_core::workspace::WorkspaceCurve) -> Option<(&str, u64, u64)> {
    let [file] = curve.provenance.source_files.as_slice() else { return None; };
    Some((file.as_str(), pair_number(curve, "source_reference_number", "vna_reference_number")?,
        pair_number(curve, "source_response_number", "vna_channel_number")?))
}

fn pair_number(curve: &vna_core::workspace::WorkspaceCurve, field: &str, legacy: &str) -> Option<u64> {
    let metadata = &curve.provenance.metadata;
    metadata.get(field).or_else(|| metadata.get(legacy))?.as_u64().filter(|number| *number > 0)
}

fn make_skeleton(measurements: &[Measurement], included: &[bool], points: &[vna_formats::point_map::Row],
    lines: &[[String; 2]]) -> Result<Shape> {
    Shape::from_skeleton_with_geometry(measurements, included,
        points.iter().map(|point| (point.point.as_str(), point.coordinates, point.enabled)), lines)
}
unsafe extern "system" fn procedure(hwnd:HWND,message:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    if message==WM_NCCREATE {
        SetWindowLongPtrW(hwnd,GWLP_USERDATA,(*(lp as *const CREATESTRUCTW)).lpCreateParams as isize);
        return DefWindowProcW(hwnd,message,wp,lp);
    }
    if message==WM_NCDESTROY{SetWindowLongPtrW(hwnd,GWLP_USERDATA,0);return DefWindowProcW(hwnd,message,wp,lp);}
    let Some(context)=(GetWindowLongPtrW(hwnd,GWLP_USERDATA)as *const Context).as_ref()
        else{return DefWindowProcW(hwnd,message,wp,lp)};
    if message==WM_DESTROY{context.closed.set(true);return 0;}
    let Ok(mut state)=context.state.try_borrow_mut()else{return DefWindowProcW(hwnd,message,wp,lp)};
    match message {
        WM_CREATE=>{state.hwnd=hwnd;state.build();0}
        WM_TIMER=>{state.refresh();0}
        WM_COMMAND=>{
            if let Err(error)=state.command(wp&0xffff){MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("模态识别").as_ptr(),MB_OK|MB_ICONERROR);}0
        }
        WM_NOTIFY=>{
            let header=&*(lp as *const NMHDR);
            if header.idFrom==MAPPING&&header.code==LVN_ITEMCHANGED {
                if let Some(index)=state.selected_rows(MAPPING).first().copied(){state.selected=Some(index);state.populate(index);}
            } else if header.idFrom == RESULTS && header.code == LVN_KEYDOWN {
                let key = &*(lp as *const NMLVKEYDOWN);
                if key.wVKey == VK_DELETE && IsWindowEnabled(state.control(REMOVE_MODES)) != 0 {
                    if let Err(error) = state.command(REMOVE_MODES) {
                        MessageBoxW(hwnd, wide(&error.to_string()).as_ptr(), wide("模态识别").as_ptr(), MB_OK | MB_ICONERROR);
                    }
                }
            }0
        }
        WM_CLOSE=>{
            if let Err(error) = state.command(CLOSE) {
                MessageBoxW(hwnd,wide(&error.to_string()).as_ptr(),wide("模态识别").as_ptr(),MB_OK|MB_ICONERROR);
            }
            0
        }
        _=>DefWindowProcW(hwnd,message,wp,lp),
    }
}
pub unsafe fn show(owner:HWND,font:HFONT,dpi:i32,client:Client,draft:&mut Draft)->Result<()> {
    let instance=GetModuleHandleW(std::ptr::null());let class=wide("PythonVNANativeModalIdentification");
    let wc=WNDCLASSW{lpfnWndProc:Some(procedure),hInstance:instance,hCursor:LoadCursorW(0,IDC_ARROW),
        hbrBackground:(COLOR_BTNFACE+1)as _,lpszClassName:class.as_ptr(),..std::mem::zeroed()};
    if RegisterClassW(&wc)==0&&GetLastError()!=ERROR_CLASS_ALREADY_EXISTS{return Err(std::io::Error::last_os_error().into());}
    let last_document=draft.document_identity;
    let context=Box::new(Context{state:RefCell::new(State{draft:draft.clone(),client,font,dpi,hwnd:0,toolbar:0,
        last_result:usize::MAX,last_view:-1,last_error:None,closing:false,selected:None,pending_view:None,
        last_document}),closed:Cell::new(false)});
    let width=920*dpi/96;let height=620*dpi/96;let mut bounds=std::mem::zeroed();GetWindowRect(owner,&mut bounds);
    let hwnd=CreateWindowExW(WS_EX_DLGMODALFRAME|WS_EX_CONTROLPARENT,class.as_ptr(),wide("模态识别与测点映射").as_ptr(),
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
    *draft=context.state.borrow().draft.clone();
    EnableWindow(owner,1);SetForegroundWindow(owner);Ok(())
}
