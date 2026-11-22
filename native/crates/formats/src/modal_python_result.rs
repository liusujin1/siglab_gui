use super::{invalid, Encoder, Identified};
use num_complex::Complex64;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use vna_core::Result;

pub(super) fn fields(encoder: &mut Encoder, value: impl Serialize) -> Result<BTreeMap<String, Value>> {
    let document = serde_json::to_value(value)?;
    Ok(document
        .as_object()
        .ok_or_else(invalid)?
        .iter()
        .map(|(name, value)| (name.clone(), encoder.value(value)))
        .collect())
}

/// Encode the Rust result and the legacy view of it using the same numeric arrays.
pub(super) fn encode(encoder: &mut Encoder, identified: Identified) -> Result<(Value, Value)> {
    let Identified { mut input, mut result } = identified;
    let channels = input.measurements.len();
    let count = result.frequency_hz.len();
    let frequency = encoder.array(&[count], std::mem::take(&mut result.frequency_hz))?;
    let measured = matrix(encoder, std::mem::take(&mut result.measured), channels)?;
    let reconstructed = optional_matrix(encoder, result.reconstructed.take(), channels)?;
    let residuals = optional_matrix(encoder, result.residual_coefficients.take(), channels)?;
    let errors = result.channel_errors.take().map(|values| encoder.array(&[channels], values))
        .transpose()?.unwrap_or(Value::Null);
    let modes = std::mem::take(&mut result.modes);
    let automac = encoder.array(
        &[modes.len(), modes.len()],
        std::mem::take(&mut result.automac).into_iter().flatten().collect::<Vec<_>>(),
    )?;
    let mut native_modes = Vec::with_capacity(modes.len());
    let mut legacy_modes = Vec::with_capacity(modes.len());
    for mut mode in modes {
        let shape = encoder.array(&[channels], std::mem::take(&mut mode.shape))?;
        let coefficients = encoder.array(&[channels], std::mem::take(&mut mode.coefficients))?;
        let mut row = fields(encoder, mode)?;
        row.insert("shape".into(), shape);
        row.insert("coefficients".into(), coefficients);
        native_modes.push(encoder.object(row.clone()));
        for key in ["mass_kg", "stiffness_n_m", "damping_n_s_m"] {
            row.insert(key.into(), Value::Null);
        }
        row.insert("source_pole_stable".into(), json!(false));
        row.insert("status".into(), json!("历史结果，仅供比对，请重新识别"));
        legacy_modes.push(encoder.object(row));
    }
    let poles = std::mem::take(&mut result.poles);
    let mut native_poles = Vec::with_capacity(poles.len());
    let mut legacy_poles = Vec::with_capacity(poles.len());
    for mut pole in poles {
        // A complex scalar list keeps large pole tables within the archive entry limit.
        let vector = list(std::mem::take(&mut pole.vector).into_iter()
            .map(|value| json!({"type":"complex","value":[value.re,value.im]})).collect());
        let mut row = fields(encoder, pole)?;
        row.insert("vector".into(), vector);
        native_poles.push(encoder.object(row.clone()));
        row.insert("stable".into(), json!(false));
        row.insert("stable_count".into(), json!(0));
        row.insert("stability_reason".into(), json!("跨实现导入，请重新识别"));
        legacy_poles.push(encoder.object(row));
    }
    let diagnostics = encoder.value(&json!({"lines": result.diagnostics}));
    let mut common = fields(encoder, result)?;
    common.insert("frequency_hz".into(), frequency.clone());
    common.insert("measured".into(), measured.clone());
    common.insert("reconstructed".into(), reconstructed);
    common.insert("channel_errors".into(), errors);
    common.insert("residual_coefficients".into(), residuals);
    common.insert("automac".into(), automac);
    let mut native = common.clone();
    native.insert("modes".into(), list(native_modes));
    native.insert("poles".into(), list(native_poles));
    common.insert("modes".into(), list(legacy_modes));
    common.insert("poles".into(), list(legacy_poles));
    common.insert("diagnostics".into(), diagnostics);
    common.insert("historical".into(), json!(true));
    common.insert("measurements".into(), encoder.value(&json!(
        input.measurements.iter().map(|m| json!({
            "label": m.label, "file_name": m.file_name, "force_key": m.force_key,
            "response_key": m.response_key, "point": m.point, "axis": m.axis,
            "coordinates": m.coordinates, "response_unit": m.response_unit, "force_unit": m.force_unit,
            "response_factor": m.response_factor, "force_factor": m.force_factor,
            "force_axis": m.force_axis, "mass_warning": m.mass_warning,
        })).collect::<Vec<_>>()
    )));
    input.frequency_hz.clear();
    input.receptance.clear();
    let mut input = fields(encoder, input)?;
    input.insert("frequency_hz".into(), frequency);
    input.insert("receptance".into(), measured);
    let input = encoder.object(input);
    let native = encoder.object(native);
    let native = encoder.object(BTreeMap::from([("input".into(), input), ("result".into(), native)]));
    Ok((native, encoder.object(common)))
}

fn list(values: Vec<Value>) -> Value {
    json!({"type":"list","value":values})
}

fn matrix(encoder: &mut Encoder, value: Vec<Vec<Complex64>>, channels: usize) -> Result<Value> {
    encoder.array(&[value.len(), channels], value.into_iter().flatten().collect::<Vec<_>>())
}

fn optional_matrix(
    encoder: &mut Encoder,
    value: Option<Vec<Vec<Complex64>>>,
    channels: usize,
) -> Result<Value> {
    Ok(value.map(|rows| matrix(encoder, rows, channels)).transpose()?.unwrap_or(Value::Null))
}
