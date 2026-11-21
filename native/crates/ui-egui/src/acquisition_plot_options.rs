use vna_core::traces::{TraceKind, ValueMode};

pub(super) struct TraceOption {
    pub label: &'static str,
    pub trace: TraceKind,
    pub log_x: bool,
    pub default_mode: (ValueMode, bool),
}

use TraceKind::*;
use ValueMode::*;

pub(super) const COMMON: &[TraceOption] = &[
    TraceOption { label: "y(t)", trace: Time, log_x: false, default_mode: (Real, false) },
    TraceOption { label: "aspec", trace: Autospectrum, log_x: true, default_mode: (PowerPerHz, true) },
    TraceOption { label: "CumPSD", trace: Cumulative, log_x: true, default_mode: (Mag, true) },
    TraceOption { label: "xfer", trace: Frf, log_x: true, default_mode: (Db, false) },
    TraceOption { label: "coh", trace: Coherence, log_x: true, default_mode: (Mag, false) },
    TraceOption { label: "地基振动", trace: ThirdOctave, log_x: true, default_mode: (Mag, true) },
    TraceOption { label: "动刚度", trace: DynamicStiffness, log_x: true, default_mode: (Mag, true) },
];

pub(super) const ADVANCED: &[TraceOption] = &[
    TraceOption { label: "cspec", trace: CrossSpectrum, log_x: true, default_mode: (Real, false) },
    TraceOption { label: "acor", trace: AutoCorrelation, log_x: false, default_mode: (Real, false) },
    TraceOption { label: "ccor", trace: CrossCorrelation, log_x: false, default_mode: (Real, false) },
    TraceOption { label: "impulse", trace: ImpulseResponse, log_x: false, default_mode: (Real, false) },
    TraceOption { label: "fft", trace: Fft, log_x: false, default_mode: (Real, false) },
];

pub(super) type ModeOption = (&'static str, ValueMode, bool);

const WAVE: &[ModeOption] = &[("real", Real, false), ("mag", Mag, false), ("imag", Imag, false)];
const FFT: &[ModeOption] = &[
    ("real", Real, false), ("mag", Mag, false), ("imag", Imag, false), ("dB", Db, false),
];
const TRANSFER: &[ModeOption] = &[
    ("real", Real, false), ("mag", Mag, false), ("imag", Imag, false), ("dB", Db, false),
    ("log mag", Mag, true), ("phase", Phase, false), ("phase u", PhaseU, false), ("nyquist", Nyquist, false),
];
const ASPEC: &[ModeOption] = &[
    ("dB rms", Db, false), ("dB rms/rt(Hz)", DbPerSqrtHz, false),
    ("rms", Linear, false), ("rms^2", Power, false), ("rms/rt(Hz)", LinearPerSqrtHz, false),
    ("rms^2/Hz", PowerPerHz, false), ("pk", Pk, false), ("p-p", P2p, false),
    ("Log rms", Linear, true), ("Log rms^2", Power, true),
    ("Log rms/rt(Hz)", LinearPerSqrtHz, true), ("Log rms^2/Hz", PowerPerHz, true),
    ("Log pk", Pk, true), ("Log p-p", P2p, true),
];

pub(super) fn modes(trace: TraceKind) -> &'static [ModeOption] {
    match trace {
        Time | AutoCorrelation | CrossCorrelation | ImpulseResponse => WAVE,
        Fft => FFT,
        Frf | CrossSpectrum => TRANSFER,
        Autospectrum => ASPEC,
        Cumulative => &[("3 sigma", Mag, true)],
        Coherence => &[("mag", Mag, false)],
        ThirdOctave => &[("um/s", Mag, true)],
        DynamicStiffness => &[("N/m", Mag, true)],
        Psd | Xy => &[],
    }
}
