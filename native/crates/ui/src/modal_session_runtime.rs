use super::{
    activate_dataset, activate_table, clear_data_selection, prepare_entry, release_data_sources,
    update, AnalysisOptions, AtomicBool, DatasetEntry, Error, Mutex, Ordering, Path, Result, Snapshot,
};
use std::{collections::BTreeSet, sync::Arc};
use vna_core::{traces::TraceKind, workspace::Workspace};
use vna_formats::modal;

pub(super) fn load(
    path: &Path,
    previous_dataset_ids: &[u64],
    state: &Arc<Mutex<Snapshot>>,
    workspace: &Mutex<Workspace>,
    cancel: &AtomicBool,
) -> Result<()> {
    let (document, sources) = modal::load_for_analysis(path, cancel)?;
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let previous: BTreeSet<_> = previous_dataset_ids.iter().copied().collect();
    let mut snapshot = state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let mut remaining: Vec<_> = snapshot
        .datasets
        .iter()
        .filter(|entry| !previous.contains(&entry.id))
        .cloned()
        .collect();
    let incoming_data = sources
        .iter()
        .map(|source| (&source.dataset, source.recorded.as_deref()));
    let remaining_data = remaining
        .iter()
        .map(|entry| (entry.dataset.as_ref(), entry.recorded_vna.as_deref()));
    let (samples, bins) = incoming_data.chain(remaining_data).fold(
        (0usize, 0usize),
        |(samples, bins), (data, archive)| {
            (
                samples.saturating_add(data.values.iter().map(Vec::len).sum()),
                bins.saturating_add(archive.map_or(0, |archive| archive.bin_values())),
            )
        },
    );
    let limit = vna_formats::project::MAX_DATA_SOURCES;
    if sources.len() + remaining.len() > limit {
        return Err(Error::Invalid(format!("导入模态会话后将超过 {limit} 个数据源，请先关闭不使用的数据集")));
    }
    if samples > 16_000_000 || bins > 16_000_000 {
        return Err(Error::Invalid("导入模态会话后，原始采样或归档频点将超过 1600 万，请先关闭不使用的数据集".into()));
    }
    let mut candidate = workspace
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    let (removed, _) = release_data_sources(&mut snapshot, &mut candidate, |entry| previous.contains(&entry.id), |_| false);
    let mut all_curves = Vec::new();
    let mut staged = Vec::with_capacity(sources.len());
    let mut next = snapshot.next_dataset_id;
    for source in sources {
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let dataset = Arc::new(source.dataset);
        let options = if snapshot.analysis_three_plots {
            AnalysisOptions::for_workbench_dataset(&dataset)?
        } else {
            AnalysisOptions::for_dataset(&dataset)?
        };
        let (analysis, frame, measurement, mut session) =
            prepare_entry(&dataset, &options, None, state, cancel)?;
        session.notes.clone_from(&source.notes);
        let start = all_curves.len();
        all_curves.extend(source.curves);
        staged.push((
            start..all_curves.len(),
            DatasetEntry {
                id: next,
                source: source.path,
                dataset,
                options,
                analysis,
                frame,
                measurement,
                session,
                imported: None,
                notes: source.notes,
                readme: Some(Arc::new(source.readme)),
                attached_lower: Vec::new(),
                vna_curves: Vec::new(),
                archived_spectra: Vec::new(),
                source_curve_ids: Vec::new(),
                recorded_vna: source.recorded,
            },
        ));
        next = next
            .checked_add(1)
            .ok_or_else(|| Error::Invalid("数据源编号已耗尽".into()))?;
    }
    let changed = !all_curves.is_empty();
    let ids = if changed {
        candidate.add_curves(all_curves)?
    } else {
        Vec::new()
    };
    let first_incoming = staged.first().map(|(_, entry)| entry.id);
    for (range, mut entry) in staged {
        let ids = &ids[range];
        entry.source_curve_ids = ids.to_vec();
        entry.vna_curves = ids.to_vec();
        let curves = ids.iter().filter_map(|&id| candidate.curve(id).ok());
        entry.archived_spectra = curves
            .clone()
            .filter(|curve| {
                matches!(
                    curve.trace,
                    TraceKind::Psd | TraceKind::Autospectrum | TraceKind::CrossSpectrum
                )
            })
            .map(|curve| curve.id)
            .collect();
        if let Some(template) = curves
            .clone()
            .find(|curve| curve.trace == TraceKind::Frf)
            .or_else(|| curves.clone().next())
        {
            entry.attached_lower = curves
                .filter(|curve| curve.trace == template.trace && curve.unit == template.unit)
                .take(4)
                .map(|curve| curve.id)
                .collect();
        }
        remaining.push(entry);
    }
    if cancel.load(Ordering::Relaxed) {
        return Ok(());
    }
    let published = (changed || removed > 0).then(|| {
        let document = Arc::clone(&candidate.document);
        let undo = candidate.can_undo();
        let redo = candidate.can_redo();
        *workspace.lock().unwrap_or_else(|error| error.into_inner()) = candidate;
        (document, undo, redo)
    });
    update(state, |view| {
        if let Some((workspace, undo, redo)) = published {
            view.workspace = workspace;
            view.workspace_can_undo = undo;
            view.workspace_can_redo = redo;
        }
        if removed > 0 {
            view.workspace_upper = snapshot.workspace_upper;
            view.workspace_lower = snapshot.workspace_lower;
            view.workspace_third = snapshot.workspace_third;
            view.workspace_result_plot = snapshot.workspace_result_plot;
            view.log_upper = snapshot.log_upper;
            view.log_lower = snapshot.log_lower;
            view.log_third = snapshot.log_third;
            view.log_page = snapshot.log_page;
        }
        view.datasets = remaining;
        view.next_dataset_id = next;
        let active_retained = view.active_table.is_some()
            || view
                .datasets
                .iter()
                .any(|entry| Some(entry.id) == view.active_dataset);
        if !active_retained {
            if let Some(entry) = view
                .datasets
                .iter()
                .find(|entry| Some(entry.id) == first_incoming)
                .or_else(|| view.datasets.first())
                .cloned()
            {
                activate_dataset(view, &entry);
            } else if let Some(entry) = view.tables.last().cloned() {
                activate_table(view, &entry);
            } else if view.active_dataset.is_some() {
                clear_data_selection(view);
            }
        }
        view.modal_input = document
            .identified
            .as_ref()
            .map(|value| Arc::new(value.input.clone()));
        view.modal_result = document
            .identified
            .as_ref()
            .map(|value| Arc::new(value.result.clone()));
        view.modal_candidates = document.candidates.clone().map(Arc::new);
        view.modal_local_input = document
            .local
            .as_ref()
            .map(|value| Arc::new(value.input.clone()));
        view.modal_local = document
            .local
            .as_ref()
            .map(|value| Arc::new(value.result.clone()));
        view.status = if document.warnings.is_empty() {
            "模态会话已恢复".into()
        } else {
            document.warnings.join("；")
        };
        view.modal_document = Some(Arc::new(document));
    });
    Ok(())
}
