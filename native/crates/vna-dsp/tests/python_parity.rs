use serde::Deserialize;
use std::collections::BTreeMap;
use vna_core::RawFrame;
use vna_dsp::{Complex64, Processor, Spectrum, Window};

#[derive(Deserialize)]
struct Case {
    name: String,
    size: usize,
    rate: f64,
    window: String,
    input: Vec<f64>,
    frequencies: Vec<f64>,
    rms_fft: Vec<[f64; 2]>,
    psd: Vec<f64>,
}
#[derive(Deserialize)]
struct Averaging {
    rate: f64,
    frames: Vec<Vec<Vec<f64>>>,
    psd: Vec<Vec<f64>>,
    cross: Vec<Vec<[f64; 2]>>,
    frf: Vec<Vec<[f64; 2]>>,
    coherence: Vec<Vec<f64>>,
}
#[derive(Deserialize)]
struct Golden {
    baseline: String,
    rtol: f64,
    atol: f64,
    cases: Vec<Case>,
    averaging: Averaging,
}

fn near(actual: f64, expected: f64, golden: &Golden, label: &str) {
    assert!(actual.is_finite() && expected.is_finite());
    assert!(
        (actual - expected).abs() <= golden.atol + golden.rtol * expected.abs(),
        "{label}: actual {actual:e}, expected {expected:e}"
    );
}
fn complex_near(actual: Complex64, expected: [f64; 2], golden: &Golden, label: &str) {
    near(actual.re, expected[0], golden, label);
    near(actual.im, expected[1], golden, label);
}
fn golden() -> Golden {
    serde_json::from_str(include_str!("../../../baseline/golden.json")).unwrap()
}

#[test]
fn rms_fft_frequency_axis_and_psd_match_python_3_2_41() {
    let golden = golden();
    assert_eq!(golden.baseline, "3.2.41");
    for case in &golden.cases {
        let window = if case.window == "hann" {
            Window::HannPeriodic
        } else {
            Window::Boxcar
        };
        let mut fft = Spectrum::new(case.size, case.rate, window).unwrap();
        let spectrum = fft.calculate(&case.input, false).unwrap();
        let psd = fft.calculate(&case.input, true).unwrap().psd;
        assert_eq!(spectrum.rms_fft.len(), case.rms_fft.len());
        for (bin, frequency) in fft.frequencies().iter().enumerate() {
            near(*frequency, case.frequencies[bin], &golden, &case.name);
            complex_near(
                spectrum.rms_fft[bin],
                case.rms_fft[bin],
                &golden,
                &case.name,
            );
            near(psd[bin], case.psd[bin], &golden, &case.name);
        }
    }
}

#[test]
fn averaged_cross_frf_and_coherence_match_scipy_including_phase() {
    let golden = golden();
    let averaging = &golden.averaging;
    let mut processor = None;
    let mut result = None;
    for (index, values) in averaging.frames.iter().enumerate() {
        let frame = RawFrame {
            actual_sample_rate: averaging.rate,
            sequence: index as u64,
            first_sample: index as u64 * values[0].len() as u64,
            channel_names: vec!["ai0".into(), "ai1".into()],
            volts: values.clone(),
            metadata: BTreeMap::new(),
        };
        if processor.is_none() {
            processor = Some(Processor::new(&frame, Window::HannPeriodic).unwrap());
        }
        result = Some(processor.as_mut().unwrap().process(&frame, true).unwrap());
    }
    let result = result.unwrap();
    assert_eq!(result.average_count, averaging.frames.len() as u64);
    for channel in 0..averaging.psd.len() {
        for bin in 0..averaging.psd[channel].len() {
            near(
                result.psd[channel][bin],
                averaging.psd[channel][bin],
                &golden,
                "averaged PSD",
            );
            complex_near(
                result.cross[channel][bin],
                averaging.cross[channel][bin],
                &golden,
                "cross",
            );
            complex_near(
                result.frf[channel][bin],
                averaging.frf[channel][bin],
                &golden,
                "FRF",
            );
            near(
                result.coherence[channel][bin],
                averaging.coherence[channel][bin],
                &golden,
                "coherence",
            );
        }
    }
}
