use super::{amplitude_warning, file_key, invalid, Autospectrum, FileOptions, FileOptionsMap};
use crate::point_map::channel_number;
use num_complex::Complex64;
use serde_json::Value;
use vna_core::{modal::Measurement, Result};

fn series<'a>(dataset: &'a Value, key: &str) -> Option<&'a Value> {
    let label = dataset["metadata"]["legacy_channels"][key]["label"].as_str();
    dataset["series"].as_array()?.iter().find(|row| {
        row["channel_key"] == key
            || label
                .is_some_and(|label| row["channel_key"] == label || row["display_name"] == label)
    })
}

pub(super) fn endpoint(dataset: &Value, key: &str) -> (String, f64) {
    let (fields, unit, scale) = if let Some(series) = series(dataset, key) {
        (series, "unit", "scale")
    } else {
        (
            &dataset["metadata"]["legacy_channels"][key],
            "eu_string",
            "euscale_fac",
        )
    };
    (
        fields[unit].as_str().unwrap_or("").into(),
        fields[scale].as_f64().unwrap_or(1.),
    )
}

pub(super) fn response_number(dataset: &Value, response: &str) -> Option<usize> {
    let legacy = dataset["metadata"]["legacy_channels"].as_object();
    let mut channels = dataset["series"].as_array().into_iter().flatten();
    let canonical = channel_number(response);
    if let Some(channel) = channels.clone().find_map(|row| {
        let number = usize::try_from(row["channel_index"].as_u64()?)
            .ok()?
            .checked_add(1)?;
        let mut aliases = legacy
            .into_iter()
            .flat_map(|entries| entries.iter())
            .filter_map(|(key, entry)| {
                let label = entry["label"].as_str()?;
                (row["channel_key"] == label || row["display_name"] == label)
                    .then_some(key.as_str())
            })
            .peekable();
        let matches = row["channel_key"] == response
            || if aliases.peek().is_none() {
                canonical == Some(number)
            } else {
                aliases.any(|key| key == response)
            };
        matches.then_some(number)
    }) {
        return Some(channel);
    }
    canonical.filter(|number| {
        !channels.any(|row| row["channel_index"].as_u64() == Some(*number as u64 - 1))
    })
}

pub(super) fn read_autospectra(datasets: &[Value]) -> Result<Vec<Autospectrum>> {
    let mut sources = Vec::new();
    let mut bins = 0usize;
    let mut seen = std::collections::BTreeSet::new();
    for dataset in datasets {
        let (Some(path), Some(spectra)) = (
            dataset["path"].as_str(), dataset["autospectrum"].as_object(),
        ) else { continue };
        if spectra.is_empty() { continue; }
        let frequency: Vec<f64> = serde_json::from_value(dataset["frequency_hz"].clone())?;
        for (key, values) in spectra {
            let channel = autospectrum_number(dataset, key);
            let (Some(channel), Some(values)) = (channel, values.as_array()) else { continue };
            let count = frequency.len().min(values.len());
            if count == 0 || channel == 0 || !seen.insert((file_key(path), channel)) { continue; }
            bins = bins.checked_add(count).filter(|count| *count <= vna_core::modal::MAX_MODAL_VALUES).ok_or_else(invalid)?;
            if sources.len() >= 256 { return Err(invalid()); }
            let values = values[..count].iter().map(|value| {
                if let Some(real) = value.as_f64() {
                    return Ok(Some(Complex64::new(real, 0.)));
                }
                serde_json::from_value::<Option<Complex64>>(value.clone()).map_err(Into::into)
            }).collect::<Result<Vec<_>>>()?;
            sources.push(Autospectrum { file_name: path.into(), channel, frequency_hz: frequency[..count].to_vec(), values });
        }
    }
    Ok(sources)
}

pub(super) fn autospectrum_number(dataset: &Value, key: &str) -> Option<usize> {
    let key = key.trim();
    response_number(dataset, key).or_else(|| {
        let normalized = key.to_lowercase();
        let row = dataset["series"].as_array()?.iter().find(|row| {
            ["channel_key", "display_name"].iter().any(|field| row[*field].as_str()
                .is_some_and(|name| name.trim().to_lowercase() == normalized))
        })?;
        usize::try_from(row["channel_index"].as_u64()?).ok()?.checked_add(1)
    }).or_else(|| key.parse::<usize>().ok())
}

pub(super) fn read(
    datasets: &[Value],
    stored_options: &Value,
) -> Result<(Vec<Measurement>, FileOptionsMap)> {
    let mut sources = Vec::new();
    let mut options = FileOptionsMap::new();
    let mut bins = 0usize;
    for dataset in datasets {
        let (Some(path), Some(frfs)) = (dataset["path"].as_str(), dataset["frf"].as_object())
        else {
            continue;
        };
        if frfs.is_empty() {
            continue;
        }
        let stored = &stored_options[path];
        let settings = FileOptions {
            force_key: stored["force_key"]
                .as_str()
                .filter(|key| !key.is_empty())
                .map(str::to_owned),
            force_unit: stored["force_unit"]
                .as_str()
                .filter(|unit| {
                    stored["force_unit_auto"].as_bool() != Some(true)
                        && matches!(*unit, "N" | "kN" | "mN")
                })
                .map(str::to_owned),
            force_factor: stored["force_factor"].as_f64().unwrap_or(1.),
            response_unit: stored["response_unit"]
                .as_str()
                .filter(|unit| vna_core::units::motion(unit).is_some())
                .map(str::to_owned),
            response_factor: stored["response_factor"].as_f64().unwrap_or(1.),
            force_axis: ["X", "Y", "Z"]
                .iter()
                .position(|axis| stored["force_axis"] == *axis),
            phase_reference: None,
        };
        if settings != FileOptions::default() {
            options.insert(file_key(path), settings);
        }
        let frequency: Vec<f64> = serde_json::from_value(dataset["frequency_hz"].clone())?;
        let mut warnings = std::collections::BTreeMap::new();
        for (pair, values) in frfs {
            let Some((force, response)) = pair.split_once("->") else {
                continue;
            };
            let Some(number) = response_number(dataset, response) else {
                continue;
            };
            bins = bins
                .checked_add(frequency.len())
                .filter(|count| *count <= vna_core::modal::MAX_MODAL_VALUES)
                .ok_or_else(invalid)?;
            if sources.len() >= 256 {
                return Err(invalid());
            }
            if !warnings.contains_key(force) {
                warnings.insert(force, amplitude_warning(dataset, force)?);
            }
            let (response_unit, response_factor) = endpoint(dataset, response);
            let (force_unit, force_factor) = endpoint(dataset, force);
            sources.push(Measurement {
                label: pair.clone(),
                file_name: path.into(),
                point: String::new(),
                axis: 0,
                coordinates: [0.; 3],
                force_key: force.into(),
                response_key: format!("ai{}", number - 1),
                frequency_hz: frequency.clone(),
                values: serde_json::from_value(values.clone())?,
                coherence: dataset["coherence"]
                    .get(pair)
                    .map(|v| serde_json::from_value(v.clone()))
                    .transpose()?
                    .unwrap_or_default(),
                response_unit,
                response_factor,
                force_unit,
                force_factor,
                force_axis: None,
                mass_warning: warnings[force].clone(),
            });
        }
    }
    Ok((sources, options))
}
