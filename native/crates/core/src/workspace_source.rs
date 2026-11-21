use crate::{traces::TraceKind, units::format_significant, workspace::CurveData};
use std::ops::Range;

pub fn label(name: &str, gain: f64) -> String {
    if gain.is_finite() && (gain - 1.).abs() > 2e-12 {
        format!("待换算: {name} (x{})", format_significant(gain, 6))
    } else {
        format!("待换算: {name}")
    }
}

/// Workspace curves have a strictly increasing, validated axis.
pub fn span(axis: &[f64], trace: TraceKind, band: [Option<f64>; 2]) -> Range<usize> {
    if trace != TraceKind::Psd {
        return 0..axis.len();
    }
    let start = band[0].map_or(0, |low| axis.partition_point(|f| *f < low));
    let end = band[1].map_or(axis.len(), |high| axis.partition_point(|f| *f <= high));
    start..end.max(start)
}

pub fn project(data: &CurveData, trace: TraceKind, span: Range<usize>, gain: f64) -> Option<CurveData> {
    let CurveData::Real { x, y } = data else { return None };
    let factor = if trace == TraceKind::Psd { gain.powi(2) } else { gain };
    let x = x.get(span.clone())?.to_vec();
    let y = y.get(span)?.iter()
        .map(|value| value.map(|sample| sample * factor).filter(|sample| sample.is_finite()))
        .collect();
    Some(CurveData::Real { x, y })
}
