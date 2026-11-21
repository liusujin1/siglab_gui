use super::{analysis_export, file_key, matches_source, spectrum_values, AnalysisArchiveSource, Autospectrum, Document, Encoder};
use crate::point_map::{channel_number, measurement_rows, Row};
use num_complex::Complex64;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use vna_core::{modal::Measurement, Result};

#[derive(Default)]
pub(super) struct PythonGroups {
    pub datasets: Vec<Value>,
    pub points: Vec<Value>,
    pub options: BTreeMap<String, Value>,
    pub measurements: BTreeSet<usize>,
    pub drafts: BTreeSet<usize>,
}

pub(super) fn export(
    encoder: &mut Encoder,
    document: &Document,
    reference_axis: Option<usize>,
    archive_sources: &mut BTreeMap<String, &AnalysisArchiveSource<'_>>,
) -> Result<PythonGroups> {
    let mut files: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (index, measurement) in document.measurements.iter().enumerate() {
        if !measurement.file_name.trim().is_empty() {
            files
                .entry(file_key(&measurement.file_name))
                .or_default()
                .push(index);
        }
    }
    let mut groups = PythonGroups::default();
    export_embedded_sources(encoder, document, &files, &mut groups, archive_sources)?;
    let mut sources: Vec<_> = files.values().collect();
    sources.sort_by_key(|indices| indices[0]);
    for indices in sources {
        if groups.measurements.contains(&indices[0]) {
            continue;
        }
        let first = &document.measurements[indices[0]];
        let source = first.file_name.as_str();
        if files
            .keys()
            .any(|path| *path != file_key(source) && matches_source(source, path, ""))
        {
            continue;
        }
        let Some(force_channel) = channel_number(&first.force_key) else {
            continue;
        };
        let mut responses: BTreeMap<usize, &Measurement> = BTreeMap::new();
        let compatible = indices.iter().all(|&index| {
            let measurement = &document.measurements[index];
            let Some(response) = channel_number(&measurement.response_key) else {
                return false;
            };
            if response == force_channel
                || measurement.file_name != source
                || measurement.force_key != first.force_key
                || measurement.frequency_hz != first.frequency_hz
                || measurement.force_factor != first.force_factor
                || measurement.force_unit != first.force_unit
                || measurement.force_axis != first.force_axis
                || measurement.mass_warning != first.mass_warning
            {
                return false;
            }
            if let Some(existing) = responses.get(&response) {
                return existing.values == measurement.values
                    && existing.coherence == measurement.coherence
                    && existing.response_unit == measurement.response_unit;
            }
            responses.insert(response, measurement);
            true
        });
        if !compatible {
            continue;
        }
        let options = document.file_options.get(&file_key(source));
        if options
            .and_then(|options| options.force_key.as_deref())
            .is_some_and(|force| force != first.force_key)
        {
            continue;
        }

        let id = indices[0] + 1;
        let force_unit = options
            .and_then(|options| options.force_unit.as_deref())
            .unwrap_or(&first.force_unit);
        let mut series = vec![channel(
            id,
            force_channel,
            &first.force_key,
            &first.force_key,
            force_unit,
        )];
        let mut frf = BTreeMap::new();
        let mut coherence = BTreeMap::new();
        for (&number, &measurement) in &responses {
            series.push(channel(
                id,
                number,
                &measurement.response_key,
                &measurement.response_key,
                &measurement.response_unit,
            ));
            let key = format!("{}->{}", first.force_key, measurement.response_key);
            let values = measurement
                .values
                .iter()
                .map(|value| value.unwrap_or(Complex64::new(f64::NAN, f64::NAN)))
                .collect();
            frf.insert(
                key.clone(),
                encoder.array(&[measurement.values.len()], values)?,
            );
            if !measurement.coherence.is_empty() {
                let values = measurement
                    .coherence
                    .iter()
                    .map(|value| value.unwrap_or(f64::NAN))
                    .collect();
                coherence.insert(key, encoder.array(&[measurement.coherence.len()], values)?);
            }
        }
        let label = source.rsplit(['/', '\\']).next().unwrap_or(source);
        let metadata =
            encoder.value(&json!({"native_modal_amplitude_warning": first.mass_warning}));
        let frequency = encoder.array(&[first.frequency_hz.len()], first.frequency_hz.clone())?;
        groups.datasets.push(json!({"type":"AnalysisDataset","value":{
            "id":id, "path":{"type":"path","value":source}, "name":label, "sample_rate":1.,
            "metadata":metadata, "series":{"type":"list","value":series}, "frequency_hz":frequency,
            "frf":encoder.object(frf), "coherence":encoder.object(coherence),
        }}));
        let axis = options
            .and_then(|options| options.force_axis)
            .or(first.force_axis)
            .or(reference_axis);
        let response_unit = options
            .and_then(|options| options.response_unit.as_deref())
            .unwrap_or("按通道单位");
        groups.options.insert(source.into(), json!({
            "force_key":first.force_key, "force_unit":force_unit,
            "force_factor":first.force_factor * options.map_or(1., |options| options.force_factor),
            "response_unit":response_unit, "response_factor":options.map_or(1., |options| options.response_factor),
            "force_axis":axis.map(|axis| ["X", "Y", "Z"][axis]).unwrap_or(""), "force_unit_auto":false,
        }));
        for entry in measurement_rows(
            indices
                .iter()
                .map(|&i| (&document.measurements[i], document.included[i])),
        ) {
            let mut row = entry.mapping;
            if let Some((index, draft)) =
                document
                    .geometry_points
                    .iter()
                    .enumerate()
                    .find(|(index, draft)| {
                        !groups.drafts.contains(index)
                            && !draft.is_geometry_only()
                            && file_key(&draft.file_name) == file_key(source)
                            && draft.point == row.point
                            && draft.coordinates == row.coordinates
                            && draft.enabled == row.enabled
                            && row
                                .channels
                                .iter()
                                .zip(draft.channels)
                                .all(|(&measured, mapped)| measured == 0 || measured == mapped)
                    })
            {
                groups.drafts.insert(index);
                for axis in 0..3 {
                    if row.channels[axis] == 0 {
                        row.channels[axis] = draft.channels[axis];
                        row.factors[axis] = draft.factors[axis];
                    }
                }
            }
            groups.points.push(point(&row));
        }
        groups.measurements.extend(indices);
    }
    Ok(groups)
}

fn export_embedded_sources(
    encoder: &mut Encoder,
    document: &Document,
    files: &BTreeMap<String, Vec<usize>>,
    groups: &mut PythonGroups,
    archive_sources: &mut BTreeMap<String, &AnalysisArchiveSource<'_>>,
) -> Result<()> {
    #[derive(Default)]
    struct Catalog<'a> {
        transfers: Vec<&'a Measurement>,
        autospectra: Vec<&'a Autospectrum>,
    }
    let mut catalogs = BTreeMap::<String, Catalog<'_>>::new();
    for source in document.embedded_sources.iter() {
        catalogs
            .entry(file_key(&source.file_name))
            .or_default()
            .transfers.push(source);
    }
    for source in document.embedded_autospectra.iter() {
        catalogs.entry(file_key(&source.file_name)).or_default()
            .autospectra.push(source);
    }
    let mut ordered: Vec<_> = catalogs.into_iter().collect();
    ordered.sort_by_key(|(key, _)| files.get(key).map_or(usize::MAX, |indices| indices[0]));
    for (index, (key, catalog)) in ordered.into_iter().enumerate() {
        let transfers = &catalog.transfers;
        let Some(path) = transfers.first().map(|source| &source.file_name)
            .or_else(|| catalog.autospectra.first().map(|source| &source.file_name)) else { continue };
        let id = document.measurements.len() + index + 1;
        let dataset = if let Some(source) = archive_sources.remove(&key) {
            Some(analysis_export::dataset(encoder, id, source, transfers)?)
        } else {
            embedded_dataset(encoder, id, path, transfers, &catalog.autospectra)?
        };
        let Some(dataset) = dataset else {
            continue;
        };
        groups.datasets.push(dataset);
        if transfers.is_empty() { continue; }
        let options = document.file_options.get(&key).cloned().unwrap_or_default();
        let automatic_force_unit = options.force_unit.is_none();
        let force = options.force_key.as_deref();
        let force_unit = options.force_unit.as_deref().unwrap_or_else(|| {
            let mut sources = transfers
                .iter()
                .filter(|source| force.map_or(true, |key| source.force_key == key));
            match sources.next() {
                Some(source)
                    if force.is_some()
                        || sources.all(|other| source.force_key == other.force_key) =>
                {
                    &source.force_unit
                }
                _ => "",
            }
        });
        groups.options.insert(path.clone(), json!({
            "force_key": force.unwrap_or(""), "force_unit": force_unit, "force_unit_auto": automatic_force_unit,
            "force_factor": options.force_factor, "response_unit": options.response_unit.as_deref().unwrap_or("按通道单位"),
            "response_factor": options.response_factor, "force_axis": options.force_axis.map(|axis| ["X", "Y", "Z"][axis]).unwrap_or(""),
        }));
        let indices: &[usize] = files.get(&key).map_or(&[], Vec::as_slice);
        for entry in measurement_rows(
            indices
                .iter()
                .map(|&i| (&document.measurements[i], document.included[i])),
        ) {
            let mut row = entry.mapping;
            if let Some((index, draft)) =
                document
                    .geometry_points
                    .iter()
                    .enumerate()
                    .find(|(index, draft)| {
                        !groups.drafts.contains(index)
                            && file_key(&draft.file_name) == key
                            && draft.point == row.point
                            && draft.coordinates == row.coordinates
                            && draft.enabled == row.enabled
                    })
            {
                groups.drafts.insert(index);
                row = draft.clone();
            } else {
                for (axis, index) in entry.indices.into_iter().enumerate() {
                    let Some(index) = index else { continue };
                    let measurement = &document.measurements[indices[index]];
                    if let Some(source) = transfers.iter().find(|source| {
                        source.force_key == measurement.force_key
                            && source.response_key == measurement.response_key
                    }) {
                        row.factors[axis] /= source.response_factor;
                    }
                }
            }
            groups.points.push(point(&row));
        }
        groups.measurements.extend(indices);
    }
    Ok(())
}

fn embedded_dataset(
    encoder: &mut Encoder,
    id: usize,
    path: &str,
    sources: &[&Measurement],
    spectra: &[&Autospectrum],
) -> Result<Option<Value>> {
    let Some(frequency) = sources.first().map(|source| &source.frequency_hz)
        .or_else(|| spectra.first().map(|source| &source.frequency_hz)) else { return Ok(None) };
    let mut endpoints = BTreeMap::<String, (String, f64)>::new();
    let mut pairs = BTreeSet::new();
    let mut warnings = BTreeMap::new();
    for source in sources {
        if &source.frequency_hz != frequency
            || !pairs.insert((&source.force_key, &source.response_key))
        {
            return Ok(None);
        }
        for (key, unit, scale) in [
            (&source.force_key, &source.force_unit, source.force_factor),
            (
                &source.response_key,
                &source.response_unit,
                source.response_factor,
            ),
        ] {
            let existing = endpoints
                .entry(key.clone())
                .or_insert_with(|| (unit.clone(), scale));
            if existing.0 != *unit || existing.1 != scale {
                return Ok(None);
            }
        }
        if !source.mass_warning.is_empty() {
            warnings.insert(&source.force_key, &source.mass_warning);
        }
    }
    let spectra: Vec<_> = spectra.iter().filter(|source| &source.frequency_hz == frequency).collect();
    for source in &spectra {
        endpoints.entry(format!("ai{}", source.channel - 1)).or_insert_with(|| (String::new(), 1.));
    }
    let mut used: BTreeSet<_> = endpoints
        .keys()
        .filter_map(|key| channel_number(key))
        .collect();
    let mut series = Vec::new();
    for (key, (unit, scale)) in endpoints {
        let number = channel_number(&key).unwrap_or_else(|| {
            let number = (1..).find(|number| !used.contains(number)).unwrap();
            used.insert(number);
            number
        });
        let mut item = channel(id, number, &key, &key, &unit);
        item["value"]["scale"] = json!(scale);
        series.push(item);
    }
    let mut frf = BTreeMap::new();
    let mut coherence = BTreeMap::new();
    let mut autospectrum = BTreeMap::new();
    for source in spectra {
        let shape = [source.values.len()];
        let values = if source.values.iter().flatten().all(|value| value.im == 0.) {
            encoder.array(&shape, source.values.iter().map(|value| value.map_or(f64::NAN, |value| value.re)).collect())?
        } else {
            encoder.array(&shape, spectrum_values(source))?
        };
        autospectrum.insert(format!("ai{}", source.channel - 1), values);
    }
    for source in sources {
        let key = format!("{}->{}", source.force_key, source.response_key);
        let values = source
            .values
            .iter()
            .map(|value| value.unwrap_or(Complex64::new(f64::NAN, f64::NAN)))
            .collect();
        frf.insert(key.clone(), encoder.array(&[source.values.len()], values)?);
        if !source.coherence.is_empty() {
            let values = source
                .coherence
                .iter()
                .map(|value| value.unwrap_or(f64::NAN))
                .collect();
            coherence.insert(key, encoder.array(&[source.coherence.len()], values)?);
        }
    }
    let label = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let metadata = encoder.value(&json!({
        "native_modal_amplitude_warning": warnings.values().next(),
        "native_modal_amplitude_warnings": warnings,
    }));
    let frequency = encoder.array(&[frequency.len()], frequency.clone())?;
    Ok(Some(json!({"type":"AnalysisDataset","value":{
        "id":id, "path":{"type":"path","value":path}, "name":label, "sample_rate":1.,
        "metadata":metadata, "series":{"type":"list","value":series}, "frequency_hz":frequency,
        "frf":encoder.object(frf), "coherence":encoder.object(coherence), "autospectrum":encoder.object(autospectrum),
    }})))
}

pub(super) fn point(row: &Row) -> Value {
    let mut fields = vec![json!(row.enabled), json!(row.point), json!(row.file_name)];
    fields.extend(row.channels.map(|value| json!(value.to_string())));
    fields.extend(row.factors.map(|value| json!(value.to_string())));
    fields.extend(row.coordinates.map(|value| json!(value.to_string())));
    Value::Array(fields)
}

fn channel(id: usize, number: usize, key: &str, label: &str, unit: &str) -> Value {
    json!({"type":"AnalysisSeries","value":{
        "dataset_id":id, "channel_index":number - 1, "channel_key":key, "display_name":label,
        "unit":unit, "scale":1.,
    }})
}
