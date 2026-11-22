use crate::{
    legacy_vna::{numeric, structure},
    mat::{self, AnalysisSource, MatValue},
    text::ConditionReadme,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use vna_core::{workspace::WorkspaceCurve, Dataset, Result};

pub struct AnalysisDataset {
    pub path: PathBuf,
    pub dataset: Dataset,
    pub curves: Vec<WorkspaceCurve>,
    pub recorded: Option<Arc<crate::recorded_vna::RecordedSpectra>>,
    pub readme: ConditionReadme,
    pub notes: String,
}

const MAX_CHANNELS: usize = 256;
pub(super) const SOURCE_HEADER: &str = "modal_session_source_header";

#[path = "modal_spectrum_convention.rs"]
mod spectrum_convention;

fn string<'a>(row: &'a Value, field: &str) -> &'a str {
    row[field].as_str().unwrap_or_default()
}

fn number(value: f64) -> MatValue {
    numeric(vec![value])
}

fn array(value: &Value) -> Result<Vec<f64>> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .map(|sample| {
            if sample.is_null() {
                return Ok(f64::NAN);
            }
            sample.as_f64().ok_or_else(super::invalid)
        })
        .collect()
}

fn spectrum(value: &Value, bins: usize) -> Result<MatValue> {
    let values = value.as_array().ok_or_else(super::invalid)?;
    let count = bins.min(values.len());
    let mut real = Vec::with_capacity(count);
    let mut imaginary = Vec::new();
    for cell in &values[..count] {
        if let Some(pair) = cell.as_array() {
            if pair.len() != 2 {
                return Err(super::invalid());
            }
            if imaginary.is_empty() {
                imaginary.extend(real.iter().map(|value: &f64| if value.is_nan() { f64::NAN } else { 0. }));
            }
            real.push(pair[0].as_f64().ok_or_else(super::invalid)?);
            imaginary.push(pair[1].as_f64().ok_or_else(super::invalid)?);
        } else {
            real.push(cell.as_f64().unwrap_or(f64::NAN));
            if !imaginary.is_empty() {
                imaginary.push(if cell.is_null() { f64::NAN } else { 0. });
            }
        }
    }
    Ok(MatValue::Numeric {
        dims: vec![count, 1],
        real,
        imaginary,
    })
}

fn entries(value: &Value) -> impl Iterator<Item = (&str, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| (key.as_str(), value))
}

pub(super) fn read(list: &Value, cancel: &AtomicBool) -> Result<Vec<AnalysisDataset>> {
    let mut sources = Vec::new();
    for row in list.as_array().into_iter().flatten() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let path = PathBuf::from(string(row, "path"));
        if path.as_os_str().is_empty() {
            return Err(super::invalid());
        }
        if let Some(source) = dataset(row, &path, cancel)? {
            sources.push(source);
        }
    }
    Ok(sources)
}

fn dataset(row: &Value, path: &Path, cancel: &AtomicBool) -> Result<Option<AnalysisDataset>> {
    let mut slots = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    let mut indices = BTreeSet::new();
    for series in row["series"].as_array().into_iter().flatten() {
        let Some(key) = series["channel_key"].as_str().filter(|key| !key.is_empty()) else {
            return Err(super::invalid());
        };
        let index = series["channel_index"]
            .as_u64()
            .filter(|index| *index < MAX_CHANNELS as u64)
            .ok_or_else(super::invalid)? as usize;
        if !indices.insert(index) || slots.insert(key, index).is_some() {
            return Err(super::invalid());
        }
    }
    let series = &row["series"];
    let keys = entries(&row["channels"])
        .chain(entries(&row["autospectrum"]))
        .map(|(key, _)| key)
        .chain(
            ["frf", "coherence", "cross_spectra"]
                .into_iter()
                .flat_map(|field| {
                    entries(&row[field])
                        .filter_map(|(pair, _)| pair.split_once("->"))
                        .flat_map(|(reference, response)| [reference, response])
                }),
        );
    for key in keys {
        if slots.contains_key(key) || aliases.contains_key(key) {
            continue;
        }
        let known = if row["autospectrum"].get(key).is_some() {
            super::python_sources::autospectrum_number(row, key)
        } else {
            super::python_sources::response_number(row, key)
        }
            .and_then(|number| number.checked_sub(1))
            .filter(|index| *index < MAX_CHANNELS);
        if let Some(index) = known.filter(|index| indices.contains(index)) {
            aliases.insert(key, index);
            continue;
        }
        let index = known
            .or_else(|| (0..MAX_CHANNELS).find(|index| !indices.contains(index)))
            .ok_or_else(super::invalid)?;
        indices.insert(index);
        slots.insert(key, index);
    }
    let Some(last) = indices.last() else {
        return Ok(None);
    };
    let mut single = vec![BTreeMap::new(); last + 1];
    let frequency = array(&row["frequency_hz"])?;
    let bins = frequency.len();
    let time = array(&row["time_s"])?;
    let rate = row["sample_rate"]
        .as_f64()
        .filter(|rate| *rate >= 0.)
        .ok_or_else(super::invalid)?;
    let slot_for = |key: &str| slots.get(key).or_else(|| aliases.get(key)).copied();
    let mut labels = BTreeSet::new();
    let mut sample_count = None;
    let uniform_time = rate > 0. && time.first().map_or(true, |origin| {
        time.iter().enumerate().all(|(index, value)| {
            (value - (origin + index as f64 / rate)).abs() <= 1e-6 / rate
        })
    });
    for (key, slot) in &slots {
        let channel = series
            .as_array()
            .into_iter()
            .flatten()
            .find(|series| series["channel_key"] == *key);
        let (unit, scale) = super::python_sources::endpoint(row, key);
        let label = channel.map_or("", |series| string(series, "display_name"));
        let mut label = if label.is_empty() {
            key.to_string()
        } else {
            label.to_owned()
        };
        while !labels.insert(label.clone()) {
            label.push_str(&format!(" ({key})"));
        }
        let fields = &mut single[*slot];
        fields.insert("label".into(), MatValue::Text(label));
        fields.insert("eu_string".into(), MatValue::Text(unit));
        fields.insert("euscale_fac".into(), number(scale));
        if let Some(values) = row["channels"].get(*key) {
            let samples = array(values)?;
            let count = samples.len();
            if (2..=1_048_576).contains(&count)
                && uniform_time
                && (time.is_empty() || count == time.len())
                && sample_count.map_or(true, |previous| previous == count)
                && samples.iter().all(|value| value.is_finite())
            {
                sample_count = Some(count);
                fields.insert("tdmeas".into(), numeric(samples));
            } else if !samples.is_empty() {
                fields.insert(crate::recorded_vna::MODAL_RAW_TIME.into(), numeric(samples));
            }
        }
    }
    let mut pairs = BTreeMap::<usize, BTreeMap<usize, BTreeMap<String, MatValue>>>::new();
    if bins != 0 {
        for (key, values) in entries(&row["autospectrum"]) {
            if let Some(slot) = slot_for(key) {
                single[slot].insert("aspec".into(), spectrum(values, bins)?);
            }
        }
        for (input, output) in [
            ("frf", "xfer"),
            ("coherence", "coh"),
            ("cross_spectra", "cspec"),
        ] {
            for (pair, values) in entries(&row[input]) {
                let Some((reference, response)) = pair.split_once("->") else {
                    continue;
                };
                let (Some(reference), Some(response)) = (slot_for(reference), slot_for(response))
                else {
                    continue;
                };
                pairs
                    .entry(reference)
                    .or_default()
                    .entry(response)
                    .or_default()
                    .insert(output.into(), spectrum(values, bins)?);
            }
        }
    }
    let count = single.len();
    let mut slm = BTreeMap::from([
        ("scmeas".into(), structure(count, 1, single)),
        ("fdxvec".into(), numeric(frequency)),
        ("tdxvec".into(), numeric(time)),
    ]);
    if let Some(rbw) = row["rbw_hz"].as_f64().filter(|value| *value > 0.) {
        slm.insert("rbw".into(), number(rbw));
    }
    if let Some(correction) = row["wincor"].as_f64().filter(|value| *value > 0.) {
        slm.insert("wincor".into(), number(correction));
    }
    if !pairs.is_empty() {
        let rows = pairs.len();
        let mut matrix = vec![BTreeMap::new(); rows * count];
        let mut responses = Vec::with_capacity(rows);
        let references = numeric(
            pairs
                .keys()
                .map(|reference| (reference + 1) as f64)
                .collect(),
        );
        for (row, (_, items)) in pairs.into_iter().enumerate() {
            responses.push(BTreeMap::from([(
                "r".into(),
                numeric(items.keys().map(|i| (i + 1) as f64).collect()),
            )]));
            for (column, fields) in items {
                matrix[row + column * rows] = fields;
            }
        }
        slm.insert(
            "xcstate".into(),
            structure(
                1,
                1,
                vec![BTreeMap::from([
                    ("refc".into(), references),
                    ("resp".into(), structure(1, rows, responses)),
                ])],
            ),
        );
        slm.insert("xcmeas".into(), structure(rows, count, matrix));
    }
    let slm = structure(1, 1, vec![slm]);
    let vars = BTreeMap::from([
        ("SampleRate".into(), number(rate)),
        ("num_io".into(), number(count as f64)),
        (
            "PythonVNAAcquisition_json".into(),
            MatValue::Text(
                json!({"version":1,"writer":"rust-native","sample_rate":rate}).to_string(),
            ),
        ),
        ("SLm".into(), slm),
    ]);
    let slm = &vars["SLm"];
    if slm.field("xcmeas").is_none()
        && crate::legacy_vna::object_rows(slm.field("scmeas"))
            .into_iter()
            .flatten()
            .all(|channel| !channel.contains_key("tdmeas") && !channel.contains_key("aspec")
                && !channel.contains_key(crate::recorded_vna::MODAL_RAW_TIME))
    {
        return Ok(None);
    }
    let density = spectrum_density(row, slm.field("fdxvec").map_or(&[], MatValue::numbers));
    let AnalysisSource::Legacy(mut dataset, curves, recorded) =
        mat::analysis_from_values(path, rate, &vars, cancel, false, Some(density))?
    else {
        return Err(super::invalid());
    };
    if let Some(name) = row["name"].as_str().filter(|name| !name.is_empty()) {
        dataset.title = name.into();
    }
    let readme = ConditionReadme {
        number: row["condition_number"].as_str().map(str::to_owned),
        path: row["readme_path"].as_str().map(PathBuf::from),
        text: string(row, "readme_text").into(),
        condition: row["condition_text"]
            .as_str()
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
    };
    readme.validate()?;
    let fallback = row["notes_fallback"]
        .as_str()
        .filter(|notes| !notes.is_empty())
        .unwrap_or_else(|| string(&row["metadata"], "notes"));
    let notes = readme.notes(fallback).to_owned();
    dataset.metadata.insert("notes".into(), json!(notes));
    dataset
        .metadata
        .insert("modal_session_source".into(), json!(true));
    let mut spectrum_keys = BTreeMap::new();
    for field in ["autospectrum", "frf", "coherence", "cross_spectra"] {
        let keys: BTreeMap<_, _> = entries(&row[field])
            .filter_map(|(key, _)| {
                let slot = if field == "autospectrum" {
                    slot_for(key)?.to_string()
                } else {
                    let (left, right) = key.split_once("->")?;
                    format!("{}:{}", slot_for(left)?, slot_for(right)?)
                };
                Some((slot, key))
            })
            .collect();
        spectrum_keys.insert(field, keys);
    }
    dataset.metadata.insert(
        SOURCE_HEADER.into(),
        json!({
            "series": series, "spectrum_keys": spectrum_keys, "metadata": row["metadata"],
            "sample_rate": rate, "rbw_hz": row["rbw_hz"], "wincor": row["wincor"],
            "notes_fallback": string(row, "notes_fallback"),
            "empty_time": row["time_s"].as_array().is_some_and(Vec::is_empty),
            "empty_frequency": row["frequency_hz"].as_array().is_some_and(Vec::is_empty),
        }),
    );
    if row["metadata"]["legacy_yapcor_index"].as_i64() == Some(2) {
        dataset.metadata.insert("legacy_yapcor_index".into(), json!(2));
    }
    Ok(Some(AnalysisDataset {
        path: path.to_owned(),
        dataset,
        curves,
        recorded,
        readme,
        notes,
    }))
}

fn spectrum_density(row: &Value, frequency: &[f64]) -> (f64, f64) {
    let explicit_rbw = row["rbw_hz"].as_f64().filter(|rbw| *rbw > 0.);
    let density = string(&row["metadata"], "autospectrum_kind").eq_ignore_ascii_case("psd");
    let inferred_rbw = if explicit_rbw.is_none() && !density {
        let mut steps: Vec<_> = frequency
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .filter(|step| step.is_finite() && *step > 0.)
            .collect();
        steps.sort_unstable_by(f64::total_cmp);
        match steps.len() {
            0 => 1.,
            count if count % 2 == 0 => (steps[count / 2 - 1] + steps[count / 2]) / 2.,
            count => steps[count / 2],
        }
    } else {
        1.
    };
    spectrum_convention::density_parameters(
        density,
        explicit_rbw,
        inferred_rbw,
        row["wincor"].as_f64(),
        row["metadata"]["legacy_yapcor_index"].as_i64() == Some(2),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_core::{traces::TraceKind, workspace::CurveData};

    #[test]
    fn modal_embedded_dataset_restores_raw_samples_and_calibrates_archived_bins_once() {
        let row = json!({
            "name": "测点；校准", "path": "离线源.vna", "sample_rate": 40.,
            "readme_text": "工况 01", "condition_number": "01", "condition_text": "锤击",
            "time_s": [-0.025, 0., 0.025], "frequency_hz": [0., 5., 10.], "rbw_hz": 2.,
            "channels": { "锤击": [1., 2., 3.], "响应": [4., 5., 6.] },
            "series": [
                {"channel_index":0,"channel_key":"锤击","display_name":"锤击","unit":"N","scale":2.},
                {"channel_index":2,"channel_key":"响应","display_name":"响应","unit":"m/s^2","scale":-4.}
            ],
            "metadata": {
                "legacy_yapcor_index": 2,
                "legacy_channels": {"ai0":{"label":"锤击"}, "ai2":{"label":"响应"}}
            },
            "wincor": 1.5, "autospectrum": {"ai2":[2., 4., null]},
            "frf": {"ai0->ai2":[[0., 1.], [2., -1.], null]},
            "coherence": {"ai0->ai2":[0.8, 0.9, null]},
            "cross_spectra": {"ai0->ai2":[[1., 1.], [2., 3.], null]}
        });
        let restored = read(&json!([row]), &AtomicBool::new(false))
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            restored.dataset.values,
            [vec![1., 2., 3.], vec![4., 5., 6.]]
        );
        assert_eq!(restored.dataset.channel_names, ["锤击", "响应"]);
        assert_eq!(restored.dataset.time_origin_seconds(), -0.025);
        assert_eq!(restored.notes, "锤击");
        assert_eq!(restored.dataset.metadata["stored_rbw_hz"], json!(2.));
        assert_eq!(restored.dataset.metadata["legacy_yapcor_index"], json!(2));
        let curve = |trace| {
            &restored
                .curves
                .iter()
                .find(|curve| curve.trace == trace)
                .unwrap()
                .data
        };
        assert!(matches!(curve(TraceKind::Frf), CurveData::Complex { y, .. }
            if y[1] == Some(num_complex::Complex64::new(-4., 2.)) && y[2].is_none()));
        assert!(matches!(curve(TraceKind::Psd), CurveData::Real { y, .. }
            if y[1] == Some(48.) && y[2].is_none()));
        assert!(
            matches!(curve(TraceKind::CrossSpectrum), CurveData::Complex { y, .. }
            if y[1] == Some(num_complex::Complex64::new(-8., -12.)) && y[2].is_none())
        );
        assert_eq!(restored.recorded.unwrap().channel_number(1), Some(3));
    }

    #[test]
    fn modal_spectra_infer_bandwidth_only_for_archived_power() {
        let mut row = json!({"wincor": 2., "metadata": {"legacy_yapcor_index": 2}});
        let frequency = [0., 1., 6., 9.];
        assert_eq!(spectrum_density(&row, &frequency), (3., 2.));
        assert_eq!(spectrum_density(&row, &[1.]), (1., 2.));
        row["rbw_hz"] = json!(1e-30);
        assert_eq!(spectrum_density(&row, &frequency), (1e-20, 2.));
        row["metadata"]["autospectrum_kind"] = json!("PSD");
        assert_eq!(spectrum_density(&row, &frequency), (1., 1.));
    }

    #[test]
    fn modal_gapped_time_uses_original_axis_and_remains_available_for_reexport() {
        let row = json!({
            "name": "测点", "path": "时程.vna", "sample_rate": 100.,
            "time_s": [0., 0.01, 0.06], "channels": {"ai0":[1.,null,3.]},
            "series": [{"channel_index":0,"channel_key":"ai0","display_name":"响应","unit":"V","scale":-2.}],
        });
        let restored = read(&json!([row]), &AtomicBool::new(false)).unwrap().pop().unwrap();
        assert!(restored.dataset.values.is_empty());
        assert_eq!(restored.dataset.channel_names, ["响应"]);
        let archive = restored.recorded.unwrap();
        let raw = archive.modal_raw_samples(0).unwrap();
        assert!(raw.numbers()[1].is_nan());
        assert_eq!(archive.modal_axes().0.numbers(), [0., 0.01, 0.06]);
        let [curve] = restored.curves.as_slice() else { panic!("expected one time curve"); };
        assert_eq!(curve.trace, TraceKind::Time);
        assert!(matches!(&curve.data, CurveData::Real { x, y }
            if x == &[0., 0.01, 0.06] && y == &[Some(-2.), None, Some(-6.)]));
    }
}
