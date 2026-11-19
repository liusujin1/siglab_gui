use crate::theme::{self, Palette};
use egui::Color32;
use egui_plot::{Corner, Legend, Line, LineStyle, Plot, PlotPoint, PlotPoints};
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

#[derive(Clone)]
pub struct OverlaySeries {
    pub label: String,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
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
        }
    }
}

pub struct DisplaySeries {
    pub label: String,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
    pub color: Color32,
    pub dashed: bool,
    pub width: f32,
}

fn format_eng(v: f64) -> String {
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
fn decimate_preserve_peaks(x: &[f64], y: &[f64], log_x: bool, log_y: bool, max_points: usize) -> Vec<[f64; 2]> {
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

fn workspace_curve_series(
    curve: &WorkspaceCurve,
    panel: &PlotPanelState,
    color: Color32,
) -> DisplaySeries {
    let display = PowerDisplay {
        mode: panel.value_mode,
        integration_index: panel.integration_index,
        ..Default::default()
    };
    let choices = XAxisUnit::choices(curve.trace);
    let x_unit = panel.x_unit.effective(choices);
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
                label: if curve.unit.is_empty() {
                    curve.name.clone()
                } else {
                    format!("{} [{}]", curve.name, curve.unit)
                },
                x: xs,
                y: ys,
                color,
                dashed: false,
                width: 1.8,
            }
        }
        CurveData::Complex { x, y } => {
            let complex: Vec<num_complex::Complex64> = y
                .iter()
                .map(|v| v.unwrap_or(num_complex::Complex64::new(f64::NAN, f64::NAN)))
                .collect();
            if traces::is_nyquist(curve.trace, panel.value_mode) {
                DisplaySeries {
                    label: format!("{} (Nyquist)", curve.name),
                    x: complex.iter().map(|c| c.re).collect(),
                    y: complex.iter().map(|c| c.im).collect(),
                    color,
                    dashed: false,
                    width: 1.8,
                }
            } else {
                let ys = traces::spectral_values(curve.trace, x, &complex, &display);
                let xs: Vec<f64> = x.iter().map(|&v| x_unit.display(v)).collect();
                DisplaySeries {
                    label: if curve.unit.is_empty() {
                        curve.name.clone()
                    } else {
                        format!("{} [{}]", curve.name, curve.unit)
                    },
                    x: xs,
                    y: ys,
                    color,
                    dashed: false,
                    width: 1.8,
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
) -> (Vec<DisplaySeries>, String, String) {
    let mut series = Vec::new();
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
        return (series, x_label, y_label);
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
        return (series, "样本 / 时间".into(), y_label);
    }

    let display = PowerDisplay {
        mode: panel.value_mode,
        integration_index: panel.integration_index,
        ..Default::default()
    };

    // 3) Offline analysis result (VIanalysis)
    if let Some(analysis) = &snapshot.analysis {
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
                        label: format!("{} vs {}", ch.name, base.name),
                        x: curve.x,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        dashed: false,
                        width: 1.7,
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
                        label: format!("{} (Nyquist)", ch.name),
                        x: complex.iter().map(|c| c.re).collect(),
                        y: complex.iter().map(|c| c.im).collect(),
                        color: theme::trace_color(i, dark),
                        dashed: false,
                        width: 1.7,
                    });
                } else if let Ok(curve) = analysis.curve(i, panel.trace, &display) {
                    let xs: Vec<f64> = curve.x.iter().map(|&v| x_unit.display(v)).collect();
                    series.push(DisplaySeries {
                        label: if ch.unit.is_empty() {
                            ch.name.clone()
                        } else {
                            format!("{} [{}]", ch.name, ch.unit)
                        },
                        x: xs,
                        y: curve.y,
                        color: theme::trace_color(i, dark),
                        dashed: false,
                        width: 1.7,
                    });
                }
            }
        }
    } else if let Some(meas) = &snapshot.measurement {
        // 4) Live acquisition / measurement (PythonVNATest)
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
                    label: format!("{name} vs {x_name}"),
                    x: curve.x,
                    y: curve.y,
                    color: theme::trace_color(i, dark),
                    dashed: false,
                    width: 1.7,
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
                match panel.trace {
                    TraceKind::Time => {
                        if let Some(samples) = snapshot.time.get(i) {
                            let ys: Vec<f64> = samples.iter().map(|&v| v * eu).collect();
                            series.push(DisplaySeries {
                                label: format!("{label_name} [{unit}]"),
                                x: time_axis.clone(),
                                y: ys,
                                color,
                                dashed: false,
                                width: 1.7,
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
                                label: format!("{label_name} [{unit}]"),
                                x: freq_axis.clone(),
                                y: ys,
                                color,
                                dashed: false,
                                width: 1.7,
                            });
                        }
                    }
                    TraceKind::Fft => {
                        if let Some(fft) = meas.fft.get(i) {
                            let scaled: Vec<_> = fft.iter().map(|&c| c * eu).collect();
                            let ys = traces::spectral_values(TraceKind::Fft, &meas.frequencies, &scaled, &display);
                            series.push(DisplaySeries {
                                label: format!("{label_name} [{unit}]"),
                                x: freq_axis.clone(),
                                y: ys,
                                color,
                                dashed: false,
                                width: 1.7,
                            });
                        }
                    }
                    TraceKind::Frf => {
                        if let Some(frf) = meas.frf.get(i) {
                            if traces::is_nyquist(TraceKind::Frf, panel.value_mode) {
                                series.push(DisplaySeries {
                                    label: format!("{label_name} (Nyquist)"),
                                    x: frf.iter().map(|c| c.re).collect(),
                                    y: frf.iter().map(|c| c.im).collect(),
                                    color,
                                    dashed: false,
                                    width: 1.7,
                                });
                            } else {
                                let ys = traces::spectral_values(TraceKind::Frf, &meas.frequencies, frf, &display);
                                series.push(DisplaySeries {
                                    label: format!("{label_name} FRF"),
                                    x: freq_axis.clone(),
                                    y: ys,
                                    color,
                                    dashed: false,
                                    width: 1.7,
                                });
                            }
                        }
                    }
                    TraceKind::Coherence => {
                        if let Some(coh) = meas.coherence.get(i) {
                            series.push(DisplaySeries {
                                label: format!("{label_name} 相干"),
                                x: freq_axis.clone(),
                                y: coh.clone(),
                                color,
                                dashed: false,
                                width: 1.7,
                            });
                        }
                    }
                    TraceKind::CrossSpectrum => {
                        if let Some(csd) = meas.cross_spectrum.get(i) {
                            let ys = traces::spectral_values(TraceKind::CrossSpectrum, &meas.frequencies, csd, &display);
                            series.push(DisplaySeries {
                                label: format!("{label_name} 互谱"),
                                x: freq_axis.clone(),
                                y: ys,
                                color,
                                dashed: false,
                                width: 1.7,
                            });
                        }
                    }
                    TraceKind::Cumulative => {
                        if let Some(psd) = meas.psd.get(i) {
                            let scaled: Vec<f64> = psd.iter().map(|&v| v * eu * eu).collect();
                            let c = vna_core::ground::cumulative(&meas.frequencies, &scaled);
                            series.push(DisplaySeries {
                                label: format!("{label_name} 3σ"),
                                x: c.x.iter().map(|&f| x_unit.display(f)).collect(),
                                y: c.y,
                                color,
                                dashed: false,
                                width: 1.7,
                            });
                        }
                    }
                    TraceKind::ThirdOctave => {
                        if let Some(psd) = meas.psd.get(i) {
                            let scaled: Vec<f64> = psd.iter().map(|&v| v * eu * eu).collect();
                            let rbw = meas.frequencies.windows(2).next().map_or(1.0, |w| (w[1] - w[0]).abs().max(1e-9));
                            let c = vna_core::ground::third_octave_velocity(&meas.frequencies, &scaled, rbw);
                            series.push(DisplaySeries {
                                label: format!("{label_name} 1/3 Oct"),
                                x: c.x.iter().map(|&f| x_unit.display(f)).collect(),
                                y: c.y,
                                color,
                                dashed: false,
                                width: 1.7,
                            });
                        }
                    }
                    _ => {
                        if let Some(psd) = meas.psd.get(i) {
                            series.push(DisplaySeries {
                                label: format!("{label_name}"),
                                x: freq_axis.clone(),
                                y: psd.clone(),
                                color,
                                dashed: false,
                                width: 1.7,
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
                    label: level.name().to_string(),
                    x: curve.x.iter().map(|&f| x_unit.display(f)).collect(),
                    y: curve.y,
                    color: theme::vc_color(idx),
                    dashed: true,
                    width: 1.5,
                });
            }
        }
    }

    // 6) Captured overlays
    if panel.show_overlays {
        for (idx, ov) in panel.overlays.iter().enumerate() {
            let base = theme::trace_color(idx, dark);
            let faded = Color32::from_rgba_unmultiplied(base.r(), base.g(), base.b(), 155);
            series.push(DisplaySeries {
                label: format!("[叠加] {}", ov.label),
                x: ov.x.clone(),
                y: ov.y.clone(),
                color: faded,
                dashed: true,
                width: 1.35,
            });
        }
    }

    (series, x_label, y_label)
}

fn export_series_csv(series: &[DisplaySeries], x_label: &str) -> Result<Option<std::path::PathBuf>, String> {
    if series.is_empty() {
        return Err("当前图窗没有可导出的曲线".into());
    }
    let Some(path) = crate::dialogs::save_file("导出当前图窗曲线 CSV", "plot_curves.csv", "csv", crate::dialogs::CSV_FILTERS) else {
        return Ok(None);
    };
    let mut writer = csv::Writer::from_path(&path).map_err(|e| e.to_string())?;
    let mut header = Vec::new();
    for s in series {
        header.push(format!("{}_x ({})", s.label, x_label));
        header.push(format!("{}_y", s.label));
    }
    writer.write_record(&header).map_err(|e| e.to_string())?;
    let max_len = series.iter().map(|s| s.x.len().min(s.y.len())).max().unwrap_or(0);
    for row in 0..max_len {
        let mut rec = Vec::with_capacity(series.len() * 2);
        for s in series {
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

pub fn render_plot_panel(
    ui: &mut egui::Ui,
    panel: &mut PlotPanelState,
    snapshot: &Snapshot,
    slot: PlotSlot,
    visible_channels: &[bool],
    p: Palette,
    height: f32,
    status_toast: &mut Option<String>,
) {
    let (series, x_label, y_label) = collect_series(snapshot, panel, slot, visible_channels, p.dark);

    theme::card_frame(p).show(ui, |ui| {
        // Compact header toolbar for this plot
        ui.horizontal_wrapped(|ui| {
            ui.label(egui::RichText::new(panel.title).strong().color(p.accent));
            ui.separator();

            let trace_name = ALL_TRACES
                .iter()
                .find(|(k, _)| *k == panel.trace)
                .map_or("时域波形", |(_, l)| *l);
            egui::ComboBox::from_id_source((panel.id, "trace"))
                .selected_text(trace_name)
                .width(126.0)
                .show_ui(ui, |ui| {
                    for &(kind, label) in ALL_TRACES {
                        if ui.selectable_value(&mut panel.trace, kind, label).changed() {
                            panel.log_y = matches!(kind, TraceKind::Psd | TraceKind::ThirdOctave | TraceKind::DynamicStiffness);
                            panel.value_mode = match kind {
                                TraceKind::Time | TraceKind::AutoCorrelation | TraceKind::CrossCorrelation | TraceKind::ImpulseResponse => ValueMode::Real,
                                TraceKind::Psd | TraceKind::Autospectrum => ValueMode::Power,
                                _ => ValueMode::Linear,
                            };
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
                .width(86.0)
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
                    .width(56.0)
                    .show_ui(ui, |ui| {
                        for &(u, label) in choices {
                            if ui.selectable_value(&mut panel.x_unit, u, label).changed() {
                                panel.reset_view_once = true;
                            }
                        }
                    });
            }

            if matches!(panel.trace, TraceKind::Fft | TraceKind::Frf | TraceKind::CrossSpectrum) {
                let cur = INTEGRATION_LABELS
                    .get(panel.integration_index.saturating_sub(1))
                    .copied()
                    .unwrap_or("原始");
                egui::ComboBox::from_id_source((panel.id, "integ"))
                    .selected_text(cur)
                    .width(74.0)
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

            if panel.trace == TraceKind::ThirdOctave {
                ui.menu_button("VC 参考线", |ui| {
                    for (idx, level) in vc::LEVELS.iter().enumerate() {
                        ui.checkbox(&mut panel.show_vc[idx], level.name());
                    }
                });
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("导出 CSV").clicked() {
                    match export_series_csv(&series, &x_label) {
                        Ok(Some(path)) => *status_toast = Some(format!("已导出曲线 CSV：{}", path.display())),
                        Ok(None) => {}
                        Err(e) => *status_toast = Some(format!("导出失败：{e}")),
                    }
                }
                if ui.small_button("自适应").on_hover_text("双击图窗也可重置坐标范围").clicked() {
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
                        if !s.dashed {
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
            });
        });

        ui.add_space(4.0);

        let log_x = panel.log_x;
        let log_y = panel.log_y;
        let xl = x_label.clone();
        let yl = y_label.clone();

        let plot_height = (height - 46.0).max(150.0);
        let mut plot = Plot::new(panel.id)
            .height(plot_height)
            .legend(Legend::default().position(Corner::RightTop))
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

        if panel.reset_view_once {
            plot = plot.reset();
            panel.reset_view_once = false;
        }

        plot.show(ui, |plot_ui| {
            for s in &series {
                let pts = decimate_preserve_peaks(&s.x, &s.y, log_x, log_y, 6000);
                if pts.is_empty() {
                    continue;
                }
                let mut line = Line::new(PlotPoints::new(pts))
                    .name(&s.label)
                    .color(s.color)
                    .width(s.width);
                if s.dashed {
                    line = line.style(LineStyle::Dashed { length: 8.0 });
                }
                plot_ui.line(line);
            }
        });
    });
}
