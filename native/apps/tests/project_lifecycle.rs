use std::{sync::{Arc, atomic::AtomicBool}, time::{Duration, Instant}};
use vna_core::{analysis::{AnalysisOptions, Calibration}, traces::{TraceKind, ValueMode},
    workspace::{Command, CurveData, Provenance, WorkspaceCurve}};
use vna_ui::runtime::{DatasetCurveSource, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest};

fn wait(runtime:&Runtime, predicate:impl Fn(&Snapshot)->bool)->Snapshot{
    let started=Instant::now();
    loop{
        let state=runtime.snapshot();
        if predicate(&state){return state;}
        assert!(started.elapsed()<Duration::from_secs(20),"project task: {} {:?}",state.status,state.error);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn source(path:&std::path::Path,gain:f64){
    let mut text=String::from("time_s,Response[V],Force[V]\n");
    for i in 0..2048{
        text.push_str(&format!("{},{},{}\n",i as f64/1024.,gain*(i as f64*0.13).sin(),(i as f64*0.13).cos()));
    }
    std::fs::write(path,text).unwrap();
}
fn idle_after(runtime:&Runtime,revision:u64)->Snapshot{
    wait(runtime,|s|s.revision>revision&&!s.busy)
}

#[test]
fn modal_session_replaces_only_previous_shared_sources_and_failed_import_is_atomic() {
    use vna_formats::modal::{Autospectrum, Document};
    let folder = tempfile::tempdir().unwrap();
    let runtime = Runtime::start_three_plot_analysis();
    let text = folder.path().join("旧会话.csv");
    source(&text, 2.);
    let request = |request| {
        let revision = runtime.snapshot().revision;
        runtime.request(request);
        idle_after(&runtime, revision)
    };
    let base = request(Request::Load { path: text.clone() });
    assert!(base.error.is_none(), "{:?}", base.error);
    let retained = base.datasets[0].id;
    let save = |name: &str, gain: f64| {
        let source = folder.path().join(format!("{name}.csv"));
        let path = folder.path().join(format!("{name}.vnamodal"));
        vna_formats::modal::save(&path, &Document {
            embedded_autospectra: Arc::new(vec![Autospectrum {
                file_name: source.to_string_lossy().into_owned(),
                channel: 3,
                frequency_hz: vec![0., 4., 8.],
                values: vec![Some(gain.into()); 3],
            }]),
            ..Default::default()
        }).unwrap();
        (path, source)
    };
    let (first, old_source) = save("旧会话", 2.);
    let first = request(Request::LoadModalSession { path: first, previous_dataset_ids: vec![] });
    assert!(first.error.is_none(), "{:?}", first.error);
    assert_eq!(first.datasets.len(), 2);
    assert_eq!(first.datasets[0].id, retained);
    assert_eq!(first.datasets[1].source, old_source);
    assert_eq!(first.datasets[0].source, first.datasets[1].source);
    let previous_dataset_ids = vec![first.datasets[1].id];
    let bad = folder.path().join("损坏会话.vnamodal");
    std::fs::write(&bad, b"not an archive").unwrap();
    let failed = request(Request::LoadModalSession { path: bad, previous_dataset_ids: previous_dataset_ids.clone() });
    assert!(failed.error.is_some());
    assert_eq!(failed.datasets.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        first.datasets.iter().map(|entry| entry.id).collect::<Vec<_>>());
    assert!(Arc::ptr_eq(failed.modal_document.as_ref().unwrap(), first.modal_document.as_ref().unwrap()));
    assert!(Arc::ptr_eq(&failed.workspace, &first.workspace));
    let (replacement, new_source) = save("新会话", 4.);
    let replaced = request(Request::LoadModalSession { path: replacement, previous_dataset_ids });
    assert!(replaced.error.is_none(), "{:?}", replaced.error);
    assert_eq!(replaced.active_dataset, Some(retained));
    assert_eq!(replaced.datasets.len(), 2);
    assert_eq!(replaced.datasets[1].source, new_source);
    assert!(replaced.datasets[1].id > first.datasets[1].id);
    assert_eq!(replaced.datasets[1].recorded_vna.as_ref().unwrap().modal_autospectrum(3).unwrap().1,
        vec![Some(4.0.into()); 3]);
    assert_eq!(replaced.datasets[0].source, text);
    assert!(text.is_file() && !new_source.exists());
}

#[test]
fn mixed_vna_workspace_preserves_measured_phase_when_switching_from_psd_to_time() {
    use vna_core::{curves::DerivationOptions, ground::{Quantity, RealCurve},
        workspace::{BatchDerivation, PsdResult}};
    use vna_ui::{mimo_display::MimoDisplay, workspace_display::Options};

    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let bridge = root.join("../target/format-bridge/Release/vna_formats.dll");
    assert!(bridge.is_file());
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("可移走的存档测量.vna");
    let project = folder.path().join("实测换算.vnaproject");
    let spectrum_only = folder.path().join("纯存档谱.vna");
    std::fs::copy(root.join("../../dsa/vna/sample.vna"), &source).unwrap();
    let request = |runtime: &Runtime, request| {
        let revision = runtime.snapshot().revision;
        runtime.request(request);
        let state = idle_after(runtime, revision);
        assert!(state.error.is_none(), "{:?}", state.error);
        state
    };
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let loaded = request(&runtime, Request::Load { path: source.clone() });
    let entry = &loaded.datasets[0];
    vna_formats::legacy_vna::write_archived_spectra(&spectrum_only, &loaded.session, None,
        entry.recorded_vna.as_ref().unwrap()).unwrap();
    let archived_psd = |state: &Snapshot| state.workspace.curves.iter().find(|curve| {
        curve.trace == TraceKind::Psd && state.datasets[0].owns_archive_curve(curve)
            && curve.data.axis().len() > 10
    }).unwrap().id;
    let psd = archived_psd(&loaded);
    let archived = loaded.workspace.curves.iter().find(|curve| curve.id == psd).unwrap();
    let channel = archived.provenance.metadata["vna_channel"].as_str().unwrap();
    let index = entry.dataset.channel_names.iter().position(|name| name == channel).unwrap();
    let rate = entry.dataset.sample_rate;
    let frequency = archived.data.axis();
    let first = frequency.iter().copied().find(|&value| value > 0.).unwrap();
    let last = *frequency.last().unwrap();
    let output_unit = archived.unit.clone();
    let controlled_transfer = WorkspaceCurve {
        id: 0, name: "已知增益的复数传递率".into(), trace: TraceKind::Frf, unit: "1".into(),
        data: CurveData::Complex { x: vec![first.min(0.01), last.max(rate)], y: vec![Some(2.0.into()); 2] },
        provenance: Default::default(), nonpositive_clipped: false,
    };
    let manual = request(&runtime, Request::Workspace(WorkspaceRequest::AddCurves(vec![controlled_transfer.clone()])));
    let transfer = manual.workspace.curves.last().unwrap().id;
    let derive = |runtime: &Runtime, input, transfer, result, output_unit: String| {
        request(runtime, Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
            targets: vec![input], transfer, name_template: "换算".into(), output_unit,
            trace: TraceKind::Psd, result,
            options: DerivationOptions { input_factor: -1.5, frequency_min_hz: Some(frequency[4]),
                frequency_max_hz: Some(frequency[10]), ..Default::default() },
            coherence_id: None,
        }))))
    };
    let options = Options::with_display(PsdResult::ApproximateTime, true,
        MimoDisplay { quantity: Quantity::Original, highpass: None });
    let preview = |runtime: &Runtime, state: &Snapshot| request(runtime, Request::PreviewWorkspaceResult {
        expected: state.workspace.clone(), ids: state.last_derivation_ids.clone(), options,
    });
    let check_time = |state: &Snapshot, source_unit: &str, expected: &RealCurve| {
        let plot = state.workspace_result_plot.as_ref().unwrap();
        assert!(plot.issue.is_none(), "{:?}", plot.issue);
        assert_eq!(plot.visible, state.last_derivation_ids);
        assert_eq!(plot.sources.len(), 1);
        let result = &plot.document.curves[0];
        let source = &plot.document.curves[1];
        assert_eq!(result.trace, TraceKind::Time);
        assert_eq!(source.trace, TraceKind::Time);
        for curve in [result, source] {
            assert_ne!(curve.provenance.metadata.get("synthetic").and_then(serde_json::Value::as_bool), Some(true));
            assert_eq!(curve.data.axis(), expected.x);
        }
        let source_scale = vna_core::units::physical(source_unit).scale;
        let overlay_gain = source_scale / vna_core::units::physical(&source.unit).scale;
        let result_gain = source_scale / vna_core::units::physical(&result.unit).scale;
        let mean = expected.y.iter().sum::<f64>() / expected.y.len() as f64;
        for ((result, input), expected) in result.data.as_real().unwrap().y.iter()
            .zip(source.data.as_real().unwrap().y).zip(&expected.y) {
            assert!((input + 1.5 * expected * overlay_gain).abs() < 1e-9, "{input}, {expected}");
            assert!((result + 3. * (expected - mean) * result_gain).abs() < 1e-9, "{result}, {expected}");
        }
    };
    let (source_unit, expected) = vna_core::analysis::calibrated_time(&entry.dataset, &entry.options, index).unwrap();
    let state = derive(&runtime, psd, transfer, PsdResult::Psd, output_unit.clone());
    let power = state.workspace.curves.last().unwrap().data.as_real().unwrap();
    assert_eq!(power.x, frequency[4..=10]);
    let archived_power = archived.data.as_real().unwrap();
    for (&calculated, &source) in power.y.iter().zip(&archived_power.y[4..=10]) {
        assert!((calculated - 9. * source).abs() < 1e-12);
    }
    let plotted = preview(&runtime, &state);
    check_time(&plotted, &source_unit, &expected);
    let measured = &plotted.workspace_result_plot.as_ref().unwrap().document.curves[0];
    let gs = vna_core::units::physical("Gs").scale;
    let to_gs = vna_core::units::physical(&measured.unit).scale / gs;
    let values = measured.data.as_real().unwrap().y;
    // Original Python loader and derive_time_from_transfer on sample.vna, Channel 1.
    for (index, reference) in [
        (0, 0.31837117606301035), (11, 0.0009078617276827572),
        (128, 0.5412347926012444), (511, -0.18545920758515422),
    ] {
        assert!((values[index] * to_gs - reference).abs() < 1e-10);
    }

    let mut magnitude_only = controlled_transfer.clone();
    magnitude_only.name = "只有幅值的传递率".into();
    magnitude_only.provenance.metadata.insert("frf_encoding".into(), "magnitude_only_db".into());
    let response = request(&runtime, Request::Workspace(WorkspaceRequest::AddCurves(vec![magnitude_only])));
    let state = derive(&runtime, psd, response.workspace.curves.last().unwrap().id, PsdResult::Psd, output_unit.clone());
    let plotted = preview(&runtime, &state);
    let plot = plotted.workspace_result_plot.as_ref().unwrap();
    assert!(plot.issue.is_none(), "{:?}", plot.issue);
    assert_eq!(plot.document.curves.len(), 2);
    assert_eq!(plot.document.curves[0].provenance.metadata["synthetic"], true);
    assert_eq!(plot.document.curves[1].data.axis(), expected.x);
    assert!(!plot.document.curves[1].provenance.metadata.contains_key("synthetic"));

    let added = request(&runtime, Request::Workspace(WorkspaceRequest::AddDatasetCurve {
        dataset: entry.id, source: DatasetCurveSource::Analyzed { channel: index, trace: TraceKind::Psd },
    }));
    let analyzed = added.workspace.curves.last().unwrap();
    let state = derive(&runtime, analyzed.id, transfer, PsdResult::ApproximateTime, analyzed.unit.clone());
    let persisted = state.workspace.curves.last().unwrap();
    assert_eq!(persisted.data.axis(), expected.x);
    assert_ne!(persisted.provenance.metadata.get("synthetic").and_then(serde_json::Value::as_bool), Some(true));
    use vna_core::workspace::verification::{metrics, MetricKind};
    assert_eq!(metrics(persisted).iter().map(|metric| metric.kind).collect::<Vec<_>>(),
        [MetricKind::PsdRms, MetricKind::TimeRms]);
    check_time(&preview(&runtime, &state), &source_unit, &expected);
    let level = 20. * 2_f64.log10();
    let edit = request(&runtime, Request::Workspace(WorkspaceRequest::Execute(Command::ApplyDbProfile {
        id: transfer,
        control: RealCurve { x: controlled_transfer.data.axis().to_vec(), y: vec![level; 2] },
    })));
    assert_eq!(edit.last_derivation_ids, state.last_derivation_ids);
    check_time(&preview(&runtime, &edit), &source_unit, &expected);

    request(&runtime, Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    std::fs::remove_file(source).unwrap();
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    let restored = request(&reopened, Request::Load { path: project });
    check_time(&preview(&reopened, &restored), &source_unit, &expected);

    let fallback = Runtime::start(vna_ui::Product::Analysis);
    let load = request(&fallback, Request::Load { path: spectrum_only });
    let manual = request(&fallback, Request::Workspace(WorkspaceRequest::AddCurves(vec![controlled_transfer])));
    let state = derive(&fallback, archived_psd(&load), manual.workspace.curves.last().unwrap().id,
        PsdResult::Psd, output_unit);
    let plotted = preview(&fallback, &state);
    let plot = plotted.workspace_result_plot.as_ref().unwrap();
    assert!(plot.issue.is_none(), "{:?}", plot.issue);
    assert!(plot.document.curves.iter().all(|curve| curve.provenance.metadata["synthetic"] == true));
    assert_eq!(plot.document.curves.len(), 2);
}

#[test]
fn valid_psd_grid_can_publish_and_reload_a_measured_time_only_result() {
    use vna_core::{curves::DerivationOptions, ground::{Quantity, RealCurve},
        workspace::{verification::{metrics, MetricKind}, BatchDerivation, PsdResult}};
    use vna_ui::{mimo_display::MimoDisplay, workspace_display::Options};

    let folder = tempfile::tempdir().unwrap();
    let input = folder.path().join("加速度.csv");
    let project = folder.path().join("时域换算.vnaproject");
    source(&input, 1.);
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let request = |runtime: &Runtime, request| {
        let revision = runtime.snapshot().revision;
        runtime.request(request);
        idle_after(runtime, revision)
    };
    let work = |runtime: &Runtime, command| request(runtime, Request::Workspace(WorkspaceRequest::Execute(command)));
    let loaded = request(&runtime, Request::Load { path: input });
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let dataset = loaded.datasets[0].id;
    let prepared = request(&runtime, Request::Workspace(WorkspaceRequest::AddDatasetCurve {
        dataset, source: DatasetCurveSource::Analyzed { channel: 0, trace: TraceKind::Psd },
    }));
    assert!(prepared.error.is_none(), "{:?}", prepared.error);
    let psd = prepared.workspace.curves.last().unwrap();
    let transfer = |name: &str, phase: bool| {
        let mut curve = WorkspaceCurve {
            id: 0, name: name.into(), trace: TraceKind::Frf, unit: "1".into(),
            data: CurveData::Complex { x: vec![1., 200.], y: vec![Some(0.0.into()); 2] },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        if !phase {
            curve.provenance.metadata.insert("frf_encoding".into(), "magnitude_only_db".into());
        }
        curve
    };
    let added = request(&runtime, Request::Workspace(WorkspaceRequest::AddCurves(vec![
        transfer("仅幅值低增益", false), transfer("零增益复数传递率", true),
    ])));
    assert!(added.error.is_none(), "{:?}", added.error);
    let complex = added.workspace.curves.last().unwrap().id;
    let magnitude = added.workspace.curves[added.workspace.curves.len() - 2].id;
    let derive = |transfer, mode, low, high| Command::DeriveBatch(BatchDerivation {
        targets: vec![psd.id], transfer, name_template: "换算结果".into(),
        output_unit: psd.unit.clone(), trace: TraceKind::Psd, result: mode, coherence_id: None,
        options: DerivationOptions { frequency_min_hz: Some(low), frequency_max_hz: Some(high), ..Default::default() },
    });
    let rejected = work(&runtime, derive(complex, PsdResult::ApproximateTime, 18.9, 19.1));
    assert!(rejected.error.as_deref().is_some_and(|error| error.contains("不足 2 个数据点")));
    let rejected = work(&runtime, derive(magnitude, PsdResult::ApproximateTime, 10., 80.));
    assert!(rejected.error.is_some());
    assert_eq!(rejected.workspace.curves.len(), added.workspace.curves.len());

    let calculated = work(&runtime, derive(complex, PsdResult::Psd, 10., 80.));
    assert!(calculated.error.is_none(), "{:?}", calculated.error);
    let id = calculated.last_derivation_ids[0];
    let check_measured_only = |state: &Snapshot| {
        assert!(state.error.is_none(), "{:?}", state.error);
        assert_eq!(state.last_derivation_ids, [id]);
        assert!(state.derivation_psd.is_empty());
        let curve = state.workspace.curves.iter().find(|curve| curve.id == id).unwrap();
        assert_eq!(curve.trace, TraceKind::Time);
        assert_eq!(curve.derivation_view_mode(), Some(PsdResult::Psd));
        assert!(!curve.provenance.metadata.contains_key("synthetic"));
        let data = curve.data.as_real().unwrap();
        assert_eq!(data.x, loaded.datasets[0].analysis.as_ref().unwrap().time_axis);
        assert!(data.y.iter().all(|&value| value == 0.));
        assert_eq!(metrics(curve).iter().map(|metric| metric.kind).collect::<Vec<_>>(), [MetricKind::TimeRms]);
    };
    check_measured_only(&calculated);
    let saved = request(&runtime, Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    assert!(saved.error.is_none(), "{:?}", saved.error);
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    let reopened_state = request(&reopened, Request::Load { path: project });
    check_measured_only(&reopened_state);
    for mode in [PsdResult::Psd, PsdResult::ApproximateTime] {
        let plotted = request(&reopened, Request::PreviewWorkspaceResult {
            expected: reopened_state.workspace.clone(), ids: vec![id],
            options: Options::with_display(mode, true, MimoDisplay { quantity: Quantity::Original, highpass: None }),
        });
        let plot = plotted.workspace_result_plot.as_ref().unwrap();
        assert!(plot.issue.is_none(), "{:?}", plot.issue);
        if mode == PsdResult::Psd {
            assert!(plot.visible.is_empty() && plot.sources.is_empty());
        } else {
            assert_eq!(plot.visible, [id]);
            assert_eq!(plot.sources.len(), 1);
        }
        let csv = folder.path().join(format!("时域换算-{mode:?}.csv"));
        let exported = request(&reopened, Request::Workspace(WorkspaceRequest::ExportCurve { id, path: csv.clone() }));
        assert!(exported.error.is_none(), "{:?}", exported.error);
        assert!(Arc::ptr_eq(&exported.workspace, &reopened_state.workspace));
        assert!(Arc::ptr_eq(exported.workspace_result_plot.as_ref().unwrap(), plot));
        let curve = vna_formats::workspace::import_curve(&csv).unwrap();
        assert_eq!(curve.trace, TraceKind::Time);
        assert_eq!(curve.data, reopened_state.workspace.curves.last().unwrap().data);
    }

    let second = work(&reopened, derive(complex, PsdResult::ApproximateTime, 10., 80.));
    assert!(second.error.is_none(), "{:?}", second.error);
    let time_id = second.last_derivation_ids[0];
    assert!(second.derivation_psd.is_empty());
    let edited = work(&reopened, Command::ApplyDbProfile { id: complex,
        control: RealCurve { x: vec![1., 200.], y: vec![0.; 2] },
    });
    assert!(edited.error.is_none(), "{:?}", edited.error);
    assert_eq!(edited.last_derivation_ids, [time_id]);
    assert!(edited.derivation_psd.contains_key(&time_id));
    let undone = work(&reopened, Command::Undo);
    assert!(undone.error.is_none(), "{:?}", undone.error);
    assert!(undone.derivation_psd.is_empty());
    let redone = work(&reopened, Command::Redo);
    assert!(redone.error.is_none(), "{:?}", redone.error);
    assert!(redone.derivation_psd.contains_key(&time_id));
    assert_eq!(redone.workspace.curves.last().unwrap().data, edited.workspace.curves.last().unwrap().data);
}

#[test]
fn editing_transfer_refreshes_the_active_result_and_its_project_psd_basis() {
    use vna_core::{
        curves::DerivationOptions,
        ground::RealCurve,
        workspace::{BatchDerivation, PsdResult},
    };

    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let request = |request| {
        let previous = runtime.snapshot().revision;
        runtime.request(request);
        let state = idle_after(&runtime, previous);
        assert!(state.error.is_none(), "{:?}", state.error);
        state
    };
    let workspace = |command| request(Request::Workspace(WorkspaceRequest::Execute(command)));
    let frequency = vec![10., 20., 40.];
    let control = |db| RealCurve { x: vec![10., 40.], y: vec![db; 2] };
    let curve = |name: &str, trace, unit: &str, data| WorkspaceCurve {
        id: 0, name: name.into(), trace, unit: unit.into(), data,
        provenance: Default::default(), nonpositive_clipped: false,
    };
    request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
        curve("传递率", TraceKind::Frf, "V/V",
            CurveData::Complex { x: vec![10., 20., 30., 40.], y: vec![Some(1.0.into()); 4] }),
        curve("输入", TraceKind::Psd, "V^2/Hz",
            CurveData::real(RealCurve { x: frequency.clone(), y: vec![3., 4., 5.] })),
    ])));
    let computed = workspace(Command::DeriveBatch(BatchDerivation {
        targets: vec![2], transfer: 1, name_template: "测试换算".into(), output_unit: "V^2/Hz".into(),
        trace: TraceKind::Psd, result: PsdResult::Cumulative,
        options: DerivationOptions { transfer_factor: 3., ..Default::default() }, coherence_id: None,
    }));
    let result_id = computed.last_derivation_ids[0];
    let verify = |state: &Snapshot, scale: f64| {
        assert_eq!(state.last_derivation_ids, [result_id]);
        assert_eq!(state.workspace.curves.len(), 3);
        let result = state.workspace.curves.iter().find(|curve| curve.id == result_id).unwrap();
        assert_eq!(result.name, "测试换算");
        assert_eq!(result.trace, TraceKind::Cumulative);
        let power = state.derivation_psd[&result_id].data.as_real().unwrap();
        assert_eq!(power.x, frequency);
        for (&actual, expected) in power.y.iter().zip([3., 4., 5.]) {
            assert!((actual - expected * scale).abs() < 1e-10, "{actual}");
        }
        let cumulative = result.data.as_real().unwrap();
        assert!((cumulative.y[2] - 3. * (125. * scale).sqrt()).abs() < 1e-10);
    };
    verify(&computed, 9.);

    let (committed, receipt) = std::sync::mpsc::channel();
    runtime.request(Request::Workspace(WorkspaceRequest::EditDbProfile {
        id: 1, control: Some(RealCurve { x: vec![25., 40.], y: vec![6.; 2] }),
        expected: computed.workspace.clone(), committed,
    }));
    let no_overlap = idle_after(&runtime, computed.revision);
    assert!(no_overlap.error.as_deref().is_some_and(|error| error.contains("不足 2 个数据点")));
    assert!(Arc::ptr_eq(&computed.workspace, &no_overlap.workspace));
    assert!(Arc::ptr_eq(&computed.derivation_psd, &no_overlap.derivation_psd));
    assert!(matches!(receipt.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));

    let gain_db = 20. * 2_f64.log10();
    verify(&workspace(Command::ApplyDbProfile { id: 1, control: control(gain_db) }), 4.);
    verify(&workspace(Command::Undo), 9.);
    verify(&workspace(Command::Redo), 4.);
    verify(&workspace(Command::ResetDbProfile { id: 1 }), 9.);
    verify(&workspace(Command::Undo), 4.);

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("换算重算.vnaproject");
    request(Request::SaveProject { path: path.clone(), display: Default::default(), modal_draft: None });
    verify(&request(Request::Load { path }), 4.);
    verify(&workspace(Command::Redo), 9.);
}

#[test]
fn channel_alias_and_absolute_factor_follow_dataset_across_refresh_and_project_restore() {
    let folder = tempfile::tempdir().unwrap();
    let input = folder.path().join("采集.csv");
    let project = folder.path().join("通道参数.vnaproject");
    source(&input, 1.);
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load { path: input.clone() });
    let loaded = idle_after(&runtime, 0);
    let entry = &loaded.datasets[0];
    let names = entry.dataset.channel_names.clone();
    let samples = entry.dataset.values.clone();
    let mut options = entry.options.clone();
    options.calibrations = options.editable_calibrations(&entry.dataset).unwrap();
    options.calibrations[0].factor = -2.;
    let request = |alias: &str, options: AnalysisOptions| Request::EditAnalysisChannel {
        id: entry.id, channel: names[0].clone(), alias: alias.into(), options: Some(options),
    };
    let check = |state: &Snapshot, expected: &[Vec<f64>]| {
        assert!(state.error.is_none(), "{:?}", state.error);
        let dataset = state.dataset.as_ref().unwrap();
        let analysis = state.analysis.as_ref().unwrap();
        assert_eq!(dataset.channel_names, names);
        assert_eq!(dataset.values, expected);
        assert_eq!(state.session.ai_channels[0].display_name(), "响应通道");
        assert_eq!(analysis.options.calibrations[0].factor, -2.);
        assert_eq!(analysis.channels[0].time[1], -2. * expected[0][1]);
        assert_eq!(analysis.channels[1].time[1], expected[1][1]);
    };
    runtime.request(request("响应通道", options.clone()));
    let edited = idle_after(&runtime, loaded.revision);
    check(&edited, &samples);
    runtime.request(request("响应通道", options.clone()));
    let repeated = idle_after(&runtime, edited.revision);
    check(&repeated, &samples);

    options.sample_start = usize::MAX;
    runtime.request(request("失败的更名", options));
    let failed = idle_after(&runtime, repeated.revision);
    assert!(failed.error.is_some());
    assert_eq!(failed.session.ai_channels[0].display_name(), "响应通道");
    assert!(Arc::ptr_eq(failed.analysis.as_ref().unwrap(), repeated.analysis.as_ref().unwrap()));

    source(&input, 3.);
    runtime.request(Request::RefreshDataSources);
    let refreshed = idle_after(&runtime, failed.revision);
    let report = refreshed.load_report.as_ref().unwrap();
    assert!(report.finished && report.refreshing);
    assert!(report.outcomes[0].result.is_ok(), "{:?}", report.outcomes[0].result);
    let fresh_samples = refreshed.dataset.as_ref().unwrap().values.clone();
    assert_ne!(fresh_samples[0][1], samples[0][1]);
    check(&refreshed, &fresh_samples);
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    let saved = idle_after(&runtime, refreshed.revision);
    assert!(saved.error.is_none() && project.is_file());
    std::fs::remove_file(input).unwrap();
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load { path: project });
    let restored = idle_after(&reopened, 0);
    check(&restored, &fresh_samples);

    let other = folder.path().join("另一组.csv");
    source(&other, 1.);
    reopened.request(Request::Load { path: other });
    let active = idle_after(&reopened, restored.revision);
    let dataset = restored.active_dataset.unwrap();
    assert_ne!(active.active_dataset, Some(dataset));
    reopened.request(Request::Workspace(WorkspaceRequest::AddDatasetCurve {
        dataset, source: DatasetCurveSource::Analyzed { channel: 0, trace: TraceKind::Time },
    }));
    let added = idle_after(&reopened, active.revision);
    assert!(added.error.is_none(), "{:?}", added.error);
    let curve = added.workspace.curves.last().unwrap();
    assert!(curve.name.contains("响应通道"));
    assert_eq!(curve.provenance.source_files, [restored.datasets[0].source.to_string_lossy()]);
    assert_eq!(curve.data.as_real().unwrap().y, restored.analysis.as_ref().unwrap().channels[0].time);
    assert_eq!(added.active_dataset, active.active_dataset);
}

#[test]
fn data_folder_loads_measurements_and_grouped_dasp_with_report_and_preserves_workspace_on_close() {
    let folder = tempfile::tempdir().unwrap();
    let directory = folder.path().join("混合数据");
    std::fs::create_dir(&directory).unwrap();
    let time = directory.join("101.csv");
    source(&time, 1.0);
    let bad = directory.join("102.csv");
    std::fs::write(&bad, "time_s,AI\n0,1\n1,2\n2,\n").unwrap();
    let spectrum = directory.join("103.csv");
    std::fs::write(&spectrum, "frequency_hz,PSD[V²/Hz]\n1,2\n2,4\n3,8\n").unwrap();
    std::fs::write(directory.join("readme.txt"), "101: 文件夹工况\n").unwrap();
    std::fs::write(directory.join("保留.vnaproject"), "ignored").unwrap();
    for channel in [1, 4] {
        std::fs::write(directory.join(format!("CH {channel}.par")), format!(
            "[Setup]\nChannel no={channel}\nAD Bit=24\nRange from=-8388608\nRange to=8388607\nVoltage from=-8000\nVoltage to=8000\nfsamp=1024\n"
        )).unwrap();
        std::fs::write(directory.join(format!("CH {channel}.sts")),
            (0..64_i32).flat_map(|i| (i * channel).to_le_bytes()).collect::<Vec<_>>()).unwrap();
    }
    let run = Runtime::start(vna_ui::Product::Analysis);
    run.request(Request::Load { path: directory.clone() });
    let loaded = wait(&run, |view| !view.busy && view.load_report.as_ref().is_some_and(|report| report.finished));
    let report = loaded.load_report.as_ref().unwrap();
    assert_eq!(report.total, 4);
    assert_eq!(report.outcomes.iter().map(|entry| (&entry.path, entry.result.is_ok())).collect::<Vec<_>>(),
        [(&directory, true), (&time, true), (&bad, false), (&spectrum, true)]);
    assert_eq!(loaded.datasets.len(), 2);
    assert_eq!(loaded.datasets[0].dataset.channel_names, ["ai0", "ai3"]);
    assert_eq!(loaded.datasets[0].dataset.values[0].len(), 64);
    assert_eq!(loaded.datasets[1].notes, "文件夹工况");
    assert_eq!(loaded.tables.len(), 1);
    assert_eq!(loaded.workspace.curves.len(), 1);
    run.request(Request::CloseDataSources);
    let closed = wait(&run, |view| !view.busy && view.status == "已关闭全部数据源");
    assert!(closed.datasets.is_empty() && closed.tables.is_empty());
    assert!(closed.active_dataset.is_none() && closed.active_table.is_none());
    assert!(closed.workspace_upper.is_empty() && closed.workspace_lower.is_empty());
    assert_eq!(closed.workspace.curves[0].id, loaded.workspace.curves[0].id);
}

#[test]
fn data_folder_treats_a_recording_manifest_and_its_segments_as_one_source() {
    let folder = tempfile::tempdir().unwrap();
    let directory = folder.path().join("连续记录");
    let mut session = vna_core::SessionConfig::default();
    session.acquisition.sample_rate = 128.0;
    session.acquisition.recording.format = vna_core::RecordingFormat::Text;
    session.ai_channels.truncate(1);
    let channels = vec!["ai0".into()];
    let samples = (0..96).map(|i| i as f64 / 128.0).collect::<Vec<_>>();
    let mut writer = vna_formats::recording::RecordingWriter::create(&directory, session, channels.clone(), 0.25).unwrap();
    writer.write(&vna_core::Frame {
        sample_rate: 128.0, frame_index: 0, start_unix_ns: 1_000_000_000, channel_names: channels,
        volts: vec![samples.clone()], metadata: Default::default(),
    }).unwrap();
    writer.finish(None).unwrap();
    let run = Runtime::start(vna_ui::Product::Analysis);
    run.request(Request::Load { path: directory.clone() });
    let loaded = wait(&run, |view| !view.busy && view.dataset.is_some());
    assert_eq!(loaded.datasets.len(), 1);
    let report = loaded.load_report.as_ref().unwrap();
    assert!(report.finished);
    assert_eq!(report.total, 1);
    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].path, directory);
    assert!(report.outcomes[0].result.is_ok());
    assert!(loaded.tables.is_empty());
    assert_eq!(loaded.dataset.unwrap().values[0], samples);
    run.request(Request::LoadRecordingRange { path: directory, start: 0, end: 24 });
    let range = idle_after(&run, loaded.revision);
    let id = range.active_dataset;
    assert_eq!(range.dataset.as_ref().unwrap().values[0], samples[..24]);
    run.request(Request::RefreshDataSources);
    let refreshed = idle_after(&run, range.revision);
    assert!(refreshed.load_report.as_ref().unwrap().outcomes.iter().all(|item| item.result.is_ok()));
    assert_eq!(refreshed.active_dataset, id);
    assert_eq!(refreshed.datasets[0].dataset.values[0], samples);
    assert_eq!(refreshed.dataset.unwrap().values[0], samples[..24]);
}

#[test]
fn analysis_seconds_reloads_an_uncached_recording_window_without_replacing_the_dataset_id() {
    use vna_core::{Frame, RecordingFormat, SessionConfig};
    use vna_formats::recording::RecordingWriter;

    for (format, expected) in [(RecordingFormat::Binary, 14..20), (RecordingFormat::Text, 15..19)] {
        let folder = tempfile::tempdir().unwrap();
        let directory = folder.path().join("区间验证");
        let project = folder.path().join("区间.vnaproject");
        let mut session = SessionConfig::default();
        session.acquisition.sample_rate = 128.;
        session.acquisition.recording.format = format;
        session.ai_channels.truncate(1);
        let channels = vec!["ai0".into()];
        let mut writer = RecordingWriter::create(&directory, session, channels.clone(), 0.125).unwrap();
        for index in 0..4 {
            writer.write(&Frame {
                sample_rate: 128., channel_names: channels.clone(), frame_index: index,
                start_unix_ns: 1_000_000_000 + index * 125_000_000,
                volts: vec![(index * 16..index * 16 + 16).map(|n| n as f64).collect()],
                metadata: Default::default(),
            }).unwrap();
        }
        writer.finish(None).unwrap();
        let run = Runtime::start(vna_ui::Product::Analysis);
        run.request(Request::LoadRecordingRange { path: directory.clone(), start: 0, end: 12 });
        let loaded = idle_after(&run, 0);
        let id = loaded.active_dataset.unwrap();
        assert_eq!(loaded.dataset.as_ref().unwrap().values[0].len(), 12);
        run.request(Request::EditAnalysisChannel {
            id, channel: "ai0".into(), alias: "传感器".into(), options: None,
        });
        let renamed = idle_after(&run, loaded.revision);
        let mut options = renamed.datasets[0].options.clone();
        options.time_window_seconds = Some([Some(0.111), Some(0.141)]);
        options.calibrations[0].factor = 2.;
        run.request(Request::AnalyzeSelection { jobs: vec![(id, options.clone())] });
        let selected = idle_after(&run, renamed.revision);
        let assert_window = |state: &Snapshot| {
            assert!(state.error.is_none(), "{:?}", state.error);
            assert_eq!(state.datasets.len(), 1);
            assert_eq!(state.active_dataset, Some(id));
            assert_eq!(state.session.ai_channels[0].label, "传感器");
            let dataset = state.dataset.as_ref().unwrap();
            let analysis = state.analysis.as_ref().unwrap();
            assert_eq!(analysis.options.time_window_seconds, options.time_window_seconds);
            assert_eq!(dataset.values[0], expected.clone().map(|sample| sample as f64).collect::<Vec<_>>());
            assert_eq!(analysis.time_axis, expected.clone().map(|sample| sample as f64 / 128.).collect::<Vec<_>>());
            assert_eq!(analysis.options.calibrations[0].factor, 2.);
        };
        assert_window(&selected);
        run.request(Request::RefreshDataSources);
        let refreshed = idle_after(&run, selected.revision);
        assert_window(&refreshed);
        run.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
        let saved = idle_after(&run, refreshed.revision);
        assert!(saved.error.is_none() && project.is_file());
        std::fs::rename(&directory, folder.path().join("暂时移走")).unwrap();
        let restored = Runtime::start(vna_ui::Product::Analysis);
        restored.request(Request::Load { path: project });
        let opened = idle_after(&restored, 0);
        assert_window(&opened);
        let mut cached = options.clone();
        cached.time_window_seconds = Some([Some(0.125), Some(0.1328125)]);
        restored.request(Request::AnalyzeSelection { jobs: vec![(id, cached)] });
        let narrowed = idle_after(&restored, opened.revision);
        assert!(narrowed.error.is_none(), "{:?}", narrowed.error);
        assert_eq!(narrowed.analysis.as_ref().unwrap().time_axis, [0.125, 0.1328125]);
        assert!(Arc::ptr_eq(narrowed.dataset.as_ref().unwrap(), opened.dataset.as_ref().unwrap()));
        let mut unavailable = options.clone();
        unavailable.time_window_seconds = Some([Some(0.3), Some(0.4)]);
        restored.request(Request::AnalyzeSelection { jobs: vec![(id, unavailable)] });
        let failed = idle_after(&restored, narrowed.revision);
        assert!(failed.error.is_some());
        assert!(Arc::ptr_eq(failed.analysis.as_ref().unwrap(), narrowed.analysis.as_ref().unwrap()));
        assert!(Arc::ptr_eq(failed.dataset.as_ref().unwrap(), narrowed.dataset.as_ref().unwrap()));
    }
}

#[test]
fn mimo_dataset_psd_applies_source_calibration_and_global_scale_before_solving() {
    use num_complex::Complex64;
    use vna_core::{coupling::{Direction, MatrixGroup}, ground::Quantity, units, vc::Level, Dataset, Frame, SessionConfig};
    use vna_ui::mimo_display::{MimoDisplay, PlotOptions, ResultMode, ResultScope};
    use vna_ui::runtime::{MimoAssembly, MimoDatasetPsd, MimoPsdSource, MimoRequest, MimoTarget};

    let bridge = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/format-bridge/Release/vna_formats.dll");
    assert!(bridge.is_file());
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let folder = tempfile::tempdir().unwrap();
    let archive = folder.path().join("基座.vna");
    let time = folder.path().join("响应.json");
    let axis = vec![0., 10., 20., 40.];
    let samples = (0..128).map(|i| {
        let phase = std::f64::consts::TAU * i as f64 / 128.;
        (phase * 10.).sin() + (phase * 20.).cos() + 2. * (phase * 40.).sin()
    }).collect::<Vec<_>>();
    let frame = Frame {
        sample_rate: 128., channel_names: vec!["ai0".into()],
        volts: vec![samples.clone()], frame_index: 0, start_unix_ns: 0, metadata: Default::default(),
    };
    let mut session = SessionConfig::default();
    session.ai_channels.truncate(1);
    session.ai_channels[0].engineering_unit = "m/s^2".into();
    session.acquisition.sample_rate = 128.;
    session.acquisition.frame_size = 128;
    let mut measurement = vna_core::dsp::Processor::new(session.clone(), true).unwrap().process(&frame).unwrap();
    let correction = measurement.metadata["window_power_correction"].as_f64().unwrap();
    measurement.frequencies = axis.clone();
    measurement.autospectrum = vec![vec![0., 4. * correction, 16. * correction, 64. * correction]];
    measurement.fft.clear();
    vna_formats::legacy_vna::write(&archive, &session, &frame, Some(&measurement)).unwrap();
    let dataset = Dataset {
        title: "时域响应".into(), sample_rate: 128., channel_names: vec!["ai0".into()],
        values: vec![samples], units: vec!["m/s^2".into()], metadata: Default::default(),
    };
    std::fs::write(&time, serde_json::to_vec(&dataset).unwrap()).unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load { path: archive.clone() });
    let loaded = idle_after(&runtime, 0);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let archive_id = loaded.active_dataset.unwrap();
    let channel = loaded.dataset.as_ref().unwrap().channel_names[0].clone();
    let mut options = loaded.analysis.as_ref().unwrap().options.clone();
    options.calibrations[0].factor *= -2.;
    runtime.request(Request::EditAnalysisChannel {
        id: archive_id, channel, alias: "基座加速度".into(), options: Some(options),
    });
    let edited = idle_after(&runtime, loaded.revision);
    assert!(edited.error.is_none(), "{:?}", edited.error);
    runtime.request(Request::Load { path: time.clone() });
    let loaded = idle_after(&runtime, edited.revision);
    let time_id = loaded.active_dataset.unwrap();
    assert_ne!(time_id, archive_id);
    let mut options = loaded.analysis.as_ref().unwrap().options.clone();
    options.quantity = Quantity::Velocity;
    runtime.request(Request::Analyze { options });
    let velocity_view = idle_after(&runtime, loaded.revision);
    assert_eq!(velocity_view.analysis.as_ref().unwrap().channels[0].unit, "um/s");
    assert_eq!(vna_ui::runtime::mimo_dataset_psd_unit(
        &velocity_view, &velocity_view.datasets[1], 0, "m/s^2", false,
    ).as_deref(), Some("m/s^2"));
    assert_eq!(vna_ui::runtime::mimo_dataset_psd_unit(
        &velocity_view, &velocity_view.datasets[1], 0, "m/s", false,
    ), None);

    let mut revision = velocity_view.revision;
    let unit = "m/s^2";
    let mut ids = Vec::new();
    for row in 0..3 {
        for column in 0..3 {
            runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add {
                curve: WorkspaceCurve {
                    id: 0, name: format!("传递 {row} ← {column}"), trace: TraceKind::Frf,
                    unit: format!("{unit}/{unit}"),
                    data: CurveData::Complex { x: axis.clone(), y: vec![Some(Complex64::from(
                        if row == column { 2. } else { 0. }
                    )); axis.len()] },
                    provenance: Default::default(), nonpositive_clipped: false,
                },
            })));
            let result = idle_after(&runtime, revision);
            assert!(result.error.is_none(), "{:?}", result.error);
            revision = result.revision;
            ids.push(result.workspace.curves.last().unwrap().id);
        }
    }
    let sources = vec![
        MimoPsdSource::Dataset { id: archive_id, channel: 0 },
        MimoPsdSource::Dataset { id: time_id, channel: 0 },
        MimoPsdSource::Vc(Level::C),
    ];
    let target = |sources, scale, from_time| MimoTarget::ImportedPsd {
            sources, settings: MimoDatasetPsd {
                scale, from_time, block_size: 128, filter: Default::default(), time_window_seconds: None,
            },
    };
    let evaluate = |sources, scale, from_time, direction| Request::Mimo(MimoRequest::Evaluate {
        target: target(sources, scale, from_time),
        direction, floor: 0.,
    });
    let assemble_and_evaluate = |title: &str, sources| Request::Mimo(MimoRequest::AssembleAndEvaluate {
        assembly: MimoAssembly {
            title: title.into(), ids: ids.clone(), input_units: vec![unit.into(); 3], output_units: vec![unit.into(); 3],
            path: vna_core::curves::Direction::BaseToTop, options: Default::default(),
        },
        target: target(sources, 1., false),
        direction: Direction::InverseIndependent, floor: 0.,
    });
    runtime.request(assemble_and_evaluate("三轴反推", sources.clone()));
    let baseline = idle_after(&runtime, revision);
    assert!(baseline.error.is_none(), "{:?}", baseline.error);
    assert_eq!(baseline.mimo_model.as_ref().unwrap().title, "三轴反推");
    assert!(baseline.mimo_result.is_some());
    runtime.request(evaluate(sources.clone(), 2.5, false, Direction::Inverse));
    let scaled = idle_after(&runtime, baseline.revision);
    assert!(scaled.error.is_none(), "{:?}", scaled.error);
    let before = baseline.mimo_result.as_ref().unwrap();
    let after = scaled.mimo_result.as_ref().unwrap();
    assert_eq!(after.direction, Some(Direction::InverseIndependent));
    assert!(after.psd_sources[0].contains("基座加速度"));
    assert_eq!(before.spectrum.frequencies, after.spectrum.frequencies);
    let index = after.spectrum.frequencies.iter().position(|frequency| *frequency == 10.).unwrap();
    let target = &after.verification.as_ref().unwrap().target.values[index];
    // The archived 4-unit power bin has a 10 Hz bandwidth.
    assert!((target[0][0].re - 10.).abs() < 1e-10, "{}", target[0][0].re);
    assert!((target[1][1].re - 3.125).abs() < 1e-10, "{}", target[1][1].re);
    for (original, scaled) in before.spectrum.values.iter().zip(&after.spectrum.values) {
        for axis in 0..3 {
            let multiplier = if axis == 2 { 1. } else { 6.25 };
            assert!((scaled[axis][axis].re - original[axis][axis].re * multiplier).abs() < 1e-10);
        }
    }
    let result_curve = scaled.workspace.curves.iter().rev().find(|curve| {
        curve.trace == TraceKind::Psd && curve.provenance.source_files.iter().any(|path| path.ends_with("响应.json"))
    }).unwrap();
    assert_eq!(result_curve.unit, units::density(unit));
    assert!(result_curve.provenance.source_files.iter().any(|path| path.ends_with("基座.vna")));
    runtime.request(evaluate(sources.clone(), 2.5, true, Direction::InverseIndependent));
    let recomputed = idle_after(&runtime, scaled.revision);
    assert!(recomputed.error.is_none(), "{:?}", recomputed.error);
    let from_time = recomputed.mimo_result.as_ref().unwrap();
    let index = from_time.spectrum.frequencies.iter().position(|frequency| *frequency == 10.).unwrap();
    assert!((from_time.verification.as_ref().unwrap().target.values[index][0][0].re - 12.5).abs() < 1e-10);
    runtime.request(assemble_and_evaluate("无效的新模型", vec![sources[0]; 3]));
    let rejected = idle_after(&runtime, recomputed.revision);
    assert!(rejected.error.is_some());
    assert!(Arc::ptr_eq(rejected.mimo_model.as_ref().unwrap(), recomputed.mimo_model.as_ref().unwrap()));
    assert!(Arc::ptr_eq(rejected.mimo_result.as_ref().unwrap(), from_time));

    let phase_data = folder.path().join("三轴响应.json");
    let values = (0..3).map(|channel| (0..128).map(|index| {
        let phase = std::f64::consts::TAU * index as f64 / 128.;
        (phase * 10. + channel as f64 * std::f64::consts::FRAC_PI_2).sin()
            + (phase * 20.).cos()
    }).collect()).collect();
    let dataset = Dataset {
        title: "三轴响应".into(), sample_rate: 128., channel_names: vec!["X".into(), "Y".into(), "Z".into()],
        values, units: vec![unit.into(); 3], metadata: Default::default(),
    };
    std::fs::write(&phase_data, serde_json::to_vec(&dataset).unwrap()).unwrap();
    runtime.request(Request::Load { path: phase_data });
    let loaded = idle_after(&runtime, rejected.revision);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    let id = loaded.active_dataset.unwrap();
    runtime.request(evaluate(
        (0..3).map(|channel| MimoPsdSource::Dataset { id, channel }).collect(),
        2., true, Direction::Inverse,
    ));
    let correlated = idle_after(&runtime, loaded.revision);
    assert!(correlated.error.is_none(), "{:?}", correlated.error);
    let result = correlated.mimo_result.as_ref().unwrap();
    assert_eq!(result.direction, Some(Direction::Inverse));
    let target = &result.verification.as_ref().unwrap().target;
    let bin = target.frequencies.iter().position(|frequency| *frequency == 10.).unwrap();
    // scipy.signal.csd(X, Y) is +2j here after applying the factor 2 to both series.
    assert!((target.values[bin][0][1] - Complex64::new(0., 2.)).norm() < 1e-10);
    assert!((result.spectrum.values[bin][0][1] - Complex64::new(0., 0.5)).norm() < 1e-10);

    let exported_path = folder.path().join("校核速度.csv");
    runtime.request(Request::Mimo(MimoRequest::ExportPsd {
        path: exported_path.clone(), group: MatrixGroup::Reconstructed, axis: 0,
        display: MimoDisplay { quantity: Quantity::Velocity, highpass: Some(10.) },
    }));
    let exported = idle_after(&runtime, correlated.revision);
    assert!(exported.error.is_none(), "{:?}", exported.error);
    assert!(Arc::ptr_eq(exported.mimo_result.as_ref().unwrap(), result));
    let csv = std::fs::read_to_string(&exported_path).unwrap();
    let mut lines = csv.lines();
    assert_eq!(lines.next(), Some("\u{feff}# python_vna_plot_export=1"));
    assert_eq!(lines.next(), Some("# plot_kind=psd"));
    assert_eq!(lines.next(), Some("# title=PSD"));
    let headers = lines.next().unwrap().split(',').collect::<Vec<_>>();
    assert_eq!(headers.len(), 4);
    assert!(headers[0].ends_with("目标响应 [(um/s)^2/Hz]_x"));
    assert!(headers[3].ends_with("重建响应 [(um/s)^2/Hz]_y"));
    let row: Vec<f64> = lines.next().unwrap().split(',').map(|value| value.parse().unwrap()).collect();
    assert_eq!((row[0], row[2]), (10., 10.));
    let expected = 2e12 / (std::f64::consts::TAU * 10.).powi(2);
    assert!((row[1] / expected - 1.).abs() < 1e-10);
    assert!((row[3] / expected - 1.).abs() < 1e-10);
    let imported = vna_formats::external_import::load(
        &exported_path, &Default::default(), &AtomicBool::new(false),
    ).unwrap();
    assert_eq!(imported.curves.len(), 2);
    assert!(imported.curves.iter().all(|curve| curve.trace == TraceKind::Psd
        && curve.unit == units::density("um/s")));

    let mut revision = exported.revision;
    let preview = |mode, display, revision: &mut u64| {
        let options = PlotOptions { mode, scope: ResultScope::All, display };
        runtime.request(Request::PreviewMimo { expected: result.clone(), options });
        let view = idle_after(&runtime, *revision);
        assert!(view.error.is_none(), "{:?}", view.error);
        assert!(Arc::ptr_eq(view.mimo_result.as_ref().unwrap(), result));
        assert_eq!(view.workspace.curves.len(), exported.workspace.curves.len());
        let plot = view.mimo_plot.unwrap();
        assert!(plot.belongs_to(result));
        assert_eq!(plot.options, options);
        assert_eq!(plot.curves.len(), 6);
        assert!(plot.curves.iter().all(|curve| !curve.reference && curve.data.x.len() >= 2));
        *revision = view.revision;
        plot
    };
    let velocity = MimoDisplay { quantity: Quantity::Velocity, highpass: Some(10.) };
    let original = MimoDisplay { quantity: Quantity::Original, highpass: None };
    let psd = preview(ResultMode::Psd, velocity, &mut revision);
    assert_eq!(psd.curves.iter().map(|curve| curve.label.as_str()).collect::<Vec<_>>(),
        ["地基输入X", "地基输入Y", "地基输入Z", "校核顶部响应X", "校核顶部响应Y", "校核顶部响应Z"]);
    assert!(psd.curves.iter().all(|curve| curve.data.x[0] >= 10.
        && curve.unit == units::density("um/s")));
    let cum = preview(ResultMode::Cumulative, velocity, &mut revision);
    for (psd, cum) in psd.curves.iter().zip(&cum.curves) {
        assert_eq!(&cum.data.x, &psd.data.x);
        assert_eq!(cum.unit, "um/s");
        assert_eq!(cum.data.y[0], 0.);
        let area = (psd.data.y[0] + psd.data.y[1]) * 0.5 * (psd.data.x[1] - psd.data.x[0]);
        assert!((cum.data.y[1] - 3. * area.sqrt()).abs() < 1e-9);
    }
    let ground = preview(ResultMode::Foundation, original, &mut revision);
    let displacement = MimoDisplay { quantity: Quantity::Displacement, highpass: Some(15.) };
    let ground_disp = preview(ResultMode::Foundation, displacement, &mut revision);
    for (first, second) in ground.curves.iter().zip(&ground_disp.curves) {
        assert_eq!(first.unit, "um/s");
        assert_eq!(first.data.x, second.data.x);
        assert_eq!(first.data.y, second.data.y);
    }
    let time = preview(ResultMode::Time, original, &mut revision);
    assert!(time.curves.iter().all(|curve| curve.label.ends_with("PSD合成")
        && curve.unit == unit && curve.data.x[0] == 0. && curve.data.x.len() <= 30_000));
    assert_eq!(time.curves[0].data.x, time.curves[1].data.x);
    assert_eq!(time.curves[0].data.x, time.curves[2].data.x);
    assert!(time.curves.iter().all(|curve| curve.data.y.iter().any(|value| value.abs() > 1e-6)));

    let time_path = folder.path().join("近似时域.csv");
    runtime.request(Request::ExportMimoPlot { path: time_path.clone(), plot: time.clone() });
    let view = idle_after(&runtime, revision);
    assert!(view.error.is_none(), "{:?}", view.error);
    let imported = vna_formats::external_import::load(
        &time_path, &Default::default(), &AtomicBool::new(false),
    ).unwrap();
    assert_eq!(imported.curves.len(), 6);
    assert_eq!(imported.curves[0].trace, TraceKind::Time);
    assert_eq!(imported.curves[0].data.as_real().unwrap().y, time.curves[0].data.y);
}

#[test]
fn refresh_restores_workbook_import_options_and_keeps_missing_sources() {
    use vna_formats::{external_import::{FrfEncoding, Kind, Options}, tables::{self, Cell, Table}};
    let folder = tempfile::tempdir().unwrap();
    let workbook = folder.path().join("频域数据.xlsx");
    let missing = folder.path().join("将移走.csv");
    let active = folder.path().join("时域.csv");
    source(&missing, 1.0);
    source(&active, 1.0);
    let sheet = |magnitude| Table {
        name: "复数传递".into(),
        headers: vec!["行号".into(), "幅值".into(), "频率[Hz]".into(), "相位".into()],
        rows: (1..=3).map(|i| vec![Cell::Number(i as f64), Cell::Number(magnitude),
            Cell::Number(10.0 * i as f64), Cell::Number(-90.0)]).collect(),
        metadata: Default::default(),
    };
    tables::write_workbook(&workbook, &[sheet(2.0)]).unwrap();
    let run = Runtime::start(vna_ui::Product::Analysis);
    run.request(Request::Load { path: missing.clone() });
    let loaded = idle_after(&run, 0);
    run.request(Request::Load { path: active.clone() });
    let loaded = idle_after(&run, loaded.revision);
    let active_id = loaded.active_dataset.unwrap();
    let mut options = loaded.analysis.as_ref().unwrap().options.clone();
    options.calibrations = vec![Calibration { factor: 3.0, unit: "V".into() }, Calibration::default()];
    options.sample_start = 4;
    run.request(Request::Analyze { options: options.clone() });
    let analyzed = idle_after(&run, loaded.revision);
    run.request(Request::Import {
        path: workbook.clone(),
        options: Options { kind: Kind::Frf, sheet: Some("复数传递".into()), axis_column: Some(2),
            value_columns: vec![1, 3], frf_encoding: FrfEncoding::MagnitudePhase, ..Default::default() },
    });
    let imported = idle_after(&run, analyzed.revision);
    let curve_id = imported.workspace.curves[0].id;
    let table_id = imported.active_table.unwrap();
    run.request(Request::Workspace(WorkspaceRequest::Execute(Command::Rename { id: curve_id, name: "自定义图例".into() })));
    let renamed = idle_after(&run, imported.revision);
    run.request(Request::SetNotes { notes: "手写工况".into() });
    let noted = idle_after(&run, renamed.revision);
    let path = folder.path().join("刷新工程.vnaproject");
    run.request(Request::SaveProject { path: path.clone(), display: Default::default(), modal_draft: None });
    let saved = idle_after(&run, noted.revision);
    assert_eq!(saved.status, "分析工程已保存", "{:?}", saved.error);
    std::fs::remove_file(missing).unwrap();
    source(&active, 2.0);
    tables::write_workbook(&workbook, &[sheet(4.0)]).unwrap();

    let restored = Runtime::start(vna_ui::Product::Analysis);
    restored.request(Request::Load { path });
    let opened = idle_after(&restored, 0);
    restored.request(Request::RefreshDataSources);
    let refreshed = idle_after(&restored, opened.revision);
    let report = refreshed.load_report.as_ref().unwrap();
    assert!(report.refreshing && report.finished);
    assert_eq!(report.outcomes.iter().map(|item| item.result.is_ok()).collect::<Vec<_>>(), [false, true, true]);
    assert!(Arc::ptr_eq(&opened.datasets[0].dataset, &refreshed.datasets[0].dataset));
    assert_eq!(refreshed.datasets[1].id, active_id);
    assert_eq!(refreshed.datasets[1].options, options);
    assert_eq!(refreshed.datasets[1].dataset.values[0][5], 2.0 * (5.0_f64 * 0.13).sin());
    assert_eq!(refreshed.active_table, Some(table_id));
    assert_eq!(refreshed.notes, "手写工况");
    assert_eq!(refreshed.workspace_lower, [curve_id]);
    assert_eq!(refreshed.workspace.curves[0].name, "自定义图例");
    let native = refreshed.imported.as_ref().unwrap();
    assert_eq!(native.table.name, "复数传递");
    assert_eq!(native.options.as_ref().unwrap().value_columns, [1, 3]);
    assert!(matches!(&refreshed.workspace.curves[0].data, CurveData::Complex { x, y }
        if x == &[10.0, 20.0, 30.0] && (y[0].unwrap() - num_complex::Complex64::new(0., -4.)).norm() < 1e-10));
    restored.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let undone = idle_after(&restored, refreshed.revision);
    assert_ne!(undone.workspace.curves[0].name, "自定义图例");
    assert!(matches!(&undone.workspace.curves[0].data, CurveData::Complex { y, .. }
        if (y[0].unwrap() - num_complex::Complex64::new(0., -4.)).norm() < 1e-10));
}

#[test]
fn refresh_rebuilds_active_log_selection_from_new_timestamped_rows() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("log.csv");
    let write = |last: &str, value: u32| std::fs::write(&path, format!(
        "timestamp,Probe[V]\n2026-11-18 08:00:00.000,2\n2026-11-18 08:00:00.123,4\n2026-11-18 08:00:00.{last},{value}\n"
    )).unwrap();
    write("456", 8);
    let run = Runtime::start(vna_ui::Product::Analysis);
    run.request(Request::Import { path: path.clone(), options: vna_formats::external_import::Options {
        kind: vna_formats::external_import::Kind::Log, ..Default::default()
    }});
    let loaded = idle_after(&run, 0);
    let key = loaded.workspace.log_sources.keys().next().unwrap().clone();
    run.request(Request::PlotLog { source: key.clone(), slot: PlotSlot::Lower, options: vna_core::logs::Options {
        channels: vec![0], start: 2, end: Some(3), demean: true, ..Default::default()
    }});
    let plotted = idle_after(&run, loaded.revision);
    assert_eq!(plotted.log_lower.as_ref().unwrap().curves[0].data.as_real().unwrap().y, [-2., 2.]);
    write("789", 14);
    run.request(Request::RefreshDataSources);
    let refreshed = idle_after(&run, plotted.revision);
    assert!(refreshed.load_report.as_ref().unwrap().outcomes[0].result.is_ok());
    let plot = refreshed.log_lower.as_ref().unwrap();
    assert_ne!(plot.source, key);
    assert_eq!(plot.curves[0].id, plotted.log_lower.as_ref().unwrap().curves[0].id);
    assert_eq!(plot.curves[0].data.as_real().unwrap().y, [-5., 5.]);
    assert!(refreshed.workspace.log_sources[&plot.source].raw_time_text[2].ends_with(".789"));
}

#[test]
fn spectral_and_mixed_vna_reopen_with_archived_channels_and_only_original_time_samples() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let bridge = root.join("../target/format-bridge/Release/vna_formats.dll");
    assert!(bridge.is_file());
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("只有频谱.vna");
    let mixed = folder.path().join("混合测量.vna");
    let project = folder.path().join("存档谱.vnaproject");
    let exported = folder.path().join("重存.vna");
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load { path: root.join("../../dsa/vna/sample.vna") });
    let ordinary = wait(&runtime, |view| !view.busy && view.dataset.is_some());
    let original = ordinary.datasets.last().unwrap().recorded_vna.as_ref().unwrap();
    vna_formats::legacy_vna::write_archived_spectra(&source, &ordinary.session, None, original).unwrap();
    assert!(vna_formats::load_dataset(&source, 1000.).is_err(), "replay reader cannot use stored spectra as samples");

    let runtime = Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load { path: source.clone() });
    let archive = idle_after(&runtime, 0);
    assert_eq!(archive.error, None);
    assert_eq!(archive.samples, 0);
    assert!(archive.frame.is_none() && archive.analysis.is_none() && archive.measurement.is_none());
    assert!(archive.dataset.as_ref().unwrap().values.is_empty());
    assert_eq!(archive.channels, ordinary.channels);
    let ids = &archive.datasets[0].vna_curves;
    assert!(archive.workspace.curves.iter().any(|curve| ids.contains(&curve.id)
        && curve.trace == TraceKind::Frf && matches!(curve.data, CurveData::Complex { .. })));
    runtime.request(Request::RefreshDataSources);
    let refreshed = idle_after(&runtime, archive.revision);
    assert!(refreshed.load_report.as_ref().unwrap().outcomes[0].result.is_ok());
    assert_eq!(refreshed.datasets[0].vna_curves, *ids);
    assert_eq!(refreshed.datasets[0].recorded_vna.as_deref(), archive.datasets[0].recorded_vna.as_deref());
    let entry = &archive.datasets[0];
    let transfer = archive.workspace.curves.iter().find(|curve| {
        ids.contains(&curve.id) && curve.trace == TraceKind::Frf
            && curve.provenance.metadata["vna_channel"] != curve.provenance.metadata["vna_reference"]
    }).unwrap();
    let channel = |key| entry.dataset.channel_names.iter().position(|name|
        Some(name.as_str()) == transfer.provenance.metadata[key].as_str()).unwrap();
    let selection = vna_ui::foundation::Selection {
        vibration_source: None,
        vibration_channels: vec![],
        stiffness_source: Some(vna_ui::foundation::SourceKey::Dataset(entry.id)),
        reference_channel: channel("vna_reference"),
        response_channels: vec![channel("vna_channel")],
    };
    runtime.request(Request::Foundation(selection));
    let analyzed = wait(&runtime, |view| !view.busy && view.foundation_report.is_some());
    assert_eq!(analyzed.error, None);
    let foundation = analyzed.foundation_report.as_ref().unwrap();
    assert_eq!(foundation.stiffness[0].provenance.parent_ids, vec![transfer.id]);
    assert!(foundation.stiffness[0].provenance.analysis_options.is_none());
    let mut display = vna_formats::project::Display { bottom: TraceKind::Frf, ..Default::default() };
    display.views[1].show_vna_spectra = true;
    display.views[1].value_mode = Some(ValueMode::Phase);
    runtime.request(Request::SaveProject { path: project.clone(), display, modal_draft: None });
    let saved = idle_after(&runtime, analyzed.revision);
    assert_eq!(saved.error, None);
    assert!(project.is_file());
    std::fs::remove_file(source).unwrap();

    let reopened = Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load { path: project });
    let restored = idle_after(&reopened, 0);
    assert_eq!(restored.error, None);
    assert_eq!(restored.samples, 0);
    assert!(restored.analysis.is_none() && restored.frame.is_none());
    assert_eq!(restored.average_count, archive.average_count);
    let display = restored.project_display.as_ref().unwrap();
    assert_eq!(display.bottom, TraceKind::Frf);
    assert!(display.views[1].show_vna_spectra);
    assert_eq!(display.views[1].value_mode, Some(ValueMode::Phase));
    assert_eq!(restored.datasets[0].vna_curves, *ids);
    assert_eq!(serde_json::to_value(&restored.workspace.curves).unwrap(),
        serde_json::to_value(&archive.workspace.curves).unwrap());
    reopened.request(Request::Analyze { options: AnalysisOptions::default() });
    let rejected = idle_after(&reopened, restored.revision);
    assert!(rejected.error.as_deref().unwrap().contains("仅含存档谱"));

    reopened.request(Request::Save { path: exported.clone(), vna_display: None, notes: None });
    let done = wait(&reopened, |view| !view.busy && view.status.starts_with("已导出 VNA 存档谱"));
    assert_eq!(done.error, None);
    let vna_formats::mat::AnalysisSource::Legacy(dataset, _, Some(recorded)) =
        vna_formats::mat::load_for_analysis(&exported, 1000., &Default::default()).unwrap()
    else { panic!("expected a stored VNA spectrum"); };
    assert!(dataset.values.is_empty());
    assert_eq!(recorded.as_ref(), restored.datasets[0].recorded_vna.as_deref().unwrap());

    let entry = &restored.datasets[0];
    let index = channel("vna_channel");
    let channel_name = entry.dataset.channel_names[index].clone();
    let mut options = entry.options.clone();
    options.calibrations = options.editable_calibrations(&entry.dataset).unwrap();
    options.calibrations[index].factor *= -2.;
    reopened.request(Request::EditAnalysisChannel {
        id: entry.id, channel: channel_name, alias: "存档响应".into(), options: Some(options),
    });
    let edited = idle_after(&reopened, done.revision);
    assert!(edited.error.is_none(), "{:?}", edited.error);
    let second_source = folder.path().join("另一组.csv");
    self::source(&second_source, 3.);
    reopened.request(Request::Load { path: second_source });
    let both = idle_after(&reopened, edited.revision);
    assert_eq!(both.datasets.len(), 2);
    assert_ne!(both.active_dataset, Some(entry.id));
    reopened.request(Request::Workspace(WorkspaceRequest::AddDatasetCurve {
        dataset: entry.id, source: DatasetCurveSource::Archived { id: transfer.id },
    }));
    let added = idle_after(&reopened, both.revision);
    assert!(added.error.is_none(), "{:?}", added.error);
    assert_eq!(added.active_dataset, both.active_dataset);
    let archived = added.workspace.curves.last().unwrap();
    assert_eq!(archived.unit, transfer.unit);
    assert_eq!(archived.provenance.parent_ids, [transfer.id]);
    assert_eq!(archived.provenance.metadata["archive_calibration_gain"], -2.);
    let expected = |curve: &WorkspaceCurve| match &curve.data {
        CurveData::Complex { x, y } => (x.clone(), y.clone()),
        _ => panic!("expected complex FRF"),
    };
    let (axis, values) = expected(transfer);
    let (saved_axis, saved_values) = expected(archived);
    assert_eq!(axis, saved_axis);
    assert_eq!(values.iter().map(|value| value.map(|value| value * -2.)).collect::<Vec<_>>(), saved_values);
    assert_eq!(expected(added.workspace.curves.iter().find(|curve| curve.id == transfer.id).unwrap()), (axis, values));
    for ext in ["csv", "xlsx"] {
        let path = folder.path().join(format!("复数谱.{ext}"));
        let revision = reopened.snapshot().revision;
        reopened.request(Request::Workspace(WorkspaceRequest::ExportCurve { id: archived.id, path: path.clone() }));
        let written = idle_after(&reopened, revision);
        assert!(written.error.is_none(), "{:?}", written.error);
        reopened.request(Request::Workspace(WorkspaceRequest::ImportCurve { path }));
        let read = idle_after(&reopened, written.revision);
        assert!(read.error.is_none(), "{:?}", read.error);
        let imported = read.workspace.curves.last().unwrap();
        assert_eq!(expected(imported), expected(archived));
        assert_eq!(imported.provenance.metadata["archive_calibration_gain"], -2.);
    }
    reopened.request(Request::Workspace(WorkspaceRequest::AddDatasetCurve {
        dataset: entry.id, source: DatasetCurveSource::Analyzed { channel: 0, trace: TraceKind::Psd },
    }));
    let rejected = wait(&reopened, |view| !view.busy && view.error.is_some());
    assert!(rejected.error.as_deref().unwrap().contains("没有时域分析结果"));

    // Reuse the original archived slots with a frame that has only its first channel.
    let frame = ordinary.frame.as_ref().unwrap();
    let sampled = &frame.channel_names[..1];
    let mut archive_value = serde_json::to_value(original).unwrap();
    archive_value["sampled_channels"] = serde_json::json!(sampled);
    let recorded = serde_json::from_value(archive_value).unwrap();
    let mut sparse_frame = (**frame).clone();
    sparse_frame.channel_names.truncate(1);
    sparse_frame.volts.truncate(1);
    let mut session = ordinary.session.clone();
    session.ai_channels.retain(|channel| sampled.contains(&channel.name));
    session.acquisition.reference_channel = sampled[0].clone();
    vna_formats::legacy_vna::write_recorded(&mixed, &session, &sparse_frame, None, &recorded).unwrap();
    let mixed_run = Runtime::start(vna_ui::Product::Analysis);
    mixed_run.request(Request::Load { path: mixed.clone() });
    let imported = idle_after(&mixed_run, 0);
    assert_eq!(imported.error, None);
    assert_eq!(imported.channels, sampled);
    assert_eq!(imported.analysis.as_ref().unwrap().channels.len(), 1);
    assert_eq!(imported.datasets[0].archived_channels(), original.channel_names());
    let mixed_entry = &imported.datasets[0];
    let unsampled_transfer = imported.workspace.curves.iter().find(|curve| {
        curve.trace == TraceKind::Frf
            && curve.provenance.metadata["vna_channel"].as_str().is_some_and(|name| name != sampled[0])
            && curve.provenance.metadata["vna_channel"] != curve.provenance.metadata["vna_reference"]
    }).unwrap();
    let find_channel = |key| mixed_entry.archived_channels().iter().position(|name|
        Some(name.as_str()) == unsampled_transfer.provenance.metadata[key].as_str()).unwrap();
    mixed_run.request(Request::Foundation(vna_ui::foundation::Selection {
        vibration_source: None,
        vibration_channels: vec![],
        stiffness_source: Some(vna_ui::foundation::SourceKey::Dataset(mixed_entry.id)),
        reference_channel: find_channel("vna_reference"),
        response_channels: vec![find_channel("vna_channel")],
    }));
    let mixed_analyzed = wait(&mixed_run, |view| !view.busy && view.foundation_report.is_some());
    assert_eq!(mixed_analyzed.foundation_report.as_ref().unwrap().stiffness[0].provenance.parent_ids,
        vec![unsampled_transfer.id]);
    let x_channel = original.channel_names().last().unwrap();
    let mut display = vna_formats::project::Display { bottom: TraceKind::Fft, ..Default::default() };
    display.views[1].show_vna_spectra = true;
    display.views[1].fft_channel_plane = true;
    display.views[1].xy_channel = Some(x_channel.clone());
    display.views[1].channel_selection = Some(sampled.to_vec());
    let project = folder.path().join("混合工程.vnaproject");
    mixed_run.request(Request::SaveProject { path: project.clone(), display, modal_draft: None });
    assert_eq!(idle_after(&mixed_run, mixed_analyzed.revision).error, None);
    std::fs::remove_file(mixed).unwrap();

    let report = folder.path().join("egui.json");
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_VIanalysis"))
        .arg("--open").arg(&project).args(["--smoke-ms", "1800", "--size", "960x600", "--report"])
        .arg(&report).arg("--no-dialog").spawn().unwrap();
    let started = Instant::now();
    let mut child = child;
    let exit = loop {
        if let Some(exit) = child.try_wait().unwrap() { break exit; }
        if started.elapsed() >= Duration::from_secs(15) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("mixed VNA project window did not close");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exit.success());
    let report: serde_json::Value = serde_json::from_reader(std::fs::File::open(report).unwrap()).unwrap();
    assert!(report["error"].is_null(), "{report}");
    assert_eq!(report["bottom_trace"], "fft");
    assert_eq!(report["plots"][1]["x_channel"], x_channel.as_str());
    assert!(report["plots"][1]["series_points"].as_array().unwrap()[0].as_u64().unwrap() > 1);

    let archive = folder.path().join("混合工程转存.vna");
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_vna-native-check"))
        .arg("--convert").arg(&project).arg("--output").arg(&archive).arg("--no-dialog")
        .output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let vna_formats::mat::AnalysisSource::Legacy(dataset, _, Some(exported)) =
        vna_formats::mat::load_for_analysis(&archive, 1000., &Default::default()).unwrap()
    else { panic!("expected a mixed VNA export"); };
    assert_eq!(dataset.channel_names, sampled);
    assert_eq!(dataset.values, sparse_frame.volts);
    assert_eq!(exported.as_ref(), mixed_entry.recorded_vna.as_deref().unwrap());
}

#[test]
fn legacy_manual_and_psd_ratio_recipes_rebind_open_datasets_and_derive() {
    use vna_core::workspace::BatchDerivation;
    let folder = tempfile::tempdir().unwrap();
    let input = folder.path().join("input.csv");
    let response = folder.path().join("response.csv");
    for (path, gain) in [(&input, 1.), (&response, 2.)] {
        let mut text = String::from("time_s,Z[m/s^2]\n");
        for index in 0..512 {
            let value = ((index * 7919 + 23) % 65537) as f64 / 65537. - 0.5;
            text.push_str(&format!("{},{value_out}\n", index as f64 / 512., value_out = gain * value));
        }
        std::fs::write(path, text).unwrap();
    }
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::LoadMany { paths: vec![input.clone(), response.clone()] });
    let initial = wait(&runtime, |view| view.datasets.len() == 2 && !view.busy);
    assert!(initial.workspace.curves.is_empty());
    let file = folder.path().join("旧换算配方.json");
    let mut recipe = serde_json::json!({
        "transfer": {"name": "手工传递率 | 控制点(dB)", "curve_type": "transfer", "unit": "",
            "frequency_min_hz": 10., "frequency_max_hz": 80., "point_count": 512, "sample_rate_hz": null},
        "targets": [{"name": "input.csv+ch1", "unit": "m/s^2", "curve_type": "series"}],
        "direction": "base_to_top", "transfer_factor": 1., "input_factor": 1.,
        "frequency_min_hz": 10., "frequency_max_hz": 80., "regularization_floor": 0.,
        "quantity": "Acceleration", "result_mode": "PSD", "coherence_correction": true,
        "allow_dimensionless": true, "output_name_template": "{name}_{mode}",
        "curve_edits": {"mode": "transfer", "identity": ["manual_transfer"],
            "frequency_hz": [10., 80.], "values_db": [6.020599913279624, 6.020599913279624]}
    });
    let load = |json: &serde_json::Value| {
        std::fs::write(&file, serde_json::to_vec(json).unwrap()).unwrap();
        let revision = runtime.snapshot().revision;
        runtime.request(Request::Workspace(WorkspaceRequest::OpenRecipe { path: file.clone() }));
        idle_after(&runtime, revision)
    };
    let derive = |loaded: &Snapshot| {
        assert!(loaded.error.is_none(), "{:?}", loaded.error);
        let recipe = loaded.restored_derivation_recipe.as_ref().unwrap();
        let transfer = recipe.transfer.resolve(&loaded.workspace, TraceKind::Frf).unwrap();
        let targets = recipe.resolve_targets(&loaded.workspace).unwrap();
        assert_eq!(targets.len(), 1);
        let curve = loaded.workspace.curves.iter().find(|curve| curve.id == transfer).unwrap();
        assert!(!curve.has_transfer_phase());
        assert!(recipe.coherence.is_none());
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
            targets: targets.clone(), transfer, name_template: recipe.name_template.clone(),
            output_unit: recipe.output_unit.clone(), trace: recipe.trace, result: recipe.result,
            options: recipe.options.clone(), coherence_id: None,
        }))));
        let result = idle_after(&runtime, loaded.revision);
        assert!(result.error.is_none(), "{:?}", result.error);
        let find = |id| result.workspace.curves.iter().find(|curve| curve.id == id).unwrap();
        let source = find(targets[0]).data.as_real().unwrap();
        let values = find(result.last_derivation_ids[0]).data.as_real().unwrap();
        assert!(values.x.len() > 20);
        for (&frequency, &value) in values.x.iter().zip(&values.y) {
            let expected = 4. * source.y[source.x.binary_search_by(|sample| sample.total_cmp(&frequency)).unwrap()];
            assert!((value / expected - 1.).abs() < 1e-10);
        }
    };
    let manual = load(&recipe);
    assert_eq!(manual.workspace.curves.len(), 2);
    assert_eq!(manual.workspace.curves[0].transfer_control_points().unwrap().x, [10., 80.]);
    derive(&manual);

    recipe["transfer"]["name"] = "PSD比值 | input.csv+ch1->response.csv+ch1".into();
    recipe["curve_edits"] = serde_json::json!({"mode": "transfer",
        "identity": ["psd_pair", "1:ai0->2:ai0", 1, "ai0", 2, "ai0"], "frequency_hz": [], "values_db": []});
    let ratio = load(&recipe);
    derive(&ratio);
    let transfer = ratio.workspace.curves.iter().find(|curve| curve.psd_ratio_units().is_some()).unwrap();
    assert_eq!(transfer.provenance.parent_ids.len(), 2);
    assert_eq!(transfer.provenance.source_files.len(), 2);

    let before = runtime.snapshot();
    recipe["transfer"]["name"] = "手工传递率 | 控制点(dB)".into();
    recipe["curve_edits"] = serde_json::json!({"mode": "transfer", "identity": ["manual_transfer"],
        "frequency_hz": [10., 80.], "values_db": [0., 0.]});
    recipe["targets"][0]["name"] = "missing.csv+ch1".into();
    let failed = load(&recipe);
    assert!(failed.error.as_deref().unwrap().contains("missing.csv+ch1"));
    assert!(failed.restored_derivation_recipe.is_none());
    assert!(Arc::ptr_eq(&before.workspace, &failed.workspace));

    let project = folder.path().join("PSD 换算.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    let saved = wait(&runtime, |view| !view.busy && view.status == "分析工程已保存");
    assert!(saved.error.is_none());
    for path in [input, response, file] {
        std::fs::remove_file(path).unwrap();
    }
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load { path: project });
    let restored = wait(&reopened, |view| !view.busy && view.status == "分析工程已恢复");
    assert_eq!(restored.last_derivation_ids, before.last_derivation_ids);
    assert_eq!(restored.last_derivation_ids.len(), 1);
    let derived_id = restored.last_derivation_ids[0];
    let derived = restored.workspace.curves.iter().find(|curve| curve.id == derived_id).unwrap();
    reopened.request(Request::Workspace(WorkspaceRequest::ExportCurves {
        ids: restored.last_derivation_ids.clone(), directory: folder.path().to_path_buf(),
    }));
    let exported = idle_after(&reopened, restored.revision);
    assert!(exported.error.is_none(), "{:?}", exported.error);
    let mut files: Vec<_> = std::fs::read_dir(folder.path().join("VIanalysis-results")).unwrap()
        .map(|entry| entry.unwrap().path()).collect();
    files.sort();
    assert_eq!(files.len(), 2);
    let loaded = vna_formats::workspace::import_curve(&files[0]).unwrap();
    assert_eq!(loaded.trace, derived.trace);
    assert_eq!(loaded.unit, derived.unit);
    assert_eq!(serde_json::to_value(loaded.data).unwrap(), serde_json::to_value(&derived.data).unwrap());
}

#[test]
fn embedded_project_restores_datasets_processing_notes_logs_and_view_without_source_files(){
    let folder=tempfile::tempdir().unwrap();
    let a_path=folder.path().join("测点006.csv");
    let b_path=folder.path().join("测点007.csv");
    let readme=folder.path().join("readme.txt");
    std::fs::write(&readme, "\u{feff}006：甲原始工况\n007：乙原始工况\n").unwrap();
    source(&a_path,1.);source(&b_path,4.);
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load{path:a_path.clone()});
    let a=wait(&runtime,|s|!s.busy&&s.datasets.len()==1);
    assert_eq!(a.notes, "甲原始工况");
    let a_id=a.active_dataset.unwrap();
    let raw_a=a.dataset.unwrap();
    let options=AnalysisOptions{sample_start:5,sample_end:Some(1029),calibrations:vec![
        Calibration{factor:2.,unit:"m/s^2".into()},Calibration{factor:3.,unit:"N".into()}],..Default::default()};
    runtime.request(Request::Analyze{options:options.clone()});
    let a=wait(&runtime,|s|!s.busy&&s.analysis.as_ref().map_or(false,|v|v.options==options));
    let computed_a=a.analysis.unwrap();
    runtime.request(Request::SetNotes{notes:"甲工况：四通道试验".into()});
    wait(&runtime,|s|s.notes=="甲工况：四通道试验");
    runtime.request(Request::Load{path:b_path.clone()});
    let b=wait(&runtime,|s|!s.busy&&s.datasets.len()==2);
    assert_eq!(b.notes, "乙原始工况");
    let b_id=b.active_dataset.unwrap();
    let raw_b=b.dataset.unwrap();
    runtime.request(Request::SetNotes{notes:"乙工况".into()});
    wait(&runtime,|s|s.notes=="乙工况");
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add{
        curve:WorkspaceCurve{id:0,name:"带缺口的复数 FRF".into(),trace:TraceKind::Frf,unit:"m/N".into(),
            data:CurveData::Complex{x:vec![1.,2.,3.],y:vec![Some(num_complex::Complex64::new(1.,2.)),None,
                Some(num_complex::Complex64::new(-2.,1.))]},provenance:Provenance::default(),nonpositive_clipped:false},
    })));
    wait(&runtime,|s|!s.busy&&s.workspace.curves.len()==1);
    let log=folder.path().join("传感器.dat");
    std::fs::write(&log,"Time SN_PS_H1(um) SN_PS_H2(um)\n2026-11-18 09:00:00 10 100\n2026-11-18 09:00:01 20 200\n2026-11-18 09:00:02 30 300\n").unwrap();
    runtime.request(Request::Load{path:log.clone()});
    let logs=wait(&runtime,|s|!s.busy&&s.workspace.log_sources.len()==1);
    let key=logs.workspace.log_sources.keys().next().unwrap().clone();
    runtime.request(Request::SelectDataset{id:a_id});
    wait(&runtime,|s|s.active_dataset==Some(a_id));
    let log_options=vna_core::logs::Options{channels:vec![0,1],start:3,end:Some(2),demean:true,..Default::default()};
    runtime.request(Request::PlotLog{source:key.clone(),options:log_options,slot:PlotSlot::Lower});
    let before=wait(&runtime,|s|!s.busy&&s.log_lower.is_some());
    let selected_log = before.log_lower.as_ref().unwrap();
    assert_eq!((selected_log.options.start, selected_log.options.end), (2, Some(3)));
    assert_eq!(selected_log.curves[0].data.as_real().unwrap().y, [-5., 5.]);
    let mut display=vna_formats::project::Display{
        top:TraceKind::Psd,bottom:TraceKind::Time,value_mode:Some(ValueMode::Db),visible_channels:vec!["Response".into()],
        analysis_scale:2.5,
        dark:true,views:[vna_formats::project::PlotView{x:Some([0.5,2.]),y:Some([-40.,20.]),cursor:Some(16.),
            annotations:vec![vna_formats::project::Annotation{name:"一阶".into(),x:16.,y:4.,
                curve_key:Some("ch_1".into()),label_offset:Some([25., -12.])}],
            removed_curves:["ch_0".into()].into_iter().collect(),
            tracking:false,log_axes:[true,false],x_unit:vna_core::traces::XAxisUnit::Rpm,..Default::default()},Default::default()],
        ..Default::default()
    };
    display.views[0].appearance = vna_formats::project::PlotAppearance {
        show_grid: false, show_axis_labels: false, legend_size: vna_formats::project::LegendSize::Small,
    };
    display.views[0].curve_styles.insert("Response [V²/Hz]".into(), vna_formats::project::CurveStyle {
        palette_index: 5, width: 3, pattern: vna_formats::project::StrokePattern::Dot,
        color_rgba: None, width_hundredths: None,
    });
    display.views[0].curve_presentation.insert("Response [V²/Hz]".into(), vna_formats::project::CurvePresentation {
        label: Some("校核用响应".into()), hidden: true,
    });
    display.views[0].markers = [Some(vna_formats::project::Annotation { name: "Response [V²/Hz]".into(), x: 16., y: 4., ..Default::default() }),
        Some(vna_formats::project::Annotation { name: "Response [V²/Hz]".into(), x: 28., y: 7., ..Default::default() })];
    display.views[0].history.previous.push([None, None]);
    display.views[0].history.next.push([Some([0.75, 1.5]), Some([-30., 10.])]);
    display.overlays.capture(0,TraceKind::Psd,ValueMode::Db,"历史曲线 [V]".into(),1,
        &vna_core::ground::RealCurve{x:vec![1.,2.,3.],y:vec![-40.,f64::NAN,20.]}).unwrap();
    display.vc_levels=vec![vna_core::vc::Level::B,vna_core::vc::Level::C];
    let project=folder.path().join("完整工程.vnaproject");
    runtime.request(Request::SaveProject{path:project.clone(),display:display.clone(),modal_draft:None});
    wait(&runtime,|s|!s.busy&&s.status=="分析工程已保存");
    // The source dataset is serialized exactly once despite imported-table/active/cache references.
    let stored=vna_formats::project::load(&project,Arc::new(AtomicBool::new(false))).unwrap();
    assert!(stored.datasets.iter().all(|e|e.imported.as_ref().unwrap().0.dataset.is_none()));
    assert_eq!(stored.datasets[0].dataset.values,raw_a.values);
    assert_eq!(stored.datasets[1].dataset.values,raw_b.values);
    for path in [&a_path,&b_path,&log,&readme]{std::fs::remove_file(path).unwrap();}
    let restored=Runtime::start(vna_ui::Product::Analysis);
    restored.request(Request::Load{path:project.clone()});
    let opened=wait(&restored,|s|!s.busy&&s.status=="分析工程已恢复");
    assert_eq!(opened.datasets.len(),2);
    assert_eq!(opened.active_dataset,Some(a_id));
    assert_eq!(opened.notes,"甲工况：四通道试验");
    assert_eq!(opened.readme.as_ref().unwrap().condition.as_deref(), Some("甲原始工况"));
    assert_eq!(opened.dataset.as_ref().unwrap().values,raw_a.values);
    assert_eq!(opened.project_display.as_ref().unwrap().views[0].markers[1].as_ref().unwrap().x, 28.);
    assert!(Arc::ptr_eq(opened.dataset.as_ref().unwrap(),&opened.datasets[0].dataset));
    assert!(Arc::ptr_eq(opened.dataset.as_ref().unwrap(),opened.imported.as_ref().unwrap().dataset.as_ref().unwrap()));
    assert_eq!(serde_json::to_value(opened.analysis.as_ref().unwrap()).unwrap(),serde_json::to_value(&computed_a).unwrap());
    assert_eq!(serde_json::to_value(&opened.workspace).unwrap(),serde_json::to_value(&before.workspace).unwrap());
    assert_eq!(serde_json::to_value(&opened.log_lower.as_ref().unwrap().curves).unwrap(),
        serde_json::to_value(&before.log_lower.as_ref().unwrap().curves).unwrap());
    let restored_log = opened.log_lower.as_ref().unwrap();
    let timestamps = &opened.workspace.log_sources[&restored_log.source];
    let axis = restored_log.curves[0].data.axis();
    assert_eq!(vna_core::logs::cursor_timestamp(timestamps, &restored_log.options, axis, axis[0]),
        Some("2026-11-18 09:00:01"));
    assert_eq!(serde_json::to_value(opened.project_display.unwrap()).unwrap(),serde_json::to_value(display).unwrap());
    restored.request(Request::SelectDataset{id:b_id});
    let selected=wait(&restored,|s|s.active_dataset==Some(b_id));
    assert_eq!(selected.notes,"乙工况");
    assert_eq!(selected.readme.as_ref().unwrap().condition.as_deref(), Some("乙原始工况"));
    assert_eq!(selected.dataset.as_ref().unwrap().values,raw_b.values);
    // A later dataset that cannot be processed must not partially replace any old dataset or workspace.
    let mut invalid=stored;
    invalid.datasets[1].options.reference_channel=999;
    let bad=folder.path().join("bad.vnaproject");
    vna_formats::project::save(&bad,&invalid,Arc::new(AtomicBool::new(false))).unwrap();
    let revision=selected.revision;
    restored.request(Request::Load{path:bad});
    let failed=idle_after(&restored,revision);
    assert!(failed.error.is_some());
    assert_eq!(failed.active_dataset,Some(b_id));
    assert!(Arc::ptr_eq(selected.dataset.as_ref().unwrap(),failed.dataset.as_ref().unwrap()));
    assert!(Arc::ptr_eq(&selected.workspace,&failed.workspace));
    assert_eq!(failed.datasets.len(),2);
}

#[test]
fn project_with_only_frequency_tables_keeps_exportable_raw_table_and_notes(){
    let folder=tempfile::tempdir().unwrap();
    let path=folder.path().join("psd.csv");
    std::fs::write(&path,"frequency_hz,PSD[(m/s^2)^2/Hz]\n1,2\n2,3\n3,4\n").unwrap();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load{path:path.clone()});
    let loaded=wait(&runtime,|s|!s.busy&&s.imported.is_some());
    assert!(loaded.dataset.is_none());
    let table=loaded.imported.as_ref().unwrap().table.clone();
    runtime.request(Request::SetNotes{notes:"频域工况".into()});
    wait(&runtime,|s|s.notes=="频域工况");
    let project=folder.path().join("频域.vnaproject");
    runtime.request(Request::SaveProject{path:project.clone(),display:Default::default(),modal_draft:None});
    wait(&runtime,|s|!s.busy&&s.status=="分析工程已保存");
    std::fs::remove_file(path).unwrap();
    let reopened=Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load{path:project});
    let restored=wait(&reopened,|s|!s.busy&&s.status=="分析工程已恢复");
    assert!(restored.dataset.is_none()&&restored.analysis.is_none()&&restored.datasets.is_empty());
    assert_eq!(restored.notes,"频域工况");
    assert_eq!(serde_json::to_value(&restored.imported.as_ref().unwrap().table).unwrap(),serde_json::to_value(table).unwrap());
    assert_eq!(serde_json::to_value(restored.workspace).unwrap(),serde_json::to_value(loaded.workspace).unwrap());

    let cancel = Arc::new(AtomicBool::new(false));
    let mut document = vna_formats::project::load(&folder.path().join("频域.vnaproject"), cancel.clone()).unwrap();
    let old_entry = document.tables.pop().unwrap();
    document.active_table = None;
    document.imported = Some(old_entry.imported);
    document.readme = old_entry.readme;
    let legacy = folder.path().join("legacy-table.vnaproject");
    vna_formats::project::save(&legacy, &document, cancel).unwrap();
    reopened.request(Request::Load { path: legacy });
    let migrated = idle_after(&reopened, restored.revision);
    assert_eq!(migrated.status, "分析工程已恢复", "{:?}", migrated.error);
    assert_eq!(migrated.tables.len(), 1);
    assert_eq!(migrated.active_table, Some(migrated.tables[0].id));
    assert_eq!(migrated.notes, "频域工况");
}

#[test]
fn selected_workbook_sheets_keep_raw_data_notes_and_curves_after_source_removal() {
    use vna_formats::{external_import::{FrfEncoding, Kind, Options}, tables::{self, Cell, Table}};

    let folder = tempfile::tempdir().unwrap();
    let measurement = folder.path().join("测量.csv");
    source(&measurement, 2.0);
    let workbook = folder.path().join("Measurement006.xlsx");
    std::fs::write(folder.path().join("readme.txt"), "006：试验工况\n").unwrap();
    let number = Cell::Number;
    let table = |name: &str, headers: &[&str], rows| Table {
        name: name.into(),
        headers: headers.iter().map(|&header| header.into()).collect(),
        rows,
        metadata: Default::default(),
    };
    let power = table("功率谱", &["频率", "轴1[V^2/Hz]"], vec![
        vec![number(1.), number(4.)],
        vec![number(2.), Cell::Empty],
        vec![number(3.), number(9.)],
    ]);
    let transfer = table("传递函数", &["频率", "轴1[V/V]", "相位"], vec![
        vec![number(1.), number(2.), number(-90.)],
        vec![number(2.), number(2.), number(0.)],
        vec![number(3.), number(2.), number(90.)],
    ]);
    tables::write_workbook(&workbook, &[power.clone(), transfer.clone()]).unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::Load { path: measurement.clone() });
    let signal = idle_after(&runtime, 0);
    let dataset = signal.active_dataset.unwrap();
    let mut current = signal;
    for (sheet, kind) in [(&power, Kind::Psd), (&transfer, Kind::Frf)] {
        runtime.request(Request::InspectImport { path: workbook.clone(), sheet: Some(sheet.name.clone()) });
        let inspected = idle_after(&runtime, current.revision);
        assert!(inspected.error.is_none(), "{:?}", inspected.error);
        assert_eq!(inspected.import_preview.as_ref().unwrap().name, sheet.name);
        runtime.request(Request::Import {
            path: workbook.clone(),
            options: Options {
                kind, sheet: Some(sheet.name.clone()), frf_encoding: FrfEncoding::MagnitudePhase,
                ..Default::default()
            },
        });
        current = idle_after(&runtime, inspected.revision);
        assert!(current.error.is_none(), "{:?}", current.error);
        assert_eq!(current.imported.as_ref().unwrap().table.name, sheet.name);
    }
    assert_eq!(current.notes, "试验工况");
    assert_eq!(current.tables.len(), 2);
    let power_id = current.tables[0].id;
    let transfer_id = current.tables[1].id;
    assert!(matches!(current.workspace.curves[0].data, CurveData::Real { ref y, .. } if y == &[Some(4.), None, Some(9.)]));
    assert!(matches!(current.workspace.curves[1].data, CurveData::Complex { ref y, .. }
        if (y[0].unwrap() - num_complex::Complex64::new(0., -2.)).norm() < 1e-10));
    runtime.request(Request::SetNotes { notes: "传递率复测".into() });
    let edited = idle_after(&runtime, current.revision);
    runtime.request(Request::SelectDataset { id: dataset });
    let selected = idle_after(&runtime, edited.revision);
    assert!(selected.analysis.is_some());
    let project = folder.path().join("便携.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    let saved = idle_after(&runtime, selected.revision);
    assert_eq!(saved.status, "分析工程已保存", "{:?}", saved.error);
    std::fs::remove_file(measurement).unwrap();
    std::fs::remove_file(workbook).unwrap();
    std::fs::remove_file(folder.path().join("readme.txt")).unwrap();

    let restored = Runtime::start(vna_ui::Product::Analysis);
    restored.request(Request::Load { path: project });
    let open = idle_after(&restored, 0);
    assert_eq!(open.active_dataset, Some(dataset));
    assert_eq!(open.tables.len(), 2);
    let mut revision = open.revision;
    for (id, table, notes) in [
        (power_id, &power, "试验工况"),
        (transfer_id, &transfer, "传递率复测"),
    ] {
        restored.request(Request::SelectTable { id });
        let current = idle_after(&restored, revision);
        assert_eq!(current.active_table, Some(id));
        assert_eq!(current.notes, notes);
        assert_eq!(current.workspace_lower.len(), 1);
        let target = folder.path().join(format!("导出{}.xlsx", table.name));
        restored.request(Request::ExportImportedTable { path: target.clone() });
        let exported = idle_after(&restored, current.revision);
        assert_eq!(exported.status, "原始表格已导出", "{:?}", exported.error);
        let raw = tables::read_workbook(&target, Some(&table.name)).unwrap();
        assert_eq!(raw.headers, table.headers);
        assert_eq!(serde_json::to_value(raw.rows).unwrap(), serde_json::to_value(&table.rows).unwrap());
        revision = exported.revision;
    }
    restored.request(Request::RemoveTable { id: transfer_id });
    let closed = idle_after(&restored, revision);
    assert_eq!(closed.active_table, Some(power_id));
    assert_eq!(closed.workspace.curves.len(), 2);
}

#[test]
fn project_reopens_modal_draft_and_both_directions_of_workspace_history() {
    let folder = tempfile::tempdir().unwrap();
    let project = folder.path().join("草稿.vnaproject");
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let curve = WorkspaceCurve {
        id: 0, name: "初始曲线".into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
        data: CurveData::Real { x: vec![1., 2.], y: vec![Some(1.), Some(2.)] },
        provenance: Provenance::default(), nonpositive_clipped: false,
    };
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add { curve })));
    let added = wait(&runtime, |state| !state.busy && state.workspace.curves.len() == 1);
    let id = added.workspace.curves[0].id;
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Rename { id, name: "重命名曲线".into() })));
    let renamed = wait(&runtime, |state| !state.busy && state.workspace.curves[0].name == "重命名曲线");
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let undone = idle_after(&runtime, renamed.revision);
    assert!(undone.workspace_can_undo && undone.workspace_can_redo);
    let camera = vna_core::modal::shape::Camera {
        center: [1., 2., 3.],
        distance: 6.,
        azimuth: 20.,
        elevation: 30.,
        fov: 45.,
        pan: [0.1, 0.2],
        zoom: 1.25,
        legacy_projection: false,
    };
    let modal_draft = Arc::new(vna_formats::project::ModalDraft {
        lines: "尚未完成的测点映射".into(),
        line_rows: vec![
            vna_formats::modal::LineRow {
                enabled: false,
                endpoints: ["测点 A".into(), "测点 B".into()],
                source: "auto".into(),
            },
            vna_formats::modal::LineRow::new(["测点 A".into(), String::new()], "manual"),
        ],
        local_frequency_hz: Some(25.5),
        settings: vna_core::modal::Settings { maximum_order: 30, ..Default::default() },
        preview_views: vna_formats::modal::PreviewViews {
            skeleton: Some(camera.clone()),
            mode_shape: Some(vna_core::modal::shape::Camera { azimuth: 55., ..camera }),
            mode_selected: true,
            playback: Some(vna_formats::modal::PreviewPlayback {
                gain: 7.5, gif_frames: 48, phase_turns: 0.25, animate: false, original: false,
            }),
            single_frequency: Some(vna_formats::modal::SingleFrequencyPreview {
                requested_frequency_hz: 25.5,
                base_scale: 0.18,
                historical_fit: None,
                shape: vna_core::modal::shape::Shape {
                    points: vec![vna_core::modal::shape::Point {
                        label: "测点 A".into(), coordinates: [1., 2., 3.],
                        displacement: [num_complex::Complex64::new(1., 0.5), 0.0.into(), 0.0.into()],
                    }],
                    lines: vec![],
                    frequency_hz: 25.48,
                    preview_only: true,
                },
            }),
            playback_speed: Some(1.5),
            show_labels: Some(false),
            ..Default::default()
        },
        ..Default::default()
    });
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(),
        modal_draft: Some(modal_draft.clone()) });
    wait(&runtime, |state| !state.busy && state.status == "分析工程已保存");
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load { path: project });
    let restored = wait(&reopened, |state| !state.busy && state.status == "分析工程已恢复");
    assert!(restored.workspace_can_undo && restored.workspace_can_redo);
    assert_eq!(serde_json::to_value(restored.project_modal_draft.as_ref().unwrap()).unwrap(),
        serde_json::to_value(modal_draft).unwrap());
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::Redo)));
    let redone = idle_after(&reopened, restored.revision);
    assert_eq!(redone.workspace.curves[0].name, "重命名曲线");
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let undone = idle_after(&reopened, redone.revision);
    assert_eq!(undone.workspace.curves[0].name, "初始曲线");
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let empty = idle_after(&reopened, undone.revision);
    assert!(empty.workspace.curves.is_empty());
}
