use super::{cancelled,fit,Input};
use crate::{Error,Result};
use nalgebra::DMatrix;
use num_complex::Complex64;
use serde::{Deserialize,Serialize};
use std::{f64::consts::PI,sync::atomic::AtomicBool};

pub fn mac(left:&[Complex64],right:&[Complex64])->f64 {
    if left.len()!=right.len(){return 0.;}
    let norm=left.iter().map(Complex64::norm_sqr).sum::<f64>()*right.iter().map(Complex64::norm_sqr).sum::<f64>();
    if norm>0.{left.iter().zip(right).map(|(a,b)|a.conj()*b).sum::<Complex64>().norm_sqr()/norm}else{0.}
}
pub(crate) fn least_squares(design:DMatrix<Complex64>,target:&DMatrix<Complex64>)->Result<DMatrix<Complex64>> {
    let decomposition=design.svd(true,true);
    let maximum=decomposition.singular_values.iter().copied().fold(0.,f64::max);
    decomposition.solve(target,maximum*1e-11).map_err(|message|Error::Invalid(format!("模态最小二乘失败：{message}")))
}
pub fn common_denominator_poles(f:&[f64],h:&[Vec<Complex64>],order:usize)->Result<Vec<Complex64>> {
    let channels=h.first().map_or(0,Vec::len);
    if f.len()<order+2||order<2||order>80||channels==0||h.len()!=f.len()
        ||f.iter().any(|v|!v.is_finite()||*v<=0.)||f.windows(2).any(|v|v[1]<=v[0])
        ||h.iter().any(|v|v.len()!=channels||v.iter().any(|z|!z.re.is_finite()||!z.im.is_finite()))
        ||f.len().saturating_mul(channels) > super::MAX_MODAL_VALUES {
        return Err(Error::Invalid("模态复数频响形状、频段或模型阶次无效".into()));
    }
    let columns = order + 1;
    if f.len().saturating_mul(columns) > 8_000_000 {
        return Err(Error::Invalid(format!("LSCF 第 {order} 阶的频率基矩阵过大，请缩小频段或降低最大阶次")));
    }
    let center=PI*(f[0]+f[f.len()-1]);
    let scale=2.*PI*(f[f.len()-1]-f[0])*0.1;
    let z:Vec<_>=f.iter().map(|f|{
        let relative=Complex64::new(0.,2.*PI*f-center);
        (scale+relative)/(scale-relative)
    }).collect();
    let basis=DMatrix::from_fn(f.len(),columns,|row,column|z[row].powu(column as u32));
    let q=basis.clone().qr().q();
    let adjoint = q.adjoint();
    let reduce = f.len().saturating_mul(channels).saturating_mul(order) > 8_000_000;
    let rows = if reduce { columns } else { f.len() };
    let mut design=DMatrix::zeros(rows*channels,order);
    let mut target=DMatrix::zeros(rows*channels,1);
    for channel in 0..channels {
        let norm=h.iter().map(|row|row[channel].norm_sqr()).sum::<f64>().sqrt().max(f64::MIN_POSITIVE);
        let block=DMatrix::from_fn(f.len(),columns,|row,column|h[row][channel]*basis[(row,column)]/norm);
        let projection=&block-&q*(&adjoint*&block);
        // QR of the augmented block preserves the least-squares residual norm.
        let projection = if reduce { projection.qr().r() } else { projection };
        design.view_mut((channel*rows,0),(rows,order)).copy_from(&projection.columns(0,order));
        for row in 0..rows{target[(channel*rows+row,0)]=-projection[(row,order)];}
    }
    let coefficients=least_squares(design,&target)?;
    let mut companion=DMatrix::zeros(order,order);
    for i in 1..order{companion[(i,i-1)]=Complex64::new(1.,0.);}
    for i in 0..order{companion[(i,order-1)]=-coefficients[(i,0)];}
    let decomposition=nalgebra::linalg::Schur::try_new(companion,1e-14,100_000)
        .ok_or_else(||Error::Invalid("模态多项式根分解未收敛".into()))?;
    let roots=decomposition.eigenvalues().ok_or_else(||Error::Invalid("模态多项式根不可用".into()))?;
    Ok(roots.iter().filter(|root|(**root+1.).norm()>1e-10).map(|root|
        scale*(root-1.)/(root+1.)+Complex64::new(0.,center))
        .filter(|pole|pole.re<0.&&pole.im>0.&&pole.re.is_finite()&&pole.im.is_finite()).collect())
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Pole {
    pub frequency_hz:f64,pub damping_ratio:f64,pub order:usize,pub stable_count:usize,pub stable:bool,
    pub frequency_change:Option<f64>,pub damping_change:Option<f64>,pub shape_mac:Option<f64>,
    pub stability_reason:String,pub vector:Vec<Complex64>,pub relative_contribution:f64,
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Mode {
    pub frequency_hz:f64,pub damping_ratio:f64,pub coefficients:Vec<Complex64>,pub shape:Vec<Complex64>,
    pub mass_kg:Option<f64>,pub stiffness_n_m:Option<f64>,pub damping_n_s_m:Option<f64>,
    pub fit_error:f64,pub local_error:f64,pub complexity:f64,pub coherence:Option<f64>,
    pub status:String,pub normalization:String,pub source_order:usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_pole_stable: Option<bool>,
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Identification {
    pub fingerprint:String,pub algorithm:String,pub settings:super::Settings,pub frequency_hz:Vec<f64>,
    pub measured:Vec<Vec<Complex64>>,pub reconstructed:Option<Vec<Vec<Complex64>>>,
    pub channel_errors:Option<Vec<f64>>,pub residual_coefficients:Option<Vec<Vec<Complex64>>>,
    pub modes:Vec<Mode>,pub automac:Vec<Vec<f64>>,pub driving_index:usize,pub warnings:Vec<String>,
    pub poles:Vec<Pole>,pub diagnostics:Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub historical: bool,
}
impl Identification {
    pub(crate) fn empty(data:&Input)->Self {
        Self{fingerprint:data.fingerprint.clone(),algorithm:super::ALGORITHM.into(),settings:data.settings.clone(),
            frequency_hz:data.frequency_hz.clone(),measured:data.receptance.clone(),reconstructed:None,
            channel_errors:None,residual_coefficients:None,modes:vec![],automac:vec![],driving_index:data.driving_index,
            warnings:data.warnings.clone(),poles:vec![],diagnostics:vec![],historical:false}
    }

    pub fn is_historical(&self) -> bool {
        self.historical || self.modes.iter().any(|mode| mode.status == "历史结果，仅供比对，请重新识别")
            || self.poles.iter().any(|pole| pole.stability_reason == "跨实现导入，请重新识别")
    }

    pub fn accelerance_cmif(&self) -> Vec<[f64; 2]> {
        self.frequency_hz.iter().zip(&self.measured).map(|(&frequency, values)| {
            let scale = (2. * PI * frequency).powi(2);
            let norm = values.iter().fold(0_f64, |norm, value| norm.hypot(value.norm()));
            [frequency, 20. * (scale * norm).max(1e-300).log10()]
        }).collect()
    }
}
pub fn pole_rows(data:&Input,cancel:&AtomicBool,progress:&mut impl FnMut(usize,&str))->Result<Vec<Pole>> {
    data.validate()?;
    let settings=&data.settings;
    let accelerance:Vec<Vec<_>>=data.frequency_hz.iter().zip(&data.receptance).map(|(f,row)|
        row.iter().map(|h|h*-(2.*PI*f).powi(2)).collect()).collect();
    let norm=accelerance.iter().flatten().map(Complex64::norm_sqr).sum::<f64>().sqrt().max(f64::MIN_POSITIVE);
    let mut rows=vec![];let mut previous:Vec<Pole>=vec![];
    for order in (2..=settings.maximum_order).step_by(2) {
        cancelled(cancel)?;
        let poles=common_denominator_poles(&data.frequency_hz,&accelerance,order)?;
        let mut current:Vec<_>=poles.iter().filter_map(|pole|{
            let frequency=pole.norm()/(2.*PI);let damping=-pole.re/pole.norm();
            (frequency>data.frequency_hz[0]&&frequency<*data.frequency_hz.last().unwrap()&&damping>1e-5&&damping<0.5)
                .then_some(Pole{frequency_hz:frequency,damping_ratio:damping,order,stable_count:1,stable:false,
                    frequency_change:None,damping_change:None,shape_mac:None,stability_reason:"前一阶次无可比较极点".into(),
                    vector:vec![],relative_contribution:0.})
        }).collect();
        current.sort_by(|a,b|a.frequency_hz.total_cmp(&b.frequency_hz));
        if !current.is_empty() {
            let frequencies:Vec<_>=current.iter().map(|p|p.frequency_hz).collect();
            let damping:Vec<_>=current.iter().map(|p|p.damping_ratio).collect();
            let linear=fit::lsfd(&data.frequency_hz,&data.receptance,&frequencies,&damping)?;
            let mut used=std::collections::HashSet::new();
            for (i,row) in current.iter_mut().enumerate() {
                row.vector=linear.coefficients[i].clone();
                let wn=2.*PI*row.frequency_hz;
                row.relative_contribution=data.frequency_hz.iter().map(|f|{
                    let w=2.*PI*f;let basis=Complex64::new(-w*w,0.)/Complex64::new(wn*wn-w*w,2.*row.damping_ratio*wn*w);
                    row.vector.iter().map(|v|(basis*v).norm_sqr()).sum::<f64>()
                }).sum::<f64>().sqrt()/norm;
                if row.relative_contribution<=1e-8 {row.stability_reason="留数近零，极点/零点抵消，不作为可观测模态".into();continue;}
                let mut matches:Vec<_>=previous.iter().enumerate().collect();
                matches.sort_by(|(_,a),(_,b)|(a.frequency_hz-row.frequency_hz).abs().total_cmp(&(b.frequency_hz-row.frequency_hz).abs()));
                for (j,old) in matches {
                    if old.relative_contribution<=1e-8{continue;}
                    let df=(row.frequency_hz/old.frequency_hz-1.).abs();
                    let dz=(row.damping_ratio/old.damping_ratio-1.).abs();
                    let shape_mac=mac(&row.vector,&old.vector);
                    if row.frequency_change.is_none() {
                        row.frequency_change=Some(df);row.damping_change=Some(dz);row.shape_mac=Some(shape_mac);
                        let mut reasons=vec![];
                        if df>settings.frequency_tolerance{reasons.push("频率差超过阈值");}
                        if dz>settings.damping_tolerance{reasons.push("阻尼差超过阈值");}
                        if shape_mac<settings.mac_tolerance{reasons.push("振型 MAC 不足");}
                        row.stability_reason=if reasons.is_empty(){"相邻阶次极点已被匹配".into()}else{reasons.join("；")};
                    }
                    if !used.contains(&j)&&df<=settings.frequency_tolerance&&dz<=settings.damping_tolerance&&shape_mac>=settings.mac_tolerance {
                        row.stable_count=old.stable_count+1;row.stable=row.stable_count>=settings.stable_orders;
                        row.frequency_change=Some(df);row.damping_change=Some(dz);row.shape_mac=Some(shape_mac);
                        row.stability_reason=if row.stable{"连续稳定".into()}else{format!("连续稳定 {}/{} 阶，尚不足",row.stable_count,settings.stable_orders)};
                        used.insert(j);break;
                    }
                }
            }
        }
        rows.extend(current.clone());previous=current;
        progress(65*order/settings.maximum_order,&format!("模型阶次 {order}"));
    }
    Ok(rows)
}
pub fn identify(data:&Input,cancel:&AtomicBool,progress:&mut impl FnMut(usize,&str))->Result<Identification> {
    let rows=pole_rows(data,cancel,progress)?;
    let mut stable:Vec<_>=rows.iter().filter(|pole|pole.stable).cloned().collect();
    stable.sort_by(|a,b|b.stable_count.cmp(&a.stable_count).then(b.order.cmp(&a.order)));
    let mut selected:Vec<Pole>=vec![];
    for row in stable {
        if !selected.iter().any(|old|(row.frequency_hz/old.frequency_hz-1.).abs()<=data.settings.frequency_tolerance
            &&mac(&row.vector,&old.vector)>=data.settings.mac_tolerance) {selected.push(row);}
    }
    let mut result=if selected.is_empty() {
        let mut result=Identification::empty(data);result.warnings.push("未达到连续稳定极点判据；未据此输出模态质量".into());result
    }else{fit::fit_selected(data,&selected,cancel,progress)?};
    let comparable=rows.iter().filter(|p|p.frequency_change.is_some()).count();
    let nstable=rows.iter().filter(|p|p.stable).count();
    result.diagnostics=vec![
        "识别算法：频带中心化复数 LSCF；频率/阻尼/MAC 和连续阶次判据未放宽".into(),
        format!("实际频段 {:.6}～{:.6} Hz；{} 个频点；{} 条复数 FRF",data.frequency_hz[0],data.frequency_hz.last().unwrap(),
            data.frequency_hz.len(),data.measurements.len()),
        format!("模型阶次 2～{}，连续 {} 阶；带内极点 {}，可比较 {}，连续稳定 {}",data.settings.maximum_order,
            data.settings.stable_orders,rows.len(),comparable,nstable),
    ];
    if nstable==0 {
        result.diagnostics.push(if rows.is_empty(){"未保留带内、负实部且阻尼在有效范围内的极点，请检查复数 FRF 相位和力参考"}
            else if rows.iter().filter_map(|p|p.frequency_change).all(|v|v>data.settings.frequency_tolerance){"相邻模型阶次频率不稳定"}
            else if rows.iter().filter(|p|p.frequency_change.map_or(false,|v|v<=data.settings.frequency_tolerance))
                .filter_map(|p|p.damping_change).all(|v|v>data.settings.damping_tolerance){"频率接近，但阻尼在相邻阶次间不稳定"}
            else{"尚不足连续稳定阶次，或振型 MAC 未通过；不能仅凭幅值峰输出质量"}.into());
    }
    result.poles=rows;cancelled(cancel)?;Ok(result)
}
