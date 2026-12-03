mod input;
mod identify;
mod fit;
mod fit_bounded;
pub mod shape;
pub mod candidates;

pub use input::{prepare,Input,Measurement,Settings};
pub use identify::{common_denominator_poles,identify,mac,Pole,Mode,Identification};
pub use fit::{lsfd,fit_selected,fit_local,remove_modes,LocalPreview};

pub const ALGORITHM:&str="complex-zoom-lscf-v2";
pub const MAX_MODAL_VALUES: usize = 16_000_000;
pub const MAX_MAPPED_RESPONSES: usize = 384;
pub(crate) fn cancelled(cancel:&std::sync::atomic::AtomicBool)->crate::Result<()> {
    if cancel.load(std::sync::atomic::Ordering::Relaxed) {
        Err(crate::Error::Invalid("已取消模态识别".into()))
    }else{Ok(())}
}
pub(crate) fn median(values:&[f64])->f64 {
    let mut sorted=values.to_vec();sorted.sort_by(f64::total_cmp);
    let n=sorted.len();if n==0{return 0.;}
    if n%2==0{(sorted[n/2-1]+sorted[n/2])*0.5}else{sorted[n/2]}
}

#[derive(serde::Serialize,serde::Deserialize)]
pub struct Request {
    pub measurements:Vec<Measurement>,
    pub driving_index:usize,
    #[serde(default)] pub settings:Settings,
    #[serde(default)] pub selected_poles:Option<Vec<Pole>>,
}
pub fn execute(request:&Request,cancel:&std::sync::atomic::AtomicBool,
    progress:&mut impl FnMut(usize,&str))->crate::Result<Identification> {
    cancelled(cancel)?;
    let input=prepare(&request.measurements,request.driving_index,&request.settings)?;
    match &request.selected_poles {
        Some(poles)=>fit_selected(&input,poles,cancel,progress),
        None=>identify(&input,cancel,progress),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_complex::Complex64;
    use std::{f64::consts::PI,sync::atomic::AtomicBool};
    fn measurements()->Vec<Measurement> {
        let f:Vec<_>=(0..600).map(|i|0.5+39.5*i as f64/599.).collect();
        let h:Vec<_>=f.iter().map(|f|{
            let w=2.*PI*f;let wn=2.*PI*10.;
            Complex64::new(-w*w/12.,0.)/Complex64::new(wn*wn-w*w,2.*0.02*wn*w)
        }).collect();
        [1.,0.5,-0.3].iter().enumerate().map(|(i,shape)|Measurement{
            label:format!("P{i}-X"),file_name:"synthetic".into(),force_key:"force".into(),response_key:format!("ai{i}"),
            point:format!("P{i}"),axis:0,coordinates:[i as f64,0.,0.],frequency_hz:f.clone(),
            values:h.iter().map(|v|Some(v*shape)).collect(),response_unit:"m/s^2".into(),force_unit:"N".into(),
            response_factor:1.,force_factor:1.,coherence:vec![],force_axis:Some(0),mass_warning:String::new(),
        }).collect()
    }
    #[test]
    fn exact_simo_identification_keeps_stability_mass_and_reconstruction_gates() {
        let data=prepare(&measurements(),0,&Settings{maximum_order:10,..Default::default()}).unwrap();
        let result=identify(&data,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert_eq!(result.modes.len(),1,"{:?}",result.diagnostics);
        let mode=&result.modes[0];
        assert!((mode.frequency_hz/10.-1.).abs()<0.002,"{mode:?}");
        assert!((mode.damping_ratio/0.02-1.).abs()<0.05,"{mode:?}");
        assert!((mode.mass_kg.unwrap_or(f64::INFINITY)/12.-1.).abs()<0.02,"{mode:?}");
        assert!(result.channel_errors.unwrap().iter().all(|v|*v<1e-6));
        assert!(result.poles.iter().any(|p|p.stable_count>=3));
    }
    #[test]
    #[ignore = "large memory and runtime; run explicitly for modal capacity qualification"]
    fn large_modal_inputs_keep_every_bin_through_lscf_and_lsfd() {
        let start = std::time::Instant::now();
        let count = 131_073;
        let channels = 64;
        let frequencies: Vec<_> = (0..count).map(|i| 1. + 39. * i as f64 / (count - 1) as f64).collect();
        let raw: Vec<_> = frequencies.iter().map(|f| {
            let w = 2. * PI * f;
            let wn = 2. * PI * 10.;
            Complex64::new(-w * w / 12., 0.) / Complex64::new(wn * wn - w * w, 0.04 * wn * w)
        }).collect();
        let example = measurements().remove(0);
        let measurements: Vec<_> = (0..channels).map(|i| Measurement {
            point: format!("P{i}"), frequency_hz: frequencies.clone(),
            values: raw.iter().map(|value| Some(value / (i + 1) as f64)).collect(), ..example.clone()
        }).collect();
        let data = prepare(&measurements, 0, &Settings { maximum_order: 6, ..Default::default() }).unwrap();
        drop(measurements);
        assert_eq!(data.frequency_hz, frequencies);
        assert_eq!(data.receptance.len() * data.measurements.len(), 8_388_672);
        eprintln!("Prepared all bins in {:?}", start.elapsed());
        let poles = common_denominator_poles(&data.frequency_hz, &data.receptance, 4).unwrap();
        let expected = Complex64::new(-0.02, (1. - 0.02_f64.powi(2)).sqrt()) * (2. * PI * 10.);
        assert!(poles.iter().any(|pole| (pole - expected).norm() < 1e-3), "{poles:?}");
        let fit = lsfd(&data.frequency_hz, &data.receptance, &[10.], &[0.02]).unwrap();
        assert_eq!(fit.reconstructed.len(), count);
        assert!((fit.coefficients[0][0].re - 1. / 12.).abs() < 1e-9);
        assert!(fit.reconstructed.iter().zip(&data.receptance).all(|(fitted, measured)|
            fitted.iter().zip(measured).all(|(a, b)| (a - b).norm() < 1e-9)));
        eprintln!("Checked LSCF poles and all LSFD responses in {:?}", start.elapsed());
    }
    #[test]
    fn removing_a_mode_refits_the_remaining_residues_without_promoting_stability() {
        let mut raw = measurements();
        for (index, channel) in raw.iter_mut().enumerate() {
            for (&f, value) in channel.frequency_hz.iter().zip(&mut channel.values) {
                let w = 2. * PI * f;
                let wn = 2. * PI * 23.;
                let residue = [0.07, -0.04, 0.02][index];
                *value = value.map(|first| first + Complex64::new(-w * w * residue, 0.)
                    / Complex64::new(wn * wn - w * w, 2. * 0.03 * wn * w));
            }
        }
        let data = prepare(&raw, 0, &Settings { maximum_order: 12, ..Default::default() }).unwrap();
        let make_pole = |frequency_hz, damping_ratio| Pole { frequency_hz, damping_ratio, order: 8,
            stable_count: 0, stable: false, frequency_change: None, damping_change: None,
            shape_mac: None, stability_reason: String::new(), vector: vec![Complex64::new(0., 0.); 3],
            relative_contribution: 0. };
        let cancel = AtomicBool::new(false);
        let mut result = fit_selected(&data, &[make_pole(10., 0.02), make_pole(23., 0.03)], &cancel, &mut |_, _| {}).unwrap();
        result.poles.push(Pole { stable: true, ..make_pole(10., 0.02) });
        let refitted = remove_modes(&data, &result, &[1], &cancel, &mut |_, _| {}).unwrap();
        assert_eq!(refitted.modes.len(), 1);
        assert!((refitted.modes[0].frequency_hz - 10.).abs() < 0.25);
        assert_eq!(refitted.modes[0].mass_kg, None);
        assert!(refitted.modes[0].status.contains("尚未连续稳定"));
        assert_eq!(refitted.automac.len(), 1);
        assert_ne!(refitted.reconstructed, result.reconstructed);
        assert_eq!(refitted.residual_coefficients.as_ref().unwrap().len(), 2);
        assert!(refitted.channel_errors.as_ref().unwrap()[0] > result.channel_errors.as_ref().unwrap()[0]);
        assert!(refitted.poles[0].stable);
        assert!(remove_modes(&data, &result, &[1, 1], &cancel, &mut |_, _| {}).is_err());
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(remove_modes(&data, &result, &[1], &cancel, &mut |_, _| {}).is_err());
    }

    #[test]
    fn drive_coherence_and_hann_warning_withhold_mass_and_keep_the_mode() {
        let mut raw = measurements();
        raw[0].coherence = vec![Some(0.55); raw[0].values.len()];
        raw[0].mass_warning = "Hanning 锤击窗幅值风险".into();
        let data = prepare(&raw, 0, &Settings { maximum_order: 10, ..Default::default() }).unwrap();
        let result = identify(&data, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        let mode = &result.modes[0];
        assert!((mode.frequency_hz - 10.).abs() < 0.02);
        assert!(mode.mass_kg.is_none());
        assert!(mode.status.contains("Hanning"));
        assert!(mode.status.contains("相干性低于 0.8"));
    }
    #[test]
    fn physical_input_units_g_phase_cancellation_and_missing_values_are_checked() {
        let raw=measurements();
        let mut gs=raw.clone();
        for m in &mut gs {m.response_unit="Gs".into();for v in m.values.iter_mut().flatten(){*v/=9.80665;}}
        let a=prepare(&raw,0,&Default::default()).unwrap();
        let b=prepare(&gs,0,&Default::default()).unwrap();
        for (x,y) in a.receptance.iter().flatten().zip(b.receptance.iter().flatten()){assert!((*x-*y).norm()<1e-12);}
        let mut invalid=raw.clone();invalid[0].force_unit="V".into();
        assert!(prepare(&invalid,0,&Default::default()).is_err());
        invalid=raw.clone();invalid[0].response_unit="V".into();
        assert!(prepare(&invalid,0,&Default::default()).is_err());
        invalid=raw.clone();invalid[0].values[20]=None;
        assert!(prepare(&invalid,0,&Default::default()).is_err());
        invalid=raw.clone();invalid[0].force_axis=Some(1);
        assert!(prepare(&invalid,0,&Default::default()).is_err());
        assert!(identify(&a,&AtomicBool::new(true),&mut|_,_|{}).is_err());
        assert!((mac(&[Complex64::new(1.,0.),Complex64::new(0.,2.)],
            &[Complex64::new(2.,0.),Complex64::new(0.,4.)])-1.).abs()<1e-12);
    }
    #[test]
    fn local_preview_has_residue_scale_no_mass_and_rejects_unfitted_channels() {
        let raw=measurements();
        let data=prepare(&raw,0,&Settings{maximum_order:10,..Default::default()}).unwrap();
        let result=fit_local(&data,10.,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert!(result.preview_only&&result.mass_kg.is_none());
        assert!(result.accepted.iter().all(|v|*v));
        assert!((result.coefficients[0].unwrap().re-1./12.).abs()<1e-8);
        assert!((result.coefficients[1].unwrap().re-0.5/12.).abs()<1e-8);
        let mut bad=raw;let mut seed=35u32;
        for value in &mut bad[2].values {
            let mut noise=||{seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);seed as f64/u32::MAX as f64-0.5};
            *value=Some(Complex64::new(noise(),noise()));
        }
        let data=prepare(&bad,0,&Settings{maximum_order:10,..Default::default()}).unwrap();
        let result=fit_local(&data,10.,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
        assert!(!result.accepted[2]);assert!(result.coefficients[2].is_none());assert!(!result.warnings.is_empty());
        let lines = [
            [data.measurements[0].point.clone(), data.measurements[1].point.clone()],
            [data.measurements[1].point.clone(), data.measurements[2].point.clone()],
        ];
        let shape = shape::Shape::from_local(&data, &result, &lines).unwrap();
        assert_eq!(shape.points.len(), 2);
        assert_eq!(shape.lines, [[0, 1]]);
    }
}
