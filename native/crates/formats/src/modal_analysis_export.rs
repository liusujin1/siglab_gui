use super::{analysis_sources::SOURCE_HEADER, Encoder};
use crate::{mat::MatValue, recorded_vna::RecordedSpectra, text::ConditionReadme};
use num_complex::Complex64;
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};
use vna_core::{analysis::Calibration, modal::Measurement, Dataset, Result};

pub struct AnalysisArchiveSource<'a> {
    pub path: &'a Path,
    pub dataset: &'a Dataset,
    pub recorded: &'a RecordedSpectra,
    pub readme: Option<&'a ConditionReadme>,
    pub notes: &'a str,
}

fn array(encoder: &mut Encoder, value: MatValue) -> Result<Value> {
    let MatValue::Numeric {
        real, imaginary, ..
    } = value
    else {
        return Ok(Value::Null);
    };
    let count = real.len();
    if imaginary.is_empty() {
        return encoder.array(&[count], real);
    }
    encoder.array(
        &[count],
        real.into_iter()
            .zip(imaginary)
            .map(|(real, imaginary)| Complex64::new(real, imaginary))
            .collect(),
    )
}

pub(super) fn dataset(
    encoder: &mut Encoder,
    id: usize,
    source: &AnalysisArchiveSource<'_>,
    transfers: &[&Measurement],
) -> Result<Value> {
    let data = source.dataset;
    let header = data.metadata.get(SOURCE_HEADER).unwrap_or(&Value::Null);
    let original_series = header["series"].as_array();
    let calibrations: Vec<Calibration> = data
        .metadata
        .get("channel_calibrations")
        .cloned()
        .map(serde_json::from_value)
        .transpose()?
        .unwrap_or_default();
    let mut channels = BTreeMap::new();
    let mut series = original_series.cloned().unwrap_or_default();
    let mut channel_keys = BTreeMap::new();
    for (index, name) in source.recorded.channel_names().iter().enumerate() {
        let slot = source.recorded.channel_number(index).unwrap_or(index + 1) - 1;
        let original = original_series.and_then(|rows| {
            rows.iter()
                .find(|row| row["channel_index"].as_u64() == Some(slot as u64))
        });
        let key = original
            .and_then(|row| row["channel_key"].as_str())
            .map_or_else(|| format!("ai{slot}"), str::to_owned);
        let sample_index = data
            .channel_names
            .iter()
            .position(|channel| channel == name);
        let archived_calibration = source.recorded.modal_calibration(slot);
        let calibration = sample_index
            .and_then(|position| calibrations.get(position))
            .or(archived_calibration.as_ref());
        let unit = calibration.map_or_else(
            || {
                sample_index
                    .and_then(|position| data.units.get(position))
                    .map_or("", String::as_str)
            },
            |calibration| calibration.unit.as_str(),
        );
        if original_series.is_none() {
            series.push(json!({
                "channel_index": slot, "channel_key": key, "display_name": name,
                "unit": unit, "scale": calibration.map_or(1., |calibration| calibration.factor),
            }));
        }
        if let Some(samples) = source.recorded.modal_raw_samples(slot) {
            channels.insert(key.clone(), array(encoder, samples)?);
        } else if let Some(samples) = sample_index.and_then(|position| data.values.get(position)) {
            channels.insert(
                key.clone(),
                encoder.array(&[samples.len()], samples.clone())?,
            );
        }
        channel_keys.insert(slot, key);
    }
    let series: Vec<_> = series
        .into_iter()
        .map(|mut row| {
            row["dataset_id"] = json!(id);
            json!({"type":"AnalysisSeries","value":row})
        })
        .collect();
    let mut spectra = BTreeMap::<_, BTreeMap<String, Value>>::new();
    for (field, left, right, values) in source.recorded.modal_arrays() {
        let Some(left_key) = channel_keys.get(&left) else {
            continue;
        };
        let (slot, key) = match right {
            Some(right) => {
                let Some(right_key) = channel_keys.get(&right) else {
                    continue;
                };
                (
                    format!("{left}:{right}"),
                    format!("{left_key}->{right_key}"),
                )
            }
            None => (left.to_string(), left_key.clone()),
        };
        let key = header["spectrum_keys"][field][slot]
            .as_str()
            .map(str::to_owned)
            .unwrap_or(key);
        spectra
            .entry(field)
            .or_default()
            .insert(key, array(encoder, values)?);
    }
    let mut metadata = header
        .get("metadata")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| {
            let mut metadata = json!({"notes": source.notes});
            if let Some(index) = data.metadata.get("legacy_yapcor_index") {
                metadata["legacy_yapcor_index"] = index.clone();
            }
            metadata
        });
    let warnings: BTreeMap<_, _> = transfers
        .iter()
        .filter(|source| !source.mass_warning.is_empty())
        .map(|source| (&source.force_key, &source.mass_warning))
        .collect();
    if let Some(warning) = warnings.values().next() {
        if metadata.get("native_modal_amplitude_warning").is_none() {
            metadata["native_modal_amplitude_warning"] = json!(warning);
        }
        if metadata.get("native_modal_amplitude_warnings").is_none() {
            metadata["native_modal_amplitude_warnings"] = json!(warnings);
        }
    }
    let fallback = header["notes_fallback"]
        .as_str()
        .or_else(|| data.metadata.get("notes").and_then(Value::as_str))
        .unwrap_or(source.notes);
    let readme = source.readme;
    let (time, frequency) = source.recorded.modal_axes();
    let fields = json!({
        "id": id, "name": data.title,
        "sample_rate": header["sample_rate"].as_f64().unwrap_or(data.sample_rate),
        "readme_text": readme.map_or("", |readme| readme.text.as_str()),
        "condition_number": readme.and_then(|readme| readme.number.as_deref()),
        "condition_text": readme.and_then(|readme| readme.condition.as_deref()).unwrap_or(""),
        "notes_fallback": fallback,
        "rbw_hz": header["rbw_hz"].as_f64().or_else(|| data.metadata.get("stored_rbw_hz")?.as_f64()).unwrap_or(0.),
        "wincor": header["wincor"].as_f64().or_else(|| data.metadata.get("legacy_recorded_window_correction")?.as_f64()).unwrap_or(1.),
    });
    let mut fields = fields.as_object().cloned().ok_or_else(super::invalid)?;
    fields.insert("path".into(), json!({"type":"path","value":source.path}));
    if let Some(path) = readme.and_then(|readme| readme.path.as_ref()) {
        fields.insert("readme_path".into(), json!({"type":"path","value":path}));
    }
    fields.insert("metadata".into(), encoder.value(&metadata));
    fields.insert("series".into(), json!({"type":"list","value":series}));
    fields.insert("channels".into(), encoder.object(channels));
    for (field, flag, axis) in [
        ("time_s", "empty_time", time),
        ("frequency_hz", "empty_frequency", frequency),
    ] {
        let value = if header[flag].as_bool() == Some(true) {
            encoder.array::<f64>(&[0], Vec::new())?
        } else {
            array(encoder, axis)?
        };
        fields.insert(field.into(), value);
    }
    for (field, values) in spectra {
        fields.insert(field.into(), encoder.object(values));
    }
    Ok(json!({"type":"AnalysisDataset","value":fields}))
}
