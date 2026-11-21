use super::{CurveData, WorkspaceCurve};
use crate::{traces::TraceKind, units, Result};
use serde::{Deserialize, Serialize};

const METADATA_KEY: &str = "derivation_verification";

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetricKind {
    PsdRms,
    TimeRms,
    SyntheticTimeRms,
    CumulativeThreeSigma,
    ThirdOctavePeak,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Metric {
    pub kind: MetricKind,
    pub value: f64,
    pub unit: String,
}

pub fn metrics(curve: &WorkspaceCurve) -> Vec<Metric> {
    let Some(value) = curve.provenance.metadata.get(METADATA_KEY) else { return Vec::new(); };
    if !value.as_array().is_some_and(|items| items.len() <= 2) { return Vec::new(); }
    serde_json::from_value(value.clone()).unwrap_or_default()
}

pub fn has_metrics(curve: &WorkspaceCurve) -> bool {
    curve.provenance.metadata.get(METADATA_KEY).and_then(serde_json::Value::as_array)
        .is_some_and(|items| (1..=2).contains(&items.len()))
}

pub(super) fn clear(curve: &mut WorkspaceCurve) {
    curve.provenance.metadata.remove(METADATA_KEY);
}

/// Update the result's verification values after its displayed data has been derived.
pub(super) fn record(curve: &mut WorkspaceCurve, source_psd: Option<&WorkspaceCurve>) -> Result<()> {
    let mut items = match source_psd {
        Some(source) => compute(source).into_iter().collect(),
        None => metrics(curve),
    };
    if let Some(item) = compute(curve) {
        let is_time = |kind| matches!(kind, MetricKind::TimeRms | MetricKind::SyntheticTimeRms);
        items.retain(|current| current.kind != item.kind && !(is_time(current.kind) && is_time(item.kind)));
        items.push(item);
    }
    if !items.is_empty() {
        curve.provenance.metadata.insert(METADATA_KEY.into(), serde_json::to_value(items)?);
    }
    Ok(())
}

fn compute(curve: &WorkspaceCurve) -> Option<Metric> {
    let CurveData::Real { x, y } = &curve.data else { return None; };
    let unit = || curve.unit.clone();
    let (kind, value, unit) = match curve.trace {
        TraceKind::Psd => (
            MetricKind::PsdRms,
            psd_rms(x, y)?,
            units::density_base(&curve.unit).unwrap_or_else(|| format!("sqrt(({})·Hz)", curve.unit)),
        ),
        TraceKind::Time => {
            let kind = if curve.provenance.metadata.get("synthetic").and_then(serde_json::Value::as_bool) == Some(true) {
                MetricKind::SyntheticTimeRms
            } else {
                MetricKind::TimeRms
            };
            (kind, time_rms(y)?, unit())
        }
        TraceKind::Cumulative => (MetricKind::CumulativeThreeSigma, y.last().copied().flatten()?, unit()),
        TraceKind::ThirdOctave => (MetricKind::ThirdOctavePeak, y.iter().flatten().copied().reduce(f64::max)?, unit()),
        _ => return None,
    };
    value.is_finite().then_some(Metric { kind, value, unit })
}

fn psd_rms(x: &[f64], y: &[Option<f64>]) -> Option<f64> {
    let scale = y.iter().flatten().copied().reduce(f64::max)?;
    if !scale.is_finite() || scale < 0. { return None; }
    let mut area = None;
    for (axis, values) in x.windows(2).zip(y.windows(2)) {
        let [Some(low), Some(high)] = values else { continue; };
        let step = axis[1] - axis[0];
        if !step.is_finite() || step <= 0. || *low < 0. || *high < 0. || !low.is_finite() || !high.is_finite() {
            continue;
        }
        let trapezoid = if scale == 0. { 0. } else { (0.5 * (low / scale) + 0.5 * (high / scale)) * step };
        area = Some(area.unwrap_or(0.) + trapezoid);
    }
    area.map(|area: f64| area.sqrt() * scale.sqrt())
}

fn time_rms(y: &[Option<f64>]) -> Option<f64> {
    let scale = y.iter().flatten().map(|value| value.abs()).reduce(f64::max)?;
    if scale == 0. { return Some(0.); }
    let mut count = 0;
    let mut power = 0.;
    for &value in y.iter().flatten() {
        count += 1;
        power += (value / scale).powi(2);
    }
    Some((power / f64::from(count)).sqrt() * scale)
}

#[cfg(test)]
#[test]
fn verification_uses_adjacent_psd_bins_and_stable_time_rms() {
    let axis = [1., 2., 3., 7., 9.];
    let power = [Some(4.), Some(4.), None, Some(4.), Some(4.)];
    assert!((psd_rms(&axis, &power).unwrap() - 12_f64.sqrt()).abs() < 1e-12);
    assert_eq!(psd_rms(&[1., 2.], &[Some(0.), Some(0.)]), Some(0.));
    assert_eq!(psd_rms(&[1., 2.], &[Some(4.), None]), None);
    assert_eq!(time_rms(&[Some(-f64::MAX), Some(f64::MAX)]), Some(f64::MAX));
    assert_eq!(time_rms(&[None]), None);
}
