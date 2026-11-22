use crate::{
    foundation,
    plot_data::ArchivedGains,
    recipe_import,
    runtime::{DatasetEntry, Snapshot},
    workspace_input_labels::{file_label, input_labels},
};
use std::sync::atomic::AtomicBool;
use vna_core::{
    analysis::AnalysisOptions,
    curves::ComplexCurve,
    ground::RealCurve,
    traces::TraceKind,
    transfer_coherence::{Profile, Source, PROFILE_KEY},
    workspace::{Command, CurveData, Provenance, Workspace, WorkspaceCurve},
    Dataset, Error, Result,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatasetInput {
    pub dataset: u64,
    pub channel: usize,
}

pub struct InputChoice {
    pub source: DatasetInput,
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DerivationSource {
    TimeTransfer(DatasetInput),
    StoredTransfer {
        dataset: u64,
        id: u64,
    },
    PsdRatio {
        base: DatasetInput,
        response: DatasetInput,
    },
}

impl DerivationSource {
    pub(super) fn uses_time_dataset(self, id: u64) -> bool {
        matches!(self, Self::TimeTransfer(source) if source.dataset == id)
    }

    pub(super) fn coherence_needs_time(self, snapshot: &Snapshot, entry: &DatasetEntry) -> bool {
        let Self::StoredTransfer { dataset, id } = self else { return false };
        dataset == entry.id && snapshot.workspace.curves.iter().find(|curve| curve.id == id)
            .and_then(|curve| archive_pair(entry, curve))
            .is_some_and(|pair| archived_coherence(snapshot, entry, pair).is_none())
    }
}

#[derive(Clone)]
pub struct BatchSettings {
    pub analysis: AnalysisOptions,
    pub transfer: Option<DerivationSource>,
}

pub const MANUAL_TRANSFER_NAME: &str = "手工传递率 | 控制点(dB)";

pub fn manual_transfer_command() -> Command {
    Command::ManualTransfer {
        name: MANUAL_TRANSFER_NAME.into(),
        control: RealCurve { x: vec![10., 100.], y: vec![0., 0.] },
    }
}

pub fn sample_at_time(count: usize, origin: f64, rate: f64, time: f64, inclusive_end: bool) -> usize {
    let (mut left, mut right) = (0, count);
    while left < right {
        let mid = left + (right - left) / 2;
        let sample_time = origin + mid as f64 / rate;
        let before = if inclusive_end { sample_time <= time } else { sample_time < time };
        if before { left = mid + 1; } else { right = mid; }
    }
    left
}

pub fn options_for_selected_source(
    draft: &AnalysisOptions, reference: &Dataset, target: &DatasetEntry, is_active: bool,
) -> AnalysisOptions {
    let mut options = draft.clone();
    if !is_active {
        options.calibrations.clone_from(&target.options.calibrations);
        options.reference_channel = target.options.reference_channel;
    }
    let dataset = &target.dataset;
    if let Some([start, end]) = options.time_window_seconds {
        if !dataset.metadata.contains_key("recording_source") {
            let count = dataset.values[0].len();
            let sample = |time, after| sample_at_time(count, dataset.time_origin_seconds(), dataset.sample_rate, time, after);
            options.sample_start = start.map_or(0, |time| sample(time, false));
            options.sample_end = end.map(|time| sample(time, true));
        }
    } else if !std::ptr::eq(reference, dataset.as_ref()) {
        let map = |index: usize, inclusive_end| {
            let time = reference.time_origin_seconds() + index as f64 / reference.sample_rate;
            sample_at_time(dataset.values[0].len(), dataset.time_origin_seconds(), dataset.sample_rate, time, inclusive_end)
        };
        if options.sample_start > 0 { options.sample_start = map(options.sample_start, false); }
        options.sample_end = options.sample_end.map(|end| map(end.saturating_sub(1), true));
    }
    options
}

impl Snapshot {
    pub fn source_for_transfer_curve(&self, curve: &WorkspaceCurve) -> Option<DerivationSource> {
        if curve.trace != TraceKind::Frf {
            return None;
        }
        let metadata = &curve.provenance.metadata;
        if metadata.get("transfer_source").and_then(serde_json::Value::as_str) == Some("time") {
            let dataset = metadata.get("analysis_dataset")?.as_u64()?;
            let entry = self.datasets.iter().find(|entry| entry.id == dataset)?;
            let name = metadata.get("analysis_channel")?.as_str()?;
            let channel = entry.dataset.channel_names.iter().position(|channel| channel == name)?;
            return Some(DerivationSource::TimeTransfer(DatasetInput { dataset, channel }));
        }
        let parent = curve.provenance.parent_ids.first().and_then(|id| {
            self.workspace.curves.iter().find(|original| original.id == *id && original.trace == TraceKind::Frf)
        });
        self.datasets.iter().find_map(|entry| {
            let original = if entry.owns_archive_curve(curve) { curve } else { parent? };
            (entry.owns_archive_curve(original) && archive_pair(entry, original).is_some())
                .then_some(DerivationSource::StoredTransfer { dataset: entry.id, id: original.id })
        })
    }

    pub fn workspace_transfer_choices(&self) -> Vec<(DerivationSource, String)> {
        let mut choices = Vec::new();
        for entry in &self.datasets {
            let stored = self.stored_transfer_choices(entry);
            if stored.is_empty() {
                choices.extend(
                    self.time_transfer_choices(entry).map(|choice| {
                        (DerivationSource::TimeTransfer(choice.source), choice.label)
                    }),
                );
            } else {
                choices.extend(stored);
            }
        }
        let power = self.archived_power_choices();
        if (2..=24).contains(&power.len()) {
            for base in &power {
                for response in &power {
                    if base.source != response.source {
                        choices.push((
                            DerivationSource::PsdRatio {
                                base: base.source,
                                response: response.source,
                            },
                            format!("PSD比值 | {}->{}", base.label, response.label),
                        ));
                    }
                }
            }
        }
        choices
    }

    fn stored_transfer_choices(&self, entry: &DatasetEntry) -> Vec<(DerivationSource, String)> {
        let file = file_label(&entry.source);
        let mut rows: Vec<_> =
            self.workspace
                .curves
                .iter()
                .filter(|curve| curve.trace == TraceKind::Frf && entry.owns_archive_curve(curve))
                .filter_map(|curve| {
                    let metadata = &curve.provenance.metadata;
                    let number = |legacy, imported| {
                        metadata
                            .get(legacy)
                            .or_else(|| metadata.get(imported))?
                            .as_u64()
                    };
                    let reference = number("vna_reference_number", "source_reference_number")?;
                    let response = number("vna_channel_number", "source_response_number")?;
                    let channel =
                        |number| {
                            entry.archived_channels().iter().enumerate().find_map(
                                |(index, name)| {
                                    (entry.archived_channel_number(index) == Some(number))
                                        .then_some(name.as_str())
                                },
                            )
                        };
                    let base = channel(reference as usize)?;
                    let top = channel(response as usize)?;
                    let key = if entry.vna_curves.contains(&curve.id) {
                        format!("ai{}->ai{}", reference.checked_sub(1)?, response.checked_sub(1)?)
                    } else {
                        format!("{base}->{top}")
                    };
                    let label = format!("{file} | Ch {reference}->Ch {response} ({key})");
                    Some((
                        key,
                        DerivationSource::StoredTransfer {
                            dataset: entry.id,
                            id: curve.id,
                        },
                        label,
                    ))
                })
                .collect();
        rows.sort_by(|left, right| left.0.cmp(&right.0));
        rows.into_iter()
            .map(|(_, source, label)| (source, label))
            .collect()
    }

    fn archived_power_choices(&self) -> Vec<InputChoice> {
        self.workspace_input_choices(TraceKind::Psd)
            .into_iter()
            .filter(|choice| {
                let Some(entry) = self
                    .datasets
                    .iter()
                    .find(|entry| entry.id == choice.source.dataset)
                else {
                    return false;
                };
                let channel = &entry.dataset.channel_names[choice.source.channel];
                entry
                    .archived_channels()
                    .iter()
                    .position(|name| name == channel)
                    .is_some_and(|index| {
                        foundation::stored(self, entry, TraceKind::Autospectrum, index, None)
                            .is_some()
                    })
            })
            .collect()
    }

    pub fn workspace_time_transfer_choices(&self) -> Vec<InputChoice> {
        self.datasets
            .iter()
            .flat_map(|entry| self.time_transfer_choices(entry))
            .collect()
    }

    fn time_transfer_choices<'a>(
        &'a self,
        entry: &'a DatasetEntry,
    ) -> impl Iterator<Item = InputChoice> + 'a {
        let available = entry.analysis.is_some() && !self.has_archived_transfer(entry);
        entry
            .dataset
            .values
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(move |(channel, samples)| {
                if !available || samples.len() < 2 || entry.dataset.values[0].len() < 2 {
                    return None;
                }
                let file = file_label(&entry.source);
                Some(InputChoice {
                    source: DatasetInput {
                        dataset: entry.id,
                        channel,
                    },
                    label: format!("{file} | Ch 1->Ch {} (time)", channel + 1),
                })
            })
    }

    pub fn workspace_input_choices(&self, trace: TraceKind) -> Vec<InputChoice> {
        let channels: Vec<_> = self
            .datasets
            .iter()
            .flat_map(|entry| {
                entry
                    .dataset
                    .channel_names
                    .iter()
                    .enumerate()
                    .map(move |(channel, name)| {
                        let archived = entry
                            .archived_channels()
                            .iter()
                            .position(|archived| archived == name);
                        let number = archived
                            .and_then(|index| entry.archived_channel_number(index))
                            .unwrap_or(channel + 1);
                        let sampled = entry
                            .analysis
                            .as_ref()
                            .is_some_and(|result| result.channels.get(channel).is_some());
                        let power = !sampled
                            && trace == TraceKind::Psd
                            && archived.is_some_and(|index| {
                                [TraceKind::Psd, TraceKind::Autospectrum]
                                    .into_iter()
                                    .any(|kind| {
                                        foundation::stored(self, entry, kind, index, None).is_some()
                                    })
                            });
                        (
                            entry.source.as_path(),
                            number,
                            InputChoice {
                                source: DatasetInput {
                                    dataset: entry.id,
                                    channel,
                                },
                                label: String::new(),
                            },
                            sampled || power,
                        )
                    })
            })
            .collect();
        let labels = input_labels(channels.iter().map(|(path, number, _, _)| (*path, *number)));
        channels
            .into_iter()
            .zip(labels)
            .filter_map(|((_, _, mut choice, available), label)| {
                choice.label = label;
                available.then_some(choice)
            })
            .collect()
    }
}

pub(crate) fn prepare(
    snapshot: &Snapshot,
    source: DerivationSource,
    fallback_coherence: bool,
    cancel: &AtomicBool,
) -> Result<WorkspaceCurve> {
    let mut curve = match source {
        DerivationSource::TimeTransfer(source) => prepare_time_transfer(snapshot, source, cancel),
        DerivationSource::StoredTransfer { dataset, id } => {
            prepare_stored_transfer(snapshot, dataset, id, fallback_coherence, cancel)
        }
        DerivationSource::PsdRatio { base, response } => {
            prepare_ratio(snapshot, base, response, cancel)
        }
    }?;
    curve.provenance.metadata.insert("source_transfer_label".into(), curve.name.as_str().into());
    Ok(curve)
}

fn archive_pair(entry: &DatasetEntry, transfer: &WorkspaceCurve) -> Option<[usize; 2]> {
    let metadata = &transfer.provenance.metadata;
    let locate = |legacy, imported| {
        let field = if entry.vna_curves.contains(&transfer.id) { legacy } else { imported };
        let number = metadata.get(field)?.as_u64()?;
        entry.archived_channels().iter().enumerate().position(|(index, _)| {
            entry.archived_channel_number(index).is_some_and(|value| value as u64 == number)
        })
    };
    Some([
        locate("vna_reference_number", "source_reference_number")?,
        locate("vna_channel_number", "source_response_number")?,
    ])
}

fn archived_coherence<'a>(
    snapshot: &'a Snapshot, entry: &DatasetEntry, [reference, response]: [usize; 2],
) -> Option<&'a CurveData> {
    let curve = foundation::stored(snapshot, entry, TraceKind::Coherence, response, Some(reference))?;
    matches!(&curve.data, CurveData::Real { x, .. } if x.len() >= 2).then_some(&curve.data)
}

fn attach_coherence(curve: &mut WorkspaceCurve, coherence: Option<Profile>) -> Result<()> {
    if let Some(profile) = coherence {
        curve.provenance.metadata.insert(PROFILE_KEY.into(), serde_json::to_value(profile)?);
    }
    Ok(())
}

fn prepare_stored_transfer(
    snapshot: &Snapshot, dataset: u64, id: u64, fallback_coherence: bool, cancel: &AtomicBool,
) -> Result<WorkspaceCurve> {
    let unavailable = || Error::Invalid("所选存档传递率已关闭".into());
    let entry = snapshot
        .datasets
        .iter()
        .find(|entry| entry.id == dataset)
        .ok_or_else(unavailable)?;
    let source = DerivationSource::StoredTransfer { dataset, id };
    let label = snapshot
        .stored_transfer_choices(entry)
        .into_iter()
        .find_map(|(candidate, label)| (candidate == source).then_some(label))
        .ok_or_else(unavailable)?;
    let mut curve = snapshot
        .workspace
        .curves
        .iter()
        .find(|curve| curve.id == id)
        .ok_or_else(unavailable)?
        .clone();
    if let Some(pair) = archive_pair(entry, &curve) {
        let coherence = match archived_coherence(snapshot, entry, pair) {
            Some(CurveData::Real { x, y }) => Some(Profile::from_samples(
                Source::Archived, x.iter().copied().zip(y).filter_map(|(f, value)| value.map(|v| (f, v))),
            )),
            _ if fallback_coherence => {
                let keys = pair.map(|index| vna_formats::project::AnalysisChannelKey {
                    dataset,
                    channel: entry.archived_channels()[index].clone(),
                });
                snapshot.time_pair_input(&keys, true)
                    .and_then(|input| crate::runtime::workspace_pair_coherence(&input, cancel))
            }
            _ => None,
        };
        attach_coherence(&mut curve, coherence)?;
    }
    ArchivedGains::new(entry).apply(&mut curve)?;
    let scale = crate::plot_data::archived_scale(&curve, true);
    curve.unit = crate::plot_data::archived_unit(&curve, true).to_owned();
    if scale != 1. {
        if let CurveData::Complex { y, .. } = &mut curve.data {
            y.iter_mut().flatten().for_each(|value| *value *= scale);
        }
    }
    curve.provenance.metadata.remove("legacy_display_si_scale");
    curve.name = label;
    curve.provenance.parent_ids = vec![id];
    curve.provenance.source_files = vec![entry.source.to_string_lossy().into_owned()];
    curve.provenance.analysis_options = Some(entry.options.clone());
    Ok(curve)
}

fn prepare_ratio(
    snapshot: &Snapshot,
    base: DatasetInput,
    response: DatasetInput,
    cancel: &AtomicBool,
) -> Result<WorkspaceCurve> {
    let power = snapshot.archived_power_choices();
    let label = |source| {
        power
            .iter()
            .find(|choice| choice.source == source)
            .map(|choice| choice.label.as_str())
    };
    let (Some(base_label), Some(response_label)) = (label(base), label(response)) else {
        return Err(Error::Invalid("所选自谱已关闭".into()));
    };
    if !(2..=24).contains(&power.len()) || base == response {
        return Err(Error::Invalid("请选择两条不同的存档自谱".into()));
    }
    let mut temporary = Workspace::default();
    let ids = temporary.add_curves(vec![
        prepare_input(snapshot, base, TraceKind::Psd, cancel)?,
        prepare_input(snapshot, response, TraceKind::Psd, cancel)?,
    ])?;
    let id = temporary
        .execute(Command::PsdTransfer {
            base: ids[0],
            response: ids[1],
            name: format!("PSD比值 | {base_label}->{response_label}"),
        })?
        .ok_or_else(|| Error::Invalid("未生成 PSD 比值传递率".into()))?;
    let mut curve = temporary.curve(id)?.clone();
    curve.provenance.parent_ids.clear();
    Ok(curve)
}

pub(crate) fn prepare_input(
    snapshot: &Snapshot,
    source: DatasetInput,
    trace: TraceKind,
    cancel: &AtomicBool,
) -> Result<WorkspaceCurve> {
    let choice = snapshot
        .workspace_input_choices(trace)
        .into_iter()
        .find(|choice| choice.source == source)
        .ok_or_else(|| Error::Invalid("所选通道已关闭或没有此类型的数据".into()))?;
    let entry = snapshot
        .datasets
        .iter()
        .find(|entry| entry.id == source.dataset)
        .ok_or_else(|| Error::Invalid("所选数据源已关闭".into()))?;
    let mut curve = recipe_import::dataset_series(
        snapshot,
        entry,
        source.channel,
        &choice.label,
        trace,
        cancel,
    )?
    .ok_or_else(|| Error::Invalid("所选通道没有可用于换算的数据".into()))?;
    bind_dataset_input(&mut curve, entry, source.channel);
    curve.provenance.metadata.insert("workspace_dataset_input".into(), true.into());
    curve.data.validate()?;
    Ok(curve)
}

pub(crate) fn bind_dataset_input(curve: &mut WorkspaceCurve, entry: &DatasetEntry, channel: usize) {
    let name = &entry.dataset.channel_names[channel];
    curve.provenance.metadata.extend([
        ("analysis_dataset".into(), entry.id.into()),
        ("analysis_channel".into(), name.as_str().into()),
        ("workspace_dataset_input_index".into(), channel.into()),
    ]);
}

fn prepare_time_transfer(
    snapshot: &Snapshot,
    source: DatasetInput,
    cancel: &AtomicBool,
) -> Result<WorkspaceCurve> {
    use vna_formats::project::AnalysisChannelKey;

    let unavailable = || Error::Invalid("所选时程通道对已关闭或无法计算传递率".into());
    let choice = snapshot
        .workspace_time_transfer_choices()
        .into_iter()
        .find(|choice| choice.source == source)
        .ok_or_else(unavailable)?;
    let entry = snapshot
        .datasets
        .iter()
        .find(|entry| entry.id == source.dataset)
        .ok_or_else(unavailable)?;
    let keys = [0, source.channel].map(|channel| AnalysisChannelKey {
        dataset: source.dataset,
        channel: entry.dataset.channel_names[channel].clone(),
    });
    let input = snapshot
        .selected_transfer_input(&keys)
        .ok_or_else(unavailable)?;
    let spectrum =
        crate::runtime::workspace_time_transfer(&input, cancel).ok_or_else(unavailable)?;
    let analysis = entry.analysis.as_ref().ok_or_else(unavailable)?;
    let reference_unit = &analysis.channels[0].source_unit;
    let response_unit = &analysis.channels[source.channel].source_unit;
    let mut curve = WorkspaceCurve {
        id: 0,
        name: choice.label,
        trace: TraceKind::Frf,
        unit: format!("{response_unit}/{reference_unit}"),
        data: CurveData::complex(ComplexCurve {
            x: spectrum.frequencies,
            y: spectrum.values,
        }),
        provenance: Provenance {
            description: "时程 Welch 传递率".into(),
            source_files: vec![entry.source.to_string_lossy().into_owned()],
            analysis_options: Some(entry.options.clone()),
            metadata: [
                ("analysis_dataset".into(), source.dataset.into()),
                ("analysis_channel".into(), keys[1].channel.as_str().into()),
                ("transfer_source".into(), "time".into()),
            ]
            .into(),
            ..Default::default()
        },
        nonpositive_clipped: false,
    };
    attach_coherence(&mut curve, spectrum.coherence)?;
    Ok(curve)
}
