use crate::runtime::DatasetEntry;
use serde::Deserialize;
use vna_core::{
    analysis,
    curves::{self, DerivationOptions},
    ground::RealCurve,
    traces::TraceKind,
    units,
    workspace::{CurveData, DerivationPsdBasis, Document, WorkspaceCurve},
    Result,
};

const RECIPE_MEASURED_INPUT: &str = "recipe_measured_input";

#[derive(serde::Deserialize, serde::Serialize)]
struct RecipeMeasuredInput {
    time: RealCurve,
    rate: f64,
}

pub(super) fn embed_recipe_input(
    curve: &mut WorkspaceCurve, document: &Document, datasets: &[DatasetEntry],
) -> Result<()> {
    if curve.provenance.metadata.contains_key(RECIPE_MEASURED_INPUT) {
        return Ok(());
    }
    if let Some((time, rate, _)) = measured_input(curve, document, datasets)? {
        curve.provenance.metadata.insert(RECIPE_MEASURED_INPUT.into(),
            serde_json::to_value(RecipeMeasuredInput { time, rate })?);
    }
    Ok(())
}

pub(super) fn measured_input(
    input: &WorkspaceCurve,
    document: &Document,
    datasets: &[DatasetEntry],
) -> Result<Option<(RealCurve, f64, String)>> {
    if input.trace != TraceKind::Psd {
        return Ok(None);
    }
    let Some(unit) = units::density_base(&input.unit) else {
        return Ok(None);
    };
    let metadata = &input.provenance.metadata;
    if let Some(saved) = metadata.get(RECIPE_MEASURED_INPUT) {
        let RecipeMeasuredInput { time, rate } = RecipeMeasuredInput::deserialize(saved)?;
        time.validate()?;
        if time.x.len() < 2 || !rate.is_finite() || rate <= 0. {
            return Err(vna_core::Error::Invalid("配方内嵌时域数据无效".into()));
        }
        return Ok(Some((time, rate, unit)));
    }
    let (entry, channel) = if let (Some(dataset), Some(channel)) = (
        metadata
            .get("analysis_dataset")
            .and_then(serde_json::Value::as_u64),
        metadata
            .get("analysis_channel")
            .and_then(serde_json::Value::as_str),
    ) {
        let Some(entry) = datasets.iter().find(|entry| {
            entry.id == dataset
                && input
                    .provenance
                    .source_files
                    .first()
                    .is_some_and(|path| entry.source.as_os_str() == std::ffi::OsStr::new(path))
        }) else {
            return Ok(None);
        };
        (entry, channel)
    } else {
        let archived = if metadata.contains_key("archive_calibration_gain") {
            match input.provenance.parent_ids.as_slice() {
                [id] => document
                    .curves
                    .iter()
                    .find(|curve| curve.id == *id && curve.trace == TraceKind::Psd),
                _ => None,
            }
        } else {
            Some(input)
        };
        let Some(archived) = archived else {
            return Ok(None);
        };
        let Some(entry) = datasets
            .iter()
            .find(|entry| entry.owns_archive_curve(archived))
        else {
            return Ok(None);
        };
        let metadata = &archived.provenance.metadata;
        let channel = metadata
            .get("vna_channel")
            .and_then(serde_json::Value::as_str)
            .or_else(|| {
                let number =
                    usize::try_from(metadata.get("source_response_number")?.as_u64()?).ok()?;
                entry
                    .archived_channels()
                    .iter()
                    .enumerate()
                    .find(|(index, _)| entry.archived_channel_number(*index) == Some(number))
                    .map(|(_, channel)| channel.as_str())
            });
        let Some(channel) = channel else {
            return Ok(None);
        };
        (entry, channel)
    };
    let Some(index) = entry
        .dataset
        .channel_names
        .iter()
        .position(|name| name == channel)
    else {
        return Ok(None);
    };
    if entry
        .dataset
        .values
        .get(index)
        .map_or(true, |samples| samples.len() < 2)
    {
        return Ok(None);
    }
    let options = input
        .provenance
        .analysis_options
        .as_ref()
        .unwrap_or(&entry.options);
    let target = units::physical(&unit);
    let ratio = |from: &str| {
        let from = units::physical(from);
        (from.kind == target.kind && units::canonical(&from.unit) == units::canonical(&target.unit))
            .then_some(from.scale / target.scale)
    };
    let rate = entry.dataset.sample_rate;
    if let Some(analysis) = entry
        .analysis
        .as_ref()
        .filter(|analysis| analysis.options == *options)
    {
        if let Some(signal) = analysis.channels.get(index) {
            if let Some(gain) = ratio(&signal.unit) {
                return Ok(Some((
                    RealCurve {
                        x: analysis.time_axis.clone(),
                        y: signal.time.iter().map(|sample| sample * gain).collect(),
                    },
                    rate,
                    unit,
                )));
            }
        }
    }
    let (source_unit, mut time) = analysis::calibrated_time(&entry.dataset, options, index)?;
    let Some(gain) = ratio(&source_unit) else {
        return Ok(None);
    };
    time.y.iter_mut().for_each(|sample| *sample *= gain);
    Ok(Some((time, rate, unit)))
}

pub(super) fn result(
    result: &WorkspaceCurve,
    input: &WorkspaceCurve,
    basis: Option<&DerivationPsdBasis>,
    document: &Document,
    datasets: &[DatasetEntry],
) -> Result<Option<WorkspaceCurve>> {
    if result.trace == TraceKind::Time
        && result
            .provenance
            .metadata
            .get("synthetic")
            .and_then(serde_json::Value::as_bool)
            != Some(true)
    {
        return Ok(None);
    }
    let Some(transfer_id) = result.provenance.parent_ids.get(1) else {
        return Ok(None);
    };
    let Some(transfer) = document
        .curves
        .iter()
        .find(|curve| curve.id == *transfer_id && curve.has_transfer_phase())
    else {
        return Ok(None);
    };
    let Some((time, rate, _)) = measured_input(input, document, datasets)? else {
        return Ok(None);
    };
    let unit = if result.trace == TraceKind::Psd {
        units::density_base(&result.unit)
    } else {
        basis.and_then(|basis| units::density_base(&basis.unit))
    };
    let Some(unit) = unit else { return Ok(None) };
    let mut options: DerivationOptions =
        serde_json::from_value(result.provenance.metadata["derivation"].clone())?;
    transfer.apply_edited_transfer_options(&mut options);
    let values = curves::derive_time(&time, rate, &transfer.data.as_transfer()?, &options.for_measured_time())?;
    let mut measured = result.clone();
    measured.trace = TraceKind::Time;
    measured.unit = unit;
    measured.data = CurveData::real(values);
    measured.provenance.metadata.remove("synthetic");
    measured
        .provenance
        .metadata
        .insert("sample_rate_hz".into(), rate.into());
    Ok(Some(measured))
}
