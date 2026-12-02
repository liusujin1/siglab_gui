use crate::{plot_data::ArchivedGains, runtime::{DatasetEntry, Snapshot}};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use vna_core::{
    analysis::AnalysisOptions,
    ground::{self, RealCurve},
    traces::{PowerDisplay, TraceKind, ValueMode},
    units::{self, Kind},
    vc::Level,
    workspace::{CurveData, Provenance, WorkspaceCurve},
    Error, Result,
};

pub use vna_formats::project::{
    FoundationReport as Report, FoundationSelection as Selection, FoundationSource as SourceKey,
};

pub struct Source {
    pub key: SourceKey,
    pub label: String,
    pub channels: BTreeMap<usize, String>,
    pub references: BTreeMap<usize, String>,
    pub time_only: bool,
}

fn archive_group(curve: &WorkspaceCurve) -> Option<&str> {
    curve.provenance.metadata.get("floor_ascii_group")?.as_str()
}

fn channel_number(curve: &WorkspaceCurve, key: &str) -> Option<usize> {
    usize::try_from(curve.provenance.metadata.get(key)?.as_u64()?).ok()
}

fn has_spectrum(snapshot: &Snapshot, entry: &DatasetEntry) -> bool {
    (0..entry.archived_channels().len()).any(|index| {
        stored(snapshot, entry, TraceKind::Psd, index, None).is_some()
            || stored(snapshot, entry, TraceKind::Autospectrum, index, None).is_some()
    })
}

fn display_label(number: usize, fallback: &str, first_axis: Option<usize>) -> String {
    first_axis.and_then(|first| number.checked_sub(first))
        .and_then(|axis| ["X", "Y", "Z"].get(axis))
        .map_or_else(|| {
            if fallback.is_empty() { format!("Ch {number}") } else { fallback.into() }
        }, |axis| (*axis).into())
}

pub fn sources(snapshot: &Snapshot, vibration: bool) -> Vec<Source> {
    let mut sources: Vec<_> = snapshot
        .datasets
        .iter()
        .map(|entry| {
            let channels: BTreeMap<_, _> = entry
                .archived_channels()
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    let unit = source_unit(snapshot, entry, index);
                    let number = entry.archived_channel_number(index).unwrap_or(index + 1);
                    let name = entry.channel_label(name);
                    (
                        index,
                        format!("{number}. {name} [{unit}]"),
                    )
                })
                .collect();
            let label = match entry.source.file_name() {
                Some(name) => format!("{}  ·  {}", name.to_string_lossy(), entry.source.display()),
                None => entry.dataset.title.clone(),
            };
            Source {
                key: SourceKey::Dataset(entry.id),
                label,
                time_only: vibration && entry.dataset.values.iter().any(|data| !data.is_empty())
                    && !has_spectrum(snapshot, entry),
                references: if vibration {
                    BTreeMap::new()
                } else {
                    channels.clone()
                },
                channels,
            }
        })
        .collect();
    let mut groups = BTreeMap::new();
    for curve in snapshot.workspace.curves.iter().rev() {
        if !(if vibration {
            curve.trace == TraceKind::Psd
        } else {
            matches!(curve.trace, TraceKind::Frf | TraceKind::Coherence)
        }) {
            continue;
        }
        let (Some(group), Some(channel)) = (
            archive_group(curve),
            channel_number(curve, "source_response_number"),
        ) else {
            continue;
        };
        let source = groups.entry(group).or_insert_with(|| Source {
            key: SourceKey::Archive(group.into()),
            label: Path::new(group).file_name().map_or_else(
                || group.into(),
                |name| format!("{}  ·  {group}", name.to_string_lossy()),
            ),
            channels: BTreeMap::new(),
            references: BTreeMap::new(),
            time_only: false,
        });
        let metadata = &curve.provenance.metadata;
        let name = |key| metadata.get(key).and_then(serde_json::Value::as_str);
        let response = name("floor_ascii_response_label").unwrap_or(&curve.name);
        source
            .channels
            .entry(channel)
            .or_insert_with(|| format!("{channel}. {response}"));
        if let (Some(reference), Some(label)) = (
            channel_number(curve, "source_reference_number"),
            name("floor_ascii_reference_label"),
        ) {
            source
                .references
                .entry(reference)
                .or_insert_with(|| format!("{reference}. {label}"));
        }
    }
    sources.extend(groups.into_values());
    sources
}

fn push_curve(report: &mut Report, curve: WorkspaceCurve, has_values: bool) {
    if !has_values {
        report.warnings.push(format!("{}：无有效数据", curve.name));
        return;
    }
    match curve.trace {
        TraceKind::ThirdOctave => &mut report.vibration,
        TraceKind::DynamicStiffness => &mut report.stiffness,
        _ => &mut report.coherence,
    }
    .push(curve);
}

pub fn reference_curves(
    trace: TraceKind,
    data: &[WorkspaceCurve],
    levels: &[Level],
) -> Vec<(String, RealCurve)> {
    match trace {
        TraceKind::ThirdOctave => levels
            .iter()
            .map(|level| (level.name().into(), level.velocity()))
            .collect(),
        TraceKind::DynamicStiffness => {
            let start = data
                .iter()
                .filter_map(|curve| curve.data.axis().first().copied())
                .fold(f64::INFINITY, f64::min)
                .max(30.);
            let end = data
                .iter()
                .filter_map(|curve| curve.data.axis().last().copied())
                .fold(0., f64::max)
                .min(1000.);
            (end > start)
                .then(|| {
                    (
                        "1e8 N/m".into(),
                        RealCurve {
                            x: vec![start, end],
                            y: vec![1e8; 2],
                        },
                    )
                })
                .into_iter()
                .collect()
        }
        _ => vec![],
    }
}

fn derived(
    entry: &DatasetEntry,
    channel: usize,
    trace: TraceKind,
    unit: &str,
    data: RealCurve,
    origin: &str,
    parent: Option<u64>,
    options: &AnalysisOptions,
) -> WorkspaceCurve {
    WorkspaceCurve {
        id: 0,
        name: format!(
            "{} · {} · {}",
            entry.dataset.title,
            entry.channel_label(&entry.archived_channels()[channel]),
            crate::controls::trace_label(trace)
        ),
        trace,
        unit: unit.into(),
        data: CurveData::real(data),
        nonpositive_clipped: false,
        provenance: Provenance {
            description: origin.into(),
            source_files: vec![entry.source.to_string_lossy().into_owned()],
            parent_ids: parent.into_iter().collect(),
            analysis_options: parent.is_none().then(|| options.clone()),
            ..Default::default()
        },
    }
}

pub(crate) fn stored<'a>(
    snapshot: &'a Snapshot,
    entry: &DatasetEntry,
    trace: TraceKind,
    response: usize,
    reference: Option<usize>,
) -> Option<&'a WorkspaceCurve> {
    let response = entry.archived_channel_number(response)? as u64;
    let reference = match reference {
        Some(index) => Some(entry.archived_channel_number(index)? as u64),
        None => None,
    };
    snapshot.workspace.curves.iter().find(|curve| {
        let metadata = &curve.provenance.metadata;
        let legacy = entry.vna_curves.contains(&curve.id);
        if curve.trace != trace || !entry.owns_archive_curve(curve) {
            return false;
        }
        let field = |key: &str| metadata.get(key).and_then(serde_json::Value::as_u64);
        let response_key = if legacy {
            "vna_channel_number"
        } else {
            "source_response_number"
        };
        let ref_key = if legacy {
            "vna_reference_number"
        } else {
            "source_reference_number"
        };
        field(response_key) == Some(response)
            && reference.map_or(true, |number| field(ref_key) == Some(number))
    })
}

fn sampled_position(entry: &DatasetEntry, index: usize) -> Option<usize> {
    let name = entry.archived_channels().get(index)?;
    entry.dataset.channel_names.iter().position(|channel| channel == name)
}

fn source_unit<'a>(snapshot: &'a Snapshot, entry: &'a DatasetEntry, index: usize) -> &'a str {
    if let Some(position) = sampled_position(entry, index) {
        if let Some(unit) = entry.analysis.as_ref().map(|analysis| &analysis.channels[position].source_unit)
            .or_else(|| entry.dataset.units.get(position)) {
            return unit;
        }
    }
    stored(snapshot, entry, TraceKind::Fft, index, None)
        .and_then(|curve| curve.provenance.metadata.get("legacy_display_unit"))
        .and_then(serde_json::Value::as_str)
        .or_else(|| snapshot.workspace.curves.iter().filter(|curve| entry.vna_curves.contains(&curve.id))
            .find_map(|curve| {
                let metadata = &curve.provenance.metadata;
                let name = entry.archived_channels().get(index)?.as_str();
                if metadata["vna_channel"].as_str() == Some(name) && curve.trace == TraceKind::Frf {
                    metadata["vna_response_unit"].as_str()
                } else if metadata["vna_reference"].as_str() == Some(name) && curve.trace == TraceKind::Frf {
                    metadata["vna_reference_unit"].as_str()
                } else { None }
            }))
        .unwrap_or("V")
}

fn legacy_engineering_gain(source: &WorkspaceCurve) -> Option<f64> {
    source.provenance.metadata.get("legacy_display_si_scale")
        .and_then(serde_json::Value::as_f64).filter(|scale| scale.is_finite() && *scale > 0.)
        .map(f64::recip)
}

fn vibration_from_archive(
    source: &WorkspaceCurve,
    persisted: Option<f64>,
    gain: f64,
    cancel: &AtomicBool,
) -> Option<RealCurve> {
    let density_unit = persisted.map(|_| format!("{}/Hz", source.unit));
    let base = units::physical(&units::density_base(
        density_unit.as_deref().unwrap_or(&source.unit),
    )?);
    if base.kind == Kind::Force {
        return None;
    }
    let CurveData::Real { x, y } = &source.data else {
        return None;
    };
    let step = *x.get(1)? - x[0];
    let bandwidth = persisted.unwrap_or(step);
    if bandwidth <= 0.
        || !bandwidth.is_finite()
        || step <= 0.
        || !step.is_finite()
        || x.windows(2)
            .any(|pair| ((pair[1] - pair[0]) / step - 1.).abs() > 1e-6)
    {
        return None;
    }
    let mut power = Vec::with_capacity(y.len());
    // Original VNA analysis integrates the stored engineering values directly.
    let legacy_gain = legacy_engineering_gain(source);
    let unit_scale = legacy_gain.unwrap_or_else(|| base.scale.powi(2));
    let scale = gain * (unit_scale / persisted.unwrap_or(1.));
    for (index, value) in y.iter().enumerate() {
        if index % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return None;
        }
        power.push(value.map_or(f64::NAN, |value| value * scale));
    }
    let acceleration = if legacy_gain.is_some() { power } else { units::acceleration_psd(&base, x, &power) };
    Some(ground::third_octave_velocity(x, &acceleration, bandwidth))
}

fn stiffness_from_archive(source: &WorkspaceCurve, gain: f64) -> Option<RealCurve> {
    let metadata = &source.provenance.metadata;
    let unit = |legacy, measurement| {
        metadata
            .get(legacy)
            .or_else(|| metadata.get(measurement))
            .and_then(serde_json::Value::as_str)
            .map(units::physical)
    };
    let input = unit("vna_reference_unit", "source_reference_unit")?;
    let output = unit("vna_response_unit", "source_response_unit")?;
    let missing = num_complex::Complex64::new(f64::NAN, f64::NAN);
    let legacy_gain = legacy_engineering_gain(source);
    let scale = gain * legacy_gain.unwrap_or(output.scale / input.scale);
    let bins: Vec<_> = match &source.data {
        CurveData::Complex { y, .. } => y
            .iter()
            .map(|value| value.unwrap_or(missing) * scale)
            .collect(),
        CurveData::Real { y, .. } => y
            .iter()
            .map(|value| value.map_or(missing, |value| (scale * value).into()))
            .collect(),
    };
    Some(if legacy_gain.is_some() {
        ground::dynamic_stiffness(source.data.axis(), &bins, 1., 1.)
    } else {
        units::stiffness(&output, &input, source.data.axis(), &bins)
    })
}

fn append_ascii(
    report: &mut Report,
    snapshot: &Snapshot,
    group: &str,
    channels: &[usize],
    reference: Option<usize>,
    cancel: &AtomicBool,
) -> Result<()> {
    if channels.is_empty() || reference.is_some_and(|index| channels.contains(&index)) {
        return Err(Error::Invalid(
            "请选择振动通道，或选择与参考不同的响应通道".into(),
        ));
    }
    let cached: Vec<_> = snapshot
        .workspace
        .curves
        .iter()
        .rev()
        .filter(|curve| {
            archive_group(curve) == Some(group)
                && channel_number(curve, "source_reference_number") == reference
        })
        .collect();
    let traces: &[_] = if reference.is_some() {
        &[
            (TraceKind::Frf, TraceKind::DynamicStiffness, "N/m"),
            (TraceKind::Coherence, TraceKind::Coherence, "1"),
        ]
    } else {
        &[(TraceKind::Psd, TraceKind::ThirdOctave, "um/s")]
    };
    for &channel in channels {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut found = false;
        for &(input, output, unit) in traces {
            let Some(source) = cached.iter().copied().find(|curve| {
                curve.trace == input
                    && channel_number(curve, "source_response_number") == Some(channel)
            }) else {
                continue;
            };
            found = true;
            let data = match (input, &source.data) {
                (TraceKind::Psd, _) => {
                    vibration_from_archive(source, None, 1., cancel).map(CurveData::real)
                }
                (TraceKind::Frf, CurveData::Complex { x, y }) => {
                    let factor = source
                        .provenance
                        .metadata
                        .get("floor_ascii_stiffness_factor")
                        .and_then(serde_json::Value::as_f64)
                        .unwrap_or(1.);
                    let missing = num_complex::Complex64::new(f64::NAN, f64::NAN);
                    let response: Vec<_> = y.iter().map(|value| value.unwrap_or(missing)).collect();
                    Some(CurveData::real(ground::dynamic_stiffness(
                        x, &response, factor, 1.,
                    )))
                }
                (TraceKind::Coherence, CurveData::Real { .. }) => Some(source.data.clone()),
                _ => None,
            };
            let Some(data) = data else {
                report.warnings.push(format!(
                    "{}：无法计算{}",
                    source.name,
                    crate::controls::trace_label(output)
                ));
                continue;
            };
            let has_values =
                matches!(&data, CurveData::Real { y, .. } if y.iter().any(Option::is_some));
            let name = Path::new(group)
                .file_name()
                .map_or(group.into(), |name| name.to_string_lossy());
            let fallback = source.provenance.metadata.get("floor_ascii_response_label")
                .and_then(serde_json::Value::as_str).unwrap_or(&source.name);
            let label = display_label(channel, fallback, Some(if input == TraceKind::Psd { 1 } else { 2 }));
            push_curve(
                report,
                WorkspaceCurve {
                    id: 0,
                    name: format!(
                        "{name} · {} · {}",
                        source.name,
                        crate::controls::trace_label(output)
                    ),
                    trace: output,
                    unit: unit.into(),
                    data,
                    nonpositive_clipped: false,
                    provenance: Provenance {
                        description: "地面振动 ASCII 存档".into(),
                        source_files: source.provenance.source_files.clone(),
                        parent_ids: vec![source.id],
                        metadata: BTreeMap::from([("foundation_display_label".into(), label.into())]),
                        ..Default::default()
                    },
                },
                has_values,
            );
        }
        if !found {
            report
                .warnings
                .push(format!("通道 {channel} 没有所选存档谱"));
        }
    }
    Ok(())
}

pub fn calculate(
    snapshot: &Snapshot,
    selection: &Selection,
    cancel: &AtomicBool,
) -> Result<Report> {
    let lookup = |source: &Option<SourceKey>| match source {
        Some(SourceKey::Dataset(id)) => snapshot
            .datasets
            .iter()
            .find(|entry| entry.id == *id)
            .map(Some)
            .ok_or_else(|| Error::Invalid("地基分析所选数据已关闭".into())),
        _ => Ok(None),
    };
    let vibration = lookup(&selection.vibration_source)?;
    let stiffness = lookup(&selection.stiffness_source)?;
    let valid = |channels: &[usize], count: usize| {
        !channels.is_empty()
            && channels
                .iter()
                .enumerate()
                .all(|(index, channel)| *channel < count && !channels[..index].contains(channel))
    };
    if selection.vibration_source.is_none() && selection.stiffness_source.is_none() {
        return Err(Error::Invalid("请至少选择一个数据源".into()));
    }
    if vibration
        .is_some_and(|entry| !valid(&selection.vibration_channels, entry.archived_channels().len()))
        || stiffness.is_some_and(|entry| {
            !valid(&selection.response_channels, entry.archived_channels().len())
                || selection.reference_channel >= entry.archived_channels().len()
                || selection
                    .response_channels
                    .contains(&selection.reference_channel)
        })
    {
        return Err(Error::Invalid(
            "请选择有效的振动通道、参考通道和不同于参考的响应通道".into(),
        ));
    }
    let stop = || {
        if cancel.load(Ordering::Relaxed) {
            Err(Error::Invalid("已取消地基分析".into()))
        } else {
            Ok(())
        }
    };
    let mut report = Report {
        selection: selection.clone(),
        vibration: vec![],
        stiffness: vec![],
        coherence: vec![],
        warnings: vec![],
    };
    if let Some(SourceKey::Archive(group)) = &selection.vibration_source {
        append_ascii(
            &mut report,
            snapshot,
            group,
            &selection.vibration_channels,
            None,
            cancel,
        )?;
    }
    if let Some(SourceKey::Archive(group)) = &selection.stiffness_source {
        append_ascii(
            &mut report,
            snapshot,
            group,
            &selection.response_channels,
            Some(selection.reference_channel),
            cancel,
        )?;
    }
    let vibration_is_time_only = vibration.is_some_and(|entry| {
        entry.dataset.values.iter().any(|data| !data.is_empty()) && !has_spectrum(snapshot, entry)
    });
    let push = |report: &mut Report,
                entry: &DatasetEntry,
                channel,
                trace,
                unit,
                data: RealCurve,
                origin,
                parent,
                options: &AnalysisOptions| {
        let has_values = data.y.iter().any(|value| value.is_finite());
        let mut curve = derived(entry, channel, trace, unit, data, origin, parent, options);
        let name = entry.channel_label(&entry.archived_channels()[channel]);
        let first_axis = (trace != TraceKind::ThirdOctave || !vibration_is_time_only).then_some(2);
        let label = display_label(channel + 1, name, first_axis);
        curve.provenance.metadata.insert("foundation_display_label".into(), label.into());
        push_curve(report, curve, has_values);
    };
    let vibration_gains = vibration.map(ArchivedGains::new);
    let mut recording_vibration = None;
    for (vibration, &channel) in vibration.into_iter().flat_map(|entry| {
        selection
            .vibration_channels
            .iter()
            .map(move |channel| (entry, channel))
    }) {
        stop()?;
        let gain = |source: &WorkspaceCurve| vibration_gains.as_ref().map_or(1., |gains| gains.curve(source));
        let read_autospectrum = || {
            let source = stored(snapshot, vibration, TraceKind::Autospectrum, channel, None)?;
            let metadata = &source.provenance.metadata;
            let bandwidth = metadata.get("archived_power_rbw_hz")
                .or_else(|| metadata.get("stored_rbw_hz"))?.as_f64()?;
            vibration_from_archive(source, Some(bandwidth), gain(source), cancel)
                .map(|curve| (source.id, curve))
        };
        let read_density = || stored(snapshot, vibration, TraceKind::Psd, channel, None)
            .and_then(|source| {
                vibration_from_archive(source, None, gain(source), cancel).map(|curve| (source.id, curve))
            });
        let archive = if vibration.vna_curves.is_empty() {
            read_density().or_else(read_autospectrum)
        } else {
            read_autospectrum().or_else(read_density)
        };
        if archive.is_none() && recording_vibration.is_none()
            && vibration.needs_recording_spectra(&vibration.options)
        {
            recording_vibration = Some(crate::runtime::recording_analysis(vibration, &vibration.options, cancel)?);
        }
        let offline = recording_vibration.as_ref().or(vibration.analysis.as_deref())
            .zip(sampled_position(vibration, channel));
        let (parent, curve) = match (archive, offline) {
            (Some((id, curve)), _) => (Some(id), curve),
            (None, Some((analysis, index))) => (None, analysis.channels[index].third_octave.clone()),
            (None, None) => {
                report.warnings.push(format!("{}：存档无可用 PSD", vibration.archived_channels()[channel]));
                continue;
            }
        };
        if units::physical(source_unit(snapshot, vibration, channel)).kind == Kind::Other {
            report.warnings.push(format!(
                "{}：振动单位未识别，按加速度 m/s² 处理",
                vibration.archived_channels()[channel]
            ));
        }
        push(
            &mut report,
            vibration,
            channel,
            TraceKind::ThirdOctave,
            "um/s",
            curve,
            if parent.is_some() {
                "存档频谱"
            } else {
                "离线计算"
            },
            parent,
            &vibration.options,
        );
    }

    let reference = Some(selection.reference_channel);
    let mut computed = None;
    if let Some(entry) = stiffness {
        if units::physical(source_unit(snapshot, entry, selection.reference_channel)).kind
            != Kind::Force
        {
            report
                .warnings
                .push("动刚度参考通道未提供力单位，估算沿用旧版换算".into());
        }
    }
    let stiffness_gains = stiffness.map(ArchivedGains::new);
    for (stiffness, &channel) in stiffness.into_iter().flat_map(|entry| {
        selection
            .response_channels
            .iter()
            .map(move |channel| (entry, channel))
    }) {
        stop()?;
        let frf = stored(snapshot, stiffness, TraceKind::Frf, channel, reference)
            .and_then(|source| {
                let gain = stiffness_gains.as_ref().map_or(1., |gains| gains.curve(source));
                stiffness_from_archive(source, gain).map(|curve| (source.id, curve))
            });
        let coherence = stored(
            snapshot,
            stiffness,
            TraceKind::Coherence,
            channel,
            reference,
        )
        .and_then(|source| match &source.data {
            CurveData::Real { x, y } => Some((
                source.id,
                RealCurve {
                    x: x.clone(),
                    y: y.iter().map(|value| value.unwrap_or(f64::NAN)).collect(),
                },
            )),
            _ => None,
        });
        let sampled_pair = sampled_position(stiffness, selection.reference_channel)
            .zip(sampled_position(stiffness, channel));
        if (frf.is_none() || coherence.is_none()) && computed.is_none() && stiffness.analysis.is_some() {
            if let Some((reference_index, _)) = sampled_pair.filter(|(index, _)| {
                *index != stiffness.options.reference_channel || stiffness.needs_recording_spectra(&stiffness.options)
            }) {
                let mut options = stiffness.options.clone();
                options.reference_channel = reference_index;
                computed = Some(if stiffness.requires_recording_spectra(&options) {
                    crate::runtime::recording_analysis(stiffness, &options, cancel)?
                } else {
                    vna_core::analysis::analyze_cancellable(&stiffness.dataset, &options, cancel, &mut |_, _| {})?
                });
            }
        }
        let calculation = computed.as_ref().or(stiffness.analysis.as_deref())
            .zip(sampled_pair.map(|(_, response)| response));
        let options = calculation.map_or(&stiffness.options, |(analysis, _)| &analysis.options);
        if let Some((parent, curve)) = frf.map(|(id, curve)| (Some(id), curve)).or_else(|| {
            calculation.map(|(analysis, index)| (None, analysis.channels[index].dynamic_stiffness.clone()))
        }) {
            push(
                &mut report,
                stiffness,
                channel,
                TraceKind::DynamicStiffness,
                "N/m",
                curve,
                if parent.is_some() { "存档 FRF" } else { "离线计算" },
                parent,
                options,
            );
        } else {
            report.warnings.push(format!("{}：存档无可用 FRF", stiffness.archived_channels()[channel]));
        }
        let coherence = match (coherence, calculation) {
            (Some((id, curve)), _) => Some((Some(id), curve)),
            (None, Some((analysis, index))) => Some((
                None,
                analysis.curve(
                    index,
                    TraceKind::Coherence,
                    &PowerDisplay {
                        mode: ValueMode::Raw,
                        ..Default::default()
                    },
                )?,
            )),
            (None, None) => None,
        };
        let Some((parent, curve)) = coherence else {
            report.warnings.push(format!("{}：存档无可用相干性", stiffness.archived_channels()[channel]));
            continue;
        };
        push(
            &mut report,
            stiffness,
            channel,
            TraceKind::Coherence,
            "1",
            curve,
            if parent.is_some() {
                "存档相干性"
            } else {
                "离线计算"
            },
            parent,
            options,
        );
    }
    stop()?;
    if report.vibration.is_empty() && report.stiffness.is_empty() && report.coherence.is_empty() {
        return Err(Error::Invalid("所选通道未生成有效的地基分析曲线".into()));
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        runtime::{Request, Runtime, WorkspaceRequest},
        Product,
    };
    use std::{
        path::Path,
        sync::Arc,
        time::{Duration, Instant},
    };

    fn wait(runtime: &Runtime, predicate: impl Fn(&Snapshot) -> bool) -> Snapshot {
        let start = Instant::now();
        loop {
            let view = runtime.snapshot();
            if predicate(&view) {
                return view;
            }
            assert!(view.error.is_none(), "{:?}", view.error);
            assert!(start.elapsed() < Duration::from_secs(10), "{}", view.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn foundation_uses_legacy_spectra_and_sends_curves_to_the_workspace() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let bridge = root.join("../../target/format-bridge/Release/vna_formats.dll");
        if std::env::var_os("VNA_FORMATS_DLL").is_none() {
            assert!(
                bridge.is_file(),
                "build the format bridge before running the legacy VNA test"
            );
            std::env::set_var("VNA_FORMATS_DLL", bridge);
        }
        let path = root.join("../../../dsa/vna/sample.vna");
        let vibration = path.with_file_name("floor_stiffness.vna");
        let runtime = Runtime::start(Product::Analysis);
        runtime.request(Request::Load { path: path.clone() });
        let view = wait(&runtime, |view| !view.busy && view.datasets.len() == 1);
        let stiffness_id = view.datasets[0].id;
        runtime.request(Request::Load {
            path: vibration.clone(),
        });
        let view = wait(&runtime, |view| !view.busy && view.datasets.len() == 2);
        let entry = view
            .datasets
            .iter()
            .find(|entry| entry.id == stiffness_id)
            .unwrap();
        let vibration_entry = view
            .datasets
            .iter()
            .find(|entry| entry.source == vibration)
            .unwrap();
        let vibration_channels: Vec<_> = vibration_entry
            .analysis
            .as_ref().unwrap()
            .channels
            .iter()
            .enumerate()
            .filter_map(|(index, channel)| {
                (units::physical(&channel.source_unit).kind != Kind::Force).then_some(index)
            })
            .collect();
        let source = view
            .workspace
            .curves
            .iter()
            .find(|curve| {
                curve.trace == TraceKind::Frf
                    && entry.vna_curves.contains(&curve.id)
                    && curve.provenance.metadata["vna_channel_number"]
                        != curve.provenance.metadata["vna_reference_number"]
            })
            .expect("historical sample has measured FRF");
        let channels = entry.dataset.metadata["legacy_channel_indices"]
            .as_array()
            .unwrap();
        let index = |field: &str| {
            let number = source.provenance.metadata[field].as_u64().unwrap();
            channels
                .iter()
                .position(|value| value.as_u64() == Some(number - 1))
                .unwrap()
        };
        let response = index("vna_channel_number");
        let reference = index("vna_reference_number");
        let count = view.workspace.curves.len();
        let selection = Selection {
            vibration_source: Some(SourceKey::Dataset(vibration_entry.id)),
            stiffness_source: Some(SourceKey::Dataset(entry.id)),
            vibration_channels: vibration_channels.clone(),
            response_channels: vec![response],
            reference_channel: reference,
        };
        runtime.request(Request::Foundation(selection.clone()));
        let mut calibrated = view.clone();
        for dataset in &mut calibrated.datasets {
            let mut options = dataset.options.clone();
            options.calibrations = options.editable_calibrations(&dataset.dataset).unwrap();
            if dataset.id == stiffness_id {
                options.calibrations[response].factor *= -3.;
                options.calibrations[reference].factor *= 2.;
            } else {
                for &channel in &vibration_channels {
                    options.calibrations[channel].factor *= -2.;
                }
            }
            dataset.options = options;
        }
        let calibrated = calculate(&calibrated, &selection, &AtomicBool::new(false)).unwrap();
        let view = wait(&runtime, |view| {
            !view.busy && view.foundation_report.is_some()
        });
        let report = view.foundation_report.unwrap();
        assert!(!report.vibration.is_empty());
        assert!(report
            .vibration
            .iter()
            .all(|curve| curve.provenance.source_files == [vibration.to_string_lossy()]));
        assert_eq!(report.stiffness[0].provenance.parent_ids, [source.id]);
        assert_eq!(
            report.stiffness[0].provenance.source_files,
            [path.to_string_lossy()]
        );
        assert_eq!(report.coherence.len(), 1);
        let check_scaled = |original: &WorkspaceCurve, adjusted: &WorkspaceCurve, gain: f64| {
            let CurveData::Real { x, y } = &original.data else { panic!("expected real curve"); };
            let CurveData::Real { x: adjusted_x, y: adjusted_y } = &adjusted.data else { panic!("expected real curve"); };
            assert_eq!(original.provenance.parent_ids, adjusted.provenance.parent_ids);
            assert_eq!(x, adjusted_x);
            assert!(y.iter().flatten().any(|&value| value != 0.));
            for (value, adjusted) in y.iter().zip(adjusted_y) {
                match (value, adjusted) {
                    (Some(value), Some(adjusted)) => assert!(
                        (value * gain - adjusted).abs() <= 1e-10 + adjusted.abs() * 1e-6
                    ),
                    (None, None) => {}
                    _ => panic!("calibration changed missing points"),
                }
            }
        };
        let mut measured_vibration = 0;
        for (original, adjusted) in report.vibration.iter().zip(&calibrated.vibration) {
            if !original.provenance.parent_ids.is_empty() {
                check_scaled(original, adjusted, 2.);
                measured_vibration += 1;
            }
        }
        assert!(measured_vibration > 0, "fixture must have stored vibration power");
        check_scaled(&report.stiffness[0], &calibrated.stiffness[0], 2. / 3.);
        assert_eq!(serde_json::to_value(&report.coherence).unwrap(), serde_json::to_value(&calibrated.coherence).unwrap());
        runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(
            report.stiffness.clone(),
        )));
        let added = wait(&runtime, |view| {
            !view.busy && view.workspace.curves.len() == count + 1
        });
        assert_eq!(
            added.workspace.curves.last().unwrap().provenance.parent_ids,
            [source.id]
        );
        assert!(added.workspace_can_undo);
    }

    #[test]
    fn archived_band_power_and_density_apply_calibration_exactly_once() {
        let frequencies = vec![16., 17., 18.];
        let mut curve = WorkspaceCurve {
            id: 1,
            name: "channel".into(),
            trace: TraceKind::Psd,
            unit: "g^2/Hz".into(),
            data: CurveData::real(RealCurve {
                x: frequencies.clone(),
                y: vec![0.5, 1., 1.5],
            }),
            provenance: Default::default(),
            nonpositive_clipped: false,
        };
        let cancel = AtomicBool::new(false);
        let expected = ground::third_octave_velocity(
            &frequencies,
            &[0.5, 1., 1.5].map(|power| power * units::STANDARD_GRAVITY_M_S2.powi(2)),
            1.,
        );
        let density = vibration_from_archive(&curve, None, 1., &cancel).unwrap();
        assert_eq!(density.x, expected.x);
        assert_eq!(density.y, expected.y);
        curve.unit = "g^2".into();
        curve.data = CurveData::real(RealCurve {
            x: frequencies,
            y: vec![1., 2., 3.],
        });
        let band_power = vibration_from_archive(&curve, Some(2.), 4., &cancel).unwrap();
        assert_eq!(band_power.x, expected.x);
        for (actual, expected) in band_power.y.iter().zip(expected.y) {
            assert!((actual / expected - 2. * 2f64.sqrt()).abs() < 1e-12);
        }
    }

    #[test]
    fn floor_ascii_import_projects_without_time_data_and_preserves_channel_pairs() {
        let directory = tempfile::tempdir().unwrap();
        let power = directory.path().join("G振动.txt");
        let transfer = directory.path().join("H动刚度.txt");
        let coherence = directory.path().join("C动刚度.txt");
        std::fs::write(
            &power,
            concat!(
                "Data written for 1 signals in a group signal\n",
                "Channel Names\tI2\n\tG2, 2\nFrequency\t Mag\nUnits:\nHz\tg\n",
                "16\t0.1\n17\t0.2\n18\t0.4\n19\t0.8\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &transfer,
            concat!(
                "Data written for 2 signals in a group signal\n",
                "Channel Names\tI1 : I4\tI1 : I9\n\tH1, 4\t\tH1, 9\n",
                "Frequency\tMag\tPhase\tMag\tPhase\nUnits:\nHz\tg / N\t\tg / N\n",
                "0\t0.3\t0\t0.10\t0\n40\t0.6\t180\t0.20\t90\n",
                "80\t1.2\t90\t0.40\t45\n"
            ),
        )
        .unwrap();
        std::fs::write(
            &coherence,
            concat!(
                "Data written for 2 signals in a group signal\n",
                "Channel Names\tI9\tI4\n\tC1, 9\tC1, 4\n",
                "Frequency\tMag\tMag\nUnits:\nHz\n",
                "20\t0.8\t0.70\n60\t0.9\t0.72\n80\t1.0\t0.74\n"
            ),
        )
        .unwrap();
        let runtime = Runtime::start(Product::Analysis);
        runtime.request(Request::Load {
            path: power.clone(),
        });
        let view = wait(&runtime, |view| {
            !view.busy && view.workspace.curves.len() == 1
        });
        let source = &view.workspace.curves[0];
        assert_eq!(source.name.as_str(), "I2 (G2, 2)");
        assert!(matches!(&source.data, CurveData::Real { y, .. }
            if (y[0].unwrap() - (0.1_f64 * 9.8).powi(2) / 0.9376).abs() < 1e-12));
        // Opening C first must find H, match by actual pair number, and retain phase.
        runtime.request(Request::Load {
            path: coherence.clone(),
        });
        let view = wait(&runtime, |view| {
            !view.busy && view.workspace.curves.len() == 5
        });
        assert!(view.datasets.is_empty());
        let frf = view
            .workspace
            .curves
            .iter()
            .find(|curve| curve.name == "I1 → I9" && curve.trace == TraceKind::Frf)
            .unwrap();
        assert!(matches!(&frf.data, CurveData::Complex { y, .. }
            if (y[1].unwrap() - num_complex::Complex64::new(0., 0.2)).norm() < 1e-12));
        let vibration = sources(&view, true);
        let stiffness = sources(&view, false);
        let selection = Selection {
            vibration_source: Some(vibration[0].key.clone()),
            stiffness_source: Some(stiffness[0].key.clone()),
            vibration_channels: vec![1],
            response_channels: vec![4],
            reference_channel: 1,
        };
        runtime.request(Request::Foundation(selection.clone()));
        let completed = wait(&runtime, |view| !view.busy && view.foundation_report.is_some());
        let report = completed.foundation_report.unwrap();
        let project = directory.path().join("存档.vnaproject");
        runtime.request(Request::SaveProject {
            path: project.clone(),
            display: Default::default(),
            modal_draft: None,
        });
        wait(&runtime, |view| !view.busy && project.is_file());
        for path in [&power, &transfer, &coherence] {
            std::fs::remove_file(path).unwrap();
        }
        let reopened = Runtime::start(Product::Analysis);
        reopened.request(Request::Load { path: project });
        let view = wait(&reopened, |view| {
            !view.busy && view.workspace.curves.len() == 5
        });
        let restored = view.foundation_report.as_ref().unwrap();
        assert_eq!(restored.selection, selection);
        assert_eq!(serde_json::to_value(restored).unwrap(), serde_json::to_value(&report).unwrap());
        let vibration = sources(&view, true);
        let stiffness = sources(&view, false);
        assert_eq!(vibration.len(), 1);
        assert_eq!(stiffness.len(), 1);
        assert_eq!(
            stiffness[0].channels.keys().copied().collect::<Vec<_>>(),
            [4, 9]
        );
        assert_eq!(
            stiffness[0].references.keys().copied().collect::<Vec<_>>(),
            [1]
        );
        let previous_revision = view.revision;
        reopened.request(Request::Foundation(selection));
        let view = wait(&reopened, |view| {
            !view.busy && view.revision > previous_revision && view.status == "地面振动计算完成"
        });
        let report = view.foundation_report.unwrap();
        assert!(report.warnings.is_empty());
        assert_eq!(report.vibration.len(), 1);
        assert_eq!(
            report.coherence[0].provenance.source_files,
            [coherence.to_string_lossy()]
        );
        assert!(matches!(&report.coherence[0].data, CurveData::Real { x, y }
            if x == &[0., 40., 80.] && y[0].is_none()
                && (y[1].unwrap() - 0.71).abs() < 1e-12 && y[2] == Some(0.74)));
        assert!(matches!(&report.stiffness[0].data, CurveData::Real { x, y }
            if x == &[40., 80.]
                && (y[0].unwrap() - (2. * std::f64::consts::PI * 40.).powi(2) / 6.).abs() < 1e-9));
        let mut invalid = report.selection.clone();
        invalid.vibration_source = Some(SourceKey::Dataset(999));
        reopened.request(Request::Foundation(invalid));
        let failed = wait(&reopened, |view| view.error.is_some());
        assert!(Arc::ptr_eq(failed.foundation_report.as_ref().unwrap(), &report));
    }
}
