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
    if trace == TraceKind::Frf {
        let Some((source, _)) = snapshot.workspace_transfer_choices().into_iter()
            .find(|(_, name)| name == label) else { return Ok(None); };
        let mut curve = crate::workspace_input::prepare(snapshot, source, false, cancel)?;
        curve.provenance.metadata.insert("workspace_dataset_transfer".into(), true.into());
        return Ok(Some(curve));
    }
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
    let mut curve = dataset_series(snapshot, entry, channel, label, trace, cancel)?;
    if let Some(curve) = curve.as_mut().filter(|curve| curve.provenance.parent_ids.is_empty()) {
        crate::workspace_input::bind_dataset_input(curve, entry, channel);
    }
    Ok(curve)
}

pub(crate) fn live_target<'a>(
    snapshot: &Snapshot, curve: &'a WorkspaceCurve,
) -> Option<(crate::workspace_input::DatasetInput, &'a str)> {
    let metadata = &curve.provenance.metadata;
    let label = metadata.get("python_series_label")?.as_str()?;
    let dataset = metadata.get("analysis_dataset")?.as_u64()?;
    let channel = usize::try_from(metadata.get("workspace_dataset_input_index")?.as_u64()?).ok()?;
    let channel_name = metadata.get("analysis_channel")?.as_str()?;
    let entry = snapshot.datasets.iter().find(|entry| entry.id == dataset)?;
    let source_file = curve.provenance.source_files.first()?;
    (entry.source == std::path::Path::new(source_file)
        && entry.dataset.channel_names.get(channel).is_some_and(|name| name == channel_name))
        .then_some((crate::workspace_input::DatasetInput { dataset, channel }, label))
}

pub(crate) fn dataset_series(
    snapshot: &Snapshot,
    entry: &crate::runtime::DatasetEntry,
    channel: usize,
    label: &str,
    trace: TraceKind,
    cancel: &AtomicBool,
) -> Result<Option<WorkspaceCurve>> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("已取消读取曲线数据".into()));
    }

    let Some(channel_name) = entry.dataset.channel_names.get(channel) else { return Ok(None); };
    let archived = if trace == TraceKind::Psd {
        let archived_index = entry.archived_channels().iter()
            .position(|name| name == channel_name).unwrap_or(channel);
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
        crate::plot_data::ArchivedGains::new(entry).apply(&mut archive)?;
        archive.provenance.parent_ids = vec![archive.id];
        archive
    } else if matches!(trace, TraceKind::Time | TraceKind::Psd) {
        let Some(current) = entry.analysis.as_deref() else { return Ok(None); };
        let mut options = entry.options.clone();
        options.quantity = vna_core::ground::Quantity::Original;
        let mut analysis = None;
        if trace == TraceKind::Psd && entry.requires_recording_spectra(&options) {
            if options != entry.options || current.recording_spectrum.is_none() {
                analysis = Some(crate::runtime::recording_analysis(entry, &options, cancel)?);
            }
        } else if options.quantity != entry.options.quantity {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{runtime::{Request, Runtime}, Product};
    use std::{path::Path, time::{Duration, Instant}};

    #[test]
    fn legacy_recipe_psd_scales_archived_power_once_and_keeps_its_source() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let runtime = Runtime::start(Product::Analysis);
        runtime.request(Request::Load { path: root.join("../../../dsa/vna/sample.vna") });
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut view = loop {
            let view = runtime.snapshot();
            assert!(view.error.is_none(), "{:?}", view.error);
            if !view.busy && !view.datasets.is_empty() { break view; }
            assert!(Instant::now() < deadline, "{}", view.status);
            std::thread::sleep(Duration::from_millis(5));
        };
        let cancel = AtomicBool::new(false);
        let baseline = series(&view, "sample+ch1", TraceKind::Psd, &cancel).unwrap().unwrap();
        assert_eq!(baseline.provenance.parent_ids.len(), 1);
        let entry = &mut view.datasets[0];
        entry.options.calibrations = entry.options.editable_calibrations(&entry.dataset).unwrap();
        entry.options.calibrations[0].factor *= -2.;
        let calibrated = series(&view, "sample+ch1", TraceKind::Psd, &cancel).unwrap().unwrap();
        assert_eq!(calibrated.provenance.parent_ids, baseline.provenance.parent_ids);
        assert_eq!(calibrated.unit, baseline.unit);
        let original = baseline.data.as_real().unwrap();
        let adjusted = calibrated.data.as_real().unwrap();
        assert_eq!(original.x, adjusted.x);
        assert!(original.y.iter().any(|&value| value > 0.));
        for (old, new) in original.y.iter().zip(&adjusted.y) {
            assert!((old * 4. - new).abs() <= 1e-10 + new.abs() * 1e-6);
        }
    }

    #[test]
    fn workspace_operation_applies_displayed_psd_and_imported_psd_in_one_undo_step() {
        use crate::runtime::{WorkspacePowerSource, WorkspaceRequest};
        use vna_core::workspace::{power_operation::Operation, Command};

        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let bridge = root.join("../../target/format-bridge/Release/vna_formats.dll");
        if std::env::var_os("VNA_FORMATS_DLL").is_none() && bridge.is_file() {
            std::env::set_var("VNA_FORMATS_DLL", bridge);
        }
        let runtime = Runtime::start(Product::Analysis);
        let request = |request| {
            let revision = runtime.snapshot().revision;
            runtime.request(request);
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let view = runtime.snapshot();
                if !view.busy && view.revision > revision {
                    assert!(view.error.is_none(), "{:?}", view.error);
                    return view;
                }
                assert!(Instant::now() < deadline, "{}", view.status);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let sample = root.join("../../../dsa/vna/sample.vna");
        let input = request(Request::Load { path: sample });
        let loaded = &input.datasets[0];
        let mut raw = dataset_series(&input, loaded, 0, "运算输入", TraceKind::Psd, &AtomicBool::new(false))
            .unwrap().unwrap();
        let powers = raw.data.as_real().unwrap();
        raw.id = 0;
        let before = request(Request::Workspace(WorkspaceRequest::AddCurves(vec![raw])));
        let mut display = before.workspace.curves.last().unwrap().clone();
        let saved_id = display.id;
        display.name = "当前换算图".into();
        display.data = CurveData::real(RealCurve {
            x: powers.x.clone(), y: powers.y.iter().map(|value| value * 2.).collect(),
        });
        let (committed, receipt) = std::sync::mpsc::channel();
        let result = request(Request::Workspace(WorkspaceRequest::OperatePower {
            sources: [
                WorkspacePowerSource::CurrentResult(saved_id),
                WorkspacePowerSource::Dataset { id: loaded.id, channel: 0 },
            ],
            current_results: vec![(WorkspacePowerSource::CurrentResult(saved_id), display)],
            display: crate::mimo_display::MimoDisplay {
                quantity: vna_core::ground::Quantity::Original, highpass: None,
            },
            operation: Operation::Subtract,
            name: "运算输入".into(),
            committed,
        }));
        let committed_revision = receipt.try_recv().unwrap();
        assert!(result.revision >= committed_revision);
        assert_eq!(result.workspace.curves.len(), before.workspace.curves.len() + 1);
        let curve = result.workspace.curves.last().unwrap();
        assert_eq!(result.last_derivation_ids, [curve.id]);
        assert_eq!(curve.name, "运算输入#2");
        let data = curve.data.as_real().unwrap();
        let positive = vna_core::curves::sorted_points(&powers.x, &powers.y, true);
        assert_eq!(data.x, positive.x);
        for (&power, &value) in positive.y.iter().zip(&data.y) {
            assert!((power - value).abs() <= 1e-10 + power.abs() * 1e-6);
        }
        let undo = request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
        assert_eq!(undo.workspace.curves.len(), before.workspace.curves.len());
        for (restored, original) in undo.workspace.curves.iter().zip(&before.workspace.curves) {
            assert_eq!((restored.id, &restored.data), (original.id, &original.data));
        }
    }
}
