use vna_core::{
    traces::{TraceKind, ValueMode},
    units::format_significant,
    ChannelConfig, SessionConfig,
};

pub(super) fn value_label(trace: TraceKind, mode: ValueMode, log: bool) -> &'static str {
    use TraceKind::*;
    use ValueMode::*;

    match (trace, mode) {
        (Cumulative, _) => "3sigma",
        (ThirdOctave, _) => "velocity_rms",
        (DynamicStiffness, _) => "stiffness",
        (Autospectrum | Psd, Linear) if log => "Log rms",
        (Frf | CrossSpectrum, Mag | Linear) if log => "log mag",
        (Autospectrum, Linear) => "rms",
        (_, Linear | Mag) => "mag",
        (Autospectrum, Power) if log => "log_power",
        (_, Power) => "rms^2",
        (_, PowerPerHz) if log => "Log rms^2/Hz",
        (_, PowerPerHz) => "rms^2/Hz",
        (_, LinearPerSqrtHz) if log => "Log rms/rt(Hz)",
        (_, LinearPerSqrtHz) => "rms/rt(Hz)",
        (_, Db) => "dB",
        (_, DbPerSqrtHz) => "dB/rt(Hz)",
        (_, Raw) => "raw",
        (_, Real) => "real",
        (_, Imag) => "imag",
        (_, Pk) if log => "Log pk",
        (_, Pk) => "pk",
        (_, P2p) if log => "Log p-p",
        (_, P2p) => "p2p",
        (_, Phase) => "phase (degrees)",
        (_, PhaseU) => "phase u (degrees)",
        (_, Nyquist) => "nyquist",
    }
}

fn join_units<'a>(units: impl IntoIterator<Item = &'a str>) -> String {
    let mut unique = Vec::new();
    for unit in units {
        if !unit.is_empty() && !unique.contains(&unit) {
            unique.push(unit);
        }
    }
    if unique.is_empty() {
        "Volts".into()
    } else {
        unique.join(",")
    }
}

pub(super) fn session_axis_labels(
    session: &SessionConfig,
    trace: TraceKind,
    mode: ValueMode,
    log: bool,
    reference_name: &str,
    mut calibration: impl FnMut(&ChannelConfig) -> (String, f64),
) -> Option<[String; 2]> {
    let enabled: Vec<_> = session
        .ai_channels
        .iter()
        .filter(|channel| channel.enabled)
        .map(|channel| {
            let (unit, db) = calibration(channel);
            let unit = if unit.trim().is_empty() {
                "Volts".into()
            } else {
                unit
            };
            (&channel.name, unit, db)
        })
        .collect();
    let displayed = join_units(enabled.iter().map(|(_, unit, _)| unit.as_str()));
    let reference = enabled
        .iter()
        .find(|(name, _, _)| *name == reference_name)
        .map_or("Volts", |(_, unit, _)| unit.as_str());
    let configured = &session.acquisition.response_channels;
    let has_configured = session
        .ai_channels
        .iter()
        .any(|channel| configured.contains(&channel.name));
    let response = join_units(
        enabled
            .iter()
            .filter(|(name, _, _)| {
                if has_configured {
                    configured.contains(name)
                } else {
                    configured.is_empty() || *name != reference_name
                }
            })
            .map(|(_, unit, _)| unit.as_str()),
    );
    let mut values = enabled.iter().map(|(_, _, db)| *db);
    let db = values
        .next()
        .filter(|value| values.all(|other| *value == other));
    axis_labels(trace, mode, log, &displayed, &response, reference, db)
}

fn axis_labels(
    trace: TraceKind,
    mode: ValueMode,
    log_value: bool,
    displayed: &str,
    response: &str,
    reference: &str,
    db_reference: Option<f64>,
) -> Option<[String; 2]> {
    use TraceKind::*;

    let value = value_label(trace, mode, log_value);
    let frequency = "Hertz";
    let time = "Seconds";
    let (x, y) = match trace {
        Time => (time, displayed.to_owned()),
        Cumulative => (frequency, format!("3 sigma ({displayed})")),
        Autospectrum => {
            let y = match db_reference {
                Some(db) if matches!(mode, ValueMode::Db | ValueMode::DbPerSqrtHz) => {
                    format!("{value} (0dB={} {displayed})", format_significant(db, 6))
                }
                _ => format!("{value} ({displayed})"),
            };
            (frequency, y)
        }
        Fft => (frequency, format!("{value} ({displayed})")),
        Frf | CrossSpectrum => {
            let operator = if trace == Frf { "/" } else { "*" };
            let units = format!("({response}){operator}{reference}");
            if mode == ValueMode::Nyquist {
                return Some([format!("real {units}"), format!("imag {units}")]);
            }
            (frequency, format!("{value} {units}"))
        }
        Coherence => (frequency, "Coherence".into()),
        ThirdOctave => (
            "Third-octave center frequency (Hz)",
            "RMS velocity (um/s)".into(),
        ),
        DynamicStiffness => (frequency, "Magnitude (N/m)".into()),
        ImpulseResponse => (time, format!("{value} ({response})/{reference}")),
        AutoCorrelation => (time, format!("{value} ({response} ^2)")),
        CrossCorrelation => (time, format!("{value} ({response})*{reference}")),
        Psd | Xy => return None,
    };
    Some([x.into(), y])
}
