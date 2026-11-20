use std::collections::BTreeMap;
use vna_core::{
    modal::Measurement,
    traces::TraceKind,
    units::{physical, Kind},
    workspace::{CurveData, WorkspaceCurve},
};

fn transfer_units(unit: &str) -> (&str, &str) {
    fn trim_unit(value: &str) -> &str {
        value.trim().trim_matches(['(', ')'])
    }
    if physical(unit).kind != Kind::Other {
        return (unit, "");
    }
    unit.match_indices('/')
        .find_map(|(index, _)| {
            let response = trim_unit(&unit[..index]);
            let reference = trim_unit(&unit[index + 1..]);
            let response_kind = physical(response).kind;
            let reference_kind = physical(reference).kind;
            (reference_kind == Kind::Force
                || (matches!(response_kind, Kind::Motion(_))
                    && matches!(reference_kind, Kind::Motion(_)))
                || (!response.is_empty()
                    && !reference.is_empty()
                    && !response.contains('/')
                    && !reference.contains('/')))
            .then_some((response, reference))
        })
        .unwrap_or((unit, ""))
}

fn pair_number(curve: &WorkspaceCurve, field: &str, legacy: &str) -> Option<u64> {
    let metadata = &curve.provenance.metadata;
    metadata
        .get(field)
        .or_else(|| metadata.get(legacy))?
        .as_u64()
        .filter(|&number| number > 0)
}

fn measured_pair(curve: &WorkspaceCurve) -> Option<(&str, u64, u64)> {
    let [file] = curve.provenance.source_files.as_slice() else {
        return None;
    };
    Some((
        file,
        pair_number(curve, "source_reference_number", "vna_reference_number")?,
        pair_number(curve, "source_response_number", "vna_channel_number")?,
    ))
}

pub fn workspace_measurements(curves: &[WorkspaceCurve]) -> Vec<Measurement> {
    let mut coherence_by_source = BTreeMap::new();
    for curve in curves
        .iter()
        .filter(|curve| curve.trace == TraceKind::Coherence)
    {
        if let Some(identity) = measured_pair(curve) {
            coherence_by_source
                .entry(identity)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(curve));
        }
    }
    curves
        .iter()
        .filter(|curve| curve.has_transfer_phase())
        .enumerate()
        .filter_map(|(index, curve)| {
            let CurveData::Complex { x, y } = &curve.data else {
                return None;
            };
            let (response_unit, force_unit) = transfer_units(&curve.unit);
            let source_unit = |field: &str| {
                curve
                    .provenance
                    .metadata
                    .get(field)
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.is_empty())
            };
            let source_key = |field: &str, legacy: &str| {
                pair_number(curve, field, legacy)
                    .and_then(|value| value.checked_sub(1))
                    .map(|index| format!("ai{index}"))
            };
            let file_name = match curve.provenance.source_files.as_slice() {
                [file] => file.clone(),
                _ => String::new(),
            };
            let coherence = measured_pair(curve)
                .and_then(|identity| coherence_by_source.get(&identity).copied().flatten())
                .and_then(|curve| match &curve.data {
                    CurveData::Real {
                        x: frequencies,
                        y: coherence,
                    } if frequencies == x && coherence.len() == y.len() => Some(
                        coherence
                            .iter()
                            .copied()
                            .map(|value| {
                                value
                                    .filter(|v| (-1e-12..=1. + 1e-12).contains(v))
                                    .map(|v| v.clamp(0., 1.))
                            })
                            .collect(),
                    ),
                    _ => None,
                })
                .unwrap_or_default();
            Some(Measurement {
                label: curve.name.clone(),
                file_name,
                force_key: source_key("source_reference_number", "vna_reference_number")
                    .unwrap_or_else(|| format!("workspace:{}:reference", curve.id)),
                response_key: source_key("source_response_number", "vna_channel_number")
                    .unwrap_or_else(|| format!("workspace:{}", curve.id)),
                point: format!("P{}", curve.id),
                axis: 0,
                coordinates: [index as f64, 0., 0.],
                frequency_hz: x.clone(),
                values: y.clone(),
                response_unit: source_unit("source_response_unit")
                    .or_else(|| source_unit("vna_response_unit"))
                    .unwrap_or(response_unit)
                    .into(),
                force_unit: source_unit("source_reference_unit")
                    .or_else(|| source_unit("vna_reference_unit"))
                    .unwrap_or(force_unit)
                    .into(),
                response_factor: 1.,
                force_factor: 1.,
                coherence,
                force_axis: None,
                mass_warning: source_unit("native_modal_amplitude_warning")
                    .unwrap_or_default()
                    .into(),
            })
        })
        .collect()
}

#[cfg(test)]
#[test]
fn transfer_unit_parsing_preserves_slashes_in_motion_units() {
    assert_eq!(transfer_units("m/s^2/m/s^2"), ("m/s^2", "m/s^2"));
    assert_eq!(transfer_units("(mm/s)/N"), ("mm/s", "N"));
    assert_eq!(transfer_units("m/s^2"), ("m/s^2", ""));
    assert_eq!(transfer_units("V/V"), ("V", "V"));
}
