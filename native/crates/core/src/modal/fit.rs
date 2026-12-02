use super::{cancelled,identify::{least_squares,mac,Identification,Mode,Pole},Input};
use crate::{Error,Result};
use levenberg_marquardt::{LeastSquaresProblem,LevenbergMarquardt};
use nalgebra::{DMatrix,DVector,Dyn,Owned};
use num_complex::Complex64;
use serde::{Deserialize,Serialize};
use std::{cell::{Cell,RefCell},f64::consts::PI,sync::atomic::AtomicBool};

const MIN_DAMPING: f64 = 1e-5;
const MAX_DAMPING: f64 = 0.5;
const MAX_JACOBIAN_VALUES: usize = 64_000_000;

pub struct LinearFit {
    pub coefficients:Vec<Vec<Complex64>>,
    pub reconstructed:Vec<Vec<Complex64>>,
}
pub fn lsfd(f:&[f64],receptance:&[Vec<Complex64>],frequencies:&[f64],damping:&[f64])->Result<LinearFit> {
    let channels=receptance.first().map_or(0,Vec::len);let modes=frequencies.len();
    if channels==0||modes==0||modes>40||f.len()<modes+3||f.len()!=receptance.len()||modes!=damping.len()
        ||f.iter().any(|v|!v.is_finite()||*v<=0.)||f.windows(2).any(|v|v[1]<=v[0])
        ||frequencies.iter().any(|v|!v.is_finite()||*v<=0.)||damping.iter().any(|v|!v.is_finite()||*v<=0.||*v>=MAX_DAMPING)
        ||receptance.iter().any(|row|row.len()!=channels||row.iter().any(|v|!v.re.is_finite()||!v.im.is_finite()))
        ||f.len().checked_mul(modes+2).map_or(true,|v|v>8_000_000) {
        return Err(Error::Invalid("LSFD 频率、阻尼或复数响应形状无效".into()));
    }
    let basis=DMatrix::from_fn(f.len(),modes+2,|row,column|{
        let w=2.*PI*f[row];
        if column==modes{Complex64::new(1.,0.)}
        else if column==modes+1{Complex64::new(-1./(w*w),0.)}
        else{let wn=2.*PI*frequencies[column];Complex64::new(1.,0.)/
            Complex64::new(wn*wn-w*w,2.*w*wn*damping[column])}
    });
    let mut design=DMatrix::from_fn(f.len(),modes+2,|row,column|basis[(row,column)]*(2.*PI*f[row]).powi(2));
    let scales:Vec<_>=(0..modes+2).map(|column|design.column(column).norm().max(f64::MIN_POSITIVE)).collect();
    for (column,scale) in scales.iter().enumerate(){design.column_mut(column).scale_mut(1./scale);}
    let target=DMatrix::from_fn(f.len(),channels,|row,column|receptance[row][column]*(2.*PI*f[row]).powi(2));
    let mut coefficients=least_squares(design,&target)?;
    for (row,scale) in scales.iter().enumerate(){coefficients.row_mut(row).scale_mut(1./scale);}
    let reconstructed=basis*&coefficients;
    Ok(LinearFit{
        coefficients:(0..modes+2).map(|i|(0..channels).map(|j|coefficients[(i,j)]).collect()).collect(),
        reconstructed:(0..f.len()).map(|i|(0..channels).map(|j|reconstructed[(i,j)]).collect()).collect(),
    })
}

struct Problem<'a> {
    data:&'a Input,parameters:DVector<f64>,lower:Vec<f64>,upper:Vec<f64>,scale:Vec<f64>,
    cancel:&'a AtomicBool,evaluations:Cell<usize>,progress:RefCell<&'a mut dyn FnMut(usize,&str)>,
}
impl Problem<'_> {
    fn physical(&self,p:&DVector<f64>)->Vec<f64> {
        p.iter().enumerate().map(|(i,v)|self.lower[i]+(self.upper[i]-self.lower[i])*(v.tanh()+1.)*0.5).collect()
    }
    fn residual(&self,p:&DVector<f64>)->Result<DVector<f64>> {
        cancelled(self.cancel)?;
        let values=self.physical(p);let count=values.len()/2;
        let fit=lsfd(&self.data.frequency_hz,&self.data.receptance,&values[..count],&values[count..])?;
        let mut real=vec![];let mut imaginary=vec![];
        for (row,&f) in self.data.frequency_hz.iter().enumerate() {
            for column in 0..self.scale.len() {
                let error=(fit.reconstructed[row][column]-self.data.receptance[row][column])
                    *(2.*PI*f).powi(2)/self.scale[column];
                real.push(error.re);imaginary.push(error.im);
            }
        }
        real.extend(imaginary);Ok(DVector::from_vec(real))
    }
}
impl LeastSquaresProblem<f64,Dyn,Dyn> for Problem<'_> {
    type ParameterStorage=Owned<f64,Dyn>;
    type ResidualStorage=Owned<f64,Dyn>;
    type JacobianStorage=Owned<f64,Dyn,Dyn>;
    fn set_params(&mut self,p:&DVector<f64>){self.parameters.copy_from(p);}
    fn params(&self)->DVector<f64>{self.parameters.clone()}
    fn residuals(&self)->Option<DVector<f64>> {
        let count=self.evaluations.get()+1;self.evaluations.set(count);
        (self.progress.borrow_mut())(70+(count.min(75)*25/75),"联合拟合模态留数与带外残余项");
        self.residual(&self.parameters).ok()
    }
    fn jacobian(&self)->Option<DMatrix<f64>> {
        let rows = 2 * self.data.frequency_hz.len() * self.scale.len();
        let mut jacobian = DMatrix::zeros(rows, self.parameters.len());
        for column in 0..self.parameters.len() {
            let step=1e-4*(1.+self.parameters[column].abs());
            let mut high=self.parameters.clone();high[column]+=step;
            let mut low=self.parameters.clone();low[column]-=step;
            jacobian.column_mut(column).copy_from(
                &((self.residual(&high).ok()?-self.residual(&low).ok()?)/(2.*step)),
            );
        }
        Some(jacobian)
    }
}

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct LocalPreview {
    pub fingerprint:String,pub frequency_hz:f64,pub damping_ratio:f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_frequency_hz: Option<f64>,
    pub coefficients:Vec<Option<Complex64>>,pub accepted:Vec<bool>,pub errors:Vec<f64>,pub warnings:Vec<String>,
    pub preview_only:bool,pub normalization:String,pub mass_kg:Option<f64>,
}
pub fn fit_local(data:&Input,target:f64,cancel:&AtomicBool,progress:&mut impl FnMut(usize,&str))->Result<LocalPreview>{
    data.validate()?;cancelled(cancel)?;
    let f=&data.frequency_hz;
    if !target.is_finite()||target<=f[0]||target>=f[f.len()-1]{return Err(Error::Invalid("局部预览频率必须位于 FRF 有效频段内部".into()));}
    let spacing=super::median(&f.windows(2).map(|p|p[1]-p[0]).collect::<Vec<_>>());
    let band=(target*0.06).max(10.*spacing);
    let indices:Vec<_>=f.iter().enumerate().filter(|(_,f)|(**f-target).abs()<=band).map(|(i,_)|i).collect();
    if indices.len()<12{return Err(Error::Invalid("局部拟合频段不足 12 个有效点，未使用原始 FRF 回退".into()));}
    let mut local=data.clone();
    local.frequency_hz=indices.iter().map(|i|f[*i]).collect();
    local.receptance=indices.iter().map(|i|data.receptance[*i].clone()).collect();
    local.coherence=indices.iter().map(|i|data.coherence[*i].clone()).collect();
    let f=&local.frequency_hz;let width=(target*0.02).max(2.*spacing);
    let lower=vec![f[0].max(target-width),1e-5];let upper=vec![f[f.len()-1].min(target+width),0.3];
    let initial=[target,0.02];
    let parameters=DVector::from_iterator(2,initial.iter().enumerate().map(|(i,p)|
        (2.*(p-lower[i])/(upper[i]-lower[i])-1.).clamp(-0.999999,0.999999).atanh()));
    let scale:Vec<_>=(0..data.measurements.len()).map(|column|f.iter().zip(&local.receptance)
        .map(|(f,row)|(row[column]*(2.*PI*f).powi(2)).norm_sqr()).sum::<f64>().sqrt().max(1e-300)).collect();
    progress(10,"局部单模态拟合，仅供预览");
    let problem=Problem{data:&local,parameters,lower,upper,scale:scale.clone(),cancel,evaluations:Cell::new(0),
        progress:RefCell::new(&mut *progress)};
    let (problem,report)=LevenbergMarquardt::new().with_tol(1e-10).with_patience(27).minimize(problem);
    cancelled(cancel)?;
    let params=problem.physical(&problem.parameters);let converged=report.termination.was_successful();drop(problem);
    let fit=lsfd(f,&local.receptance,&params[..1],&params[1..])?;
    let errors:Vec<_>=(0..data.measurements.len()).map(|column|f.iter().enumerate().map(|(row,f)|
        ((fit.reconstructed[row][column]-local.receptance[row][column])*(2.*PI*f).powi(2)).norm_sqr()).sum::<f64>().sqrt()/scale[column]).collect();
    let accepted:Vec<_>=errors.iter().zip(&fit.coefficients[0]).map(|(error,value)|converged
        &&*error<=data.settings.maximum_fit_error&&value.re.is_finite()&&value.im.is_finite()).collect();
    let coefficients=fit.coefficients[0].iter().zip(&accepted).map(|(value,good)|good.then_some(*value)).collect();
    let mut warnings:Vec<_>=data.measurements.iter().zip(&errors).zip(&accepted).filter(|(_,good)|!**good)
        .map(|((measurement,error),_)|format!("{}：局部拟合误差 {:.3}%，未纳入预览",measurement.label,error*100.)).collect();
    if !converged{warnings.push("局部拟合未收敛".into());}
    if !accepted.iter().any(|v|*v){return Err(Error::Invalid("没有通过误差校核的局部拟合通道，未使用原始 FRF 回退".into()));}
    progress(100,"局部预览拟合完成");
    Ok(LocalPreview{fingerprint:data.fingerprint.clone(),frequency_hz:params[0],damping_ratio:params[1],target_frequency_hz:Some(target),coefficients,accepted,
        errors,warnings,preview_only:true,normalization:"display_only".into(),mass_kg:None})
}

pub fn fit_selected(data:&Input,poles:&[Pole],cancel:&AtomicBool,progress:&mut impl FnMut(usize,&str))->Result<Identification> {
    data.validate()?;
    if poles.is_empty()||poles.len()>40||poles.iter().any(|p|!p.frequency_hz.is_finite()||p.frequency_hz<=data.frequency_hz[0]
        ||p.frequency_hz>=*data.frequency_hz.last().unwrap()||!p.damping_ratio.is_finite()||p.damping_ratio<=MIN_DAMPING||p.damping_ratio>=MAX_DAMPING) {
        return Err(Error::Invalid("没有有效的选中极点；请检查频段、最大阶次或手动选择".into()));
    }
    cancelled(cancel)?;
    let mut poles=poles.to_vec();poles.sort_by(|a,b|a.frequency_hz.total_cmp(&b.frequency_hz));
    let n=poles.len();let f=&data.frequency_hz;
    if f.len().saturating_mul(data.measurements.len()).saturating_mul(4 * n) > MAX_JACOBIAN_VALUES {
        return Err(Error::Invalid("联合拟合的频点与模态阶数组合过大，请缩小频段或减少同时拟合的模态".into()));
    }
    let spacing=super::median(&f.windows(2).map(|v|v[1]-v[0]).collect::<Vec<_>>());
    let mut lower=vec![];let mut upper=vec![];
    for pole in &poles {
        let width=(pole.frequency_hz*0.02).max(spacing*2.);
        lower.push((f[0]*1.000001).max(pole.frequency_hz-width));
        upper.push((f[f.len()-1]*0.999999).min(pole.frequency_hz+width));
    }
    // tanh can round to either endpoint. Keep returned modes valid as refit seeds.
    lower.extend(std::iter::repeat(f64::from_bits(MIN_DAMPING.to_bits() + 1)).take(n));
    upper.extend(std::iter::repeat(f64::from_bits(MAX_DAMPING.to_bits() - 1)).take(n));
    let initial:Vec<_>=poles.iter().map(|p|p.frequency_hz).chain(poles.iter().map(|p|p.damping_ratio)).collect();
    let parameters=DVector::from_iterator(2*n,initial.iter().enumerate().map(|(i,p)|{
        ((2.*(p-lower[i])/(upper[i]-lower[i])-1.).clamp(-0.999999,0.999999)).atanh()
    }));
    let scale:Vec<_>=(0..data.measurements.len()).map(|column|f.iter().zip(&data.receptance)
        .map(|(f,row)|(row[column]*(2.*PI*f).powi(2)).norm_sqr()).sum::<f64>().sqrt().max(f64::MIN_POSITIVE)).collect();
    let problem=Problem{data,parameters,lower,upper,scale:scale.clone(),cancel,evaluations:Cell::new(0),progress:RefCell::new(progress)};
    let (problem,report)=LevenbergMarquardt::new().with_ftol(1e-10).with_xtol(1e-10).with_gtol(1e-10)
        .with_patience(80/(2*n+1).max(1)+1).minimize(problem);
    cancelled(cancel)?;
    let physical=problem.physical(&problem.parameters);
    let converged=report.termination.was_successful();drop(problem);
    let frequencies=&physical[..n];let damping=&physical[n..];
    let fit=lsfd(f,&data.receptance,frequencies,damping)?;
    let errors:Vec<_>=(0..data.measurements.len()).map(|column|f.iter().enumerate().map(|(row,f)|
        ((fit.reconstructed[row][column]-data.receptance[row][column])*(2.*PI*f).powi(2)).norm_sqr()
    ).sum::<f64>().sqrt()/scale[column]).collect();
    let mut modes=vec![];
    for i in 0..n {
        cancelled(cancel)?;
        let frequency=frequencies[i];let zeta=damping[i];let coefficients=fit.coefficients[i].clone();
        let driver=coefficients[data.driving_index];
        let maximum=coefficients.iter().map(|v|v.norm()).fold(0.,f64::max).max(f64::MIN_POSITIVE);
        let norm=coefficients.iter().map(Complex64::norm_sqr).sum::<f64>().sqrt().max(f64::MIN_POSITIVE);
        let complexity=coefficients.iter().map(|v|v.im*v.im).sum::<f64>().sqrt()/norm;
        let local:Vec<_>=f.iter().enumerate().filter(|(_,f)|(**f-frequency).abs()<=(frequency*zeta*3.).max(spacing*2.))
            .map(|(i,_)|i).collect();
        let measured_norm=local.iter().map(|row|data.receptance[*row][data.driving_index].norm_sqr()).sum::<f64>().sqrt();
        let local_error=local.iter().map(|row|(fit.reconstructed[*row][data.driving_index]-data.receptance[*row][data.driving_index]).norm_sqr())
            .sum::<f64>().sqrt()/measured_norm.max(f64::MIN_POSITIVE);
        let coherence:Vec<_>=local.iter().filter_map(|row|data.coherence[*row][data.driving_index]).collect();
        let coherence=if coherence.is_empty(){None}else{Some(coherence.iter().sum::<f64>()/coherence.len()as f64)};
        let mut reasons=vec![];
        if !poles[i].stable{reasons.push("所选极点尚未连续稳定".to_string());}
        if !converged{reasons.push("非线性精修未收敛".into());}
        if zeta <= MIN_DAMPING + 1e-10 || zeta >= MAX_DAMPING - 1e-10 {
            reasons.push("阻尼拟合到达约束边界".into());
        }
        if !data.measurements[data.driving_index].mass_warning.is_empty(){reasons.push(data.measurements[data.driving_index].mass_warning.clone());}
        if driver.re<=0.{reasons.push("驱动点系数非正，检查力/响应极性".into());}
        if driver.norm()<=(maximum*1e-3).max(f64::MIN_POSITIVE){reasons.push("驱动点接近该阶节点".into());}
        if complexity>data.settings.maximum_complexity{reasons.push("复模态特征显著".into());}
        if driver.im.abs()/driver.norm().max(f64::MIN_POSITIVE)>data.settings.maximum_complexity{reasons.push("驱动点系数存在显著虚部".into());}
        if errors[data.driving_index]>data.settings.maximum_fit_error||local_error>data.settings.maximum_fit_error{reasons.push("驱动点拟合误差过大".into());}
        if frequency-3.*frequency*zeta<=f[0]||frequency+3.*frequency*zeta>=f[f.len()-1]{reasons.push("模态靠近频段边缘，带宽不完整".into());}
        if coherence.map_or(false,|v|v<0.8){reasons.push("驱动点相干性低于 0.8".into());}
        let contribution=driver.norm()/(2.*zeta*(2.*PI*frequency).powi(2)).max(1e-300);
        let measured_peak=local.iter().map(|row|data.receptance[*row][data.driving_index].norm()).fold(0.,f64::max);
        if contribution<0.02*measured_peak.max(f64::MIN_POSITIVE){reasons.push("驱动点该阶贡献过弱".into());}
        let mass=if reasons.is_empty(){Some(1./driver.re)}else{None};
        let shape=coefficients.iter().map(|value|if driver.norm()>f64::MIN_POSITIVE{value/driver}else{value/maximum}).collect();
        modes.push(Mode{frequency_hz:frequency,damping_ratio:zeta,coefficients,shape,mass_kg:mass,
            stiffness_n_m:mass.map(|mass|mass*(2.*PI*frequency).powi(2)),damping_n_s_m:mass.map(|mass|2.*mass*zeta*2.*PI*frequency),
            fit_error:errors[data.driving_index],local_error,complexity,coherence,status:if reasons.is_empty(){"有效".into()}else{reasons.join("；")},
            normalization:"driving_point_unity".into(),source_order:poles[i].order,source_pole_stable:Some(poles[i].stable)});
    }
    let automac:Vec<Vec<_>>=modes.iter().map(|a|modes.iter().map(|b|mac(&a.shape,&b.shape)).collect()).collect();
    for i in 0..modes.len() {
        if (0..modes.len()).any(|j|j!=i&&automac[i][j]>0.98&&(modes[i].frequency_hz/modes[j].frequency_hz-1.).abs()<0.01) {
            let mode=&mut modes[i];mode.mass_kg=None;mode.stiffness_n_m=None;mode.damping_n_s_m=None;
            mode.status=if mode.status=="有效"{"相邻结果高度相关，检查重复极点".into()}else{format!("{}；相邻结果高度相关，检查重复极点",mode.status)};
        }
    }
    let mut result=Identification::empty(data);result.modes=modes;result.automac=automac;
    result.reconstructed=Some(fit.reconstructed);result.channel_errors=Some(errors);
    result.residual_coefficients=Some(fit.coefficients[n..].to_vec());
    progress(100,"模态拟合与校核完成");Ok(result)
}

pub fn remove_modes(
    data: &Input, previous: &Identification, removed: &[usize], cancel: &AtomicBool,
    progress: &mut impl FnMut(usize, &str),
) -> Result<Identification> {
    cancelled(cancel)?;
    if data.fingerprint != previous.fingerprint {
        return Err(Error::Invalid("测点或处理参数已修改，请重新识别后再删除模态".into()));
    }
    let removed_count = removed.len();
    let removed: std::collections::HashSet<_> = removed.iter().copied().collect();
    if removed.is_empty() || removed.len() != removed_count || removed.iter().any(|&index| index >= previous.modes.len()) {
        return Err(Error::Invalid("选中的模态行已失效，请重新选择".into()));
    }
    let retained: Vec<_> = previous.modes.iter().enumerate().filter(|(index, _)| !removed.contains(index))
        .map(|(_, mode)| Pole {
            frequency_hz: mode.frequency_hz, damping_ratio: mode.damping_ratio, order: mode.source_order,
            stable: mode.source_pole_stable == Some(true), stable_count: 0, frequency_change: None,
            damping_change: None, shape_mac: None, stability_reason: String::new(), vector: mode.coefficients.clone(),
            relative_contribution: 0.,
        }).collect();
    let mut result = if retained.is_empty() {
        data.validate()?;
        Identification::empty(data)
    } else {
        fit_selected(data, &retained, cancel, progress)?
    };
    cancelled(cancel)?;
    result.poles.clone_from(&previous.poles);
    result.diagnostics.clone_from(&previous.diagnostics);
    result.warnings.clone_from(&previous.warnings);
    result.diagnostics.push(format!("已删除 {} 阶模态，剩余 {} 阶", removed.len(), result.modes.len()));
    Ok(result)
}
