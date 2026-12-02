use super::*;
use vna_formats::project::{self, Display, Document, LogSelection};

pub(super) fn save(path:&Path,snapshot:&Snapshot,display:Display,
    workspace: &Arc<Mutex<vna_core::workspace::Workspace>>, modal_draft: Option<Arc<project::ModalDraft>>, state:&Arc<Mutex<Snapshot>>,
    cancel:Arc<AtomicBool>)->Result<()>{
    let document = document(snapshot, display, workspace, modal_draft);
    project::save(path,&document,cancel.clone())?;
    if !cancel.load(Ordering::Relaxed){update(state,|view|view.status="分析工程已保存".into());}
    Ok(())
}

pub(super) fn document(snapshot: &Snapshot, display: Display,
    workspace: &Arc<Mutex<vna_core::workspace::Workspace>>, modal_draft: Option<Arc<project::ModalDraft>>) -> Document {
    let modal_results = modal_draft.as_deref().map_or_else(project::ModalResults::default, |draft| snapshot.modal_results_for(draft));
    Document{
        format:"pythonvna-native-project".into(),version:1,title:snapshot.session.title.clone(),
        session:snapshot.session.clone(),notes:snapshot.notes.clone(),
        readme: if snapshot.active_dataset.is_none() && snapshot.active_table.is_none() { snapshot.readme.clone() } else { None },
        datasets:snapshot.datasets.iter().map(|entry|project::DatasetEntry{
            id:entry.id,source:entry.source.clone(),dataset:entry.dataset.clone(),options:entry.options.clone(),
            session:entry.session.clone(),notes:entry.notes.clone(),readme:entry.readme.clone(),
            imported:entry.imported.clone().map(ProjectImport),
            attached_lower:entry.attached_lower.iter().copied()
                .filter(|id|snapshot.workspace.curves.iter().any(|curve|curve.id==*id)).collect(),
            vna_curves:entry.vna_curves.iter().copied()
                .filter(|id|snapshot.workspace.curves.iter().any(|curve|curve.id==*id)).collect(),
            archived_spectra: entry.archived_spectra.iter().copied()
                .filter(|id|snapshot.workspace.curves.iter().any(|curve|curve.id==*id)).collect(),
            source_curve_ids: entry.source_curve_ids.clone(),
            recorded_vna:entry.recorded_vna.clone(),
        }).collect(),
        active_dataset:snapshot.active_dataset,
        imported:if snapshot.active_dataset.is_none() && snapshot.active_table.is_none(){
            snapshot.imported.clone().map(ProjectImport)
        }else{None},
        tables: snapshot.tables.iter().cloned().map(|mut entry| {
            for ids in &mut entry.plot {
                ids.retain(|id| snapshot.workspace.curves.iter().any(|curve| curve.id == *id));
            }
            entry
        }).collect(),
        active_table: snapshot.active_table,
        workspace:snapshot.workspace.clone(),workspace_upper:snapshot.workspace_upper.clone(),
        workspace_history: workspace.lock().unwrap_or_else(|error| error.into_inner()).history(),
        modal_draft,
        modal_results,
        workspace_lower:snapshot.workspace_lower.clone(),
        workspace_third:snapshot.workspace_third.clone(),
        last_derivation_ids:snapshot.last_derivation_ids.clone(),
        derivation_psd: snapshot.derivation_psd.clone(),
        log_upper:snapshot.log_upper.as_ref().map(|p|LogSelection{source:p.source.clone(),options:p.options.clone()}),
        log_lower:snapshot.log_lower.as_ref().map(|p|LogSelection{source:p.source.clone(),options:p.options.clone()}),
        log_third:snapshot.log_third.as_ref().map(|p|LogSelection{source:p.source.clone(),options:p.options.clone()}),
        host_log_plot: snapshot.log_page.as_deref().map(crate::host_logs::Plot::project),
        mimo_model:snapshot.mimo_model.clone(), mimo_result:snapshot.mimo_result.clone(),
        foundation_report:snapshot.foundation_report.clone(), display,
    }
}

impl Snapshot {
    pub(crate) fn modal_results_for(&self, draft: &project::ModalDraft) -> project::ModalResults {
        let (identification, candidates) = draft.fingerprints(
            self.modal_result.is_some() || self.modal_local.is_some(),
            !draft.candidates_stale && self.modal_candidates.as_ref().is_some_and(|value| !value.stale));
        let matching = |result: &vna_core::modal::Input| identification.as_ref() == Some(&result.fingerprint);
        project::ModalResults {
            identified: self.modal_input.as_deref().zip(self.modal_result.as_deref())
                .filter(|(input, _)| matching(input))
                .map(|(input, result)| {
                    let mut result = result.clone();
                    result.historical |= draft.fit_stale;
                    vna_formats::modal::Identified { input: input.clone(), result }
                }),
            local: self.modal_local_input.as_deref().zip(self.modal_local.as_deref())
                .filter(|(input, result)| !draft.local_stale && matching(input) && draft.local_frequency_hz.map_or(true, |frequency|
                    result.target_frequency_hz.is_some_and(|target| (frequency - target).abs() <= 1e-10 * frequency.max(1.))))
                .map(|(input, result)| vna_formats::modal::Local { input: input.clone(), result: result.clone() }),
            candidates: self.modal_candidates.as_deref().map(|result| {
                let mut result = result.clone();
                result.stale |= draft.candidates_stale || candidates.as_ref() != Some(&result.fingerprint);
                result
            }),
        }
    }
}

fn restore_log(selection:Option<LogSelection>,workspace:&vna_core::workspace::Document,
    cancel:&AtomicBool)->Result<Option<Arc<LogPlot>>>{
    let Some(selection)=selection else{return Ok(None)};
    let source=workspace.log_sources.get(&selection.source).ok_or_else(||Error::Invalid("工程日志源不存在".into()))?;
    let curves=workspace.curves.iter().filter(|curve|curve.provenance.metadata.get("log_source")
        .and_then(serde_json::Value::as_str)==Some(selection.source.as_str()));
    let curves=vna_core::logs::select_from(source,curves,&selection.options,cancel)?;
    Ok(Some(Arc::new(LogPlot{source:selection.source,options:selection.options,curves})))
}

pub(super) fn load(path:&Path,state:&Arc<Mutex<Snapshot>>,
    workspace:&Arc<Mutex<vna_core::workspace::Workspace>>,cancel:Arc<AtomicBool>)->Result<()>{
    let document=project::load(path,cancel.clone())?;
    restore(document, state, workspace, cancel)
}

pub(super) fn restore(document: Document, state:&Arc<Mutex<Snapshot>>,
    workspace:&Arc<Mutex<vna_core::workspace::Workspace>>,cancel:Arc<AtomicBool>)->Result<()>{
    let candidate_workspace=vna_core::workspace::Workspace::from_history(document.workspace, document.workspace_history)?;
    let mut candidate=Snapshot::default();
    candidate.session=document.session;
    candidate.session.title=document.title;
    candidate.notes=document.notes;
    candidate.readme=document.readme;
    candidate.imported=document.imported.map(|v|v.reconnect(None));
    candidate.workspace=Arc::clone(&candidate_workspace.document);
    candidate.workspace_can_undo=candidate_workspace.can_undo();
    candidate.workspace_can_redo=candidate_workspace.can_redo();
    candidate.project_modal_draft=document.modal_draft;
    if let Some(value) = document.modal_results.identified {
        candidate.modal_input = Some(Arc::new(value.input));
        candidate.modal_result = Some(Arc::new(value.result));
    }
    if let Some(value) = document.modal_results.local {
        candidate.modal_local_input = Some(Arc::new(value.input));
        candidate.modal_local = Some(Arc::new(value.result));
    }
    candidate.modal_candidates = document.modal_results.candidates.map(Arc::new);
    candidate.mimo_model=document.mimo_model;
    candidate.mimo_result=document.mimo_result;
    candidate.foundation_report=document.foundation_report;
    candidate.tables = document.tables.into_iter().map(|mut entry| {
        if entry.readme.is_none() && entry.source.parent().is_some() {
            let readme = vna_formats::text::read_condition_notes(&entry.source, false);
            if readme.path.is_some() {
                if entry.notes.trim().is_empty() {
                    entry.notes = readme.notes("").to_owned();
                }
                entry.readme = Some(Arc::new(readme));
            }
        }
        entry
    }).collect();
    candidate.next_table_id = candidate.tables.iter().map(|entry| entry.id + 1).max().unwrap_or(1);
    for (index,mut entry) in document.datasets.into_iter().enumerate(){
        if cancel.load(Ordering::Relaxed){return Ok(());}
        update(state,|view|view.status=format!("恢复数据集 {}…",index+1));
        let streamed_recording = entry.dataset.metadata.contains_key("recording_source")
            && entry.dataset.metadata.get("partial_preview").and_then(serde_json::Value::as_bool) == Some(true)
            && super::long_recording_selection(&entry.dataset, &entry.options);
        let preview = streamed_recording.then(|| super::recording_preview_options(&entry.options));
        let (mut analysis,frame,measurement,session)=prepare_entry(
            &entry.dataset, preview.as_ref().unwrap_or(&entry.options), Some(entry.session), state, &cancel)?;
        if let Some(analysis) = analysis.as_mut().filter(|_| streamed_recording) {
            Arc::make_mut(analysis).options.clone_from(&entry.options);
        }
        let imported=entry.imported.map(|v|v.reconnect(Some(entry.dataset.clone())));
        candidate.next_dataset_id=candidate.next_dataset_id.max(entry.id+1);
        let archived_spectra = if entry.archived_spectra.is_empty() { entry.vna_curves.clone() } else { entry.archived_spectra };
        if entry.readme.is_none() && entry.source.parent().is_some() {
            let recording = entry.dataset.metadata.contains_key("recording_source");
            let readme = vna_formats::text::read_condition_notes(&entry.source, recording);
            if readme.path.is_some() {
                entry.readme = Some(Arc::new(readme));
            }
        }
        candidate.datasets.push(DatasetEntry{id:entry.id,source:entry.source,dataset:entry.dataset,
            options:entry.options,analysis,frame,measurement,
            session,notes:entry.notes,readme:entry.readme,imported,
            attached_lower:entry.attached_lower,vna_curves:entry.vna_curves,archived_spectra,
            source_curve_ids: entry.source_curve_ids, recorded_vna:entry.recorded_vna});
    }
    if let Some(id)=document.active_dataset {
        let entry=candidate.datasets.iter().find(|v|v.id==id).cloned()
            .ok_or_else(||Error::Invalid("工程活动数据集不存在".into()))?;
        activate_dataset(&mut candidate,&entry);
    } else if let Some(id) = document.active_table {
        let entry = candidate.tables.iter().find(|entry| entry.id == id).cloned()
            .ok_or_else(|| Error::Invalid("工程活动表格不存在".into()))?;
        activate_table(&mut candidate, &entry);
    } else if let Some(imported) = candidate.imported.clone() {
        let id = candidate.next_table_id;
        candidate.tables.push(TableEntry {
            id,
            source: PathBuf::from(&imported.source),
            imported: ProjectImport(imported),
            notes: candidate.notes.clone(),
            readme: candidate.readme.clone(),
            plot: [document.workspace_upper.clone(), document.workspace_lower.clone()],
        });
        candidate.active_table = Some(id);
        candidate.next_table_id = id.saturating_add(1);
    }
    candidate.workspace_upper=document.workspace_upper;
    candidate.workspace_lower=document.workspace_lower;
    candidate.workspace_third=document.workspace_third;
    candidate.last_derivation_ids=document.last_derivation_ids;
    candidate.derivation_psd=document.derivation_psd;
    candidate.log_upper=restore_log(document.log_upper,&candidate.workspace,&cancel)?;
    candidate.log_lower=restore_log(document.log_lower,&candidate.workspace,&cancel)?;
    candidate.log_third=restore_log(document.log_third,&candidate.workspace,&cancel)?;
    if let Some(plot) = document.host_log_plot {
        candidate.log_page = Some(Arc::new(crate::host_logs::Plot::restore(&candidate.workspace, plot, &cancel)?));
    }
    candidate.project_display=Some(Arc::new(document.display));
    candidate.status="分析工程已恢复".into();
    if cancel.load(Ordering::Relaxed){return Ok(());}
    *workspace.lock().unwrap_or_else(|e|e.into_inner())=candidate_workspace;
    update(state,|view|{
        candidate.analysis_three_plots = view.analysis_three_plots;
        candidate.devices=std::mem::take(&mut view.devices);
        candidate.backend=std::mem::take(&mut view.backend);
        candidate.revision=view.revision;
        candidate.busy=true;
        *view=candidate;
    });
    Ok(())
}
