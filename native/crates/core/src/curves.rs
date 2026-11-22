use crate::{dsp, filter, ground::{Quantity, RealCurve}, units, Error, Result};
use num_complex::Complex64;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComplexCurve {
    pub x: Vec<f64>,
    pub y: Vec<Complex64>,
}
impl ComplexCurve {
    pub fn validate(&self) -> Result<()> {
        if self.x.len()!=self.y.len() || self.x.len()<2
            || self.x.iter().any(|v| !v.is_finite() || *v<=0.0)
            || self.x.windows(2).any(|v|v[1]<=v[0])
            || self.y.iter().any(|v| !v.re.is_finite() || !v.im.is_finite()) {
            return Err(Error::Invalid("Invalid complex transfer curve or frequency grid".into()));
        }
        Ok(())
    }
    pub fn interpolate(&self, frequency:f64) -> Complex64 {
        let high=self.x.partition_point(|v|*v<frequency);
        if high==0 {return self.y[0];}
        if high>=self.x.len(){return self.y[self.y.len()-1];}
        let t=(frequency-self.x[high-1])/(self.x[high]-self.x[high-1]);
        self.y[high-1]*(1.0-t)+self.y[high]*t
    }
}
pub fn sorted_points(x:&[f64],y:&[f64],positive_y:bool)->RealCurve{
    let mut points:Vec<_>=x.iter().copied().zip(y.iter().copied())
        .filter(|(x,y)|x.is_finite()&&y.is_finite()&&*x>0.0&&(!positive_y||*y>0.0)).collect();
    points.sort_by(|a,b|a.0.total_cmp(&b.0));
    let mut curve=RealCurve{x:vec![],y:vec![]};
    for (x,y) in points{
        if curve.x.last().map_or(false,|last|(x-last).abs()<=1e-12*last.abs()){
            *curve.y.last_mut().unwrap()=y;
        }else{curve.x.push(x);curve.y.push(y);}
    }
    curve
}
pub fn interpolate(curve:&RealCurve,x:f64,log_frequency:bool)->f64{
    let high=curve.x.partition_point(|value|*value<x);
    if high==0{return curve.y[0];}
    if high>=curve.x.len(){return curve.y[curve.y.len()-1];}
    let (a,b,t)=if log_frequency{
        (curve.x[high-1].log10(),curve.x[high].log10(),x.log10())
    }else{(curve.x[high-1],curve.x[high],x)};
    let weight=(t-a)/(b-a);
    curve.y[high-1]*(1.0-weight)+curve.y[high]*weight
}
fn endpoint_slope(h0:f64,h1:f64,m0:f64,m1:f64)->f64{
    let slope=((2.0*h0+h1)*m0-h0*m1)/(h0+h1);
    if slope.signum()!=m0.signum(){0.0}
    else if m0.signum()!=m1.signum()&&slope.abs()>3.0*m0.abs(){3.0*m0}
    else{slope}
}
pub fn db_profile(control:&RealCurve,targets:&[f64])->Result<RealCurve>{
    let control=sorted_points(&control.x,&control.y,false);
    if control.x.len()<2{return Err(Error::Invalid("A control curve requires at least two distinct positive frequencies".into()));}
    let x:Vec<_>=control.x.iter().map(|v|v.log10()).collect();
    let h:Vec<_>=x.windows(2).map(|v|v[1]-v[0]).collect();
    let slope:Vec<_>=control.y.windows(2).zip(&h).map(|(v,h)|(v[1]-v[0])/h).collect();
    let n=x.len();
    let mut derivatives=vec![slope[0];n];
    if n>2{
        derivatives[0]=endpoint_slope(h[0],h[1],slope[0],slope[1]);
        derivatives[n-1]=endpoint_slope(h[n-2],h[n-3],slope[n-2],slope[n-3]);
        for i in 1..n-1{
            derivatives[i]=if slope[i-1]==0.0||slope[i]==0.0||slope[i-1].signum()!=slope[i].signum(){0.0}
                else{
                    let w1=2.0*h[i]+h[i-1];let w2=h[i]+2.0*h[i-1];
                    (w1+w2)/(w1/slope[i-1]+w2/slope[i])
                };
        }
    }
    let mut result=RealCurve{x:vec![],y:vec![]};
    for &frequency in targets{
        if !frequency.is_finite()||frequency<control.x[0]||frequency>*control.x.last().unwrap(){continue;}
        let t=frequency.log10();
        let index=x.partition_point(|v|*v<=t).saturating_sub(1).min(n-2);
        let step=h[index];
        let u=(t-x[index])/step;
        let value=(2.0*u.powi(3)-3.0*u.powi(2)+1.0)*control.y[index]
            +(u.powi(3)-2.0*u.powi(2)+u)*step*derivatives[index]
            +(-2.0*u.powi(3)+3.0*u.powi(2))*control.y[index+1]
            +(u.powi(3)-u.powi(2))*step*derivatives[index+1];
        if value.is_finite(){result.x.push(frequency);result.y.push(value);}
    }
    Ok(result)
}
pub fn apply_transfer_profile(source:&ComplexCurve,control:&RealCurve)->Result<ComplexCurve>{
    source.validate()?;
    let fitted=db_profile(control,&source.x)?;
    let values=fitted.x.iter().zip(&fitted.y).map(|(f,db)|{
        let old=source.interpolate(*f);
        Complex64::from_polar(10f64.powf(db/20.0),old.arg())
    }).collect();
    Ok(ComplexCurve{x:fitted.x,y:values})
}
pub fn apply_power_profile(source:&RealCurve,control:&RealCurve)->Result<RealCurve>{
    let source=sorted_points(&source.x,&source.y,true);
    if source.x.len()<2{return Err(Error::Invalid("Source power curve is empty".into()));}
    let mut fitted=db_profile(control,&source.x)?;
    for value in &mut fitted.y{*value=10f64.powf(*value/10.0);}
    Ok(fitted)
}

pub fn preview_power_profile(source: &RealCurve, control: &RealCurve) -> Option<RealCurve> {
    apply_power_profile(source, control).ok().filter(|edited| edited.x.len() >= 2)
}
pub fn sample_db_points(source:&RealCurve,count:usize,power_values:bool,maximum:Option<usize>,threshold:Option<f64>)->Result<RealCurve>{
    sample_db_points_on_grid(source, count, power_values, &[], maximum, threshold)
}

/// Initial control points for the VIanalysis curve editor.
pub fn sample_editor_db_points(source: &RealCurve, power_values: bool) -> Result<RealCurve> {
    let mut valid = source.x.iter().copied().filter(|f| f.is_finite() && *f > 0.);
    let Some(first) = valid.next() else {
        return sample_db_points(source, 8, power_values, None, None);
    };
    let (low, high, count) = valid.fold((first, first, 1usize), |(low, high, count), f| {
        (low.min(f), high.max(f), count + 1)
    });
    let bands = crate::ground::third_octave_bands(low, high);
    let mut grid: Vec<_> = bands.lower.into_iter().chain(bands.centers).chain(bands.upper)
        .filter(|f| (low..=high).contains(f)).collect();
    if !grid.is_empty() {
        grid.extend([low, high]);
        grid.sort_by(f64::total_cmp);
        grid.dedup();
    } else if low < high {
        grid = logarithmic_points(low, high, count.clamp(2, 8));
    }
    let limit = count.min((grid.len() * 3).clamp(48, 180));
    sample_db_points_on_grid(source, 8, power_values, &grid, Some(limit), Some(2.))
}

fn logarithmic_points(low: f64, high: f64, count: usize) -> Vec<f64> {
    let (start, end) = (low.log10(), high.log10());
    (0..count).map(|i| {
        10f64.powf(start + (end - start) * i as f64 / (count - 1) as f64)
    }).collect()
}

fn sample_db_points_on_grid(
    source: &RealCurve, count: usize, power_values: bool, targets: &[f64],
    maximum: Option<usize>, threshold: Option<f64>,
) -> Result<RealCurve> {
    let source=sorted_points(&source.x,&source.y,true);
    if source.x.len()<2{return Err(Error::Invalid("Cannot sample an empty curve".into()));}
    let low=source.x[0];let high=source.x[source.x.len() - 1];
    let count=count.max(2).min(source.x.len());
    let multiplier=if power_values{10.0}else{20.0};
    let db=RealCurve{x:source.x.clone(),y:source.y.iter().map(|v|multiplier*v.max(1e-300).log10()).collect()};
    let mut x: Vec<_> = targets.iter().copied().filter(|f| (low..=high).contains(f)).collect();
    if x.len() < 2 {
        x = logarithmic_points(low, high, count);
        // Retain exact endpoints to avoid losing them to log/exp roundoff.
        x[0] = low;
        x[count - 1] = high;
    }
    let y: Vec<_> = x.iter().map(|&f| interpolate(&db, f, true)).collect();
    let mut control=sorted_points(&x, &y, false);
    if let (Some(maximum),Some(threshold))=(maximum,threshold){
        if threshold.is_finite()&&threshold>0.0{
            let limit=maximum.max(2).min(source.x.len());
            while control.x.len()<limit{
                let fitted=db_profile(&control,&source.x)?;
                let mut worst = None;
                let mut worst_error = threshold;
                let mut index = 0;
                for (&f, &value) in fitted.x.iter().zip(&fitted.y) {
                    while index < control.x.len() && control.x[index] < f { index += 1; }
                    let near = |old: f64| (f - old).abs() <= 1e-10 * old;
                    if (index > 0 && near(control.x[index - 1]))
                        || control.x.get(index).copied().is_some_and(near) {
                        continue;
                    }
                    let original = interpolate(&db, f, true);
                    let error = (value - original).abs();
                    if error > worst_error {
                        worst_error = error;
                        worst = Some((index, f, original));
                    }
                }
                let Some((index, f, value)) = worst else { break };
                control.x.insert(index, f);
                control.y.insert(index, value);
            }
        }
    }
    Ok(control)
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct PowerOperation{
    pub curve:RealCurve,
    pub nonpositive_clipped:bool,
}
pub fn add_power(left:&RealCurve,right:&RealCurve,subtract:bool)->Result<PowerOperation>{
    let left=sorted_points(&left.x,&left.y,true);
    let right=sorted_points(&right.x,&right.y,true);
    if left.x.len()<2||right.x.len()<2{return Err(Error::Invalid("Two valid PSD curves are required".into()));}
    let low=left.x[0].max(right.x[0]);let high=left.x.last().unwrap().min(*right.x.last().unwrap());
    if high<=low{return Err(Error::Invalid("PSD curves have no overlapping frequency range".into()));}
    let mut x:Vec<_>=left.x.iter().chain(&right.x).copied().filter(|f|*f>=low&&*f<=high).collect();
    x.extend([low,high]);x.sort_by(f64::total_cmp);x.dedup();
    let mut clipped=false;
    let y=x.iter().map(|f|{
        let a=interpolate(&left,*f,true);let b=interpolate(&right,*f,true);
        let value=if subtract{a-b}else{a+b};clipped|=value<=0.0;value.max(1e-300)
    }).collect();
    Ok(PowerOperation{curve:RealCurve{x,y},nonpositive_clipped:clipped})
}

pub fn psd_transfer(base: &RealCurve, response: &RealCurve) -> Result<ComplexCurve> {
    let base = sorted_points(&base.x, &base.y, true);
    let response = sorted_points(&response.x, &response.y, true);
    let invalid = || Error::Invalid("两条 PSD 需在同一频段内各有至少两个正值点".into());
    if base.x.len() < 2 || response.x.len() < 2 {
        return Err(invalid());
    }
    let low = base.x[0].max(response.x[0]);
    let high = base.x.last().unwrap().min(*response.x.last().unwrap());
    if high <= low {
        return Err(invalid());
    }
    let mut grid: Vec<_> = base.x.iter().chain(&response.x).copied()
        .filter(|frequency| (low..=high).contains(frequency)).collect();
    grid.sort_by(f64::total_cmp);
    grid.dedup();
    let mut transfer = ComplexCurve { x: vec![], y: vec![] };
    for frequency in grid {
        let denominator = interpolate(&base, frequency, false).max(1e-300);
        let numerator = interpolate(&response, frequency, false);
        let magnitude = numerator.sqrt() / denominator.sqrt();
        if magnitude.is_finite() && magnitude > 0. {
            transfer.x.push(frequency);
            transfer.y.push(Complex64::from(magnitude));
        }
    }
    if transfer.x.len() < 2 {
        return Err(invalid());
    }
    Ok(transfer)
}

pub fn manual_transfer(control: &RealCurve) -> Result<ComplexCurve> {
    control.validate()?;
    if !(2..=4096).contains(&control.x.len()) || control.x[0] <= 0. {
        return Err(Error::Invalid("手工传递率需要 2 到 4096 个按频率递增的正频率控制点".into()));
    }
    let low = control.x[0];
    let high = *control.x.last().unwrap();
    let span = high.log10() - low.log10();
    if span <= 0. || control.x.windows(2).any(|pair| pair[1] - pair[0] <= 1e-12 * pair[0]) {
        return Err(Error::Invalid("手工传递率频率范围过窄".into()));
    }
    let mut grid: Vec<_> = (0..512)
        .map(|index| 10f64.powf(low.log10() + span * f64::from(index) / 511.))
        .collect();
    grid[0] = low;
    grid[511] = high;
    let fitted = db_profile(control, &grid)?;
    let result = ComplexCurve { x: fitted.x,
        y: fitted.y.iter().map(|db| Complex64::from(10f64.powf(db / 20.))).collect() };
    if result.x.len() != grid.len() || result.y.iter().any(|value| value.re <= 0.) {
        return Err(Error::Invalid("手工传递率的控制点超出可计算范围".into()));
    }
    result.validate()?;
    Ok(result)
}

pub fn stitch(left:&RealCurve,right:&RealCurve,split:f64,blend_width:Option<f64>)->Result<RealCurve>{
    let left=sorted_points(&left.x,&left.y,true);let right=sorted_points(&right.x,&right.y,true);
    if left.x.len()<2||right.x.len()<2||!split.is_finite()||split<=0.0{
        return Err(Error::Invalid("Invalid curves or stitch frequency".into()));
    }
    let low=left.x[0].max(right.x[0]);let high=left.x.last().unwrap().min(*right.x.last().unwrap());
    if high<low||split<low||split>high{return Err(Error::Invalid("The stitch split must lie in the measured overlap".into()));}
    let mut points:Vec<_>=left.x.iter().zip(&left.y).filter(|(f,_)|**f<=split).map(|(f,y)|(*f,*y)).collect();
    if left.x[0]<split&&split<*left.x.last().unwrap()&&points.last().map_or(true,|v|v.0<split){
        points.push((split,interpolate(&left,split,false)));
    }
    points.extend(right.x.iter().zip(&right.y).filter(|(f,_)|**f>split).map(|(f,y)|(*f,*y)));
    if let Some(width)=blend_width{
        if !width.is_finite()||width<=0.0{return Err(Error::Invalid("Stitch blending width must be positive".into()));}
        let begin=low.max(split-width/2.0);let end=high.min(split+width/2.0);
        if end>begin{
            points.retain(|p|p.0<begin||p.0>end);
            let mut grid:Vec<_>=left.x.iter().chain(&right.x).copied().filter(|f|*f>=begin&&*f<=end).collect();
            grid.extend([begin,end]);grid.sort_by(f64::total_cmp);grid.dedup();
            for f in grid{
                let weight=(f-begin)/(end-begin);
                let value=((1.0-weight)*interpolate(&left,f,true).max(1e-300).ln()
                    +weight*interpolate(&right,f,true).max(1e-300).ln()).exp();
                points.push((f,value));
            }
        }
    }
    points.sort_by(|a,b|a.0.total_cmp(&b.0));
    Ok(RealCurve{x:points.iter().map(|p|p.0).collect(),y:points.iter().map(|p|p.1).collect()})
}
#[derive(Debug,Clone,Copy,Serialize,Deserialize,PartialEq,Eq)]
#[serde(rename_all="snake_case")]
pub enum Direction{BaseToTop,TopToBase}
impl Default for Direction{fn default()->Self{Self::BaseToTop}}
#[derive(Debug,Clone,PartialEq,Serialize,Deserialize)]
#[serde(default)]
pub struct DerivationOptions{
    pub direction:Direction,
    pub regularization_floor:f64,
    pub coherence:Option<RealCurve>,
    pub coherence_floor:f64,
    pub automatic_coherence:bool,
    pub transfer_factor:f64,
    pub input_factor:f64,
    pub frequency_min_hz:Option<f64>,
    pub frequency_max_hz:Option<f64>,
    pub transfer_profile: Option<RealCurve>,
    pub output_quantity: Option<OutputQuantity>,
    pub allow_dimensionless: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_psd_profile: Option<ResultPsdProfile>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultPsdProfile {
    pub label: String,
    pub control: RealCurve,
}

impl ResultPsdProfile {
    pub fn from_legacy(label: String, frequency: Vec<f64>, db: Vec<f64>) -> Result<Self> {
        if frequency.len() != db.len() {
            return Err(Error::Invalid("频率和值的数量不一致。".into()));
        }
        let mut rows: Vec<_> = frequency.into_iter().zip(db)
            .filter(|(f, value)| f.is_finite() && *f > 0. && value.is_finite())
            .collect();
        rows.sort_by(|a, b| a.0.total_cmp(&b.0));
        if rows.len() < 2 {
            return Err(Error::Invalid("至少需要 2 个有效控制点。".into()));
        }
        if rows.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(Error::Invalid("控制点包含重复频率，请合并后再计算。".into()));
        }
        let (x, y) = rows.into_iter().unzip();
        let profile = Self { label, control: RealCurve { x, y } };
        profile.validate()?;
        Ok(profile)
    }

    pub fn matches_target(&self, target: &str, direction: Direction, gain: f64) -> bool {
        let destination = match direction {
            Direction::BaseToTop => "顶部估算",
            Direction::TopToBase => "地基估算",
        };
        let mut label = format!("{target} -> {destination}");
        if gain.is_finite() && (gain - 1.).abs() > 2e-12 {
            label.push_str(&format!(" (x{})", units::format_significant(gain, 6)));
        }
        self.label == label
    }

    fn validate(&self) -> Result<()> {
        self.control.validate()?;
        if self.label.is_empty() || self.label.len() > 4096
            || !(2..=4096).contains(&self.control.x.len()) || self.control.x[0] <= 0. {
            return Err(Error::Invalid("配方的 PSD 控制点或曲线标识无效".into()));
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputQuantity {
    pub source_unit: String,
    pub quantity: Quantity,
}

impl OutputQuantity {
    pub fn conversion(&self) -> Result<units::Conversion> {
        let source = units::physical(&self.source_unit);
        if !matches!((&source.kind, self.quantity),
            (units::Kind::Motion(_), Quantity::Acceleration | Quantity::Velocity | Quantity::Displacement)
                | (units::Kind::Force, Quantity::Force)) {
            return Err(Error::Invalid("换算后的物理量与 FRF 输出单位不匹配".into()));
        }
        let mut conversion = units::Conversion::new(&source, self.quantity);
        conversion.scale *= source.scale;
        Ok(conversion)
    }
}

impl Default for DerivationOptions{
    fn default()->Self{Self{direction:Direction::BaseToTop,regularization_floor:0.0,coherence:None,coherence_floor:1e-6,automatic_coherence:false,
        transfer_factor:1.,input_factor:1.,frequency_min_hz:None,frequency_max_hz:None,
        transfer_profile:None,output_quantity:None,allow_dimensionless:true,result_psd_profile:None}}
}

#[derive(Clone, Copy)]
pub enum DerivationScalar {
    Factor,
    ReverseFloor,
}

impl DerivationScalar {
    pub fn decimals(self) -> usize {
        match self {
            Self::Factor => 1,
            Self::ReverseFloor => 9,
        }
    }

    pub fn maximum(self) -> f64 {
        match self {
            Self::Factor => 1e12,
            Self::ReverseFloor => 1e6,
        }
    }

    pub fn committed(self, value: f64) -> f64 {
        if value <= 0.0 {
            return 0.0;
        }
        let value = value.min(self.maximum());
        let decimals = self.decimals();
        let midpoint = value * f64::from(1_u32 << (decimals + 1));
        // Qt rounds exact decimal midpoints up. In binary these are odd multiples of 2^-(n+1).
        let value_for_rounding = if midpoint % 2.0 == 1.0 {
            f64::from_bits(value.to_bits() + 1)
        } else {
            value
        };
        format!("{value_for_rounding:.decimals$}").parse().unwrap_or(value)
    }
}

impl DerivationOptions {
    pub(crate) fn applied_coherence_floor(&self) -> f64 {
        let value = if self.automatic_coherence { self.regularization_floor } else { self.coherence_floor };
        value.max(1e-20)
    }

    pub fn input_unit_warning(&self, unit: &str) -> Result<Option<&'static str>> {
        if !units::is_dimensionless(unit) {
            return Ok(None);
        }
        if self.allow_dimensionless {
            return Ok(Some("本次按无量纲数据继续，导出元数据会记录此覆盖。"));
        }
        Err(Error::Invalid("待换算数据单位为空或无量纲，请确认后勾选“按无量纲继续”。".into()))
    }

    /// The frequency limits and coherence correction apply to PSD, not measured time.
    pub fn for_measured_time(mut self) -> Self {
        self.frequency_min_hz = None;
        self.frequency_max_hz = None;
        self.coherence = None;
        self
    }

    pub fn validate(&self) -> Result<()> {
        if !self.regularization_floor.is_finite() || self.regularization_floor < 0.
            || !self.coherence_floor.is_finite() || !(0. ..=1.).contains(&self.coherence_floor) || self.coherence_floor == 0.
            || !self.transfer_factor.is_finite() || self.transfer_factor == 0. || !self.input_factor.is_finite()
            || self.frequency_min_hz.is_some_and(|f| !f.is_finite() || f < 0.)
            || self.frequency_max_hz.is_some_and(|f| !f.is_finite() || f <= 0.)
            || matches!((self.frequency_min_hz, self.frequency_max_hz), (Some(a), Some(b)) if a >= b) {
            return Err(Error::Invalid("请检查派生系数、频段、相干性下限和反推下限".into()));
        }
        if let Some(coherence) = &self.coherence {
            coherence.validate()?;
            if coherence.x.len() < 2 || coherence.x[0] < 0.
                || coherence.y.iter().any(|&value| !(0. ..=1.).contains(&value)) {
                return Err(Error::Invalid("相干性曲线需要至少两个频点，数值范围为 0 到 1".into()));
            }
        }
        if let Some(profile) = &self.transfer_profile {
            profile.validate()?;
            if profile.x.len() < 2 || profile.x.len() > 4096 || profile.x[0] <= 0. {
                return Err(Error::Invalid("配方的 FRF 控制点无效".into()));
            }
        }
        if let Some(quantity) = &self.output_quantity { quantity.conversion()?; }
        if let Some(profile) = &self.result_psd_profile { profile.validate()?; }
        Ok(())
    }

    fn band(&self, transfer: &ComplexCurve) -> Result<[f64; 2]> {
        let start = transfer.x[0].max(self.frequency_min_hz.unwrap_or(0.));
        let end = transfer.x.last().unwrap().min(self.frequency_max_hz.unwrap_or(f64::INFINITY));
        if end <= start {
            return Err(Error::Invalid("选定频段与 FRF 没有共同覆盖范围".into()));
        }
        Ok([start, end])
    }

    pub(crate) fn edited_transfer(&self, transfer: &ComplexCurve) -> Result<Option<ComplexCurve>> {
        let Some(control) = &self.transfer_profile else { return Ok(None); };
        let mut transfer = transfer.clone();
        transfer.y.iter_mut().for_each(|value| *value *= self.transfer_factor);
        let edited = apply_transfer_profile(&transfer, control)?;
        edited.validate()?;
        Ok(Some(edited))
    }
}

pub fn derive_power(psd:&RealCurve,transfer:&ComplexCurve,options:&DerivationOptions)->Result<RealCurve>{
    derive_power_on_grid(sorted_points(&psd.x, &psd.y, true), transfer, options, None)?
        .ok_or_else(|| Error::Invalid("No valid PSD derivation overlap".into()))
}

pub(crate) fn derive_power_if_available(
    psd: &RealCurve, transfer: &ComplexCurve, options: &DerivationOptions,
) -> Result<Option<RealCurve>> {
    derive_power_on_grid(sorted_points(&psd.x, &psd.y, false), transfer, options, None)
}

fn power_band(
    target: &[f64], transfer: &ComplexCurve, options: &DerivationOptions,
) -> Result<std::ops::Range<usize>> {
    let [first, .., last] = target else {
        return Err(Error::Invalid("待换算数据没有足够的有效频点。".into()));
    };
    let low = first.max(transfer.x[0]).max(options.frequency_min_hz.unwrap_or(0.));
    let high = last.min(transfer.x[transfer.x.len() - 1])
        .min(options.frequency_max_hz.unwrap_or(f64::INFINITY));
    if high <= low {
        return Err(Error::Invalid("传递率与待换算数据没有可用的重叠频段。".into()));
    }
    let start = target.partition_point(|&frequency| frequency < low);
    let end = target.partition_point(|&frequency| frequency <= high);
    if end - start < 2 {
        return Err(Error::Invalid("实际计算频段内不足 2 个数据点。".into()));
    }
    Ok(start..end)
}

pub(crate) fn derive_power_on_grid(
    psd: RealCurve, transfer: &ComplexCurve, options: &DerivationOptions,
    validation_grid: Option<&[f64]>,
) -> Result<Option<RealCurve>> {
    transfer.validate()?;
    options.validate()?;
    let coherence=options.coherence.as_ref();
    let coherence_floor = options.applied_coherence_floor();
    let edited = options.edited_transfer(transfer)?;
    let scale = if edited.is_some() { 1. } else { options.transfer_factor };
    let transfer = edited.as_ref().unwrap_or(transfer);
    let conversion = options.output_quantity.as_ref().map(OutputQuantity::conversion).transpose()?;
    if let Some(grid) = validation_grid {
        power_band(grid, transfer, options)?;
    }
    let range = power_band(&psd.x, transfer, options)?;
    if options.direction == Direction::TopToBase && options.regularization_floor == 0.
        && transfer.y.iter().any(|value| (*value * scale).norm() <= f64::EPSILON)
    {
        return Err(Error::Invalid("反算频段含零或近零传递率，请设置反推下限。".into()));
    }
    let mut result=RealCurve{x:vec![],y:vec![]};
    for (&f,&value) in psd.x[range.clone()].iter().zip(&psd.y[range]){
        if value <= 0. { continue; }
        let magnitude=(transfer.interpolate(f) * scale).norm_sqr();
        let value = value * options.input_factor.powi(2);
        let coh=coherence
            .map(|curve|interpolate(curve,f,false).clamp(0.0,1.0).max(coherence_floor));
        let output=match options.direction{
            Direction::BaseToTop=>value*magnitude/coh.unwrap_or(1.0),
            Direction::TopToBase=>value/magnitude.max(options.regularization_floor.powi(2))*coh.unwrap_or(1.0),
        } * conversion.as_ref().map_or(1., |value| value.power_gain(f, None));
        if output.is_finite()&&output>0.0{result.x.push(f);result.y.push(output);}
    }
    Ok((result.x.len() >= 2).then_some(result))
}
pub fn derive_time(time:&RealCurve,rate:f64,transfer:&ComplexCurve,options:&DerivationOptions)->Result<RealCurve>{
    transfer.validate()?;time.validate()?;
    options.validate()?;
    if time.x.len()<2||!rate.is_finite()||rate<=0.0||options.coherence.is_some(){
        return Err(Error::Invalid("Invalid time derivation inputs".into()));
    }
    let edited = options.edited_transfer(transfer)?;
    let scale = if edited.is_some() { 1. } else { options.transfer_factor };
    let transfer = edited.as_ref().unwrap_or(transfer);
    let conversion = options.output_quantity.as_ref().map(OutputQuantity::conversion).transpose()?;
    let [low, high] = options.band(transfer)?;
    let n = time.y.len();
    let frequency_step = 1. / (n as f64 * rate.recip());
    let mut frequencies = (1..=n / 2).map(|index| index as f64 * frequency_step);
    if !frequencies.find(|&f| f >= low).is_some_and(|f| f <= high) {
        return Ok(RealCurve { x: time.x.clone(), y: vec![0.; n] });
    }
    let values: Vec<_> = time.y.iter().map(|value| value * options.input_factor).collect();
    let values = filter::remove_mean(&values);
    let mut spectrum = dsp::Spectrum::new(n)?.transform(&values, &vec![1.; n], false)?;
    for (index,value) in spectrum.iter_mut().enumerate(){
        let f = index as f64 * frequency_step;
        if index == 0 || f < low || f > high { *value = Complex64::default(); continue; }
        let h=transfer.interpolate(f) * scale;
        match options.direction{
            Direction::BaseToTop=>*value*=h,
            Direction::TopToBase=>{*value=if h.norm()>=options.regularization_floor&&h.norm()>0.0{*value/h}else{Complex64::default()};}
        }
        if let Some(conversion) = &conversion {
            let jw = Complex64::new(0., std::f64::consts::TAU * f);
            *value *= jw.powi(conversion.derivative) * conversion.scale;
        }
    }
    let result = RealCurve { x: time.x.clone(), y: dsp::inverse_real(&spectrum, n)? };
    result.validate()?;
    Ok(result)
}
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(tag="operation",rename_all="snake_case")]
pub enum Request{
    DbProfile{control:RealCurve,targets:Vec<f64>},
    ApplyTransferProfile{source:ComplexCurve,control:RealCurve},
    ApplyPowerProfile{source:RealCurve,control:RealCurve},
    SampleDbPoints{source:RealCurve,count:usize,power_values:bool,maximum:Option<usize>,threshold:Option<f64>},
    AddPower{left:RealCurve,right:RealCurve,subtract:bool},
    Stitch{left:RealCurve,right:RealCurve,split_hz:f64,blend_width_hz:Option<f64>},
    DerivePower{source:RealCurve,transfer:ComplexCurve,options:DerivationOptions},
    DeriveTime{source:RealCurve,sample_rate:f64,transfer:ComplexCurve,options:DerivationOptions},
}
#[derive(Debug,Clone,Serialize,Deserialize)]
#[serde(tag="kind",rename_all="snake_case")]
pub enum Response{
    Real{curve:RealCurve},
    Complex{curve:ComplexCurve},
    PowerOperation{result:PowerOperation},
}
pub fn execute(request:&Request)->Result<Response>{
    let curve=match request{
        Request::DbProfile{control,targets}=>db_profile(control,targets)?,
        Request::ApplyPowerProfile{source,control}=>apply_power_profile(source,control)?,
        Request::SampleDbPoints{source,count,power_values,maximum,threshold}=>sample_db_points(source,*count,*power_values,*maximum,*threshold)?,
        Request::Stitch{left,right,split_hz,blend_width_hz}=>stitch(left,right,*split_hz,*blend_width_hz)?,
        Request::DerivePower{source,transfer,options}=>derive_power(source,transfer,options)?,
        Request::DeriveTime{source,sample_rate,transfer,options}=>derive_time(source,*sample_rate,transfer,options)?,
        Request::ApplyTransferProfile{source,control}=>{
            let curve=apply_transfer_profile(source,control)?;curve.validate()?;
            return Ok(Response::Complex{curve});
        }
        Request::AddPower{left,right,subtract}=>{
            let result=add_power(left,right,*subtract)?;result.curve.validate()?;
            return Ok(Response::PowerOperation{result});
        }
    };
    curve.validate()?;
    if curve.x.len()<2{return Err(Error::Invalid("The curve operation has no valid overlap".into()));}
    Ok(Response::Real{curve})
}

#[cfg(test)]
mod tests{
    use super::*;
    use std::f64::consts::PI;
    #[test]
    fn pchip_controls_keep_monotonicity_and_exact_control_values(){
        let control=RealCurve{x:vec![1.0,10.0,100.0,1000.0],y:vec![0.0,20.0,20.0,30.0]};
        let targets:Vec<_>=(0..1000).map(|i|10f64.powf(3.0*i as f64/999.0)).collect();
        let curve=db_profile(&control,&targets).unwrap();
        assert!(curve.y.windows(2).all(|v|v[1]>=v[0]-1e-12));
        assert_eq!(db_profile(&control,&control.x).unwrap().y,control.y);
    }
    #[test]
    fn inverse_derivation_retains_complex_phase_and_never_extrapolates(){
        let transfer=ComplexCurve{x:vec![1.0,100.0],y:vec![Complex64::new(0.0,2.0);2]};
        let source=RealCurve{x:vec![0.5,1.0,10.0,100.0,200.0],y:vec![3.0;5]};
        let forward=derive_power(&source,&transfer,&Default::default()).unwrap();
        assert_eq!(forward.x,vec![1.0,10.0,100.0]);
        assert_eq!(forward.y,vec![12.0;3]);
        let restored=derive_power(&forward,&transfer,&DerivationOptions{direction:Direction::TopToBase,..Default::default()}).unwrap();
        assert_eq!(restored.y,vec![3.0;3]);
        let time=RealCurve{x:(0..1024).map(|i|i as f64/1024.0).collect(),
            y:(0..1024).map(|i|(2.0*PI*16.0*i as f64/1024.0).sin()).collect()};
        let result=derive_time(&time,1024.0,&transfer,&Default::default()).unwrap();
        for (i,value) in result.y.iter().enumerate(){
            assert!((value-2.0*(2.0*PI*16.0*i as f64/1024.0).cos()).abs()<1e-10);
        }
    }

    #[test]
    fn derivation_rejects_a_profile_between_two_transfer_samples() {
        let input = RealCurve { x: vec![2., 3.], y: vec![1., 1.] };
        let transfer = ComplexCurve { x: vec![1., 4.], y: vec![Complex64::from(1.); 2] };
        let options = DerivationOptions {
            transfer_profile: Some(input.clone()),
            ..Default::default()
        };
        assert!(derive_power(&input, &transfer, &options).is_err());
        assert!(derive_time(&input, 1., &transfer, &options).is_err());
    }

    #[test]
    fn time_derivation_keeps_the_original_axis_when_the_transfer_contains_no_fft_bins() {
        let time = RealCurve {
            x: (0..7).map(|i| 0.125 + f64::from(i) / 64.).collect(),
            y: vec![5., 11., 4., 8., 8., -1., 7.],
        };
        for band in [[35., 40.], [10., 11.]] {
            let transfer = ComplexCurve { x: band.into(), y: vec![Complex64::new(0., 2.); 2] };
            for direction in [Direction::BaseToTop, Direction::TopToBase] {
                let result = derive_time(&time, 64., &transfer, &DerivationOptions {
                    direction,
                    ..Default::default()
                }).unwrap();
                assert_eq!(result.x, time.x);
                assert_eq!(result.y, vec![0.; 7]);
            }
        }
    }

    #[test]
    fn time_derivation_includes_an_fft_bin_at_the_lower_transfer_endpoint() {
        let rate = 64.1;
        let time = RealCurve {
            x: (0..5).map(|i| 0.125 + f64::from(i) / rate).collect(),
            y: vec![2., 5., 0., 4., 3.],
        };
        let transfer = ComplexCurve {
            x: vec![12.82, 13.],
            y: vec![Complex64::new(2., 0.5); 2],
        };
        let result = derive_time(&time, rate, &transfer, &DerivationOptions {
            input_factor: 1.3,
            ..Default::default()
        }).unwrap();
        let reference = [
            1.168763422689089, -0.38861359362716397, -1.408939832040916,
            -0.48215911067769013, 1.110949113656681,
        ];
        assert_eq!(result.x, time.x);
        assert!(result.y.iter().zip(reference).all(|(actual, expected)| (actual - expected).abs() < 1e-10));
    }
    #[test]
    fn subtract_reports_nonpositive_clipping_and_stitch_rejects_gaps(){
        let a=RealCurve{x:vec![1.0,10.0],y:vec![1.0;2]};
        let b=RealCurve{x:vec![1.0,10.0],y:vec![2.0;2]};
        let result=add_power(&a,&b,true).unwrap();
        assert!(result.nonpositive_clipped);
        assert_eq!(result.curve.y,vec![1e-300;2]);
        let gap=RealCurve{x:vec![20.0,30.0],y:vec![1.0;2]};
        assert!(stitch(&a,&gap,15.0,None).is_err());
    }
}
