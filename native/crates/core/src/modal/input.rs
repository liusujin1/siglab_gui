use crate::{Error,Result};
use num_complex::Complex64;
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use std::{collections::HashSet,f64::consts::PI};

#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(default)]
pub struct Settings {
    pub minimum_hz:f64,pub maximum_hz:f64,pub maximum_order:usize,
    pub frequency_tolerance:f64,pub damping_tolerance:f64,pub mac_tolerance:f64,
    pub stable_orders:usize,pub maximum_fit_error:f64,pub maximum_complexity:f64,
}
impl Default for Settings {
    fn default()->Self {Self{minimum_hz:0.,maximum_hz:0.,maximum_order:24,
        frequency_tolerance:0.01,damping_tolerance:0.10,mac_tolerance:0.95,stable_orders:3,
        maximum_fit_error:0.15,maximum_complexity:0.20}}
}
impl Settings {
    pub fn validate(&self)->Result<()> {
        if !(6..=80).contains(&self.maximum_order)||self.maximum_order%2!=0
            ||self.stable_orders<3||self.stable_orders>40
            ||!self.minimum_hz.is_finite()||!self.maximum_hz.is_finite()
            ||self.minimum_hz<0.||self.maximum_hz<0.
            ||(self.maximum_hz!=0.&&self.minimum_hz>=self.maximum_hz)
            ||[self.frequency_tolerance,self.damping_tolerance,self.maximum_fit_error,self.maximum_complexity].iter()
                .any(|v|!v.is_finite()||*v<=0.||*v>=1.)
            ||!self.mac_tolerance.is_finite()||self.mac_tolerance<=0.||self.mac_tolerance>1. {
            return Err(Error::Invalid("模态频段、阶次或稳定性/质量校核参数无效".into()));
        }
        Ok(())
    }
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Measurement {
    pub label:String,pub file_name:String,pub force_key:String,pub response_key:String,
    pub point:String,pub axis:usize,pub coordinates:[f64;3],
    pub frequency_hz:Vec<f64>,pub values:Vec<Option<Complex64>>,pub response_unit:String,
    #[serde(default="default_force")] pub force_unit:String,
    #[serde(default="one")] pub response_factor:f64,
    #[serde(default="one")] pub force_factor:f64,
    #[serde(default)] pub coherence:Vec<Option<f64>>,
    #[serde(default)] pub force_axis:Option<usize>,
    #[serde(default)] pub mass_warning:String,
}
fn default_force()->String{"N".into()}
fn one()->f64{1.}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Input {
    pub frequency_hz:Vec<f64>,
    pub receptance:Vec<Vec<Complex64>>,
    pub coherence:Vec<Vec<Option<f64>>>,
    pub measurements:Vec<Measurement>,
    pub driving_index:usize,pub settings:Settings,pub fingerprint:String,pub warnings:Vec<String>,
}
impl Input {
    pub fn validate(&self)->Result<()> {
        self.settings.validate()?;
        let channels=self.measurements.len();let n=self.frequency_hz.len();
        if channels==0||channels>256||self.driving_index>=channels||n<32.max(self.settings.maximum_order*3)
            ||n.checked_mul(channels).map_or(true,|values|values>super::MAX_MODAL_VALUES)
            ||self.receptance.len()!=n||self.coherence.len()!=n
            ||self.frequency_hz.iter().any(|f|!f.is_finite()||*f<=0.)
            ||self.frequency_hz.windows(2).any(|p|p[1]<=p[0])
            ||self.receptance.iter().any(|row|row.len()!=channels||row.iter().any(|v|!v.re.is_finite()||!v.im.is_finite()))
            ||self.coherence.iter().any(|row|row.len()!=channels||row.iter().flatten().any(|v|!v.is_finite()||!(0.0..=1.0).contains(v))) {
            return Err(Error::Invalid("模态输入的频率、复数响应或相干性维度无效".into()));
        }Ok(())
    }
}
pub fn response_scale(unit:&str)->Result<(i32,f64)> {
    let mut unit=crate::units::canonical(unit);
    if unit.ends_with("/n"){unit.truncate(unit.len()-2);}
    crate::units::motion(&unit).ok_or_else(||Error::Invalid(format!("不支持或未明确的响应单位：{unit}")))
}
pub fn prepare(measurements:&[Measurement],driving_index:usize,settings:&Settings)->Result<Input> {
    settings.validate()?;
    if measurements.is_empty()||measurements.len()>256||driving_index>=measurements.len() {
        return Err(Error::Invalid("请选择有效的同点同向驱动点响应".into()));
    }
    let force_axis=measurements[driving_index].force_axis;
    if measurements.iter().any(|m|m.force_axis!=force_axis||m.force_axis.map_or(false,|a|a>2)) {
        return Err(Error::Invalid("单输入识别不能混合不同敲击方向".into()));
    }
    if force_axis.map_or(false,|axis|axis!=measurements[driving_index].axis) {
        return Err(Error::Invalid("驱动点响应必须与力参考同点同向".into()));
    }
    let mut identities=HashSet::new();let mut frozen=vec![];let mut converted=vec![];
    let mut band_values = 0;
    for original in measurements {
        let mut measurement=original.clone();let m=&mut measurement;
        if m.axis>2||m.point.trim().is_empty()||m.coordinates.iter().any(|v|!v.is_finite())
            ||m.force_key.trim().is_empty()||m.response_key.trim().is_empty() {
            return Err(Error::Invalid(format!("{}：测点坐标、方向或输入/响应通道无效",m.label)));
        }
        if !identities.insert((m.point.to_uppercase(),m.axis)) {
            return Err(Error::Invalid(format!("测点 {} 的方向重复",m.point)));
        }
        if m.frequency_hz.len()!=m.values.len()||m.frequency_hz.len()>2_097_152
            ||(!m.coherence.is_empty()&&m.coherence.len()!=m.values.len()) {
            return Err(Error::Invalid(format!("{}：FRF、相干性与频率形状不一致",m.label)));
        }
        let mut f=vec![];let mut h=vec![];let mut coh=vec![];
        for (i,&frequency) in m.frequency_hz.iter().enumerate() {
            if !frequency.is_finite()||frequency<=0.||frequency<settings.minimum_hz
                ||(settings.maximum_hz>0.&&frequency>settings.maximum_hz){continue;}
            band_values += 1;
            if band_values > super::MAX_MODAL_VALUES {
                return Err(Error::Invalid(format!("所选频段超过 {} 个通道频点，请缩小识别频段", super::MAX_MODAL_VALUES)));
            }
            let value=m.values[i].filter(|v|v.re.is_finite()&&v.im.is_finite())
                .ok_or_else(||Error::Invalid(format!("{}：FRF 有内部缺失值",m.label)))?;
            let quality=m.coherence.get(i).copied().flatten();
            if quality.map_or(false,|v|!v.is_finite()||!(0.0..=1.0).contains(&v)) {
                return Err(Error::Invalid("相干性必须位于 0 到 1".into()));
            }
            f.push(frequency);h.push(value);coh.push(quality);
        }
        if f.len()<32||f.windows(2).any(|p|p[1]<=p[0]) {
            return Err(Error::Invalid(format!("{}：至少需要 32 个严格递增的正频率点",m.label)));
        }
        let norm=h.iter().map(|v|v.norm_sqr()).sum::<f64>().sqrt();
        let imaginary=h.iter().map(|v|v.im*v.im).sum::<f64>().sqrt();
        if norm==0.||imaginary<=norm*1e-12 {return Err(Error::Invalid(format!("{}：FRF 全零或缺少可用相位",m.label)));}
        let (power,scale)=response_scale(&m.response_unit)?;
        let force_scale=match m.force_unit.as_str(){"N"=>1.,"kN"=>1000.,"mN"=>0.001,
            _=>return Err(Error::Invalid("力单位必须明确为 N、kN 或 mN".into()))};
        if !m.response_factor.is_finite()||m.response_factor==0.||!m.force_factor.is_finite()||m.force_factor<=0. {
            return Err(Error::Invalid("响应系数须非零，力系数须大于零".into()));
        }
        let values:Vec<_>=f.iter().zip(&h).map(|(f,h)|h*scale*m.response_factor/(force_scale*m.force_factor)
            /Complex64::new(0.,2.*PI*f).powi(power)).collect();
        if values.iter().any(|v|!v.re.is_finite()||!v.im.is_finite()){return Err(Error::Invalid("模态单位换算溢出".into()));}
        m.frequency_hz=f;m.values=h.into_iter().map(Some).collect();m.coherence=coh;
        frozen.push(measurement);converted.push(values);
    }
    let mut base=0;let mut widest=0.;
    for (i,m) in frozen.iter().enumerate() {
        let spacing=super::median(&m.frequency_hz.windows(2).map(|v|v[1]-v[0]).collect::<Vec<_>>());
        if spacing>widest{base=i;widest=spacing;}
    }
    let low=frozen.iter().map(|m|m.frequency_hz[0]).fold(settings.minimum_hz,f64::max);
    let high=frozen.iter().map(|m|*m.frequency_hz.last().unwrap()).fold(
        if settings.maximum_hz>0.{settings.maximum_hz}else{f64::INFINITY},f64::min);
    let grid:Vec<_>=frozen[base].frequency_hz.iter().copied().filter(|f|*f>=low&&*f<=high).collect();
    if grid.len()<32.max(settings.maximum_order*3) {
        return Err(Error::Invalid("共同频段有效点不足，请调整频段或降低模型阶次".into()));
    }
    if grid.len().saturating_mul(frozen.len()) > super::MAX_MODAL_VALUES {
        return Err(Error::Invalid(format!("共同频段对齐后超过 {} 个通道频点，请缩小识别频段", super::MAX_MODAL_VALUES)));
    }
    let mut receptance=vec![vec![Complex64::default();frozen.len()];grid.len()];
    let mut quality=vec![vec![None;frozen.len()];grid.len()];
    for (column,m) in frozen.iter().enumerate() {
        let mut index=0;
        for (row,&f) in grid.iter().enumerate() {
            while index+1<m.frequency_hz.len()&&m.frequency_hz[index+1]<f {index+=1;}
            let (left,right)=if m.frequency_hz[index]==f{(index,index)}else{(index,(index+1).min(m.frequency_hz.len()-1))};
            let weight=if left==right{0.}else{(f-m.frequency_hz[left])/(m.frequency_hz[right]-m.frequency_hz[left])};
            receptance[row][column]=converted[column][left]*(1.-weight)+converted[column][right]*weight;
            quality[row][column]=if weight==0.{m.coherence[left]}else if weight==1.{m.coherence[right]}
                else{m.coherence[left].zip(m.coherence[right]).map(|(a,b)|a*(1.-weight)+b*weight)};
        }
    }
    let mut warnings=vec![];
    if frozen.iter().any(|m|m.frequency_hz!=frozen[base].frequency_hz){warnings.push("各文件网格不同，已在共同频段按最粗原始网格插值，不补带外数据".into());}
    if quality.iter().flatten().any(Option::is_none){warnings.push("部分或全部相干性未提供".into());}
    if frozen.iter().any(|m|!m.mass_warning.is_empty()){warnings.push("部分 FRF 存在绝对幅值风险，受影响驱动点不输出模态质量".into());}
    drop(converted);
    let mut digest = Sha256::new();
    serde_json::to_writer(&mut digest, &(super::ALGORITHM, &frozen, driving_index, settings))?;
    let fingerprint = format!("{:x}", digest.finalize());
    let input=Input{frequency_hz:grid,receptance,coherence:quality,measurements:frozen,driving_index,
        settings:settings.clone(),fingerprint,warnings};
    input.validate()?;Ok(input)
}
