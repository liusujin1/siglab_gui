use std::ops::RangeInclusive;
use vna_core::traces::TraceKind;

pub const FFT_RANGE: RangeInclusive<usize> = 16..=1_048_576;
pub const FFT_STEP: f64 = 256.;
pub const FILTER_FREQUENCY_RANGE: RangeInclusive<f64> = 0.0..=1_000_000.;

pub const TRACES: &[(TraceKind, &str)] = &[
    (TraceKind::Time, "Time"),
    (TraceKind::Psd, "PSD"),
    (TraceKind::Cumulative, "CumPSD"),
    (TraceKind::Frf, "Trans"),
    (TraceKind::Coherence, "Coherence"),
];

pub fn trace_name(trace: TraceKind) -> Option<&'static str> {
    TRACES.iter().find_map(|&(kind, name)| (kind == trace).then_some(name))
}

pub fn x_label(trace: TraceKind) -> Option<&'static str> {
    trace_name(trace).map(|_| match trace {
        TraceKind::Time => "Time (s)",
        _ => "Frequency (Hz)",
    })
}

pub fn spectral_y_label(trace: TraceKind) -> Option<&'static str> {
    match trace {
        TraceKind::Frf => Some("dB"),
        TraceKind::Coherence => Some("Coherence"),
        _ => None,
    }
}

pub fn time_y_label(unit: &str) -> Option<&'static str> {
    match unit {
        "m/s^2" => Some("Acceleration (m/s^2)"),
        "um/s" => Some("Velocity (um/s)"),
        "um" => Some("Displacement (um)"),
        "N" => Some("Force (N)"),
        _ => None,
    }
}
