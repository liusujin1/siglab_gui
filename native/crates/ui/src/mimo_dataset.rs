use std::{
    borrow::Cow,
    sync::atomic::{AtomicBool, Ordering},
};
use vna_core::{
    analysis::AnalysisOptions,
    coupling::{self, Evaluation, Model, TargetPair},
    curves::ComplexCurve,
    dsp::{self, Window},
    filter,
    ground::RealCurve,
    traces::TraceKind,
    units,
    workspace::{CurveData, Provenance, WorkspaceCurve},
    Dataset, Error, Result,
};

use crate::{
    foundation::stored,
    plot_data::ArchivedGains,
    runtime::{DatasetEntry, MimoDatasetPsd, Snapshot},
};

#[path = "mimo_dataset_power.rs"]
mod power;

fn sampled_channel(entry: &DatasetEntry, channel: usize) -> Option<usize> {
    let name = entry.archived_channels().get(channel)?;
    entry
        .dataset
        .channel_names
        .iter()
        .position(|item| item == name)
}

fn archive<'a>(
    view: &'a Snapshot,
    entry: &DatasetEntry,
    channel: usize,
) -> Option<(&'a WorkspaceCurve, f64)> {
    if let Some(bins) = stored(view, entry, TraceKind::Autospectrum, channel, None) {
        let metadata = &bins.provenance.metadata;
        if let Some(rbw) = metadata
            .get("stored_rbw_hz")
            .or_else(|| metadata.get("archived_power_rbw_hz"))
            .and_then(serde_json::Value::as_f64)
            .filter(|value| *value > 0. && value.is_finite())
        {
            let correction = if entry
                .dataset
                .metadata
                .get("legacy_yapcor_index")
                .and_then(serde_json::Value::as_u64)
                == Some(2)
            {
                metadata
                    .get("legacy_window_power_correction")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or(1.)
            } else {
                1.
            };
            return Some((bins, correction / rbw));
        }
    }
    stored(view, entry, TraceKind::Psd, channel, None).map(|curve| (curve, 1.))
}

fn amplitude_ratio(source: &str, target: &str) -> Option<f64> {
    let (source, target) = (units::physical(source), units::physical(target));
    (units::canonical(&source.unit) == units::canonical(&target.unit) && source.kind == target.kind)
        .then_some(source.scale / target.scale)
}

fn stored_gain(entry: &DatasetEntry, gains: &ArchivedGains<'_>, name: &str) -> f64 {
    let gain = gains.channel(name);
    if gain != 0. {
        return gain;
    }
    let index = entry
        .dataset
        .channel_names
        .iter()
        .position(|channel| channel == name);
    AnalysisOptions::for_dataset(&entry.dataset)
        .and_then(|options| options.editable_calibrations(&entry.dataset))
        .ok()
        .and_then(|original| original.get(index?).map(|value| value.factor.recip()))
        .unwrap_or(1.)
}

pub(super) fn source_unit(
    view: &Snapshot,
    entry: &DatasetEntry,
    channel: usize,
    from_time: bool,
) -> Option<String> {
    if !from_time {
        if let Some((curve, _)) = archive(view, entry, channel) {
            return if curve.trace == TraceKind::Autospectrum {
                units::density_base(&format!("{}/Hz", curve.unit))
            } else {
                units::density_base(&curve.unit)
            };
        }
    }
    let index = sampled_channel(entry, channel)?;
    if entry.dataset.values.get(index)?.len() < 2 {
        return None;
    }
    Some(entry.options.calibrations.get(index).map_or_else(
        || entry.dataset.units[index].clone(),
        |calibration| calibration.unit.clone(),
    ))
}

pub(super) fn matches_unit(source: &str, target: &str) -> bool {
    amplitude_ratio(source, target).is_some()
}

pub(super) fn curve(
    view: &Snapshot,
    entry: &DatasetEntry,
    channel: usize,
    expected: &str,
    settings: &MimoDatasetPsd,
    cancel: &AtomicBool,
) -> Result<WorkspaceCurve> {
    let name = entry
        .archived_channels()
        .get(channel)
        .ok_or_else(|| Error::Invalid("目标 PSD 通道已不存在".into()))?;
    let source_unit = source_unit(view, entry, channel, settings.from_time).ok_or_else(|| {
        Error::Invalid(format!(
            "{} 缺少可用的 PSD 或时程",
            entry.channel_label(name)
        ))
    })?;
    let unit_gain = amplitude_ratio(&source_unit, expected).ok_or_else(|| {
        Error::Invalid(format!(
            "目标 PSD 单位 {source_unit} 与模型轴单位 {expected} 不符"
        ))
    })?;
    if !settings.scale.is_finite() || settings.block_size < 2 || cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("PSD 计算参数无效或任务已取消".into()));
    }
    let archived = (!settings.from_time)
        .then(|| archive(view, entry, channel))
        .flatten();
    let mut parents = Vec::new();
    let mut analysis_options = None;
    let data = if let Some((source, bandwidth_gain)) = archived {
        let CurveData::Real { x, y } = &source.data else {
            return Err(Error::Invalid("数据集存档 PSD 必须为实数".into()));
        };
        let gain = stored_gain(entry, &ArchivedGains::new(entry), name);
        parents.push(source.id);
        positive(
            x.iter()
                .copied()
                .zip(y.iter().map(|value| value.unwrap_or(f64::NAN))),
            settings.scale * unit_gain * gain,
            bandwidth_gain,
        )
    } else {
        let index = sampled_channel(entry, channel)
            .ok_or_else(|| Error::Invalid("目标通道缺少时程".into()))?;
        let (psd, options) = from_time(entry, index, settings, cancel)?;
        analysis_options = Some(options);
        positive(psd.x.into_iter().zip(psd.y), settings.scale * unit_gain, 1.)
    };
    if data.x.len() < 2 {
        return Err(Error::Invalid(format!(
            "{} 的有效 PSD 频点不足",
            entry.channel_label(name)
        )));
    }
    let file = entry
        .source
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(&entry.dataset.title);
    Ok(WorkspaceCurve {
        id: 0,
        name: format!("{file} · {}", entry.channel_label(name)),
        trace: TraceKind::Psd,
        unit: units::density(expected),
        data: CurveData::real(data),
        provenance: Provenance {
            parent_ids: parents,
            source_files: vec![entry.source.to_string_lossy().into_owned()],
            analysis_options,
            ..Default::default()
        },
        nonpositive_clipped: false,
    })
}

fn from_time(
    entry: &DatasetEntry,
    index: usize,
    settings: &MimoDatasetPsd,
    cancel: &AtomicBool,
) -> Result<(RealCurve, AnalysisOptions)> {
    let mut recording_options = entry.options.clone();
    if settings.time_window_seconds.is_some() {
        recording_options.time_window_seconds = settings.time_window_seconds;
    }
    if entry.requires_recording_spectra(&recording_options) {
        recording_options.block_size = settings.block_size;
        recording_options.filter = settings.filter.clone();
        recording_options.method = vna_core::analysis::SpectralMethod::Workbench;
        recording_options.quantity = vna_core::ground::Quantity::Original;
        recording_options.correlations = false;
        recording_options.trim_filter_edges = true;
        recording_options.calibrations = recording_options.editable_calibrations(&entry.dataset)?;
        recording_options.calibrations[index].factor =
            power::series_factor(recording_options.calibrations[index].factor);
        let full = crate::runtime::recording_analysis(entry, &recording_options, cancel)?;
        return Ok((RealCurve { x: full.frequencies, y: full.channels[index].psd.clone() }, recording_options));
    }
    let (dataset, mut options) = time_window(entry, settings, cancel)?;
    let values = filtered_signal(&dataset, &options, index)?;
    let block = settings.block_size.min(values.len());
    let (x, y) = if block < values.len() {
        let estimate = dsp::welch(
            &values,
            &values,
            dataset.sample_rate,
            block,
            0.,
            Window::HannPeriodic,
            true,
        )?;
        (estimate.frequencies, estimate.response_psd)
    } else {
        dsp::periodogram(&values, dataset.sample_rate, Window::Boxcar, true)?
    };
    options.quantity = vna_core::ground::Quantity::Original;
    Ok((RealCurve { x, y }, options))
}

fn time_window<'a>(
    entry: &'a DatasetEntry,
    settings: &MimoDatasetPsd,
    cancel: &AtomicBool,
) -> Result<(Cow<'a, Dataset>, AnalysisOptions)> {
    let mut dataset = Cow::Borrowed(entry.dataset.as_ref());
    let mut options = entry.options.clone();
    let count = dataset.values.first().map_or(0, Vec::len);
    if let Some(seconds) = settings.time_window_seconds {
        if dataset.metadata.contains_key("recording_source") {
            let range = vna_formats::recording::sample_range_from_seconds(&dataset, seconds)?;
            let cached_start = dataset
                .metadata
                .get("recording_sample_start")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            if range.start >= cached_start && range.end <= cached_start.saturating_add(count as u64)
            {
                options.sample_start = (range.start - cached_start) as usize;
                options.sample_end = Some((range.end - cached_start) as usize);
            } else {
                let data = vna_formats::recording::load_recording_range(
                    &entry.source,
                    range.start,
                    range.end,
                    cancel,
                    &mut |_, _| {},
                )?;
                if data.channel_names != dataset.channel_names
                    || data.sample_rate != dataset.sample_rate
                    || data.metadata.get("recording_start_unix_ns")
                        != dataset.metadata.get("recording_start_unix_ns")
                {
                    return Err(Error::Invalid(
                        "记录源的采样或通道信息已变化，请重新导入".into(),
                    ));
                }
                dataset = Cow::Owned(data);
                options.sample_start = 0;
                options.sample_end = None;
            }
        } else {
            let [start, end] = seconds;
            let sample = |time, inclusive| {
                let mut range = 0..count;
                while range.start < range.end {
                    let middle = range.start + (range.end - range.start) / 2;
                    let at = dataset.time_origin_seconds() + middle as f64 / dataset.sample_rate;
                    if at < time || (inclusive && at == time) {
                        range.start = middle + 1;
                    } else {
                        range.end = middle;
                    }
                }
                range.start
            };
            options.sample_start = start.map_or(0, |time| sample(time, false));
            options.sample_end = end.map(|time| sample(time, true));
        }
        options.time_window_seconds = Some(seconds);
    }
    options.block_size = settings.block_size;
    options.filter = settings.filter.clone();
    Ok((dataset, options))
}

fn filtered_signal(dataset: &Dataset, options: &AnalysisOptions, index: usize) -> Result<Vec<f64>> {
    let raw = &dataset.values[index];
    let end = options.sample_end.unwrap_or(raw.len()).min(raw.len());
    let raw = raw
        .get(options.sample_start..end)
        .filter(|values| values.len() >= 2)
        .ok_or_else(|| Error::Invalid("目标 PSD 时程区间不足两个样本".into()))?;
    let calibration = options
        .calibrations
        .get(index)
        .map_or(1., |calibration| calibration.factor);
    let calibration = power::series_factor(calibration);
    let filtered = filter::apply(raw, dataset.sample_rate, &options.filter)?;
    let trim = filtered.trim_samples;
    Ok(filtered.values[trim..filtered.values.len() - trim]
        .iter()
        .map(|value| value * calibration)
        .collect())
}

fn time_pairs(
    entry: &DatasetEntry,
    indices: [usize; 3],
    model: &Model,
    settings: &MimoDatasetPsd,
    cancel: &AtomicBool,
) -> Result<Option<[TargetPair; 6]>> {
    let [Some(x), Some(y), Some(z)] = indices.map(|channel| sampled_channel(entry, channel)) else {
        return Ok(None);
    };
    let mut options = entry.options.clone();
    if settings.time_window_seconds.is_some() {
        options.time_window_seconds = settings.time_window_seconds;
    }
    if entry.requires_recording_spectra(&options) {
        options.block_size = settings.block_size;
        options.filter = settings.filter.clone();
        let calibrations = options.editable_calibrations(&entry.dataset)?;
        let mut selected = [(0, 0.); 3];
        for ((axis, index), target) in selected.iter_mut().zip([x, y, z]).zip(&model.output_units) {
            let calibration = &calibrations[index];
            let Some(ratio) = amplitude_ratio(&calibration.unit, target) else { return Ok(None); };
            *axis = (index, settings.scale * ratio * power::series_factor(calibration.factor));
        }
        let (reader, range) = crate::runtime::recording_spectra_source(entry, &options, cancel)?;
        return vna_core::analysis::recording_target_pairs(
            &options, range, entry.dataset.sample_rate, entry.dataset.channel_names.len(),
            selected, settings.from_time, crate::runtime::recording_samples(reader, cancel), cancel,
        );
    }
    let (data, options) = time_window(entry, settings, cancel)?;
    let start = options.sample_start;
    let count = data.values[x].len();
    if options
        .sample_end
        .unwrap_or(count)
        .min(count)
        .saturating_sub(start)
        < 8
    {
        return Ok(None);
    }
    let mut signals = [Vec::new(), Vec::new(), Vec::new()];
    for ((signal, index), target_unit) in signals.iter_mut().zip([x, y, z]).zip(&model.output_units)
    {
        let source_unit = options
            .calibrations
            .get(index)
            .map_or(data.units[index].as_str(), |cal| &cal.unit);
        let Some(ratio) = amplitude_ratio(source_unit, target_unit) else {
            return Ok(None);
        };
        *signal = filtered_signal(&data, &options, index)?;
        for value in signal {
            *value *= settings.scale * ratio;
        }
    }
    coupling::time_target_pairs(
        &signals,
        data.sample_rate,
        settings.block_size,
        settings.from_time,
        cancel,
    )
}

fn stored_pairs(
    view: &Snapshot,
    entry: &DatasetEntry,
    axes: [usize; 3],
    model: &Model,
    diagonals: [&WorkspaceCurve; 3],
    settings: &MimoDatasetPsd,
) -> Result<Option<([TargetPair; 6], Vec<u64>)>> {
    let gains = ArchivedGains::new(entry);
    let mut parents = Vec::new();
    let mut pairs = Vec::with_capacity(6);
    for (row, &left) in axes.iter().enumerate() {
        let left_name = &entry.archived_channels()[left];
        for (column, &right) in axes[..=row].iter().enumerate() {
            if column == row {
                let diagonal = diagonals[row].data.as_real()?;
                pairs.push(TargetPair {
                    primary: ComplexCurve {
                        x: diagonal.x,
                        y: diagonal
                            .y
                            .into_iter()
                            .map(num_complex::Complex64::from)
                            .collect(),
                    },
                    reverse: None,
                });
                continue;
            }
            let read_pair = |response, reference| {
                let curve = stored(
                    view,
                    entry,
                    TraceKind::CrossSpectrum,
                    response,
                    Some(reference),
                )?;
                let CurveData::Complex { x, y } = &curve.data else {
                    return None;
                };
                let metadata = &curve.provenance.metadata;
                let rbw = metadata
                    .get("archived_power_rbw_hz")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|value| *value > 0.)
                    .unwrap_or(1.);
                let right_name = &entry.archived_channels()[right];
                let reference_unit = metadata
                    .get("vna_reference_unit")
                    .or_else(|| metadata.get("source_reference_unit"))
                    .and_then(serde_json::Value::as_str)?;
                let response_unit = metadata
                    .get("vna_response_unit")
                    .or_else(|| metadata.get("source_response_unit"))
                    .and_then(serde_json::Value::as_str)?;
                let (reference_axis, response_axis) = if reference == left {
                    (row, column)
                } else {
                    (column, row)
                };
                let ratio = amplitude_ratio(reference_unit, &model.output_units[reference_axis])?
                    * amplitude_ratio(response_unit, &model.output_units[response_axis])?;
                let factor = stored_gain(entry, &gains, left_name)
                    * stored_gain(entry, &gains, right_name)
                    * settings.scale.powi(2)
                    * ratio
                    / rbw;
                let (x, y): (Vec<_>, Vec<_>) = x
                    .iter()
                    .copied()
                    .zip(y)
                    .filter_map(|(f, value)| {
                        let value = value.as_ref()? * factor;
                        (f.is_finite() && f > 0. && value.re.is_finite() && value.im.is_finite())
                            .then_some((f, value))
                    })
                    .unzip();
                (x.len() >= 2).then_some((ComplexCurve { x, y }, curve.id))
            };
            // The stored key is reference -> response, which defines the Python matrix row and column.
            let forward = read_pair(right, left);
            let reverse = read_pair(left, right);
            let (primary, reverse) = match (forward, reverse) {
                (Some((primary, id)), reverse) => {
                    parents.push(id);
                    let reverse = reverse.map(|(curve, id)| {
                        parents.push(id);
                        curve
                    });
                    (primary, reverse)
                }
                (None, Some((mut primary, id))) => {
                    parents.push(id);
                    primary.y.iter_mut().for_each(|value| *value = value.conj());
                    (primary, None)
                }
                (None, None) => return Ok(None),
            };
            pairs.push(TargetPair { primary, reverse });
        }
    }
    Ok(pairs.try_into().ok().map(|pairs| (pairs, parents)))
}

pub(super) fn correlated(
    view: &Snapshot,
    entry: &DatasetEntry,
    model: &Model,
    axes: [usize; 3],
    diagonals: [&WorkspaceCurve; 3],
    settings: &MimoDatasetPsd,
    floor: f64,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(usize, usize),
) -> Result<Option<(Evaluation, Vec<u64>)>> {
    let (pairs, parents) = match time_pairs(entry, axes, model, settings, cancel) {
        Ok(Some(pairs)) => (pairs, Vec::new()),
        Err(error) if cancel.load(Ordering::Relaxed) => return Err(error),
        _ => match stored_pairs(view, entry, axes, model, diagonals, settings)? {
            Some(pairs) => pairs,
            None => return Ok(None),
        },
    };
    let mut result = coupling::evaluate_target_pairs(
        model,
        diagonals.map(|curve| curve.data.axis()),
        &pairs,
        floor,
        cancel,
        progress,
    )?;
    result.psd_sources = diagonals.iter().map(|curve| curve.name.clone()).collect();
    Ok(Some((result, parents)))
}

fn positive(values: impl Iterator<Item = (f64, f64)>, gain: f64, density: f64) -> RealCurve {
    let (x, y) = values
        .filter_map(|(frequency, sample)| {
            power::positive_psd(frequency, sample, gain, density).map(|power| (frequency, power))
        })
        .unzip();
    RealCurve { x, y }
}

#[cfg(test)]
mod tests {
    use super::*;
    use num_complex::Complex64;
    use std::{collections::BTreeMap, sync::Arc};
    use vna_core::{coupling::pair_matrix, workspace::Document};

    #[test]
    fn mimo_archived_cross_spectra_convert_units_and_keep_pair_direction() {
        let frequencies = vec![10., 20.];
        let unit = "mm/s^2";
        let names = vec!["X".into(), "Y".into(), "Z".into()];
        let archive = |id, reference, response, value| WorkspaceCurve {
            id,
            name: format!("{reference} -> {response}"),
            trace: TraceKind::CrossSpectrum,
            unit: format!("{unit}*{unit}"),
            data: CurveData::Complex {
                x: frequencies.clone(),
                y: vec![Some(value); 2],
            },
            provenance: Provenance {
                metadata: BTreeMap::from([
                    (
                        "source_reference_number".into(),
                        serde_json::json!(reference),
                    ),
                    ("source_response_number".into(), serde_json::json!(response)),
                    ("source_reference_unit".into(), unit.into()),
                    ("source_response_unit".into(), unit.into()),
                    ("archived_power_rbw_hz".into(), 10.into()),
                ]),
                ..Default::default()
            },
            nonpositive_clipped: false,
        };
        let curves = vec![
            archive(1, 1, 2, Complex64::new(0., 5.)),
            archive(2, 2, 1, Complex64::new(0., -15.)),
            archive(3, 3, 1, Complex64::new(0., 10.)),
            archive(4, 2, 3, Complex64::new(10., 0.)),
        ];
        let dataset = Arc::new(Dataset {
            title: "存档".into(),
            sample_rate: 40.,
            channel_names: names.clone(),
            units: vec![unit.into(); 3],
            values: vec![vec![0., 0.]; 3],
            metadata: Default::default(),
        });
        let entry = DatasetEntry {
            id: 1,
            source: "archive.h5".into(),
            dataset,
            options: Default::default(),
            analysis: None,
            frame: None,
            measurement: None,
            session: Default::default(),
            imported: None,
            notes: String::new(),
            readme: None,
            attached_lower: Vec::new(),
            vna_curves: Vec::new(),
            archived_spectra: vec![1, 2, 3, 4],
            source_curve_ids: Vec::new(),
            recorded_vna: None,
        };
        let mut view = Snapshot::default();
        view.workspace = Arc::new(Document {
            curves,
            ..Default::default()
        });
        let model = Model {
            format: "pythonvna-native-coupling".into(),
            version: 2,
            title: "目标".into(),
            input_names: names.clone(),
            output_names: names,
            input_units: vec!["m/s^2".into(); 3],
            output_units: vec!["m/s^2".into(); 3],
            source_analysis: None,
            options: Default::default(),
            estimate: None,
            imported_transfer: None,
            transfer_sources: Vec::new(),
            magnitude_only: Vec::new(),
        };
        let diagonal = WorkspaceCurve {
            id: 0,
            name: "目标".into(),
            trace: TraceKind::Psd,
            unit: units::density("m/s^2"),
            data: CurveData::Real {
                x: frequencies,
                y: vec![Some(1.); 2],
            },
            provenance: Default::default(),
            nonpositive_clipped: false,
        };
        let settings = MimoDatasetPsd {
            scale: 2.,
            from_time: false,
            block_size: 16,
            filter: Default::default(),
            time_window_seconds: None,
        };
        let (pairs, parents) =
            stored_pairs(&view, &entry, [0, 1, 2], &model, [&diagonal; 3], &settings)
                .unwrap()
                .unwrap();
        assert_eq!(parents.len(), 4);
        let matrix = pair_matrix(&pairs, 15.);
        assert!((matrix[0][1] - Complex64::new(0., 4e-6)).norm() < 1e-18);
        assert!((matrix[0][2] - Complex64::new(0., -4e-6)).norm() < 1e-18);
        assert!((matrix[1][2] - Complex64::new(4e-6, 0.)).norm() < 1e-18);
    }
}
