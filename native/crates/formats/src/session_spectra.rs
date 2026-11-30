use crate::{
    legacy_vna::{self, numeric, object_rows, scalar, structure, LegacyDisplay, LegacyPanel},
    mat::{self, AnalysisSource, MatValue},
    recorded_vna::RecordedSpectra,
};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeMap,
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::AtomicBool,
};
use vna_core::{
    traces::{TraceKind, ValueMode, XAxisUnit},
    Dataset, Error, Result, SessionConfig,
};

const PAIR_FIELDS: [(&str, &str); 5] = [
    ("xfer", "frf"),
    ("coh", "coherence"),
    ("cspec", "cross_spectra"),
    ("ccor", "correlations"),
    ("imp", "impulse_responses"),
];

fn slot_name(slot: usize) -> String {
    format!("ai{slot}")
}

fn document_array(array: &MatValue) -> Option<Value> {
    let MatValue::Numeric {
        real, imaginary, ..
    } = array
    else {
        return None;
    };
    if real.is_empty() {
        return None;
    }
    Some(if imaginary.is_empty() {
        json!(real)
    } else {
        json!({"real": real, "imag": imaginary})
    })
}

fn numbers(value: &Value) -> Result<Vec<f64>> {
    fn number(value: &Value) -> Result<f64> {
        if value.is_null() {
            return Ok(f64::NAN);
        }
        value
            .as_f64()
            .ok_or_else(|| Error::Invalid("JSON 存档谱含无效数值".into()))
    }
    if let Some(values) = value.as_array() {
        return values.iter().map(number).collect();
    }
    Ok(vec![number(value)?])
}

fn archived_array(value: &Value) -> Result<MatValue> {
    if value.is_object() {
        let component = |key| {
            value
                .get(key)
                .ok_or_else(|| Error::Invalid("JSON 复数谱缺少实部或虚部".into()))
        };
        let real = numbers(component("real")?)?;
        let imaginary = numbers(component("imag")?)?;
        if real.len() != imaginary.len() {
            return Err(Error::Invalid("JSON 存档谱实部和虚部长度不同".into()));
        }
        return Ok(MatValue::Numeric {
            dims: vec![real.len(), 1],
            real,
            imaginary,
        });
    }
    Ok(numeric(numbers(value)?))
}

fn map_array(
    source: Option<&Value>,
    destination: &mut BTreeMap<String, MatValue>,
    field: &str,
) -> Result<()> {
    if let Some(value) = source {
        destination.insert(field.into(), archived_array(value)?);
    }
    Ok(())
}

pub fn write_spectral_session(
    path: &Path,
    session: &SessionConfig,
    dataset: &Dataset,
    archive: &RecordedSpectra,
    display: Option<&LegacyDisplay>,
) -> Result<()> {
    let mut config = archive.export_session(session)?;
    let values = legacy_vna::measurement_variables(&config, None, None, display, Some(archive))?;
    let slm = &values["SLm"];
    let channels = object_rows(slm.field("scmeas"));
    let names: BTreeMap<_, _> = config
        .ai_channels
        .iter()
        .enumerate()
        .map(|(slot, channel)| (channel.name.clone(), slot_name(slot)))
        .collect();
    let acquisitions = &mut config.acquisition;
    if let Some(reference) = names.get(&acquisitions.reference_channel) {
        acquisitions.reference_channel.clone_from(reference);
    }
    if let Some(source) = names.get(&acquisitions.trigger.source) {
        acquisitions.trigger.source.clone_from(source);
    }
    acquisitions.response_channels = acquisitions
        .response_channels
        .iter()
        .filter_map(|name| names.get(name).cloned())
        .collect();
    let calibrations: Vec<vna_core::analysis::Calibration> =
        serde_json::from_value(dataset.metadata["channel_calibrations"].clone())?;
    let settings: Vec<legacy_vna::RecordedChannelSettings> = dataset
        .metadata
        .get("legacy_recorded_channel_settings")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()?
        .unwrap_or_default();
    let mut legacy_channels = Map::new();
    let mut fft = Map::new();
    let mut autospectrum = Map::new();
    let mut pairs: [Map<String, Value>; PAIR_FIELDS.len()] = Default::default();
    let mut labels = vec![None; channels.len()];
    for (index, name) in archive.channel_names().iter().enumerate() {
        let Some(slot) = archive
            .channel_number(index)
            .and_then(|number| number.checked_sub(1))
        else {
            continue;
        };
        let channel = &mut config.ai_channels[slot];
        let row = channels[slot].ok_or_else(|| Error::Invalid("VNA 存档通道缺失".into()))?;
        channel.label.clone_from(name);
        channel.name = slot_name(slot);
        labels[slot] = Some(name.as_str());
        if let Some(calibration) = calibrations.get(index) {
            channel.sensitivity = calibration.factor;
            channel.per_eu_mode = "/Volt".into();
            channel.engineering_unit.clone_from(&calibration.unit);
        }
        if let Some(settings) = settings.get(index) {
            settings.apply_to_export(channel);
        }
        channel.db_reference =
            legacy_vna::channel_db_reference(dataset, index).unwrap_or(channel.db_reference);
        legacy_channels.insert(channel.name.clone(), json!({
            "name": channel.name, "label": name, "euscale_fac": channel.sensitivity,
            "eu_string": channel.engineering_unit, "db_ref": channel.db_reference, "fs_val": channel.full_scale,
            "per_eu_mode": channel.per_eu_mode,
        }));
        for (field, output) in [("fft", &mut fft), ("aspec", &mut autospectrum)] {
            if let Some(array) = row.get(field).and_then(document_array) {
                output.insert(name.clone(), array);
            }
        }
        if let Some(array) = row.get("acor").and_then(document_array) {
            pairs[3].insert(format!("{}:auto", channel.name), array);
        }
    }
    for (index, channel) in config.ai_channels.iter_mut().enumerate() {
        channel.name = slot_name(index);
    }
    let state = slm.field("xcstate");
    let references = state
        .and_then(|state| state.field("refc"))
        .map_or(&[][..], MatValue::numbers);
    let responses = object_rows(state.and_then(|state| state.field("resp")));
    let rows = object_rows(slm.field("xcmeas"));
    let mut reference_names = Vec::new();
    let mut response_names = Vec::new();
    for (index, &reference) in references.iter().enumerate() {
        let reference = slot_name(reference as usize - 1);
        reference_names.push(reference.clone());
        let Some(Some(response)) = responses.get(index) else {
            continue;
        };
        for &response in response.get("r").map_or(&[][..], MatValue::numbers) {
            let column = response as usize - 1;
            let response = slot_name(column);
            if !response_names.contains(&response) {
                response_names.push(response.clone());
            }
            let Some(Some(row)) = rows.get(index + column * references.len()) else {
                continue;
            };
            for ((field, _), output) in PAIR_FIELDS.iter().zip(&mut pairs) {
                if let Some(array) = row.get(*field).and_then(document_array) {
                    output.insert(format!("{reference}->{response}"), array);
                }
            }
        }
    }
    let [frf, coherence, cross_spectra, correlations, impulse_responses] = pairs;
    let frequencies = slm.field("fdxvec").map_or(&[][..], MatValue::numbers);
    let units_label = object_rows(slm.field("units"))
        .into_iter()
        .next()
        .flatten()
        .and_then(|entry| entry.get("str"))
        .map_or("rms", MatValue::text);
    let display = display.cloned().unwrap_or_default();
    let default_reference = state
        .and_then(|state| state.field("refc"))
        .and_then(|field| field.numbers().first())
        .map_or_else(|| slot_name(0), |slot| slot_name(*slot as usize - 1));
    let legacy_display = python_display(&display, |name| {
        labels.iter().position(|label| *label == Some(name)).map(slot_name)
    }, &default_reference);
    let document = json!({
        "config": config,
        "measurement": {
            "sample_rate": dataset.sample_rate,
            "time_data": {"t": slm.field("tdxvec").map_or(&[][..], MatValue::numbers), "channels": {}},
            "spectra": {"f": frequencies, "fft": fft, "autospectrum": autospectrum},
            "frf": frf, "coherence": coherence, "cross_spectra": cross_spectra,
            "correlations": correlations, "impulse_responses": impulse_responses,
            "metadata": {
                "source": "legacy_vna", "notes": session.notes, "legacy_channels": legacy_channels,
                "legacy_winsel": scalar(slm.field("winsel")), "legacy_wincor": scalar(slm.field("wincor")).unwrap_or(1.),
                "legacy_runtime_wincor": dataset.metadata["legacy_window_power_correction"],
                "legacy_config_state": {"window_index": dataset.metadata["legacy_window_index"]},
                "legacy_units_value": dataset.metadata.get("legacy_units_value").and_then(Value::as_f64).unwrap_or(1.),
                "legacy_units_label": units_label, "legacy_measured_average_count": scalar(slm.field("navg")),
                "rbw_hz": dataset.metadata["stored_rbw_hz"], "reference_channels": reference_names,
                "response_channels": response_names, "legacy_display_state": legacy_display,
                "rust_vna_display": display,
            }
        }
    });
    super::atomic_write(path, |file| {
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, &document)?;
        writer.flush()?;
        Ok(())
    })
}

pub(super) fn python_display(
    display: &LegacyDisplay,
    channel_id: impl Fn(&str) -> Option<String>,
    default_reference: &str,
) -> Value {
    let mut output = json!({"layout": if display.single { "single" } else { "dual" }});
    for (key, panel) in ["top", "bottom"].into_iter().zip(&display.panels) {
        let Some(panel) = panel else {
            continue;
        };
        let trace = if panel.trace == TraceKind::Psd {
            TraceKind::Autospectrum
        } else {
            panel.trace
        };
        let default_value = json!(panel.value_mode.unwrap_or_default());
        let value = match (
            panel.trace,
            panel.value_mode.unwrap_or_default(),
            panel.log_axes[1],
        ) {
            (TraceKind::Psd, ValueMode::Db | ValueMode::DbPerSqrtHz, _) => "dB_per_sqrt_hz",
            (TraceKind::Psd, ValueMode::Power | ValueMode::PowerPerHz, true) => "log_power_per_hz",
            (TraceKind::Psd, ValueMode::Power | ValueMode::PowerPerHz, false) => "power_per_hz",
            (TraceKind::Psd, _, true) => "log_linear_per_sqrt_hz",
            (TraceKind::Psd, _, false) => "linear_per_sqrt_hz",
            (_, ValueMode::Db, _) => "dB",
            (_, ValueMode::Raw, _) => "real",
            (_, ValueMode::Mag, true) => "log_mag",
            (_, ValueMode::Linear, true) => "log_linear",
            (_, ValueMode::Power, true) => "log_power",
            (_, ValueMode::PowerPerHz, true) => "log_power_per_hz",
            (_, ValueMode::LinearPerSqrtHz, true) => "log_linear_per_sqrt_hz",
            _ => default_value.as_str().unwrap_or("real"),
        };
        let reference = panel
            .reference
            .as_deref()
            .and_then(&channel_id)
            .unwrap_or_else(|| default_reference.to_owned());
        let pair = matches!(
            trace,
            TraceKind::Frf
                | TraceKind::Coherence
                | TraceKind::CrossSpectrum
                | TraceKind::CrossCorrelation
                | TraceKind::ImpulseResponse
        );
        let names = panel
            .channels
            .iter()
            .flatten()
            .filter_map(|name| {
                if pair {
                    channel_id(name).map(|response| format!("{reference}->{response}"))
                } else {
                    Some(name.clone())
                }
            })
            .collect::<Vec<_>>();
        let mut state = json!({
            "mode": trace, "value_mode": value, "xscale": if panel.log_axes[0] { "log" } else { "linear" },
            "trace_names": names, "reference_channel": reference, "legacy_yintfac_index": panel.integration_index,
            "legacy_yapcor_index": if panel.window_correction == Some(true) { 2 } else { 1 },
            "legacy_x_unit_index": panel.x_unit.legacy_index(trace),
        });
        if let Some([xmin, xmax]) = panel.x {
            let [ymin, ymax] = panel.y.unwrap_or([-1., -1.]);
            state["axis_range"] =
                json!({"xmin": xmin, "xmax": xmax, "ymin": ymin, "ymax": ymax, "visible": true});
        }
        output[key] = state;
    }
    output
}

pub(super) fn read(path: &Path, document: &Value, cancel: &AtomicBool) -> Result<AnalysisSource> {
    let mut session: SessionConfig = serde_json::from_value(document["config"].clone())?;
    let measurement = &document["measurement"];
    let metadata = &measurement["metadata"];
    let spectra = &measurement["spectra"];
    let legacy = &metadata["legacy_channels"];
    session.acquisition.sample_rate = measurement["sample_rate"]
        .as_f64()
        .ok_or_else(|| Error::Invalid("JSON 存档谱缺少采样率".into()))?;
    // The reconstructed VNA fields describe recorded bins, never a live capture.
    session.acquisition.trigger = Default::default();
    for channel in &mut session.ai_channels {
        let info = &legacy[&channel.name];
        if let Some(label) = info["label"].as_str() {
            channel.label = label.into();
        }
        if let Some(value) = info["euscale_fac"].as_f64() {
            channel.sensitivity = value;
            channel.per_eu_mode = "/Volt".into();
        }
        if let Some(unit) = info["eu_string"].as_str() {
            channel.engineering_unit = unit.into();
        }
        if let Some(value) = info["db_ref"].as_f64() {
            channel.db_reference = value;
        }
    }
    let mut values = legacy_vna::measurement_variables(&session, None, None, None, None)?;
    let labels: Vec<_> = session
        .ai_channels
        .iter()
        .map(|channel| channel.display_name().to_owned())
        .collect();
    let count = labels.len();
    let slots: BTreeMap<_, _> = session
        .ai_channels
        .iter()
        .enumerate()
        .map(|(slot, channel)| (channel.name.as_str(), slot))
        .collect();
    let find_label = |name: &str| labels.iter().position(|label| label == name);
    let resolve = |name: &str| slots.get(name).copied().or_else(|| find_label(name));
    let Some(MatValue::Struct { values: roots, .. }) = values.get_mut("SLm") else {
        unreachable!();
    };
    let slm = &mut roots[0];
    map_array(measurement["time_data"].get("t"), slm, "tdxvec")?;
    map_array(spectra.get("f"), slm, "fdxvec")?;
    for (name, field) in [
        ("rbw_hz", "rbw"),
        ("legacy_winsel", "winsel"),
        ("legacy_wincor", "wincor"),
        ("legacy_measured_average_count", "navg"),
    ] {
        if let Some(value) = metadata[name].as_f64() {
            slm.insert(field.into(), numeric(vec![value]));
        }
    }
    if let Some(value) = metadata["legacy_units_value"].as_f64() {
        let label = metadata["legacy_units_label"].as_str().unwrap_or("rms");
        slm.insert(
            "units".into(),
            structure(
                1,
                1,
                vec![[
                    ("val".into(), numeric(vec![value])),
                    ("str".into(), MatValue::Text(label.into())),
                ]
                .into()],
            ),
        );
    }
    let Some(MatValue::Struct {
        values: singles, ..
    }) = slm.get_mut("scmeas")
    else {
        unreachable!();
    };
    for (name, field) in [("fft", "fft"), ("autospectrum", "aspec")] {
        for (key, array) in spectra[name].as_object().into_iter().flatten() {
            let slot = if metadata["source"] == "legacy_vna" {
                find_label(key).or_else(|| resolve(key))
            } else {
                resolve(key)
            };
            let slot =
                slot.ok_or_else(|| Error::Invalid(format!("JSON 存档谱引用未知通道：{key}")))?;
            singles[slot].insert(field.into(), archived_array(array)?);
        }
    }
    for (slot, channel) in session.ai_channels.iter().enumerate() {
        let key = format!("{}:auto", channel.name);
        map_array(
            measurement["correlations"].get(&key),
            &mut singles[slot],
            "acor",
        )?;
    }

    let mut pairs = BTreeMap::<usize, BTreeMap<usize, BTreeMap<String, MatValue>>>::new();
    for (field, name) in PAIR_FIELDS {
        for (key, array) in measurement[name].as_object().into_iter().flatten() {
            let Some((left, right)) = key.split_once("->") else {
                continue;
            };
            let (Some(left), Some(right)) = (resolve(left), resolve(right)) else {
                return Err(Error::Invalid(format!("JSON 存档谱引用未知通道：{key}")));
            };
            pairs
                .entry(left)
                .or_default()
                .entry(right)
                .or_default()
                .insert(field.into(), archived_array(array)?);
        }
    }
    let mut order = Vec::new();
    for name in metadata["reference_channels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if let Some(slot) =
            resolve(name).filter(|slot| pairs.contains_key(slot) && !order.contains(slot))
        {
            order.push(slot);
        }
    }
    for slot in pairs.keys() {
        if !order.contains(slot) {
            order.push(*slot);
        }
    }
    let mut cells = vec![BTreeMap::new(); order.len() * count];
    let lists = order
        .iter()
        .enumerate()
        .map(|(row, reference)| {
            let responses = pairs.remove(reference).unwrap_or_default();
            let indices = responses.keys().map(|slot| (slot + 1) as f64).collect();
            for (column, fields) in responses {
                cells[row + column * order.len()] = fields;
            }
            [("r".into(), numeric(indices))].into()
        })
        .collect();
    slm.insert(
        "xcstate".into(),
        structure(
            1,
            1,
            vec![[
                (
                    "refc".into(),
                    numeric(order.iter().map(|slot| (slot + 1) as f64).collect()),
                ),
                ("resp".into(), structure(1, order.len(), lists)),
            ]
            .into()],
        ),
    );
    slm.insert("xcmeas".into(), structure(order.len(), count, cells));

    let display: LegacyDisplay = if let Some(value) = metadata.get("rust_vna_display") {
        serde_json::from_value(value.clone())?
    } else {
        read_python_display(&metadata["legacy_display_state"], &resolve, &labels)
    };
    values.insert(
        "PythonVNADisplay_json".into(),
        MatValue::Text(serde_json::to_string(&display)?),
    );
    if let Some(notes) = metadata["notes"].as_str() {
        values.insert("Cmprssd_Notes".into(), MatValue::Text(notes.into()));
    }
    if let Some(index) = metadata["legacy_config_state"]["window_index"].as_f64() {
        values.insert("vdlg2_s1".into(), numeric(vec![1., 0., 0., 1., index]));
    }
    mat::analysis_from_values(
        path,
        session.acquisition.sample_rate,
        &values,
        cancel,
        false,
        None,
    )
}

pub(super) fn read_python_display(
    value: &Value,
    resolve: &impl Fn(&str) -> Option<usize>,
    labels: &[String],
) -> LegacyDisplay {
    let label = |name: &str| resolve(name).and_then(|slot| labels.get(slot)).cloned();
    let panels = ["top", "bottom"].map(|key| {
        let panel = &value[key];
        let trace = serde_json::from_value::<TraceKind>(panel["mode"].clone()).ok()?;
        let mode = panel["value_mode"].as_str().unwrap_or("real");
        let value_mode = match mode.trim_start_matches("log_") {
            "dB" => Some(ValueMode::Db),
            "dB_per_sqrt_hz" => Some(ValueMode::DbPerSqrtHz),
            other => serde_json::from_value(json!(other)).ok(),
        };
        let range = &panel["axis_range"];
        Some(LegacyPanel {
            trace,
            value_mode,
            log_axes: [panel["xscale"] == "log", mode.starts_with("log_")],
            x_unit: XAxisUnit::from_legacy(
                trace,
                panel["legacy_x_unit_index"].as_u64().unwrap_or(1) as usize,
            ),
            xy_channel: None,
            xy_x_mode: None,
            x: range["xmin"]
                .as_f64()
                .zip(range["xmax"].as_f64())
                .map(|(a, b)| [a, b]),
            y: None,
            history: Default::default(),
            original_display_units: false,
            channels: panel["trace_names"].as_array().map(|values| {
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(|name| {
                        if let Some((_, response)) = name.split_once("->") {
                            label(response)
                        } else {
                            labels
                                .iter()
                                .find(|candidate| *candidate == name)
                                .cloned()
                                .or_else(|| label(name))
                        }
                    })
                    .collect()
            }),
            reference: panel["reference_channel"].as_str().and_then(label),
            integration_index: panel["legacy_yintfac_index"].as_u64().unwrap_or(1) as usize,
            window_correction: panel["legacy_yapcor_index"]
                .as_u64()
                .map(|index| index == 2),
        })
    });
    LegacyDisplay {
        panels,
        single: value["layout"] == "single",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_core::workspace::CurveData;

    #[test]
    fn python_spectral_json_keeps_gaps_and_display_channel_labels() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("python.json");
        let mut config = SessionConfig::default();
        config.notes = "NaN and Infinity are text".into();
        config.acquisition.trigger.enabled = true;
        config.acquisition.trigger.mode = "Every Frame".into();
        config.acquisition.trigger.level = 0.;
        config.ai_channels.truncate(2);
        config.ai_channels[0].label = "Force".into();
        config.ai_channels[1].label = "Response".into();
        let document = json!({
            "config": config,
            "measurement": {
                "sample_rate": 2560., "time_data": {"t": [], "channels": {}},
                "spectra": {"f": [10., 20., 30.], "autospectrum": {"Response": [4., "__NaN__", "__inf__"]}},
                "frf": {"ai0->ai1": {"real": [1., "__NaN__", 3.], "imag": [-1., 0., 1.]}},
                "metadata": {"source": "legacy_vna", "legacy_display_state": {
                    "layout": "single", "top": {"mode": "frf", "value_mode": "phase",
                        "trace_names": ["ai0->ai1"], "reference_channel": "ai0", "xscale": "log"}
                }}
            }
        });
        std::fs::write(
            &path,
            document
                .to_string()
                .replace("\"__NaN__\"", "NaN")
                .replace("\"__inf__\"", "Infinity"),
        )
        .unwrap();
        let AnalysisSource::Legacy(dataset, curves, Some(_)) =
            super::super::read_for_analysis(&path, &Default::default()).unwrap()
        else {
            panic!("Expected stored curves");
        };
        assert_eq!(dataset.metadata["notes"], "NaN and Infinity are text");
        assert_eq!(dataset.channel_names, ["Force", "Response"]);
        assert!(dataset.values.is_empty());
        let display: LegacyDisplay =
            serde_json::from_value(dataset.metadata["legacy_display"].clone()).unwrap();
        let top = display.panels[0].as_ref().unwrap();
        assert!(display.single);
        assert_eq!(top.channels.as_deref(), Some(&["Response".into()][..]));
        assert_eq!(top.reference.as_deref(), Some("Force"));
        assert_eq!(top.value_mode, Some(ValueMode::Phase));
        let frf = curves
            .iter()
            .find(|curve| curve.trace == TraceKind::Frf)
            .unwrap();
        let CurveData::Complex { x, y } = &frf.data else {
            panic!("Expected complex FRF");
        };
        assert_eq!(x, &[10., 20., 30.]);
        assert_eq!(y[0].unwrap().im, -1.);
        assert!(y[1].is_none());
    }
}
