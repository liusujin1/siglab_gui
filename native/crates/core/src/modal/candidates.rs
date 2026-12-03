use super::{cancelled,common_denominator_poles,median};
use crate::{Error,Result};
use num_complex::Complex64;
use serde::{Deserialize,Serialize};
use sha2::{Digest,Sha256};
use std::{collections::BTreeSet,sync::atomic::AtomicBool};

#[derive(Debug,Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
#[serde(rename_all="snake_case")]
pub enum Method { Cmif,Prominence,Segmented,Consensus }
impl Default for Method {fn default()->Self{Self::Cmif}}
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(default)]
pub struct Settings {
    pub method:Method,pub minimum_hz:f64,pub maximum_hz:f64,pub prominence_db:f64,
    pub minimum_spacing_hz:f64,pub relative_spacing:f64,pub maximum_candidates:usize,
    pub band_width_hz:f64,pub band_overlap:f64,pub maximum_order:usize,
    pub frequency_tolerance:f64,pub damping_tolerance:f64,pub stable_orders:usize,
}
impl Default for Settings {
    fn default()->Self{Self{method:Method::Cmif,minimum_hz:0.,maximum_hz:0.,prominence_db:1.,
        minimum_spacing_hz:0.,relative_spacing:0.002,maximum_candidates:24,band_width_hz:0.,band_overlap:0.25,
        maximum_order:16,frequency_tolerance:0.01,damping_tolerance:0.2,stable_orders:3}}
}
impl Settings {
    pub fn validate(&self)->Result<()> {
        if [self.minimum_hz,self.maximum_hz,self.prominence_db,self.minimum_spacing_hz,self.relative_spacing,self.band_width_hz]
            .iter().any(|v|!v.is_finite()||*v<0.)
            ||(self.maximum_hz>0.&&self.maximum_hz<=self.minimum_hz)
            ||!self.band_overlap.is_finite()||!(0.0..0.8).contains(&self.band_overlap)
            ||!(6..=40).contains(&self.maximum_order)||self.maximum_order%2!=0
            ||!(1..=200).contains(&self.maximum_candidates)||!(3..=10).contains(&self.stable_orders)
            ||[self.frequency_tolerance,self.damping_tolerance].iter().any(|v|!v.is_finite()||*v<=0.||*v>=1.) {
            return Err(Error::Invalid("候选频段、突出度、数量或极点稳定性参数无效".into()));
        }Ok(())
    }
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Curve {pub label:String,pub frequency_hz:Vec<f64>,pub values:Vec<Option<Complex64>>}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Request {pub curves:Vec<Curve>,#[serde(default)] pub settings:Settings}
#[derive(Debug,Clone)]
pub struct Data {
    pub frequency_hz:Vec<f64>,pub values:Vec<Vec<Option<Complex64>>>,pub labels:Vec<String>,
    pub settings:Settings,pub fingerprint:String,pub warnings:Vec<String>,
}
impl Data {
    fn validate(&self)->Result<()> {
        self.settings.validate()?;
        if self.frequency_hz.len()<8||self.labels.is_empty()||self.labels.len()>super::MAX_MAPPED_RESPONSES
            ||self.frequency_hz.len()!=self.values.len()
            ||self.frequency_hz.iter().any(|f|!f.is_finite()||*f<=0.)
            ||self.frequency_hz.windows(2).any(|p|p[1]<=p[0])
            ||self.values.iter().any(|row|row.len()!=self.labels.len()||row.iter().flatten()
                .any(|v|!v.re.is_finite()||!v.im.is_finite()))
            ||self.frequency_hz.len().checked_mul(self.labels.len()).map_or(true,|n|n>super::MAX_MODAL_VALUES) {
            return Err(Error::Invalid("候选输入网格或复数曲线形状无效".into()));
        }Ok(())
    }
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Candidate {
    pub frequency_hz:f64,pub methods:Vec<String>,pub families:Vec<String>,pub score:f64,
    pub channels:Vec<usize>,pub stable_orders:usize,pub damping_ratio:Option<f64>,pub bands:Vec<[f64;2]>,pub confirmed:bool,
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct Pole {
    pub frequency_hz:f64,pub damping_ratio:f64,pub order:usize,pub stable_orders:usize,pub band:[f64;2],
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct SearchResult {
    pub fingerprint:String,pub settings:Settings,pub frequency_hz:Vec<f64>,pub indicator_db:Vec<Option<f64>>,
    pub candidates:Vec<Candidate>,pub poles:Vec<Pole>,pub labels:Vec<String>,pub warnings:Vec<String>,pub stale:bool,
}
pub fn prepare(curves:&[Curve],settings:&Settings)->Result<Data> {
    settings.validate()?;
    if curves.is_empty()||curves.len()>super::MAX_MAPPED_RESPONSES||curves.iter().try_fold(0usize,|n,c|n.checked_add(c.values.len()))
        .map_or(true,|n|n>super::MAX_MODAL_VALUES){return Err(Error::Invalid("候选搜索曲线为空或数据量过大".into()));}
    let mut clean=vec![];let mut warnings=vec![];
    for original in curves {
        if original.frequency_hz.len()!=original.values.len(){
            warnings.push(format!("{}：不是有效复数 FRF，已跳过",original.label));continue;
        }
        let indices:Vec<_>=original.frequency_hz.iter().enumerate().filter(|(_,f)|f.is_finite()&&**f>0.
            &&**f>=settings.minimum_hz&&(settings.maximum_hz==0.||**f<=settings.maximum_hz)).map(|(i,_)|i).collect();
        let f:Vec<_>=indices.iter().map(|i|original.frequency_hz[*i]).collect();
        if f.len()<8||f.windows(2).any(|p|p[1]<=p[0]){warnings.push(format!("{}：频段内不足 8 点或频率未递增，已跳过",original.label));continue;}
        let h=indices.iter().map(|i|original.values[*i].filter(|v|v.re.is_finite()&&v.im.is_finite())).collect::<Vec<_>>();
        clean.push((original.label.clone(),f,h));
    }
    if clean.is_empty(){return Err(Error::Invalid("没有可搜索的复数 FRF，自谱/PSD 不能替代".into()));}
    let mut base=0;let mut coarsest=0.;
    for (i,(_,f,_)) in clean.iter().enumerate(){
        let spacing=median(&f.windows(2).map(|p|p[1]-p[0]).collect::<Vec<_>>());
        if spacing>coarsest{base=i;coarsest=spacing;}
    }
    let grid=clean[base].1.clone();
    if grid.len().saturating_mul(clean.len()) > super::MAX_MODAL_VALUES {
        return Err(Error::Invalid("候选搜索对齐后超过 1600 万个频点，请缩小搜索频段".into()));
    }
    let mut values=vec![vec![None;clean.len()];grid.len()];
    for (column,(_,f,h)) in clean.iter().enumerate() {
        let mut start=0;
        while start<h.len() {
            if h[start].is_none(){start+=1;continue;}
            let end=(start..h.len()).find(|i|h[*i].is_none()).unwrap_or(h.len());
            if end-start>=2 {
                let mut index=start;
                for (row,&frequency) in grid.iter().enumerate().filter(|(_,frequency)|**frequency>=f[start]&&**frequency<=f[end-1]) {
                    while index+1<end&&f[index+1]<frequency{index+=1;}
                    let right=if f[index]==frequency{index}else{(index+1).min(end-1)};
                    let weight=if index==right{0.}else{(frequency-f[index])/(f[right]-f[index])};
                    values[row][column]=Some(h[index].unwrap()*(1.-weight)+h[right].unwrap()*weight);
                }
            }
            start=end;
        }
    }
    let keep:Vec<_>=(0..clean.len()).filter(|column|values.iter().filter(|row|row[*column].is_some()).count()>=8).collect();
    if keep.is_empty(){return Err(Error::Invalid("候选公共参考网格不足".into()));}
    let labels=keep.iter().map(|i|clean[*i].0.clone()).collect::<Vec<_>>();
    let values=values.iter().map(|row|keep.iter().map(|i|row[*i]).collect()).collect::<Vec<Vec<_>>>();
    let fingerprint=format!("{:x}",Sha256::digest(serde_json::to_vec(&(&labels,settings,&grid,&values))?));
    Ok(Data{frequency_hz:grid,values,labels,settings:settings.clone(),fingerprint,warnings})
}
fn indicator(values:&[Vec<Option<Complex64>>])->Result<(Vec<Option<f64>>,Vec<Vec<Option<f64>>>)> {
    let channels=values[0].len();let mut normalized=vec![vec![None;channels];values.len()];
    for column in 0..channels {
        let amplitudes:Vec<_>=values.iter().filter_map(|row|row[column].map(|v|v.norm())).collect();
        let scale=median(&amplitudes);
        if scale>0. {
            for (output,row) in normalized.iter_mut().zip(values) {
                if let Some(value)=row[column] {
                    let amplitude=value.norm()/scale;
                    if !amplitude.is_finite(){return Err(Error::Invalid("候选幅值归一化溢出".into()));}
                    output[column]=Some(amplitude);
                }
            }
        }
    }
    let magnitude:Vec<_>=normalized.iter().map(|row|{
        let mut count=0;let mut norm=0f64;
        for v in row.iter().flatten(){count+=1;norm=norm.hypot(*v);}
        (count>0).then_some(norm)
    }).collect();
    let maximum=magnitude.iter().flatten().copied().fold(0.,f64::max);
    let db=if maximum>0.{magnitude.iter().map(|v|v.map(|v|20.*(v/maximum).max(1e-300).log10())).collect()}
        else{vec![None;values.len()]};
    Ok((db,normalized))
}
fn spectral_peaks(f:&[f64],y:&[Option<f64>],settings:&Settings,method:&str,channels:Vec<usize>)->Vec<Candidate> {
    let mut rows=vec![];let mut start=0;
    while start<y.len() {
        if y[start].is_none(){start+=1;continue;}
        let end=(start..y.len()).find(|i|y[*i].is_none()).unwrap_or(y.len());
        if end-start>=3 {
            let mut smooth:Vec<_>=(start..end).map(|i|y[i].unwrap()).collect();
            for i in 1..smooth.len()-1{smooth[i]=(y[start+i-1].unwrap()+y[start+i].unwrap()+y[start+i+1].unwrap())/3.;}
            let mut finder=find_peaks::PeakFinder::new(&smooth);finder.with_min_prominence(settings.prominence_db);
            for peak in finder.find_peaks() {
                // The library stores an exclusive end; SciPy chooses the
                // lower middle bin for an even-width plateau.
                let index=(peak.position.start+peak.position.end-1)/2;
                rows.push(Candidate{frequency_hz:f[start+index],methods:vec![method.into()],families:vec!["spectral".into()],
                    score:peak.prominence.unwrap_or(0.),channels:channels.clone(),stable_orders:0,damping_ratio:None,bands:vec![],confirmed:false});
            }
        }
        start=end;
    }
    rows
}
fn segmented(data:&Data,cancel:&AtomicBool,progress:&mut impl FnMut(usize,&str))->Result<(Vec<Candidate>,Vec<Pole>)> {
    let f=&data.frequency_hz;let settings=&data.settings;
    let df=median(&f.windows(2).map(|p|p[1]-p[0]).collect::<Vec<_>>());let span=f[f.len()-1]-f[0];
    let width=if settings.band_width_hz>0.{settings.band_width_hz}else{(span/4.).max(df*(3*settings.maximum_order+4)as f64)};
    let step=width*(1.-settings.band_overlap);
    if span/step>128.{return Err(Error::Invalid("候选分频段数量超过 128，请增大宽度".into()));}
    let bands=(span/step).ceil()as usize;
    let mut rows=vec![];let mut diagnostics=vec![];
    for band_index in 0..bands {
        cancelled(cancel)?;
        let lo=f[0]+band_index as f64*step;let hi=(lo+width).min(f[f.len()-1]);
        let indices:Vec<_>=f.iter().enumerate().filter(|(_,f)|**f>=lo&&**f<=hi).map(|(i,_)|i).collect();
        let usable:Vec<_>=(0..data.labels.len()).filter(|column|indices.iter().filter(|i|data.values[**i][*column].is_some()).count()
            >=24.max(settings.maximum_order*3)).collect();
        if usable.is_empty(){continue;}
        let mut best=0..0;let mut start=0;
        while start<indices.len() {
            if usable.iter().any(|column|data.values[indices[start]][*column].is_none()){start+=1;continue;}
            let end=(start..indices.len()).find(|i|usable.iter().any(|column|data.values[indices[*i]][*column].is_none())).unwrap_or(indices.len());
            if end-start>best.len(){best=start..end;}start=end;
        }
        if best.len()<24.max(settings.maximum_order*3){continue;}
        let band_f=indices[best.clone()].iter().map(|i|f[*i]).collect::<Vec<_>>();
        let band_h=indices[best].iter().map(|i|usable.iter().map(|j|data.values[*i][*j].unwrap()).collect()).collect::<Vec<Vec<_>>>();
        let mut previous:Vec<(f64,f64,usize)>=vec![];
        for order in (2..=settings.maximum_order).step_by(2) {
            cancelled(cancel)?;
            let mut poles=common_denominator_poles(&band_f,&band_h,order)?;
            poles.sort_by(|a,b|a.norm().total_cmp(&b.norm()));
            let mut current=vec![];let mut matched=BTreeSet::new();
            for pole in poles {
                let frequency=pole.norm()/(2.*std::f64::consts::PI);let damping=-pole.re/pole.norm();
                if frequency<=band_f[0]||frequency>=band_f[band_f.len()-1]||damping<=1e-5||damping>=0.3{continue;}
                let mut count=1;
                let mut matches=previous.iter().enumerate().collect::<Vec<_>>();
                matches.sort_by(|(_,a),(_,b)|(a.0-frequency).abs().total_cmp(&(b.0-frequency).abs()));
                for (j,old) in matches {
                    if !matched.contains(&j)&&(frequency/old.0-1.).abs()<=settings.frequency_tolerance
                        &&(damping/old.1-1.).abs()<=settings.damping_tolerance {
                        count=old.2+1;matched.insert(j);break;
                    }
                }
                current.push((frequency,damping,count));
                diagnostics.push(Pole{frequency_hz:frequency,damping_ratio:damping,order,stable_orders:count,band:[lo,hi]});
                if count>=settings.stable_orders {
                    rows.push(Candidate{frequency_hz:frequency,methods:vec!["分频段极点".into()],families:vec!["pole".into()],
                        score:count as f64,channels:usable.clone(),stable_orders:count,damping_ratio:Some(damping),bands:vec![[lo,hi]],confirmed:false});
                }
            }
            previous=current;
        }
        progress(10+85*(band_index+1)/bands.max(1),&format!("候选频段 {lo:.4}～{hi:.4} Hz"));
    }
    Ok((rows,diagnostics))
}
pub fn merge(mut remaining:Vec<Candidate>,settings:&Settings)->Vec<Candidate> {
    remaining.sort_by(|a,b|b.families.len().cmp(&a.families.len()).then(b.score.total_cmp(&a.score)));
    let mut groups=vec![];
    while !remaining.is_empty() {
        let seed=remaining.remove(0);
        let tolerance=settings.minimum_spacing_hz.max(settings.relative_spacing*seed.frequency_hz);
        let mut members=vec![seed.clone()];let mut other=vec![];
        for row in remaining {if (row.frequency_hz-seed.frequency_hz).abs()<=tolerance{members.push(row);}else{other.push(row);}}
        remaining=other;
        let mut representative=seed;
        for row in &members {
            if row.families.iter().any(|f|f=="pole")&&(!representative.families.iter().any(|f|f=="pole")
                ||row.stable_orders>representative.stable_orders){representative=row.clone();}
        }
        representative.methods=members.iter().flat_map(|m|m.methods.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
        representative.families=members.iter().flat_map(|m|m.families.iter().cloned()).collect::<BTreeSet<_>>().into_iter().collect();
        representative.channels=members.iter().flat_map(|m|m.channels.iter().copied()).collect::<BTreeSet<_>>().into_iter().collect();
        let mut bands=members.iter().flat_map(|m|m.bands.iter().copied()).collect::<Vec<_>>();
        bands.sort_by(|a,b|a[0].total_cmp(&b[0]).then(a[1].total_cmp(&b[1])));bands.dedup();representative.bands=bands;
        representative.confirmed=representative.families.len()>=2;
        if settings.method!=Method::Consensus||representative.confirmed{groups.push(representative);}
    }
    groups.sort_by(|a,b|b.confirmed.cmp(&a.confirmed).then(b.stable_orders.cmp(&a.stable_orders)).then(b.score.total_cmp(&a.score)));
    groups.truncate(settings.maximum_candidates);
    groups.sort_by(|a,b|a.frequency_hz.total_cmp(&b.frequency_hz));groups
}
pub fn search(data:&Data,cancel:&AtomicBool,progress:&mut impl FnMut(usize,&str))->Result<SearchResult> {
    data.validate()?;
    cancelled(cancel)?;
    let (db,normalized)=indicator(&data.values)?;let settings=&data.settings;let f=&data.frequency_hz;
    let mut rows=vec![];let mut poles=vec![];
    if matches!(settings.method,Method::Cmif|Method::Consensus){
        rows.extend(spectral_peaks(f,&db,settings,"CMIF",(0..data.labels.len()).collect()));
    }
    if matches!(settings.method,Method::Prominence|Method::Consensus){
        for column in 0..data.labels.len(){
            cancelled(cancel)?;
            let y=normalized.iter().map(|row|row[column].filter(|v|*v>0.).map(|v|20.*v.log10())).collect::<Vec<_>>();
            rows.extend(spectral_peaks(f,&y,settings,"突出度",vec![column]));
        }
    }
    if matches!(settings.method,Method::Segmented|Method::Consensus){
        let (local,diagnostics)=segmented(data,cancel,progress)?;rows.extend(local);poles=diagnostics;
    }
    let candidates=merge(rows,settings);let mut warnings=data.warnings.clone();
    if settings.method==Method::Consensus&&candidates.is_empty(){warnings.push("没有谱峰与稳定极点共同支持的候选，未退回单算法结果".into());}
    if data.values.iter().flatten().any(Option::is_none){warnings.push("存在缺失频点：未补零、未外推、未跨缺口拟合".into());}
    progress(100,"候选搜索完成");cancelled(cancel)?;
    Ok(SearchResult{fingerprint:data.fingerprint.clone(),settings:settings.clone(),frequency_hz:f.clone(),
        indicator_db:db,candidates,poles,labels:data.labels.clone(),warnings,stale:false})
}
pub fn execute(request:&Request,cancel:&AtomicBool,progress:&mut impl FnMut(usize,&str))->Result<SearchResult>{
    cancelled(cancel)?;let data=prepare(&request.curves,&request.settings)?;search(&data,cancel,progress)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn curves()->Vec<Curve> {
        let f:Vec<_>=(0..2400).map(|i|0.2+79.8*i as f64/2399.).collect();
        let shapes=[[1.,0.05,0.4],[0.1,2.,-0.3],[-0.2,0.8,1.]];
        (0..3).map(|channel|Curve{label:format!("P{channel}"),frequency_hz:f.clone(),
            values:f.iter().map(|f|Some([3.,12.,52.].iter().enumerate().map(|(i,frequency)|{
                let q=f/frequency;Complex64::new(-q*q,0.)/Complex64::new(1.-q*q,2.*0.015*q)*shapes[channel][i]
            }).sum())).collect()}).collect()
    }
    #[test]
    fn all_four_methods_find_low_weak_and_high_modes_without_mutating_frf() {
        let curves=curves();let original=curves[0].values.clone();
        for method in [Method::Cmif,Method::Prominence,Method::Segmented,Method::Consensus]{
            let data=prepare(&curves,&Settings{method,maximum_order:12,band_width_hz:32.,..Default::default()}).unwrap();
            let result=search(&data,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
            for truth in [3.,12.,52.] {
                assert!(result.candidates.iter().any(|c|(c.frequency_hz-truth).abs()<0.15),"{method:?} {truth}: {:?}",result.candidates);
            }
            if method==Method::Consensus{assert!(result.candidates.iter().all(|c|c.confirmed&&c.families.len()==2));}
        }
        assert_eq!(curves[0].values,original);
    }
    #[test]
    fn gaps_flat_input_cancellation_and_tiny_bands_cannot_manufacture_candidates() {
        let mut curves=curves();
        for curve in &mut curves{curve.values[300..340].fill(None);}
        let data=prepare(&curves,&Default::default()).unwrap();
        let result=search(&data,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert!(result.indicator_db[300..340].iter().all(Option::is_none));
        assert!(result.warnings.iter().any(|w|w.contains("未补零")));
        assert!(search(&data,&AtomicBool::new(true),&mut|_,_|{}).is_err());
        let flat=Curve{label:"flat".into(),frequency_hz:(1..101).map(|i|i as f64).collect(),values:vec![Some(1.0.into());100]};
        assert!(execute(&Request{curves:vec![flat],settings:Default::default()},&AtomicBool::new(false),&mut|_,_|{}).unwrap().candidates.is_empty());
        let tiny=prepare(&curves,&Settings{method:Method::Segmented,band_width_hz:0.0001,..Default::default()}).unwrap();
        assert!(search(&tiny,&AtomicBool::new(false),&mut|_,_|{}).unwrap_err().to_string().contains("128"));
    }
    #[test]
    fn consensus_needs_pole_evidence_instead_of_two_related_spectral_detectors() {
        let row=|method:&str,family:&str,frequency|Candidate{frequency_hz:frequency,methods:vec![method.into()],families:vec![family.into()],
            score:5.,channels:vec![0],stable_orders:3,damping_ratio:None,bands:vec![],confirmed:false};
        let settings=Settings{method:Method::Consensus,..Default::default()};
        assert!(merge(vec![row("CMIF","spectral",50.),row("突出度","spectral",50.)],&settings).is_empty());
        let result=merge(vec![row("CMIF","spectral",50.),row("分频段极点","pole",50.05)],&settings);
        assert_eq!(result.len(),1);assert!(result[0].confirmed);assert_eq!(result[0].frequency_hz,50.05);
    }
}
