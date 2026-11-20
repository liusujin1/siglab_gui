use crate::{foundation, runtime::Snapshot};
use std::sync::atomic::{AtomicBool, Ordering};
use vna_core::{
    ground::RealCurve,
    traces::TraceKind,
    units,
    workspace::{CurveData, Workspace, WorkspaceCurve},
    Error, Result,
};

pub fn series(
    snapshot: &Snapshot,
    label: &str,
    trace: TraceKind,
    cancel: &AtomicBool,
) -> Result<Option<WorkspaceCurve>> {
    let (series_label, occurrence) = label
        .rsplit_once('#')
        .and_then(|(base, index)| {
            index
                .parse::<usize>()
                .ok()
                .filter(|index| *index > 1)
                .map(|index| (base, index))
        })
        .unwrap_or((label, 1));
    let Some((file, number)) = series_label.rsplit_once("+ch") else {
        return Ok(None);
    };
    let Some(channel) = number
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
    else {
        return Ok(None);
    };
    let mut matches = snapshot.datasets.iter().filter(|entry| {
        let source = &entry.source;
        let name = if source
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("vna"))
        {
            source.file_stem()
        } else {
            source.file_name()
        };
        name.is_some_and(|name| name == file) && channel < entry.dataset.channel_names.len()
    });
    let Some(entry) = matches.nth(occurrence - 1) else {
        return Ok(None);
    };
    if occurrence == 1 && matches.next().is_some() {
        return Err(Error::Invalid(format!(
            "有多个已打开的数据文件匹配 {label}"
        )));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("已取消加载处理配方".into()));
    }

    let archived = if trace == TraceKind::Psd {
        let archived_index = entry.archived_channels().iter()
            .position(|name| name == &entry.dataset.channel_names[channel]).unwrap_or(channel);
        let per_bin = || {
            let power = foundation::stored(snapshot, entry, TraceKind::Autospectrum, archived_index, None)?;
            let metadata = &power.provenance.metadata;
            let bandwidth = metadata
                .get("stored_rbw_hz")
                .or_else(|| metadata.get("archived_power_rbw_hz"))?
                .as_f64()?;
            if !bandwidth.is_finite() || bandwidth <= 0. {
                return None;
            }
            let CurveData::Real { x, y } = &power.data else {
                return None;
            };
            let mut curve = power.clone();
            curve.trace = TraceKind::Psd;
            curve.unit = format!("{}/Hz", power.unit);
            if let Some(unit) = metadata
                .get("legacy_display_unit")
                .and_then(serde_json::Value::as_str)
            {
                curve
                    .provenance
                    .metadata
                    .insert("legacy_display_unit".into(), format!("{unit}/Hz").into());
            }
            curve.data = CurveData::real(RealCurve {
                x: x.clone(),
                y: y.iter()
                    .map(|value| value.map_or(f64::NAN, |value| value / bandwidth))
                    .collect(),
            });
            Some(curve)
        };
        // Python's recipe PSD reads VNA autospectrum bin powers without the plot's window correction.
        per_bin()
            .or_else(|| foundation::stored(snapshot, entry, TraceKind::Psd, archived_index, None).cloned())
    } else {
        None
    };
    let mut curve = if let Some(mut archive) = archived {
        archive.provenance.parent_ids = vec![archive.id];
        archive
    } else if matches!(trace, TraceKind::Time | TraceKind::Psd) {
        let Some(current) = entry.analysis.as_deref() else { return Ok(None); };
        let mut options = entry.options.clone();
        options.quantity = vna_core::ground::Quantity::Original;
        let mut analysis = None;
        if options.quantity != entry.options.quantity {
            analysis = Some(vna_core::analysis::analyze_cancellable(
                &entry.dataset,
                &options,
                cancel,
                &mut |_, _| {},
            )?);
        }
        Workspace::analysis_curve(analysis.as_ref().unwrap_or(current), channel, trace)?
    } else {
        return Ok(None);
    };
    if trace == TraceKind::Psd {
        let archived_unit = curve
            .provenance
            .metadata
            .get("legacy_display_unit")
            .and_then(serde_json::Value::as_str);
        let scale = crate::plot_data::archived_scale(&curve, true);
        if let Some(archived_unit) = archived_unit {
            curve.unit = archived_unit.into();
            if let CurveData::Real { y, .. } = &mut curve.data {
                for value in y.iter_mut().flatten() {
                    *value *= scale;
                }
            }
        }
        if let CurveData::Real { x, y } = &curve.data {
            curve.data = CurveData::real(vna_core::curves::sorted_points(
                x,
                &y.iter()
                    .map(|value| value.unwrap_or(f64::NAN))
                    .collect::<Vec<_>>(),
                true,
            ));
        }
        if units::density_base(&curve.unit).is_none() {
            return Err(Error::Invalid(format!("{label} 缺少 PSD 密度单位")));
        }
    }
    curve.name = label.into();
    curve.provenance.source_files = vec![entry.source.to_string_lossy().into_owned()];
    Ok(Some(curve))
}
