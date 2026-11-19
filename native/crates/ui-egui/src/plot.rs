use crate::theme::{self, Palette};
use egui::Color32;
use egui_plot::{Corner, Legend, Line, LineStyle, Plot, PlotBounds, PlotPoint, PlotPoints, Points, VLine};
use std::collections::BTreeMap;
use vna_core::{
    traces::{self, PowerDisplay, TraceKind, ValueMode, XAxisUnit},
    vc,
    workspace::{CurveData, WorkspaceCurve},
};
use vna_ui::runtime::{PlotSlot, Snapshot};

pub const ALL_TRACES: &[(TraceKind, &str)] = &[
    (TraceKind::Time, "时域波形"),
    (TraceKind::Psd, "功率谱密度 (PSD)"),
    (TraceKind::Autospectrum, "自谱"),
    (TraceKind::Fft, "FFT 频谱"),
    (TraceKind::Frf, "频响函数 (FRF)"),
    (TraceKind::CrossSpectrum, "互谱"),
    (TraceKind::Coherence, "相干性"),
    (TraceKind::AutoCorrelation, "自相关"),
    (TraceKind::CrossCorrelation, "互相关"),
    (TraceKind::ImpulseResponse, "冲激响应"),
    (TraceKind::Cumulative, "累积谱 (3σ)"),
    (TraceKind::ThirdOctave, "1/3 倍频程速度"),
    (TraceKind::DynamicStiffness, "动刚度"),
    (TraceKind::Xy, "XY 李萨如"),
];

pub const VALUE_MODES: &[(ValueMode, &str)] = &[
    (ValueMode::Linear, "线性 / 幅值"),
    (ValueMode::Db, "dB"),
    (ValueMode::Power, "功率"),
    (ValueMode::Real, "实部"),
    (ValueMode::Imag, "虚部"),
    (ValueMode::Phase, "相位 (°)"),
    (ValueMode::PhaseU, "解卷相位 (°)"),
    (ValueMode::Nyquist, "Nyquist"),
];

pub const INTEGRATION_LABELS: &[&str] = &["原始", "1次积分", "2次积分", "1次微分", "2次微分"];

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StrokeKind {
    Solid,
    Dashed,
    Dotted,
}

#[derive(Clone)]
pub struct CurveStyleOverride {
    pub alias: String,
    pub hidden: bool,
    pub color: Option<Color32>,
    pub width: f32,
    pub stroke: StrokeKind,
}

impl Default for CurveStyleOverride {
    fn default() -> Self {
        Self {
            alias: String::new(),
            hidden: false,
            color: None,
            width: 1.8,
            stroke: StrokeKind::Solid,
        }
    }
}

#[derive(Clone)]
pub struct OverlaySeries {
    pub label: String,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MarkerPickMode {
    None,
    PickA,
    PickB,
}

#[derive(Clone)]
pub struct PlotPanelState {
    pub id: &'static str,
    pub title: &'static str,
    pub trace: TraceKind,
    pub value_mode: ValueMode,
    pub x_unit: XAxisUnit,
    pub integration_index: usize,
    pub log_x: bool,
    pub log_y: bool,
    pub xy_channel: usize,
    pub show_vc: [bool; 6],
    pub overlays: Vec<OverlaySeries>,
    pub show_overlays: bool,
    pub reset_view_once: bool,
    // A/B markers stored in displayed linear/physical coordinates (not log10)
    pub marker_a: Option<[f64; 2]>,
    pub marker_b: Option<[f64; 2]>,
    pub marker_pick: MarkerPickMode,
    // Manual axis bounds
    pub manual_x: bool,
    pub manual_x_min: f64,
    pub manual_x_max: f64,
    pub manual_y: bool,
    pub manual_y_min: f64,
    pub manual_y_max: f64,
    pub apply_bounds_once: bool,
    // Per-curve visual customization
    pub styles: BTreeMap<String, CurveStyleOverride>,
}

impl PlotPanelState {
    pub fn new(id: &'static str, title: &'static str, trace: TraceKind) -> Self {
        let log_y = matches!(trace, TraceKind::Psd | TraceKind::ThirdOctave | TraceKind::DynamicStiffness);
        let value_mode = match trace {
            TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse => ValueMode::Real,
            TraceKind::Psd | TraceKind::Autospectrum => ValueMode::Power,
            _ => ValueMode::Linear,
        };
        Self {
            id,
            title,
            trace,
            value_mode,
            x_unit: XAxisUnit::Native,
            integration_index: 1,
            log_x: false,
            log_y,
            xy_channel: 0,
            show_vc: [false; 6],
            overlays: Vec::new(),
            show_overlays: true,
            reset_view_once: false,
            marker_a: None,
            marker_b: None,
            marker_pick: MarkerPickMode::None,
            manual_x: false,
            manual_x_min: 0.0,
            manual_x_max: 1000.0,
            manual_y: false,
            manual_y_min: -10.0,
            manual_y_max: 10.0,
            apply_bounds_once: false,
            styles: BTreeMap::new(),
        }
    }
}

pub struct DisplaySeries {
    pub key: String,
    pub label: String,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    pub color: Color32,
    pub stroke: StrokeKind,
    pub width: f32,
    pub is_reference: bool,
}

pub fn format_eng(v: f64) -> String {
    if !v.is_finite() {
        return "NaN".into();
    }
    let a = v.abs();
    if a == 0.0 {
        "0".into()
    } else if !(1e-3..1e5).contains(&a) {
        format!("{v:.3e}")
    } else if a >= 100.0 {
        format!("{v:.2}")
    } else if a >= 1.0 {
        format!("{v:.3}")
    } else {
        format!("{v:.4}")
    }
}

/// Min-max peak-preserving decimation so 1M+ sample curves render at 60fps without losing spikes.
pub fn decimate_preserve_peaks(x: &[f64], y: &[f64], log_x: bool, log_y: bool, max_points: usize) -> Vec<[f64; 2]> {
    let n = x.len().min(y.len());
    let mut valid: Vec<[f64; 2]> = Vec::with_capacity(n.min(max_points + 8));
    let transform = |xv: f64, yv: f64| -> Option<[f64; 2]> {
        if !xv.is_finite() || !yv.is_finite() {
            return None;
        }
        let tx = if log_x {
            if xv > 0.0 { xv.log10() } else { return None }
        } else {
            xv
        };
        let ty = if log_y {
            if yv > 0.0 { yv.log10() } else { return None }
        } else {
            yv
        };
        Some([tx, ty])
    };

    if n <= max_points {
        for i in 0..n {
            if let Some(pt) = transform(x[i], y[i]) {
                valid.push(pt);
            }
        }
        return valid;
    }

    let buckets = (max_points / 2).max(64);
    let step = n as f64 / buckets as f64;
    for b in 0..buckets {
        let start = (b as f64 * step) as usize;
        let end = (((b + 1) as f64 * step) as usize).min(n);
        if start >= end {
            continue;
        }
        let mut min_pt: Option<(usize, [f64; 2])> = None;
        let mut max_pt: Option<(usize, [f64; 2])> = None;
        for i in start..end {
            if let Some(pt) = transform(x[i], y[i]) {
                if min_pt.map_or(true, |(_, m)| pt[1] < m[1]) {
                    min_pt = Some((i, pt));
                }
                if max_pt.map_or(true, |(_, m)| pt[1] > m[1]) {
                    max_pt = Some((i, pt));
                }
            }
        }
        match (min_pt, max_pt) {
            (Some((i1, p1)), Some((i2, p2))) if i1 != i2 => {
                if i1 < i2 {
                    valid.push(p1);
                    valid.push(p2);
                } else {
                    valid.push(p2);
                    valid.push(p1);
                }
            }
            (Some((_, p1)), _) => valid.push(p1),
            _ => {}
        }
    }
    valid
}

fn workspace_curve_series(curve: &WorkspaceCurve, panel: &PlotPanelState, color: Color32) -> DisplaySeries {
    let display = PowerDisplay {
        mode: panel.value_mode,
        integration_index: panel.integration_index,
        ..Default::default()
    };
    let choices = XAxisUnit::choices(curve.trace);
    let x_unit = panel.x_unit.effective(choices);
    let key = format!("ws#{}", curve.id);
    match &curve.data {
        CurveData::Real { x, y } => {
            let xs: Vec<f64> = x.iter().map(|&v| x_unit.display(v)).collect();
            let ys: Vec<f64> = y.iter().map(|v| v.unwrap_or(f64::NAN)).collect();
            let ys = if panel.value_mode == ValueMode::Db {
                ys.iter()
                    .map(|&v| {
                        if v.is_finite() {
                            let scale = if matches!(curve.trace, TraceKind::Psd | TraceKind::Autospectrum) {
                                10.0
                            } else {
                                20.0
                            };
                            scale * v.abs().max(1e-30).log10()
                        } else {
                            f64::NAN
                        }
                    })
                    .collect()
            } else {
                ys
            };
            DisplaySeries {
                key,
                label: if curve.unit.is_empty() {
                    curve.name.clone()
                } else {
                    format!("{} [{}]", curve.name, curve.unit)
                },
                x: xs,
                y: ys,
                color,
                stroke: StrokeKind::Solid,
                width: 1.8,
                is_reference: false,
            }
        }
        CurveData::Complex { x, y } => {
            let complex: Vec<num_complex::Complex64> = y
                .iter()
                .map(|v| v.unwrap_or(num_complex::Complex64::new(f64::NAN, f64::NAN)))
                .collect();
            if traces::is_nyquist(curve.trace, panel.value_mode) {
                DisplaySeries {
                    key,
                    label: format!("{} (Nyquist)", curve.name),
                    x: complex.iter().map(|c| c.re).collect(),
                    y: complex.iter().map(|c| c.im).collect(),
                    color,
                    stroke: StrokeKind::Solid,
                    width: 1.8,
                    is_reference: false,
                }
            } else {
                let ys = traces::spectral_values(curve.trace, x, &complex, &display);
                let xs: Vec<f64> = x.iter().map(|&v| x_unit.display(v)).collect();
                DisplaySeries {
                    key,
                    label: if curve.unit.is_empty() {
                        curve.name.clone()
                    } else {
                        format!("{} [{}]", curve.name, curve.unit)
                    },
                    x: xs,
                    y: ys,
                    color,
                    stroke: StrokeKind::Solid,
                    width: 1.8,
                    is_reference: false,
                }
            }
        }
    }
}

pub fn collect_series(
    snapshot: &Snapshot,
    panel: &PlotPanelState,
    slot: PlotSlot,
    visible_channels: &[bool],
    dark: bool,
) -> (Vec<DisplaySeries>, String, String, Vec<String>) {
    let mut series = Vec::new();
    let mut available_channels = Vec::new();
    let choices = XAxisUnit::choices(panel.trace);
    let x_unit = panel.x_unit.effective(choices);
    let mut x_label = if traces::is_nyquist(panel.trace, panel.value_mode) {
        "实部 (Real)".to_string()
    } else if panel.trace == TraceKind::Xy {
        "X 通道".to_string()
    } else if let Some(sym) = x_unit.symbol() {
        sym.to_string()
    } else if matches!(
        panel.trace,
        TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse
    ) {
        "时间 (s)".to_string()
    } else {
        "频率 (Hz)".to_string()
    };
    let mut y_label = if traces::is_nyquist(panel.trace, panel.value_mode) {
        "虚部 (Imag)".to_string()
    } else if panel.value_mode == ValueMode::Db {
        "幅值 (dB)".to_string()
    } else if matches!(panel.value_mode, ValueMode::Phase | ValueMode::PhaseU) {
        "相位 (°)".to_string()
    } else {
        match panel.trace {
            TraceKind::Coherence => "相干性".into(),
            TraceKind::ThirdOctave => "速度 (um/s)".into(),
            TraceKind::DynamicStiffness => "动刚度 (N/m)".into(),
            _ => "幅值".into(),
        }
    };

    // 1) Workspace plotted curves take priority if assigned to this slot
    let ws_ids = match slot {
        PlotSlot::Upper => &snapshot.workspace_upper,
        PlotSlot::Lower => &snapshot.workspace_lower,
    };
    if !ws_ids.is_empty() {
        for (idx, id) in ws_ids.iter().enumerate() {
            if let Some(curve) = snapshot.workspace.curves.iter().find(|c| c.id == *id) {
                series.push(workspace_curve_series(curve, panel, theme::trace_color(idx, dark)));
            }
        }
        return (series, x_label, y_label, available_channels);
    }

    // 2) Log plot if assigned to this slot
    let log_plot = match slot {
        PlotSlot::Upper => &snapshot.log_upper,
        PlotSlot::Lower => &snapshot.log_lower,
    };
    if let Some(log) = log_plot {
        for (idx, curve) in log.curves.iter().enumerate() {
            series.push(workspace_curve_series(curve, panel, theme::trace_color(idx, dark)));
        }
        return (series, "样本 / 时间".into(), y_label, available_channels);
    }

    let display = PowerDisplay {
        mode: panel.value_mode,
        integration_index: panel.integration_index,
        ..Default::default()
    };

    // 3) Offline analysis result (VIanalysis)
    if let Some(analysis) = &snapshot.analysis {
        available_channels = analysis.channels.iter().map(|c| c.name.clone()).collect();
        if panel.trace == TraceKind::Xy {
            let x_ch = panel.xy_channel.min(analysis.channels.len().saturating_sub(1));
            if let Some(base) = analysis.channels.get(x_ch) {
                x_label = format!("{} [{}]", base.name, base.unit);
                for (i, ch) in analysis.channels.iter().enumerate() {
                    if i == x_ch || !visible_channels.get(i).copied().unwrap_or(true) {
                        continue;
                    }
                    let curve = traces::paired_time_curve(&base.time, &ch.time, 1.0, 1.0, ValueMode::Real, ValueMode::Real);
                    series.push(DisplaySeries {
                        key: format!("xy_{i}"),
                        label: format!("{} vs {}", ch.name, base.name),
                        x: curve.x,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        stroke: StrokeKind::Solid,
                        width: 1.7,
                        is_reference: false,
                    });
                }
            }
        } else {
            for (i, ch) in analysis.channels.iter().enumerate() {
                if !visible_channels.get(i).copied().unwrap_or(true) {
                    continue;
                }
                if i == 0 && !ch.unit.is_empty() && y_label == "幅值" {
                    y_label = match panel.trace {
                        TraceKind::Psd => format!("({unit})²/Hz", unit = ch.unit),
                        TraceKind::Autospectrum => format!("({unit})²", unit = ch.unit),
                        _ => ch.unit.clone(),
                    };
                }
                if traces::is_nyquist(panel.trace, panel.value_mode) {
                    let complex = match panel.trace {
                        TraceKind::Frf => &ch.frf,
                        TraceKind::CrossSpectrum => &ch.cross_psd,
                        _ => &ch.fft,
                    };
                    series.push(DisplaySeries {
                        key: format!("ch_{i}"),
                        label: format!("{} (Nyquist)", ch.name),
                        x: complex.iter().map(|c| c.re).collect(),
                        y: complex.iter().map(|c| c.im).collect(),
                        color: theme::trace_color(i, dark),
                        stroke: StrokeKind::Solid,
                        width: 1.7,
                        is_reference: false,
                    });
                } else if let Ok(curve) = analysis.curve(i, panel.trace, &display) {
                    let xs: Vec<f64> = curve.x.iter().map(|&v| x_unit.display(v)).collect();
                    series.push(DisplaySeries {
                        key: format!("ch_{i}"),
                        label: if ch.unit.is_empty() {
                            ch.name.clone()
                        } else {
                            format!("{} [{}]", ch.name, ch.unit)
                        },
                        x: xs,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        stroke: StrokeKind::Solid,
                        width: 1.7,
                        is_reference: false,
                    });
                }
            }
        }
    } else if let Some(meas) = &snapshot.measurement {
        // 4) Live acquisition / measurement (PythonVNATest)
        available_channels = meas.channel_names.clone();
        let fs = meas.sample_rate.max(1.0);
        let n_time = snapshot.time.first().map_or(0, Vec::len);
        let time_axis: Vec<f64> = (0..n_time).map(|k| x_unit.display(k as f64 / fs)).collect();
        let freq_axis: Vec<f64> = meas.frequencies.iter().map(|&f| x_unit.display(f)).collect();

        if panel.trace == TraceKind::Xy && !snapshot.time.is_empty() {
            let x_ch = panel.xy_channel.min(snapshot.time.len() - 1);
            let x_name = snapshot.channels.get(x_ch).cloned().unwrap_or_else(|| format!("ch{x_ch}"));
            x_label = x_name.clone();
            for (i, ys) in snapshot.time.iter().enumerate() {
                if i == x_ch || !visible_channels.get(i).copied().unwrap_or(true) {
                    continue;
                }
                let name = snapshot.channels.get(i).cloned().unwrap_or_else(|| format!("ch{i}"));
                let curve = traces::paired_time_curve(&snapshot.time[x_ch], ys, 1.0, 1.0, ValueMode::Real, ValueMode::Real);
                series.push(DisplaySeries {
                    key: format!("xy_{i}"),
                    label: format!("{name} vs {x_name}"),
                    x: curve.x,
                    y: curve.y,
                    color: theme::trace_color(i, dark),
                    stroke: StrokeKind::Solid,
                    width: 1.7,
                    is_reference: false,
                });
            }
        } else {
            for (i, name) in meas.channel_names.iter().enumerate() {
                if !visible_channels.get(i).copied().unwrap_or(true) {
                    continue;
                }
                let ch_cfg = snapshot.session.ai_channels.get(i);
                let eu = ch_cfg.map_or(1.0, |c| c.eu_per_volt());
                let unit = ch_cfg.map_or("V", |c| c.engineering_unit.as_str());
                let label_name = ch_cfg.map_or(name.as_str(), |c| c.display_name());
                let color = theme::trace_color(i, dark);
                let key = format!("live_{i}");
                match panel.trace {
                    TraceKind::Time => {
                        if let Some(samples) = snapshot.time.get(i) {
                            let ys: Vec<f64> = samples.iter().map(|&v| v * eu).collect();
                            series.push(DisplaySeries {
                                key,
                                label: format!("{label_name} [{unit}]"),
                                x: time_axis.clone(),
                                y: ys,
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                    TraceKind::Psd | TraceKind::Autospectrum => {
                        if let Some(psd) = meas.psd.get(i) {
                            let scale = eu * eu;
                            let ys: Vec<f64> = psd
                                .iter()
                                .map(|&v| {
                                    let val = v * scale;
                                    if panel.value_mode == ValueMode::Db {
                                        10.0 * val.max(1e-30).log10()
                                    } else {
                                        val
                                    }
                                })
                                .collect();
                            series.push(DisplaySeries {
                                key,
                                label: format!("{label_name} [{unit}]"),
                                x: freq_axis.clone(),
                                y: ys,
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                    TraceKind::Fft => {
                        if let Some(fft) = meas.fft.get(i) {
                            let scaled: Vec<_> = fft.iter().map(|&c| c * eu).collect();
                            let ys = traces::spectral_values(TraceKind::Fft, &meas.frequencies, &scaled, &display);
                            series.push(DisplaySeries {
                                key,
                                label: format!("{label_name} [{unit}]"),
                                x: freq_axis.clone(),
                                y: ys,
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                    TraceKind::Frf => {
                        if let Some(frf) = meas.frf.get(i) {
                            if traces::is_nyquist(TraceKind::Frf, panel.value_mode) {
                                series.push(DisplaySeries {
                                    key,
                                    label: format!("{label_name} (Nyquist)"),
                                    x: frf.iter().map(|c| c.re).collect(),
                                    y: frf.iter().map(|c| c.im).collect(),
                                    color,
                                    stroke: StrokeKind::Solid,
                                    width: 1.7,
                                    is_reference: false,
                                });
                            } else {
                                let ys = traces::spectral_values(TraceKind::Frf, &meas.frequencies, frf, &display);
                                series.push(DisplaySeries {
                                    key,
                                    label: format!("{label_name} FRF"),
                                    x: freq_axis.clone(),
                                    y: ys,
                                    color,
                                    stroke: StrokeKind::Solid,
                                    width: 1.7,
                                    is_reference: false,
                                });
                            }
                        }
                    }
                    TraceKind::Coherence => {
                        if let Some(coh) = meas.coherence.get(i) {
                            series.push(DisplaySeries {
                                key,
                                label: format!("{label_name} 相干"),
                                x: freq_axis.clone(),
                                y: coh.clone(),
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                    TraceKind::CrossSpectrum => {
                        if let Some(csd) = meas.cross_spectrum.get(i) {
                            let ys = traces::spectral_values(TraceKind::CrossSpectrum, &meas.frequencies, csd, &display);
                            series.push(DisplaySeries {
                                key,
                                label: format!("{label_name} 互谱"),
                                x: freq_axis.clone(),
                                y: ys,
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                    TraceKind::Cumulative => {
                        if let Some(psd) = meas.psd.get(i) {
                            let scaled: Vec<f64> = psd.iter().map(|&v| v * eu * eu).collect();
                            let c = vna_core::ground::cumulative(&meas.frequencies, &scaled);
                            series.push(DisplaySeries {
                                key,
                                label: format!("{label_name} 3σ"),
                                x: c.x.iter().map(|&f| x_unit.display(f)).collect(),
                                y: c.y,
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                    TraceKind::ThirdOctave => {
                        if let Some(psd) = meas.psd.get(i) {
                            let scaled: Vec<f64> = psd.iter().map(|&v| v * eu * eu).collect();
                            let rbw = meas.frequencies.windows(2).next().map_or(1.0, |w| (w[1] - w[0]).abs().max(1e-9));
                            let c = vna_core::ground::third_octave_velocity(&meas.frequencies, &scaled, rbw);
                            series.push(DisplaySeries {
                                key,
                                label: format!("{label_name} 1/3 Oct"),
                                x: c.x.iter().map(|&f| x_unit.display(f)).collect(),
                                y: c.y,
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                    _ => {
                        if let Some(psd) = meas.psd.get(i) {
                            series.push(DisplaySeries {
                                key,
                                label: label_name.to_string(),
                                x: freq_axis.clone(),
                                y: psd.clone(),
                                color,
                                stroke: StrokeKind::Solid,
                                width: 1.7,
                                is_reference: false,
                            });
                        }
                    }
                }
            }
        }
    }

    // 5) VC A-F Reference lines on ThirdOctave plots
    if panel.trace == TraceKind::ThirdOctave {
        for (idx, level) in vc::LEVELS.iter().enumerate() {
            if panel.show_vc[idx] {
                let curve = level.velocity();
                series.push(DisplaySeries {
                    key: format!("vc_{idx}"),
                    label: level.name().to_string(),
                    x: curve.x.iter().map(|&f| x_unit.display(f)).collect(),
                    y: curve.y,
                    color: theme::vc_color(idx),
                    stroke: StrokeKind::Dashed,
                    width: 1.5,
                    is_reference: true,
                });
            }
        }
    }

    // 6) Captured overlays
    if panel.show_overlays {
        for (idx, ov) in panel.overlays.iter().enumerate() {
            let base = theme::trace_color(idx, dark);
            let faded = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), 160);
            series.push(DisplaySeries {
                key: format!("ov_{idx}"),
                label: format!("[叠加] {}", ov.label),
                x: ov.x.clone(),
                y: ov.y.clone(),
                color: faded,
                stroke: StrokeKind::Dashed,
                width: 1.35,
                is_reference: true,
            });
        }
    }

    (series, x_label, y_label, available_channels)
}

fn export_series_csv(series: &[DisplaySeries], styles: &BTreeMap<String, CurveStyleOverride>, x_label: &str) -> Result<Option<std::path::PathBuf>, String> {
    let visible: Vec<&DisplaySeries> = series
        .iter()
        .filter(|s| !styles.get(&s.key).map_or(false, |st| st.hidden))
        .collect();
    if visible.is_empty() {
        return Err("当前图窗没有可导出的可见曲线".into());
    }
    let Some(path) = crate::dialogs::save_file("导出当前图窗曲线 CSV", "plot_curves.csv", "csv", crate::dialogs::CSV_FILTERS) else {
        return Ok(None);
    };
    let mut writer = csv::Writer::from_path(&path).map_err(|e| e.to_string())?;
    let mut header = Vec::new();
    for s in &visible {
        let name = styles
            .get(&s.key)
            .filter(|st| !st.alias.trim().is_empty())
            .map_or(s.label.as_str(), |st| st.alias.trim());
        header.push(format!("{name}_x ({x_label})"));
        header.push(format!("{name}_y"));
    }
    writer.write_record(&header).map_err(|e| e.to_string())?;
    let max_len = visible.iter().map(|s| s.x.len().min(s.y.len())).max().unwrap_or(0);
    for row in 0..max_len {
        let mut rec = Vec::with_capacity(visible.len() * 2);
        for s in &visible {
            if row < s.x.len().min(s.y.len()) {
                rec.push(format!("{}", s.x[row]));
                rec.push(format!("{}", s.y[row]));
            } else {
                rec.push(String::new());
                rec.push(String::new());
            }
        }
        writer.write_record(&rec).map_err(|e| e.to_string())?;
    }
    writer.flush().map_err(|e| e.to_string())?;
    Ok(Some(path))
}

fn nearest_point_on_series(series: &[DisplaySeries], styles: &BTreeMap<String, CurveStyleOverride>, x_target: f64, y_target: f64) -> [f64; 2] {
    let mut best: Option<(f64, [f64; 2])> = None;
    for s in series {
        if styles.get(&s.key).map_or(false, |st| st.hidden) || s.x.is_empty() {
            continue;
        }
        let n = s.x.len().min(s.y.len());
        // Sample-order scan for nearest X (or 2D for non-monotonic XY)
        let monotonic = n >= 2 && s.x[1] > s.x[0] && s.x[n - 1] > s.x[0];
        if monotonic {
            let idx = s.x.partition_point(|&v| v < x_target);
            for cand in [idx.saturating_sub(1), idx.min(n - 1)] {
                let xv = s.x[cand];
                let yv = s.y[cand];
                if xv.is_finite() && yv.is_finite() {
                    let dist = (xv - x_target).hypot(yv - y_target);
                    if best.map_or(true, |(d, _)| dist < d) {
                        best = Some((dist, [xv, yv]));
                    }
                }
            }
        } else {
            let stride = (n / 2000).max(1);
            for i in (0..n).step_by(stride) {
                let xv = s.x[i];
                let yv = s.y[i];
                if xv.is_finite() && yv.is_finite() {
                    let dist = (xv - x_target).hypot(yv - y_target);
                    if best.map_or(true, |(d, _)| dist < d) {
                        best = Some((dist, [xv, yv]));
                    }
                }
            }
        }
    }
    best.map_or([x_target, y_target], |(_, pt)| pt)
}

pub fn render_plot_panel(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    height: f32,
    link_x_group: Option<egui::Id>,
    status_toast: &mut Option<String>,
) {
    let (series, x_label, y_label, available_channels) = collect_series(snapshot, panel, slot, visible_channels, p.dark);

    let frame = theme::card_frame(p);
    let plot_bottom = ui.next_widget_position().y + height - frame.inner_margin.bottom - frame.stroke.width;
    frame.show(ui, |ui| {
        let plot_width = ui.available_width().max(64.0);
        // Primary toolbar
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(panel.title).strong().color(p.accent));
            ui.separator();

            let trace_name = ALL_TRACES
                .iter()
                .find(|(k, _)| *k == panel.trace)
                .map_or("时域波形", |(_, l)| *l);
            egui::ComboBox::from_id_source((panel.id, "trace"))
                .selected_text(trace_name)
                .width(124.0)
                .show_ui(ui, |ui| {
                    for &(kind, label) in ALL_TRACES {
                        if ui.selectable_value(&mut panel.trace, kind, label).changed() {
                            panel.log_y = matches!(kind, TraceKind::Psd | TraceKind::ThirdOctave | TraceKind::DynamicStiffness);
                            panel.value_mode = match kind {
                                TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse => ValueMode::Real,
                                TraceKind::Psd | TraceKind::Autospectrum => ValueMode::Power,
                                _ => ValueMode::Linear,
                            };
                            panel.marker_a = None;
                            panel.marker_b = None;
                            panel.reset_view_once = true;
                        }
                    }
                });

            let mode_name = VALUE_MODES
                .iter()
                .find(|(m, _)| *m == panel.value_mode)
                .map_or("线性", |(_, l)| *l);
            egui::ComboBox::from_id_source((panel.id, "mode"))
                .selected_text(mode_name)
                .width(84.0)
                .show_ui(ui, |ui| {
                    for &(m, label) in VALUE_MODES {
                        if ui.selectable_value(&mut panel.value_mode, m, label).changed() {
                            panel.reset_view_once = true;
                        }
                    }
                });

            let choices = XAxisUnit::choices(panel.trace);
            if !choices.is_empty() {
                let effective = panel.x_unit.effective(choices);
                let cur_label = choices.iter().find(|(u, _)| *u == effective).map_or("s", |(_, l)| *l);
                egui::ComboBox::from_id_source((panel.id, "xunit"))
                    .selected_text(cur_label)
                    .width(52.0)
                    .show_ui(ui, |ui| {
                        for &(u, label) in choices {
                            if ui.selectable_value(&mut panel.x_unit, u, label).changed() {
                                panel.reset_view_once = true;
                            }
                        }
                    });
            }

        });

        ui.horizontal_wrapped(|ui| {
            if panel.trace == TraceKind::Xy && !available_channels.is_empty() {
                let x_idx = panel.xy_channel.min(available_channels.len() - 1);
                let name = &available_channels[x_idx];
                let label: String = name.chars().take(12).collect();
                let label = if label.len() < name.len() { format!("{label}…") } else { label };
                let combo = egui::ComboBox::from_id_source((panel.id, "xy_ch"))
                    .selected_text(format!("X: {label}"))
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        for (idx, name) in available_channels.iter().enumerate() {
                            ui.selectable_value(&mut panel.xy_channel, idx, name);
                        }
                    });
                combo.response.on_hover_text(name);
            }
            if matches!(panel.trace, TraceKind::Fft | TraceKind::Frf | TraceKind::CrossSpectrum) {
                let cur = INTEGRATION_LABELS
                    .get(panel.integration_index.saturating_sub(1))
                    .copied()
                    .unwrap_or("原始");
                egui::ComboBox::from_id_source((panel.id, "integ"))
                    .selected_text(cur)
                    .width(70.0)
                    .show_ui(ui, |ui| {
                        for (idx, &label) in INTEGRATION_LABELS.iter().enumerate() {
                            ui.selectable_value(&mut panel.integration_index, idx + 1, label);
                        }
                    });
            }

            if ui.selectable_label(panel.log_x, "LogX").clicked() {
                panel.log_x = !panel.log_x;
                panel.reset_view_once = true;
            }
            if ui.selectable_label(panel.log_y, "LogY").clicked() {
                panel.log_y = !panel.log_y;
                panel.reset_view_once = true;
            }

            // A/B marker buttons
            ui.separator();
            let pick_a = panel.marker_pick == MarkerPickMode::PickA;
            if ui.selectable_label(pick_a, "标 A").on_hover_text("激活后单击图窗放置 A 标记").clicked() {
                panel.marker_pick = if pick_a { MarkerPickMode::None } else { MarkerPickMode::PickA };
            }
            let pick_b = panel.marker_pick == MarkerPickMode::PickB;
            if ui.selectable_label(pick_b, "标 B").on_hover_text("激活后单击图窗放置 B 标记").clicked() {
                panel.marker_pick = if pick_b { MarkerPickMode::None } else { MarkerPickMode::PickB };
            }
            if panel.marker_a.is_some() || panel.marker_b.is_some() {
                if ui.small_button("清标记").clicked() {
                    panel.marker_a = None;
                    panel.marker_b = None;
                    panel.marker_pick = MarkerPickMode::None;
                }
            }

            if panel.trace == TraceKind::ThirdOctave {
                ui.menu_button("VC 参考", |ui| {
                    for (idx, level) in vc::LEVELS.iter().enumerate() {
                        ui.checkbox(&mut panel.show_vc[idx], level.name());
                    }
                });
            }

            // Axis range menu
            ui.menu_button("范围", |ui| {
                ui.checkbox(&mut panel.manual_x, "手动横轴范围");
                ui.horizontal(|ui| {
                    ui.add_enabled(panel.manual_x, egui::DragValue::new(&mut panel.manual_x_min).prefix("X起 "));
                    ui.add_enabled(panel.manual_x, egui::DragValue::new(&mut panel.manual_x_max).prefix("X止 "));
                });
                ui.checkbox(&mut panel.manual_y, "手动纵轴范围");
                ui.horizontal(|ui| {
                    ui.add_enabled(panel.manual_y, egui::DragValue::new(&mut panel.manual_y_min).prefix("Y起 "));
                    ui.add_enabled(panel.manual_y, egui::DragValue::new(&mut panel.manual_y_max).prefix("Y止 "));
                });
                ui.horizontal(|ui| {
                    if ui.button("应用范围").clicked() {
                        panel.apply_bounds_once = true;
                        ui.close_menu();
                    }
                    if ui.button("恢复自动").clicked() {
                        panel.manual_x = false;
                        panel.manual_y = false;
                        panel.reset_view_once = true;
                        ui.close_menu();
                    }
                });
            });

            // Per-curve style manager
            if !series.is_empty() {
                ui.menu_button("曲线样式", |ui| {
                    ui.set_min_width(340.0);
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for s in &series {
                            let entry = panel.styles.entry(s.key.clone()).or_insert_with(|| CurveStyleOverride {
                                alias: String::new(),
                                hidden: false,
                                color: Some(s.color),
                                width: s.width,
                                stroke: s.stroke,
                            });
                            ui.horizontal(|ui| {
                                let mut visible = !entry.hidden;
                                if ui.checkbox(&mut visible, "").changed() {
                                    entry.hidden = !visible;
                                }
                                let mut c = entry.color.unwrap_or(s.color);
                                if ui.color_edit_button_srgba(&mut c).changed() {
                                    entry.color = Some(c);
                                }
                                ui.add(
                                    egui::TextEdit::singleline(&mut entry.alias)
                                        .desired_width(120.0)
                                        .hint_text(&s.label),
                                );
                                ui.add(egui::DragValue::new(&mut entry.width).speed(0.1).clamp_range(0.5..=5.0).suffix("px"));
                                egui::ComboBox::from_id_source((panel.id, "st", &s.key))
                                    .width(56.0)
                                    .selected_text(match entry.stroke {
                                        StrokeKind::Solid => "实线",
                                        StrokeKind::Dashed => "虚线",
                                        StrokeKind::Dotted => "点线",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut entry.stroke, StrokeKind::Solid, "实线");
                                        ui.selectable_value(&mut entry.stroke, StrokeKind::Dashed, "虚线");
                                        ui.selectable_value(&mut entry.stroke, StrokeKind::Dotted, "点线");
                                    });
                            });
                        }
                    });
                    if ui.small_button("重置全部样式").clicked() {
                        panel.styles.clear();
                    }
                });
            }

            {
                if ui.small_button("导出 CSV").clicked() {
                    match export_series_csv(&series, &panel.styles, &x_label) {
                        Ok(Some(path)) => *status_toast = Some(format!("已导出曲线 CSV：{}", path.display())),
                        Ok(None) => {}
                        Err(e) => *status_toast = Some(format!("导出失败：{e}")),
                    }
                }
                if ui.small_button("自适应").on_hover_text("双击图窗也可重置坐标范围").clicked() {
                    panel.manual_x = false;
                    panel.manual_y = false;
                    panel.reset_view_once = true;
                }
                if !panel.overlays.is_empty() {
                    if ui.small_button("清叠加").clicked() {
                        panel.overlays.clear();
                    }
                    ui.checkbox(&mut panel.show_overlays, format!("叠加({})", panel.overlays.len()));
                }
                if ui.small_button("捕获叠加").on_hover_text("将当前图窗曲线固定为虚线参考对比").clicked() {
                    for s in &series {
                        if !s.is_reference && !panel.styles.get(&s.key).map_or(false, |st| st.hidden) {
                            if panel.overlays.len() >= 6 {
                                panel.overlays.remove(0);
                            }
                            panel.overlays.push(OverlaySeries {
                                label: s.label.clone(),
                                x: s.x.clone(),
                                y: s.y.clone(),
                            });
                        }
                    }
                }
            }
        });

        // A/B marker readout strip (only consumes space when markers exist or picking active)
        if panel.marker_a.is_some() || panel.marker_b.is_some() || panel.marker_pick != MarkerPickMode::None {
            ui.horizontal_wrapped(|ui| {
                if panel.marker_pick != MarkerPickMode::None {
                    let msg = if panel.marker_pick == MarkerPickMode::PickA {
                        "单击图窗放置标记 A"
                    } else {
                        "单击图窗放置标记 B"
                    };
                    theme::pill_badge(ui, msg, p.warning, Color32::WHITE);
                }
                if let Some(a) = panel.marker_a {
                    theme::pill_badge(
                        ui,
                        &format!("A: ({}, {})", format_eng(a[0]), format_eng(a[1])),
                        Color32::from_rgb(0xC9, 0x85, 0x1F),
                        Color32::WHITE,
                    );
                }
                if let Some(b) = panel.marker_b {
                    theme::pill_badge(
                        ui,
                        &format!("B: ({}, {})", format_eng(b[0]), format_eng(b[1])),
                        p.accent,
                        Color32::WHITE,
                    );
                }
                if let (Some(a), Some(b)) = (panel.marker_a, panel.marker_b) {
                    let dx = b[0] - a[0];
                    let dy = b[1] - a[1];
                    let ratio_str = if a[1].abs() > 1e-30 {
                        format!(" · B/A={:.3}", b[1] / a[1])
                    } else {
                        String::new()
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "B−A: ΔX={} · ΔY={}{}",
                            format_eng(dx),
                            format_eng(dy),
                            ratio_str
                        ))
                        .strong()
                        .size(11.5)
                        .color(p.text),
                    );
                }
            });
        }

        ui.add_space(4.0);

        let log_x = panel.log_x;
        let log_y = panel.log_y;
        let xl = x_label.clone();
        let yl = y_label.clone();

        let plot_height = (plot_bottom - ui.next_widget_position().y).max(64.0);
        let mut plot = Plot::new(panel.id)
            .width(plot_width)
            .height(plot_height)
            .x_axis_label(if log_x { format!("{xl} (log10)") } else { xl.clone() })
            .y_axis_label(if log_y { format!("{yl} (log10)") } else { yl.clone() })
            .x_axis_formatter(move |mark, _, _| {
                if log_x {
                    format_eng(10.0_f64.powf(mark.value))
                } else {
                    format_eng(mark.value)
                }
            })
            .y_axis_formatter(move |mark, _, _| {
                if log_y {
                    format_eng(10.0_f64.powf(mark.value))
                } else {
                    format_eng(mark.value)
                }
            })
            .label_formatter(move |name, pt: &PlotPoint| {
                let real_x = if log_x { 10.0_f64.powf(pt.x) } else { pt.x };
                let real_y = if log_y { 10.0_f64.powf(pt.y) } else { pt.y };
                if name.is_empty() {
                    format!("{xl}: {}\n{yl}: {}", format_eng(real_x), format_eng(real_y))
                } else {
                    format!("{name}\n{xl}: {}\n{yl}: {}", format_eng(real_x), format_eng(real_y))
                }
            });
        if plot_width >= 560.0 && plot_height >= 180.0 {
            plot = plot.legend(Legend::default().position(Corner::RightTop));
        }

        if let Some(group) = link_x_group {
            plot = plot.link_axis(group, true, false).link_cursor(group, true, false);
        }
        if panel.reset_view_once {
            plot = plot.reset();
            panel.reset_view_once = false;
        }

        let mut clicked_coord: Option<[f64; 2]> = None;

        plot.show(ui, |plot_ui| {
            if panel.apply_bounds_once {
                let cur = plot_ui.plot_bounds();
                let mut min = cur.min();
                let mut max = cur.max();
                if panel.manual_x && panel.manual_x_max > panel.manual_x_min {
                    min[0] = if log_x && panel.manual_x_min > 0.0 { panel.manual_x_min.log10() } else { panel.manual_x_min };
                    max[0] = if log_x && panel.manual_x_max > 0.0 { panel.manual_x_max.log10() } else { panel.manual_x_max };
                }
                if panel.manual_y && panel.manual_y_max > panel.manual_y_min {
                    min[1] = if log_y && panel.manual_y_min > 0.0 { panel.manual_y_min.log10() } else { panel.manual_y_min };
                    max[1] = if log_y && panel.manual_y_max > 0.0 { panel.manual_y_max.log10() } else { panel.manual_y_max };
                }
                plot_ui.set_plot_bounds(PlotBounds::from_min_max(min, max));
                panel.apply_bounds_once = false;
            }

            for s in &series {
                let style_override = panel.styles.get(&s.key);
                if style_override.map_or(false, |st| st.hidden) {
                    continue;
                }
                let pts = decimate_preserve_peaks(&s.x, &s.y, log_x, log_y, 6000);
                if pts.is_empty() {
                    continue;
                }
                let name = style_override
                    .filter(|st| !st.alias.trim().is_empty())
                    .map_or(s.label.as_str(), |st| st.alias.trim());
                let color = style_override.and_then(|st| st.color).unwrap_or(s.color);
                let width = style_override.map_or(s.width, |st| st.width);
                let stroke = style_override.map_or(s.stroke, |st| st.stroke);

                let mut line = Line::new(PlotPoints::new(pts))
                    .name(name)
                    .color(color)
                    .width(width);
                line = match stroke {
                    StrokeKind::Solid => line,
                    StrokeKind::Dashed => line.style(LineStyle::Dashed { length: 8.0 }),
                    StrokeKind::Dotted => line.style(LineStyle::Dotted { spacing: 5.0 }),
                };
                plot_ui.line(line);
            }

            // Render A/B markers
            let to_plot = |pt: [f64; 2]| -> Option<[f64; 2]> {
                let tx = if log_x { if pt[0] > 0.0 { pt[0].log10() } else { return None } } else { pt[0] };
                let ty = if log_y { if pt[1] > 0.0 { pt[1].log10() } else { return None } } else { pt[1] };
                Some([tx, ty])
            };
            if let Some(a) = panel.marker_a.and_then(to_plot) {
                let col = Color32::from_rgb(0xC9, 0x85, 0x1F);
                plot_ui.vline(VLine::new(a[0]).color(Color32::from_rgba_unmultiplied(201, 133, 31, 130)).style(LineStyle::Dashed { length: 5.0 }));
                plot_ui.points(Points::new(vec![a]).name("标记 A").radius(6.0).color(col));
            }
            if let Some(b) = panel.marker_b.and_then(to_plot) {
                let col = p.accent;
                plot_ui.vline(VLine::new(b[0]).color(Color32::from_rgba_unmultiplied(col.r(), col.g(), col.b(), 130)).style(LineStyle::Dashed { length: 5.0 }));
                plot_ui.points(Points::new(vec![b]).name("标记 B").radius(6.0).color(col));
            }

            if panel.marker_pick != MarkerPickMode::None && plot_ui.response().clicked() {
                if let Some(pos) = plot_ui.pointer_coordinate() {
                    let rx = if log_x { 10.0_f64.powf(pos.x) } else { pos.x };
                    let ry = if log_y { 10.0_f64.powf(pos.y) } else { pos.y };
                    clicked_coord = Some([rx, ry]);
                }
            }
        });

        if let Some([rx, ry]) = clicked_coord {
            let snapped = nearest_point_on_series(&series, &panel.styles, rx, ry);
            match panel.marker_pick {
                MarkerPickMode::PickA => {
                    panel.marker_a = Some(snapped);
                    panel.marker_pick = MarkerPickMode::None;
                }
                MarkerPickMode::PickB => {
                    panel.marker_b = Some(snapped);
                    panel.marker_pick = MarkerPickMode::None;
                }
                MarkerPickMode::None => {}
            }
        }
    });
}
