use super::*;
use vna_core::{logs, workspace::{Document, Workspace, WorkspaceCurve}};
use vna_formats::{
    external_import::{self, Imported, Options},
    mat::AnalysisSource,
};

enum Source {
    Dataset(DatasetEntry),
    Table(TableEntry),
}

impl Source {
    fn path(&self) -> &Path {
        match self {
            Self::Dataset(entry) => &entry.source,
            Self::Table(entry) => &entry.source,
        }
    }
}

pub(super) fn refresh(state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<Workspace>>,
    cancel: &AtomicBool) -> Result<()> {
    let sources: Vec<_> = {
        let view = state.lock().unwrap_or_else(|error| error.into_inner());
        view.datasets.iter().cloned().map(Source::Dataset)
            .chain(view.tables.iter().cloned().map(Source::Table)).collect()
    };
    if sources.is_empty() {
        return Err(Error::Invalid("没有可刷新的数据源".into()));
    }
    let mut report = LoadReport { total: sources.len(), refreshing: true, ..Default::default() };
    publish_report(state, &report);
    let mut sources = sources.into_iter();
    while let Some(source) = sources.next() {
        let path = source.path().to_owned();
        if cancel.load(Ordering::Relaxed) {
            report.skipped.push(path);
            report.skipped.extend(sources.map(|source| source.path().to_owned()));
            break;
        }
        let result = match source {
            Source::Dataset(entry) => refresh_dataset(entry, state, workspace, cancel),
            Source::Table(entry) => refresh_table(entry, state, workspace, cancel),
        };
        if cancel.load(Ordering::Relaxed) {
            report.skipped.push(path);
            report.skipped.extend(sources.map(|source| source.path().to_owned()));
            break;
        }
        report.outcomes.push(LoadOutcome { path, result: result.map_err(|error| error.to_string()) });
        if report.outcomes.len() < report.total { publish_report(state, &report); }
    }
    report.finished = true;
    publish_report(state, &report);
    Ok(())
}

fn publish_report(state: &Arc<Mutex<Snapshot>>, report: &LoadReport) {
    update(state, |view| {
        view.status = report.summary();
        view.load_report = Some(Arc::new(report.clone()));
    });
}

fn reload_table(path: &Path, previous: &Imported, cancel: &AtomicBool) -> Result<Imported> {
    let options = match &previous.options {
        Some(options) => options.clone(),
        None => {
            let options = Options {
                sheet: vna_formats::tables::is_workbook(path).then(|| previous.table.name.clone()),
                ..Default::default()
            };
            let inferred = external_import::from_table(path, previous.table.clone(), &options, cancel)?;
            let same_dataset = match (&previous.dataset, &inferred.dataset) {
                (Some(old), Some(new)) => old.channel_names == new.channel_names
                    && old.sample_rate == new.sample_rate && old.units == new.units && old.values == new.values,
                (None, None) => true,
                _ => false,
            };
            if !same_dataset || previous.kind != inferred.kind || previous.curves.len() != inferred.curves.len()
                || previous.curves.iter().zip(&inferred.curves).any(|(a, b)| !same_curve(a, b)) {
                return Err(Error::Invalid("旧工程缺少原始列映射，请按原设置重新导入".into()));
            }
            options
        }
    };
    let imported = external_import::load(path, &options, cancel)?;
    if imported.kind != previous.kind || imported.table.headers != previous.table.headers {
        return Err(Error::Invalid("原文件的表头或导入类型已变化，请重新选择工作表和数据列".into()));
    }
    Ok(imported)
}

fn same_curve(a: &WorkspaceCurve, b: &WorkspaceCurve) -> bool {
    use vna_core::workspace::CurveData;
    a.trace == b.trace && a.unit == b.unit && a.name == b.name && match (&a.data, &b.data) {
        (CurveData::Real { x, y }, CurveData::Real { x: x2, y: y2 }) => x == x2 && y == y2,
        (CurveData::Complex { x, y }, CurveData::Complex { x: x2, y: y2 }) => x == x2 && y == y2,
        _ => false,
    }
}

pub(super) fn original_id(source: &WorkspaceCurve, workspace: &Document) -> Option<u64> {
    if source.id != 0 { return Some(source.id); }
    let mut matches = workspace.curves.iter().filter(|curve| same_curve(source, curve)
        && source.provenance.source_files == curve.provenance.source_files);
    match (matches.next(), matches.next()) {
        (Some(curve), None) => Some(curve.id),
        _ => None,
    }
}

pub(crate) fn original_ids(curves: &[WorkspaceCurve], workspace: &Document) -> Result<Vec<u64>> {
    curves.iter().map(|source| original_id(source, workspace).ok_or_else(||
        Error::Invalid("无法唯一匹配旧工程的原始曲线，请重新导入该数据源".into()))).collect()
}

fn refresh_dataset(mut entry: DatasetEntry, state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<Workspace>>,
    cancel: &AtomicBool) -> Result<()> {
    let (dataset, curves, recorded, mut imported) = if let Some(previous) = &entry.imported {
        let imported = reload_table(&entry.source, previous, cancel)?;
        let dataset = imported.dataset.clone().ok_or_else(|| Error::Invalid("刷新后源文件不再包含时域数据".into()))?;
        (dataset, imported.curves.clone(), None, Some(imported))
    } else if entry.dataset.metadata.contains_key("recording_source") {
        let range = &entry.dataset.metadata;
        let start = range.get("recording_sample_start").and_then(serde_json::Value::as_u64).unwrap_or(0);
        let end = range.get("recording_sample_end").and_then(serde_json::Value::as_u64);
        let mut progress = |current, total| update(state, |view| view.status = format!("读取记录 {current}/{total} 点…"));
        let explicit = range.get("recording_explicit_range").and_then(serde_json::Value::as_bool);
        let dataset = match end.filter(|_| explicit.unwrap_or(start != 0)) {
            Some(end) => vna_formats::recording::load_recording_range(&entry.source, start, end, cancel, &mut progress)?,
            None => vna_formats::recording::load_recording_preview(&entry.source, cancel, &mut progress)?,
        };
        (Arc::new(dataset), Vec::new(), None, None)
    } else {
        match read_data_source(&entry.source, state, cancel, None)? {
            AnalysisSource::Dataset(dataset) => (Arc::new(dataset), Vec::new(), None, None),
            AnalysisSource::Legacy(dataset, curves, recorded) => (Arc::new(dataset), curves, recorded, None),
            AnalysisSource::Cangfu(_) => return Err(Error::Invalid("原文件的数据类型已变化，请重新导入".into())),
        }
    };
    if dataset.channel_names != entry.dataset.channel_names || dataset.units != entry.dataset.units
        || dataset.values.is_empty() != entry.dataset.values.is_empty()
        || recorded.is_some() != entry.recorded_vna.is_some() {
        return Err(Error::Invalid("源文件的通道、单位或测量类型已变化，请重新导入".into()));
    }
    {
        let view = state.lock().unwrap_or_else(|error| error.into_inner());
        let samples = view.datasets.iter().filter(|other| other.id != entry.id).map(|other| other.dataset.as_ref())
            .chain(std::iter::once(dataset.as_ref())).flat_map(|dataset| &dataset.values).map(Vec::len).sum::<usize>();
        let bins = view.datasets.iter().filter(|other| other.id != entry.id).filter_map(|other| other.recorded_vna.as_ref())
            .chain(recorded.as_ref()).map(|recording| recording.bin_values()).fold(0, usize::saturating_add);
        if samples > 16_000_000 || bins > 16_000_000 {
            return Err(Error::Invalid("刷新后的数据超过当前工程容量".into()));
        }
    }
    let mut saved = entry.session.clone();
    saved.acquisition.sample_rate = dataset.sample_rate;
    let readme = vna_formats::text::read_condition_notes(&entry.source, dataset.metadata.contains_key("recording_source"));
    let embedded_notes = |dataset: &Dataset| dataset.metadata.get("notes").and_then(serde_json::Value::as_str)
        .unwrap_or_default().to_owned();
    let previous_notes = embedded_notes(&entry.dataset);
    let previous_notes = entry.readme.as_ref().map_or(previous_notes.as_str(), |readme| readme.notes(&previous_notes));
    if entry.notes == previous_notes {
        entry.notes = readme.notes(&embedded_notes(&dataset)).to_owned();
    }
    saved.notes.clone_from(&entry.notes);
    let previous_calibration = AnalysisOptions::for_dataset(&entry.dataset)?.calibrations;
    if entry.options.calibrations == previous_calibration {
        entry.options.calibrations = AnalysisOptions::for_dataset(&dataset)?.calibrations;
    }
    let (analysis, frame, measurement, session) = prepare_entry(&dataset, &entry.options, Some(saved), state, cancel)?;
    let mut candidate = workspace.lock().unwrap_or_else(|error| error.into_inner()).clone();
    let ids = if !entry.source_curve_ids.is_empty() {
        entry.source_curve_ids.clone()
    } else if let Some(previous) = &entry.imported {
        original_ids(&previous.curves, &candidate.document)?
    } else if entry.vna_curves.len() == curves.len() {
        entry.vna_curves.clone()
    } else {
        return Err(Error::Invalid("旧工程缺少原始频谱索引，请重新导入该数据源".into()));
    };
    if !curves.is_empty() || !ids.is_empty() { candidate.refresh_source_curves(&ids, &curves)?; }
    if let Some(imported) = &mut imported {
        for (curve, &id) in imported.curves.iter_mut().zip(&ids) { curve.id = id; }
    }
    entry.dataset = dataset;
    entry.analysis = analysis;
    entry.frame = frame;
    entry.measurement = measurement;
    entry.session = session;
    entry.imported = imported.map(Arc::new);
    entry.recorded_vna = recorded;
    entry.readme = Some(Arc::new(readme));
    entry.source_curve_ids = ids;
    let logs = refresh_log_views(state, &candidate.document, &entry.source_curve_ids, cancel)?;
    let host_log = refresh_host_log(state, &candidate.document, &entry.source_curve_ids, cancel)?;
    if cancel.load(Ordering::Relaxed) { return Ok(()); }
    install_workspace(state, workspace, candidate, |view| {
        if view.active_dataset == Some(entry.id) {
            let assignments = view.take_plot_assignments();
            activate_dataset(view, &entry);
            view.restore_plot_assignments(assignments);
        }
        if let Some(previous) = view.datasets.iter_mut().find(|item| item.id == entry.id) { *previous = entry; }
        [view.log_upper, view.log_lower, view.log_third] = logs;
        view.log_page = host_log;
    });
    Ok(())
}

fn refresh_table(mut entry: TableEntry, state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<Workspace>>,
    cancel: &AtomicBool) -> Result<()> {
    let mut imported = reload_table(&entry.source, &entry.imported.0, cancel)?;
    if imported.dataset.is_some() {
        return Err(Error::Invalid("原表格已变为时域数据，请重新导入".into()));
    }
    let mut candidate = workspace.lock().unwrap_or_else(|error| error.into_inner()).clone();
    let ids = original_ids(&entry.imported.0.curves, &candidate.document)?;
    candidate.refresh_source_curves(&ids, &imported.curves)?;
    for (curve, &id) in imported.curves.iter_mut().zip(&ids) { curve.id = id; }
    entry.imported = ProjectImport(Arc::new(imported));
    let readme = vna_formats::text::read_condition_notes(&entry.source, false);
    if entry.notes == entry.readme.as_ref().map_or("", |previous| previous.notes("")) {
        entry.notes = readme.notes("").to_owned();
    }
    entry.readme = Some(Arc::new(readme));
    {
        let view = state.lock().unwrap_or_else(|error| error.into_inner());
        let cells = view.tables.iter().filter(|other| other.id != entry.id).map(TableEntry::cell_count)
            .fold(entry.cell_count(), usize::saturating_add);
        if cells > MAX_STANDALONE_TABLE_CELLS { return Err(Error::Invalid("刷新后的表格超过当前工程容量".into())); }
    }
    let logs = refresh_log_views(state, &candidate.document, &ids, cancel)?;
    let host_log = refresh_host_log(state, &candidate.document, &ids, cancel)?;
    if cancel.load(Ordering::Relaxed) { return Ok(()); }
    install_workspace(state, workspace, candidate, |view| {
        if view.active_table == Some(entry.id) {
            let assignments = view.take_plot_assignments();
            activate_table(view, &entry);
            view.restore_plot_assignments(assignments);
        }
        if let Some(previous) = view.tables.iter_mut().find(|item| item.id == entry.id) { *previous = entry; }
        [view.log_upper, view.log_lower, view.log_third] = logs;
        view.log_page = host_log;
    });
    Ok(())
}

fn refresh_host_log(state: &Arc<Mutex<Snapshot>>, workspace: &Document, ids: &[u64],
    cancel: &AtomicBool) -> Result<Option<Arc<crate::host_logs::Plot>>> {
    let plot = state.lock().unwrap_or_else(|error| error.into_inner()).log_page.clone();
    crate::host_logs::Plot::refresh(plot, workspace, ids, cancel)
}

fn refresh_log_views(state: &Arc<Mutex<Snapshot>>, workspace: &Document, ids: &[u64],
    cancel: &AtomicBool) -> Result<[Option<Arc<LogPlot>>; 3]> {
    let [upper, lower, third] = {
        let view = state.lock().unwrap_or_else(|error| error.into_inner());
        PlotSlot::ALL.map(|slot| view.plot_log(slot).cloned())
    };
    let refresh = |plot: Option<Arc<LogPlot>>| -> Result<Option<Arc<LogPlot>>> {
        let Some(plot) = plot else { return Ok(None); };
        let changed = plot.curves.iter().find(|curve| ids.contains(&curve.id));
        let Some(changed) = changed else { return Ok(Some(plot)); };
        let fresh = workspace.curves.iter().find(|curve| curve.id == changed.id)
            .ok_or_else(|| Error::Invalid("已显示的日志原始曲线缺失".into()))?;
        let source = fresh.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str)
            .ok_or_else(|| Error::Invalid("刷新后日志数据源缺失".into()))?;
        let definition = workspace.log_sources.get(source)
            .ok_or_else(|| Error::Invalid("刷新后日志分组缺失".into()))?;
        let curves = workspace.curves.iter().filter(|curve| ids.contains(&curve.id)
            && curve.provenance.metadata.get("log_source").and_then(serde_json::Value::as_str) == Some(source))
            .cloned().collect::<Vec<_>>();
        let curves = logs::select(definition, &curves, &plot.options, cancel)?;
        Ok(Some(Arc::new(LogPlot { source: source.to_owned(), options: plot.options.clone(), curves })))
    };
    Ok([refresh(upper)?, refresh(lower)?, refresh(third)?])
}

fn install_workspace(state: &Arc<Mutex<Snapshot>>, workspace: &Arc<Mutex<Workspace>>, candidate: Workspace,
    publish: impl FnOnce(&mut Snapshot)) {
    let document = Arc::clone(&candidate.document);
    let (undo, redo) = (candidate.can_undo(), candidate.can_redo());
    *workspace.lock().unwrap_or_else(|error| error.into_inner()) = candidate;
    update(state, |view| {
        view.workspace = document;
        view.workspace_can_undo = undo;
        view.workspace_can_redo = redo;
        publish(view);
    });
}
