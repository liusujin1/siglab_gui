use crate::{dsp,filter,ground::{Quantity,RealCurve},Error,Result};
use num_complex::Complex64;
use std::f64::consts::PI;

pub const STANDARD_GRAVITY_M_S2:f64=9.80665;
#[derive(Clone,Copy,Debug,PartialEq)]
pub enum Kind{Motion(i32),Force,Other}
#[derive(Clone,Debug)]
pub struct Physical {
    pub original:String,
    pub unit:String,
    pub scale:f64,
    pub kind:Kind,
}
pub fn canonical(unit:&str)->String{
    unit.to_lowercase().replace(' ',"").replace('²',"^2").replace("**","^")
        .replace('μ',"u").replace('µ',"u")
}
pub fn is_dimensionless(unit: &str) -> bool {
    matches!(unit.trim().to_lowercase().replace(' ', "").as_str(), "" | "1" | "-" | "none" | "无量纲")
}

pub fn motion(unit:&str)->Option<(i32,f64)>{
    let unit=canonical(unit);
    Some(match unit.trim_matches(['(',')']){
        "g"|"gs"=>(2,STANDARD_GRAVITY_M_S2),
        "m/s^2"|"m/s2"|"m/s/s"=>(2,1.),
        "mm/s^2"|"mm/s2"|"mm/s/s"=>(2,1e-3),
        "um/s^2"|"um/s2"|"um/s/s"=>(2,1e-6),
        "nm/s^2"|"nm/s2"|"nm/s/s"=>(2,1e-9),
        "m/s"=>(1,1.),"mm/s"=>(1,1e-3),"um/s"=>(1,1e-6),"nm/s"=>(1,1e-9),
        "m"=>(0,1.),"mm"=>(0,1e-3),"um"=>(0,1e-6),"nm"=>(0,1e-9),
        _=>return None,
    })
}
pub fn physical(unit:&str)->Physical{
    let original=unit.trim().to_string();
    if let Some((order,scale))=motion(&original){
        return Physical{original,unit:match order{0=>"m",1=>"m/s",_=>"m/s^2"}.into(),scale,kind:Kind::Motion(order)};
    }
    let force=match original.as_str(){"N"|"n"=>Some(1.),"kN"|"kn"=>Some(1000.),"mN"=>Some(0.001),"MN"=>Some(1e6),_=>None};
    if let Some(scale)=force{return Physical{original,unit:"N".into(),scale,kind:Kind::Force};}
    Physical{unit:original.clone(),original,scale:1.,kind:Kind::Other}
}
pub fn squared(unit:&str)->String{
    if unit.contains(['/', '^']){format!("({unit})^2")}else{format!("{unit}^2")}
}
pub fn density(unit:&str)->String{format!("{}/Hz",squared(unit))}

pub fn format_significant(value: f64, precision: usize) -> String {
    let precision = precision.max(1);
    let scientific = format!("{value:.decimals$e}", decimals = precision - 1);
    let Some((mantissa, exponent)) = scientific.split_once('e') else { return scientific.to_lowercase() };
    let Ok(exponent) = exponent.parse::<i32>() else { return scientific };
    if exponent < -4 || exponent >= precision as i32 {
        format!("{}e{exponent:+03}", strip_decimal_padding(mantissa))
    } else {
        let decimals = (precision as i32 - 1 - exponent).max(0) as usize;
        strip_decimal_padding(&format!("{value:.decimals$}")).to_owned()
    }
}

fn strip_decimal_padding(value: &str) -> &str {
    if value.contains('.') {
        value.trim_end_matches('0').trim_end_matches('.')
    } else {
        value
    }
}

pub fn density_base(unit: &str) -> Option<String> {
    let normalized = unit.trim().replace('²', "^2").replace(' ', "");
    let base = normalized.strip_suffix("/Hz").or_else(|| normalized.strip_suffix("/hz"))?
        .strip_suffix("^2")?;
    let base = base.strip_prefix('(').and_then(|value| value.strip_suffix(')')).unwrap_or(base);
    (!base.is_empty()).then(|| base.to_owned())
}

/// Values entering this conversion have already been calibrated and normalized to SI.
pub struct Conversion{pub derivative:i32,pub scale:f64,pub unit:String}
impl Conversion{
    pub fn new(source:&Physical,target:Quantity)->Self{
        if target==Quantity::Original{
            return Self{derivative:0,scale:1./source.scale,unit:source.original.clone()};
        }
        if source.kind==Kind::Force||target==Quantity::Force{
            return Self{derivative:0,scale:1.,unit:source.unit.clone()};
        }
        let order=match source.kind{Kind::Motion(order)=>order,_=>2};
        let derivative=2-target.order()-order;
        let scale=if target.order()>0{1e6}else{1.};
        let unit=if target.order()>0||matches!(source.kind,Kind::Motion(_)){target.time_unit().into()}else{source.unit.clone()};
        Self{derivative,scale,unit}
    }
    pub fn power_gain(&self,frequency:f64,highpass:Option<f64>)->f64{
        if self.derivative!=0&&frequency==0.{return 0.;}
        if self.derivative<0&&highpass.map_or(false,|cutoff|frequency<cutoff){return 0.;}
        (2.*PI*frequency).powi(self.derivative*2)*self.scale*self.scale
    }
    pub(crate) fn spectral_gain(&self, frequency: f64, highpass: Option<f64>) -> Complex64 {
        if self.derivative != 0 && frequency == 0.
            || self.derivative < 0 && highpass.is_some_and(|cutoff| frequency < cutoff)
        {
            Complex64::default()
        } else {
            Complex64::new(0., 2. * PI * frequency).powi(self.derivative) * self.scale
        }
    }
    pub fn apply_time(&self,values:&[f64],rate:f64,highpass:Option<f64>)->Result<Vec<f64>>{
        if values.len()<2||!rate.is_finite()||rate<=0.||values.iter().any(|v|!v.is_finite()){
            return Err(Error::Invalid("物理量换算的输入、长度或采样率无效".into()));
        }
        let converted=if self.derivative==0{values.iter().map(|v|v*self.scale).collect::<Vec<_>>()}
            else{
                let work=filter::remove_mean(values);let n=values.len();
                let mut bins=dsp::Spectrum::new(n)?.transform(&work,&vec![1.;n],false)?;
                for (index,value) in bins.iter_mut().enumerate(){
                    let frequency=index as f64*rate/n as f64;
                    if index==0||(self.derivative<0&&highpass.map_or(false,|cutoff|frequency<cutoff)){*value=Complex64::default();}
                    else{*value*=Complex64::new(0.,2.*PI*frequency).powi(self.derivative)*self.scale;}
                }
                dsp::inverse_real(&bins,n)?
            };
        if converted.iter().any(|v|!v.is_finite()){return Err(Error::Invalid("物理量换算溢出".into()));}
        Ok(converted)
    }
}
pub fn acceleration_psd(source:&Physical,frequency:&[f64],psd:&[f64])->Vec<f64>{
    let order=match source.kind{Kind::Motion(order)=>order,_=>2};
    frequency.iter().zip(psd).map(|(f,p)|p*(2.*PI*f).powi(2*(2-order))).collect()
}
pub fn stiffness(source:&Physical,reference:&Physical,frequency:&[f64],frf:&[Complex64])->RealCurve{
    if reference.kind!=Kind::Force{
        return crate::ground::dynamic_stiffness(frequency,frf,1.,1.);
    }
    let Kind::Motion(order)=source.kind else{return RealCurve{x:vec![],y:vec![]}};
    let mut result=RealCurve{x:vec![],y:vec![]};
    for (f,h) in frequency.iter().zip(frf).filter(|(f,_)|f.is_finite()&&**f>0.){
        let receptance=*h/Complex64::new(0.,2.*PI*f).powi(order);
        let value=1./receptance.norm();
        if value.is_finite()&&value>0.{result.x.push(*f);result.y.push(value);}
    }
    result
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn physical_units_do_not_confuse_prefixes_or_infer_force_from_voltage(){
        assert_eq!(physical("mN").scale,0.001);assert_eq!(physical("MN").scale,1e6);
        assert_eq!(physical("Gs").scale,STANDARD_GRAVITY_M_S2);
        assert_eq!(physical("μm/s²").kind,Kind::Motion(2));
        assert_eq!(physical("V").kind,Kind::Other);
        assert_eq!(physical("m/N").kind,Kind::Other);
    }
    #[test]
    fn velocity_and_displacement_are_not_integrated_again_and_derivatives_keep_phase(){
        let rate=1024.;let omega=2.*PI*16.;
        let displacement=(0..1024).map(|i|(omega*i as f64/rate).sin()).collect::<Vec<_>>();
        let velocity=Conversion::new(&physical("m"),Quantity::Velocity).apply_time(&displacement,rate,None).unwrap();
        let acceleration=Conversion::new(&physical("m"),Quantity::Acceleration).apply_time(&displacement,rate,None).unwrap();
        for i in 0..1024{
            assert!((velocity[i]-omega*(omega*i as f64/rate).cos()*1e6).abs()<0.01);
            assert!((acceleration[i]+omega*omega*displacement[i]).abs()<1e-5);
        }
        let converted=Conversion::new(&physical("um/s"),Quantity::Velocity);
        assert_eq!(converted.derivative,0);
        let raw=vec![1e-6,2e-6,3e-6];
        assert_eq!(converted.apply_time(&raw,rate,Some(100.)).unwrap(),vec![1.,2.,3.]);
    }
    #[test]
    fn original_quantity_keeps_calibrated_units_and_values_while_spectral_source_is_si(){
        let source=physical("Gs");assert_eq!(source.unit,"m/s^2");
        let conversion=Conversion::new(&source,Quantity::Original);
        assert_eq!(conversion.unit,"Gs");
        let values=[0.25,0.5,0.75].map(|v|v*source.scale);
        for (actual,expected) in conversion.apply_time(&values,100.,None).unwrap().iter().zip([0.25,0.5,0.75]){
            assert!((actual-expected).abs()<1e-14);
        }
    }
}
