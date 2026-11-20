use super::*;
use vna_core::traces::TraceKind;
use vna_formats::{mat::AnalysisSource, project::{Display, Document}};

pub(super) fn open(
    snapshot: &Snapshot, display: Display, notes: String,
    workspace: &Arc<Mutex<vna_core::workspace::Workspace>>, executable: Option<&Path>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let from = executable.map(Path::to_owned).map_or_else(std::env::current_exe, Ok)?;
    let target = from.with_file_name("VIanalysis.exe");
    if !target.is_file() {
        return Err(Error::Invalid("请将 VIanalysis.exe 与 PythonVNATest.exe 放在同一发行目录".into()));
    }
    let document = document(snapshot, display, notes, workspace, &cancel)?;
    if cancel.load(Ordering::Relaxed) { return Ok(()); }
    let mut command = ProcessCommand::new(target);
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let Some(document) = document else {
        command.stdin(Stdio::null()).spawn()?;
        return Ok(());
    };
    document.validate()?;
    if cancel.load(Ordering::Relaxed) { return Ok(()); }
    let mut child = command.arg("--measurement-stdin").stdin(Stdio::piped()).spawn()?;
    let input = child.stdin.take().ok_or_else(|| Error::Invalid("无法打开测量传输通道".into()))?;
    vna_formats::project::write_json(input, &document, cancel)
}

fn document(
    snapshot: &Snapshot, display: Display, notes: String,
    workspace: &Arc<Mutex<vna_core::workspace::Workspace>>, cancel: &AtomicBool,
) -> Result<Option<Document>> {
    if notes.len() > 1024 * 1024 { return Err(Error::Invalid("工况说明超过 1 MiB".into())); }
    if snapshot.active_dataset.is_some() || snapshot.active_table.is_some() {
        let mut document = project::document(snapshot, display, workspace, None);
        document.notes.clone_from(&notes);
        document.session.notes.clone_from(&notes);
        if let Some(entry) = document.datasets.iter_mut().find(|entry| Some(entry.id) == document.active_dataset) {
            entry.session.notes.clone_from(&notes);
            entry.notes = notes;
        } else if let Some(entry) = document.tables.iter_mut().find(|entry| Some(entry.id) == document.active_table) {
            entry.notes = notes;
        }
        return Ok(Some(document));
    }
    let Some(frame) = snapshot.frame.as_deref() else { return Ok(None); };
    capture_document(frame, snapshot.measurement.as_deref(), &snapshot.session, notes, display, cancel).map(Some)
}

fn capture_document(
    frame: &Frame, measurement: Option<&Measurement>, session: &SessionConfig,
    notes: String, mut display: Display, cancel: &AtomicBool,
) -> Result<Document> {
    let source = PathBuf::from("当前测量.vna");
    let mut capture_session = session.clone();
    capture_session.notes.clone_from(&notes);
    let mut labels = std::collections::HashSet::new();
    if capture_session.ai_channels.iter().filter(|channel| channel.enabled)
        .any(|channel| !labels.insert(channel.display_name().trim())) {
        for channel in &mut capture_session.ai_channels { channel.label.clear(); }
    }
    let AnalysisSource::Legacy(mut dataset, curves, recorded) =
        vna_formats::mat::capture_for_analysis(&source, &capture_session, frame, measurement, cancel)?
    else {
        return Err(Error::Invalid("无法准备当前测量的时程和频谱".into()));
    };
    dataset.title.clone_from(&session.title);
    for (key, value) in &frame.metadata {
        dataset.metadata.entry(key.clone()).or_insert_with(|| value.clone());
    }
    dataset.metadata.insert("notes".into(), serde_json::Value::String(notes.clone()));
    if frame.start_unix_ns != 0 {
        dataset.metadata.insert("frame_start_unix_ns".into(), frame.start_unix_ns.into());
    }
    let indices: Vec<usize> = serde_json::from_value(dataset.metadata["legacy_channel_indices"].clone())?;
    let names: std::collections::BTreeMap<_, _> = indices.iter().zip(&dataset.channel_names)
        .filter_map(|(&index, name)| session.ai_channels.get(index).map(|channel| (channel.name.clone(), name.clone())))
        .collect();
    let rename = |name: &mut String| {
        if let Some(label) = names.get(name) { name.clone_from(label); }
    };
    display.visible_channels.iter_mut().for_each(rename);
    for capture in display.overlays.slots.iter_mut().flatten() {
        if let Some((channel, _)) = &mut capture.xy_axis { rename(channel); }
    }
    for (view, trace) in display.views.iter_mut().zip([display.top, display.bottom]) {
        view.xy_channel.iter_mut().for_each(rename);
        view.vna_reference.iter_mut().for_each(rename);
        if let Some(channels) = &mut view.channel_selection { channels.iter_mut().for_each(rename); }
        view.show_vna_spectra = curves.iter().any(|curve| curve.trace == trace);
        if view.show_vna_spectra && view.vna_reference.is_none() {
            view.vna_reference = names.get(&session.acquisition.reference_channel).cloned();
        }
    }
    let mut options = AnalysisOptions::for_dataset(&dataset)?;
    if let Some(name) = names.get(&session.acquisition.reference_channel) {
        options.reference_channel = dataset.channel_names.iter().position(|channel| channel == name).unwrap_or(0);
    }
    let mut workspace = vna_core::workspace::Workspace::default();
    let vna_curves = if curves.is_empty() { Vec::new() } else { workspace.add_curves(curves)? };
    let archived_spectra = workspace.document.curves.iter().filter(|curve| {
        matches!(curve.trace, TraceKind::Psd | TraceKind::Autospectrum | TraceKind::CrossSpectrum)
    }).map(|curve| curve.id).collect();
    let mut session = dataset_session(&dataset, frame.volts[0].len());
    session.notes.clone_from(&notes);
    session.acquisition.reference_channel = dataset.channel_names[options.reference_channel].clone();
    let snapshot = Snapshot {
        session: session.clone(),
        notes: notes.clone(),
        active_dataset: Some(1),
        workspace: Arc::new(workspace.document.clone()),
        datasets: vec![DatasetEntry {
            id: 1, source, options, session, notes, recorded_vna: recorded,
            dataset: Arc::new(dataset), analysis: None, frame: None, measurement: None, imported: None,
            readme: None, attached_lower: Vec::new(), source_curve_ids: vna_curves.clone(), vna_curves, archived_spectra,
        }],
        ..Snapshot::default()
    };
    Ok(project::document(&snapshot, display, &Arc::new(Mutex::new(workspace)), None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_transfer_keeps_actual_raw_channels_average_and_unsaved_notes() {
        let mut session = SessionConfig::default();
        session.title = "当前采集".into();
        session.acquisition.sample_rate = 2560.0;
        session.acquisition.frame_size = 64;
        session.acquisition.reference_channel = "ai2".into();
        session.acquisition.averaging.count = 3;
        for channel in &mut session.ai_channels { channel.enabled = false; }
        for (index, label, unit, factor) in [(0, "响应", "m/s²", 3.0), (2, "锤击", "N", 2.0)] {
            let channel = &mut session.ai_channels[index];
            channel.enabled = true;
            channel.label = label.into();
            channel.engineering_unit = unit.into();
            channel.per_eu_mode = "/Volt".into();
            channel.sensitivity = factor;
        }
        let samples = (0..64).map(|i| (i as f64 * 0.35).sin()).collect::<Vec<_>>();
        let mut frame = Frame {
            sample_rate: 2500.0, frame_index: 0, start_unix_ns: 7_000_000_000,
            channel_names: vec!["ai0".into(), "ai2".into()],
            volts: vec![samples.iter().map(|v| v * 0.5).collect(), samples],
            metadata: [("time_origin_seconds".into(), 4.0.into())].into(),
        };
        let mut measured_session = session.clone();
        measured_session.acquisition.sample_rate = frame.sample_rate;
        let mut processor = Processor::new(measured_session, true).unwrap();
        processor.process(&frame).unwrap();
        frame.frame_index += 1;
        processor.process(&frame).unwrap();
        frame.frame_index += 1;
        let measurement = processor.process(&frame).unwrap();
        assert_eq!(measurement.average_count, 3);
        let display = Display {
            bottom: TraceKind::Frf,
            visible_channels: vec!["ai0".into()],
            ..Default::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let document = capture_document(&frame, Some(&measurement), &session, "本次测试备注".into(), display, &cancel).unwrap();
        document.validate().unwrap();
        let mut json = Vec::new();
        vna_formats::project::write_json(&mut json, &document, cancel.clone()).unwrap();
        let received = vna_formats::project::read_json(json.as_slice(), cancel).unwrap();
        let entry = &received.datasets[0];
        assert_eq!(entry.dataset.values, frame.volts);
        assert_eq!(entry.dataset.sample_rate, frame.sample_rate);
        assert_eq!(entry.dataset.channel_names, ["响应", "锤击"]);
        assert_eq!(entry.dataset.metadata["frame_start_unix_ns"], frame.start_unix_ns);
        assert_eq!(entry.dataset.metadata["time_origin_seconds"], 4.0);
        assert_eq!(entry.options.calibrations[0].factor, 3.0);
        assert_eq!(entry.options.reference_channel, 1);
        assert_eq!(entry.session.acquisition.reference_channel, "锤击");
        assert_eq!(entry.recorded_vna.as_ref().unwrap().average_count(), 3);
        assert_eq!(entry.notes, "本次测试备注");
        assert_eq!(received.display.visible_channels, ["响应"]);
        assert!(received.display.views[1].show_vna_spectra);
        assert_eq!(received.display.views[1].vna_reference.as_deref(), Some("锤击"));
        assert!(received.workspace.curves.iter().any(|curve| {
            curve.trace == TraceKind::Frf && curve.provenance.metadata["vna_reference"] == "锤击"
        }));
    }
}
