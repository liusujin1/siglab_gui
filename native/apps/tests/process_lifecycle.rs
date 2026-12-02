use std::{
    io::{BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
use vna_core::{protocol::{self, Command as HostCommand, Event}, SessionConfig};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn wait_for_exit(process: &mut Process) {
    let started = Instant::now();
    loop {
        if let Some(status) = process.0.try_wait().unwrap() {
            assert!(status.success(), "preview exited with {status}");
            return;
        }
        assert!(started.elapsed() < Duration::from_secs(10), "preview process did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn exercise_host(executable: &str) {
    for _ in 0..5 {
        let mut process = Process(Command::new(executable).arg("--daq-host")
            .creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped())
            .stderr(Stdio::null()).spawn().unwrap());
        let mut input = process.0.stdin.take().unwrap();
        let output = process.0.stdout.take().unwrap();
        let (sender, events) = mpsc::channel();
        std::thread::spawn(move || {
            let mut output = BufReader::new(output);
            loop {
                let event: Event = protocol::read_message(&mut output).unwrap();
                if matches!(event, Event::Data) {
                    let frame = protocol::read_frame(&mut output).unwrap();
                    assert_eq!(frame.channel_names, ["ai0", "ai1", "ai2", "ai3"]);
                    assert_eq!(frame.sample_rate, 4096.0);
                    frame.validate().unwrap();
                }
                let closed = matches!(event, Event::Closed);
                if sender.send(event).is_err() || closed { break; }
            }
        });
        let next = || events.recv_timeout(Duration::from_secs(5)).expect("host response timed out");
        assert!(matches!(next(), Event::Ready));
        let mut session = SessionConfig::default();
        session.acquisition.sample_rate = 4096.0;
        session.acquisition.frame_size = 1024;
        protocol::write_message(&mut input, &HostCommand::Configure {
            backend: "simulated".into(), device: None, profile: None, session,
        }).unwrap();
        assert!(matches!(next(), Event::Configured { actual_sample_rate, replay_channels: None } if actual_sample_rate == 4096.0));
        protocol::write_message(&mut input, &HostCommand::Start).unwrap();
        assert!(matches!(next(), Event::Started));
        for _ in 0..4 { assert!(matches!(next(), Event::Data)); }
        let stopping = Instant::now();
        protocol::write_message(&mut input, &HostCommand::RequestStop).unwrap();
        loop {
            match next() {
                Event::Stopped => break,
                Event::Data => {}
                event => panic!("unexpected event during stop: {event:?}"),
            }
        }
        assert!(stopping.elapsed() < Duration::from_millis(500), "simulated stop exceeded 500ms");
        protocol::write_message(&mut input, &HostCommand::Close).unwrap();
        assert!(matches!(next(), Event::Closed));
        input.flush().unwrap();
        wait_for_exit(&mut process);
    }
}

#[test]
fn both_windowed_executables_support_isolated_host_and_repeated_stop() {
    exercise_host(env!("CARGO_BIN_EXE_VNATest"));
    exercise_host(env!("CARGO_BIN_EXE_VIanalysis"));
}

#[test]
fn smoke_closes_window_and_exits_process_after_simulated_average() {
    let directory = tempfile::tempdir().unwrap();
    for (name, executable) in [
        ("test", env!("CARGO_BIN_EXE_VNATest")),
        ("analysis", env!("CARGO_BIN_EXE_VIanalysis")),
    ] {
        let report = directory.path().join(format!("{name}.json"));
        let mut process = Process(Command::new(executable).args(["--smoke-ms", "1500", "--report"])
            .arg(&report).arg("--no-dialog").spawn().unwrap());
        wait_for_exit(&mut process);
        let report: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
        assert_eq!(report["frontend"], "egui");
        assert!(report["error"].is_null(), "{report}");
        assert!(report["frames_painted"].as_u64().unwrap() > 0);
        if name == "test" {
            assert_eq!(report["average_count"], 3);
            assert!(report["samples_received"].as_u64().unwrap() >= 3072);
            assert_eq!(report["status"], "已停止");
        }
    }
}

#[test]
fn analysis_main_window_accepts_project_from_inherited_pipe_without_source_files() {
    use std::sync::{atomic::AtomicBool, Arc};
    use vna_ui::{runtime::{Request, Runtime}, Product};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("样本.json");
    let project = dir.path().join("intermediate.vnaproject");
    let report = dir.path().join("window.json");
    let dataset = vna_core::Dataset {
        title: "离线测量".into(), sample_rate: 128.0, channel_names: vec!["响应".into()],
        values: vec![(0..128).map(|index| (index as f64 * 0.17).sin()).collect()],
        units: vec!["V".into()], metadata: [("notes".into(), "无需保留原文件".into())].into(),
    };
    std::fs::write(&source, serde_json::to_vec(&dataset).unwrap()).unwrap();
    let sender = Runtime::start(Product::Test);
    let wait = |status: &str| {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let snapshot = sender.snapshot();
            assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
            if !snapshot.busy && snapshot.status.starts_with(status) { break; }
            assert!(Instant::now() < deadline, "waiting for {status}: {}", snapshot.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    sender.request(Request::Load { path: source.clone() });
    wait("已载入完整数组");
    sender.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    wait("分析工程已保存");
    let cancel = Arc::new(AtomicBool::new(false));
    let document = vna_formats::project::load(&project, cancel.clone()).unwrap();
    std::fs::remove_file(source).unwrap();
    std::fs::remove_file(project).unwrap();

    let mut receiver = Process(Command::new(env!("CARGO_BIN_EXE_VIanalysis"))
        .args(["--measurement-stdin", "--smoke-ms", "1800", "--size", "960x600", "--report"])
        .arg(&report).arg("--no-dialog").stdin(Stdio::piped()).spawn().unwrap());
    vna_formats::project::write_json(receiver.0.stdin.take().unwrap(), &document, cancel).unwrap();
    wait_for_exit(&mut receiver);
    let report: serde_json::Value = serde_json::from_reader(std::fs::File::open(report).unwrap()).unwrap();
    assert_eq!(report["frontend"], "egui");
    assert!(report["error"].is_null(), "{report}");
    assert_eq!(report["samples_received"], 128);
    assert_eq!(report["status"], "分析工程已恢复");
    assert_eq!(report["visible_channels"], serde_json::json!(["响应"]));
    assert_eq!(report["plots"][0]["series_points"], serde_json::json!([128]));
}

#[test]
fn acquisition_window_restores_user_defaults_without_opening_a_device() {
    use vna_ui::acquisition_defaults::{self, Settings};
    use windows_sys::Win32::{Foundation::{BOOL, HWND, LPARAM}, UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE, WM_COMMAND,
    }};
    unsafe extern "system" fn find_owned_window(hwnd: HWND, context: LPARAM) -> BOOL {
        let target = &mut *(context as *mut (u32, HWND));
        let mut owner = 0;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == target.0 && IsWindowVisible(hwnd) != 0 {
            let mut class_buf = [0u16; 64];
            let len = GetClassNameW(hwnd, class_buf.as_mut_ptr(), class_buf.len() as i32) as usize;
            if String::from_utf16_lossy(&class_buf[..len]) == "PythonVNANativeWindow" {
                target.1 = hwnd;
                return 0;
            }
        }
        1
    }
    let directory = tempfile::tempdir().unwrap();
    let defaults = directory.path().join("PythonVNA/NativePreview/AcquisitionDefaults");
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 6400.0;
    session.acquisition.frame_size = 128;
    let display = vna_formats::project::Display {
        bottom: vna_core::traces::TraceKind::Frf, visible_channels: vec!["ai1".into()],
        dark: true, single_plot: true, ..Default::default()
    };
    acquisition_defaults::save(&defaults, Settings {
        backend: "simulated".into(), device: String::new(), session, display,
    }).unwrap();
    let report = directory.path().join("startup.json");
    // Native control IDs belong to the Win32 comparison window.
    let mut process = Process(Command::new(env!("CARGO_BIN_EXE_vna-native-check"))
        .env("LOCALAPPDATA", directory.path())
        .arg("--report").arg(&report).arg("--no-dialog").spawn().unwrap());
    let wait_report = |predicate: &dyn Fn(&serde_json::Value) -> bool| {
        let start = Instant::now();
        loop {
            let current = std::fs::read(&report).ok().and_then(|data| serde_json::from_slice(&data).ok());
            if let Some(current) = current.as_ref().filter(|value| predicate(value)) { return current.clone(); }
            assert!(start.elapsed() < Duration::from_secs(8), "last startup report: {current:?}");
            std::thread::sleep(Duration::from_millis(25));
        }
    };
    let restored = wait_report(&|report| report["acquisition_default_restored"] == true);
    assert!(restored["first_paint_after_entry_ms"].is_number());
    assert_eq!(restored["acquisition_backend"], "simulated");
    assert_eq!(restored["acquisition_sample_rate"], 6400.0);
    assert_eq!(restored["acquisition_frame_size"], 128);
    assert_eq!(restored["single_plot"], true);
    assert_eq!(restored["bottom_trace"], "frf");
    assert_eq!(restored["samples_received"], 0);

    let mut target = (process.0.id(), 0);
    unsafe { EnumWindows(Some(find_owned_window), (&mut target as *mut (u32, HWND)) as LPARAM); }
    let hwnd = target.1;
    assert_ne!(hwnd, 0);
    assert_ne!(unsafe { PostMessageW(hwnd, WM_COMMAND, 103, 0) }, 0);
    let _ = wait_report(&|report| report["samples_received"].as_u64().unwrap_or(0) > 0);
    assert_ne!(unsafe { PostMessageW(hwnd, WM_COMMAND, 106, 0) }, 0);
    let _ = wait_report(&|report| {
        report["status"] == "已停止" && report["running"] == false && report["busy"] == false
    });
    assert_ne!(unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) }, 0);
    wait_for_exit(&mut process);
    let captured: serde_json::Value = serde_json::from_slice(&std::fs::read(&report).unwrap()).unwrap();
    assert!(captured["samples_received"].as_u64().unwrap() > 0, "{captured}");
    assert_eq!(captured["visible_channels"], serde_json::json!([false, true, false, false]));
    assert_eq!(captured["acquisition_sample_rate"], 6400.0);
    assert!(captured["error"].is_null());
}

#[test]
fn multi_file_import_preserves_successes_and_stops_at_first_failure() {
    use vna_ui::runtime::{Request, Runtime};
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("第一组.csv");
    let bad = directory.path().join("坏文件.csv");
    let project = directory.path().join("单独打开.vnaproject");
    let last = directory.path().join("最后一组.csv");
    std::fs::write(&first, "time_s,ai0\n0,2\n0.01,1\n0.02,4\n0.03,3\n").unwrap();
    std::fs::write(&bad, "time_s,ai0\n0,1\n0.01,2\n0.02,\n").unwrap();
    std::fs::write(&last, "time_s,ai1\n0,6\n0.02,5\n0.04,8\n0.06,9\n").unwrap();
    let paths = vec![first.clone(), bad.clone(), project.clone(), last.clone()];
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    runtime.request(Request::LoadMany { paths: paths.clone() });
    let started = Instant::now();
    let snapshot = loop {
        let snapshot = runtime.snapshot();
        if !snapshot.busy && snapshot.load_report.as_ref().is_some_and(|report| report.finished) { break snapshot; }
        assert!(started.elapsed() < Duration::from_secs(10), "multi-file import: {}", snapshot.status);
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!(snapshot.error.is_none());
    assert_eq!(snapshot.datasets.len(), 1);
    assert_eq!(snapshot.datasets[0].source, first);
    assert_eq!(snapshot.active_dataset, Some(snapshot.datasets[0].id));
    let report = snapshot.load_report.unwrap();
    assert_eq!(report.total, 4);
    assert!(report.stopped_on_error);
    assert_eq!(report.outcomes.iter().map(|item| &item.path).collect::<Vec<_>>(), [&first, &bad]);
    assert_eq!(report.skipped, [project, last]);
    assert!(report.outcomes[0].result.is_ok());
    assert!(report.outcomes[1].result.is_err());
    assert!(report.detail_text().contains("上一文件加载失败，未读取"));
}

#[test]
fn offline_runtime_keeps_full_data_through_processing_export_and_errors() {
    use vna_ui::runtime::{Request, Runtime};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("full.npz");
    let values: Vec<_> = (0..8192).map(|i| (i as f64 * 0.13).sin()).collect();
    let frame = vna_core::Frame { sample_rate: 1024.0, channel_names: vec!["ai0".into()],
        volts: vec![values.clone()], frame_index: 0, start_unix_ns: 0, metadata: Default::default() };
    vna_formats::write_npz(&path, &frame, None).unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |predicate: &dyn Fn(&vna_ui::runtime::Snapshot)->bool| {
        let started = Instant::now();
        loop {
            let snapshot = runtime.snapshot();
            if predicate(&snapshot) { return snapshot; }
            assert!(started.elapsed() < Duration::from_secs(10), "offline task timed out: {}", snapshot.status);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load { path });
    let snapshot = wait(&|s| s.analysis.is_some() && !s.busy);
    assert_eq!(snapshot.samples, 8192);
    assert_eq!(snapshot.frame.as_ref().unwrap().volts[0].len(), 4096);
    assert_eq!(snapshot.dataset.as_ref().unwrap().values[0], values);
    assert_eq!(snapshot.analysis.as_ref().unwrap().channels[0].time.len(), 8192);
    let options = vna_core::analysis::AnalysisOptions { sample_start: 512, sample_end: Some(4608),
        calibrations: vec![vna_core::analysis::Calibration { factor: 3.0, unit: "m/s^2".into() }],
        ..Default::default() };
    runtime.request(Request::Analyze { options: options.clone() });
    let processed = wait(&|s| !s.busy && s.analysis.as_ref().map_or(false, |v|v.options == options));
    assert_eq!(processed.analysis.as_ref().unwrap().channels[0].time[0], values[512] * 3.0);
    let exported = directory.path().join("export.npz");
    runtime.request(Request::Save { path: exported.clone(), vna_display: None, notes: None });
    wait(&|s| !s.busy && s.status.contains("完整原始数据"));
    assert_eq!(vna_formats::read_npz(&exported).unwrap().values[0], values);
    let mut invalid = options;
    invalid.reference_channel = 9;
    runtime.request(Request::Analyze { options: invalid });
    let failed = wait(&|s| !s.busy && s.error.is_some());
    assert_eq!(failed.dataset.as_ref().unwrap().values[0].len(), 8192);
    assert_eq!(failed.analysis.as_ref().unwrap().start_sample, 512);
}

#[test]
fn latest_derived_batch_exports_exactly_its_results_and_is_cleared_by_undo() {
    use vna_core::{traces::TraceKind, workspace::{BatchDerivation, Command, CurveData, PsdResult, WorkspaceCurve}};
    use vna_ui::runtime::{Request, Runtime, WorkspaceRequest};
    let directory = tempfile::tempdir().unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |predicate: &dyn Fn(&vna_ui::runtime::Snapshot) -> bool| {
        let start = Instant::now();
        loop {
            let state = runtime.snapshot();
            if predicate(&state) { return state; }
            assert!(start.elapsed() < Duration::from_secs(10), "{} {:?}", state.status, state.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    for (index, (name, trace, unit, data)) in [
        ("FRF", TraceKind::Frf, "N/N", CurveData::Complex {
            x: vec![1., 10.], y: vec![Some(num_complex::Complex64::from(2.)); 2],
        }),
        ("输入一", TraceKind::Psd, "N^2/Hz", CurveData::Real {
            x: vec![1., 10.], y: vec![Some(1.), Some(2.)],
        }),
        ("输入二", TraceKind::Psd, "N^2/Hz", CurveData::Real {
            x: vec![1., 10.], y: vec![Some(3.), Some(4.)],
        }),
    ].into_iter().enumerate() {
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add { curve: WorkspaceCurve {
            id: 0, name: name.into(), trace, unit: unit.into(), data,
            provenance: Default::default(), nonpositive_clipped: false,
        }})));
        wait(&|state| !state.busy && state.workspace.curves.len() == index + 1);
    }
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
        targets: vec![2, 3], transfer: 1, name_template: "{name}-{mode}".into(),
        output_unit: "N^2/Hz".into(), trace: TraceKind::Psd, result: PsdResult::Psd,
        options: Default::default(), coherence_id: None,
    }))));
    let derived = wait(&|state| !state.busy && state.last_derivation_ids.len() == 2);
    assert_eq!(derived.last_derivation_ids, [4, 5]);
    runtime.request(Request::Workspace(WorkspaceRequest::ExportCurves {
        ids: derived.last_derivation_ids, directory: directory.path().to_path_buf(),
    }));
    wait(&|state| !state.busy && state.status.starts_with("已导出 2 条曲线"));
    let exported = directory.path().join("VIanalysis-results");
    assert_eq!(std::fs::read_dir(&exported).unwrap().count(), 4);
    let curve = vna_formats::workspace::import_curve(&exported.join("002-输入二-PSD.csv")).unwrap();
    assert_eq!(curve.data.as_real().unwrap().y, [12., 16.]);
    let metrics = vna_core::workspace::verification::metrics(&curve);
    assert_eq!(metrics[0].kind, vna_core::workspace::verification::MetricKind::PsdRms);
    assert_eq!(metrics[0].unit, "N");
    assert!((metrics[0].value - 126_f64.sqrt()).abs() < 1e-12);
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    wait(&|state| !state.busy && state.workspace.curves.len() == 3 && state.last_derivation_ids.is_empty());
}

#[test]
fn processing_unit_confirmation_applies_to_each_batch_target_and_export() {
    use std::sync::mpsc;
    use vna_core::{
        curves::DerivationOptions, traces::TraceKind,
        workspace::{batch::BatchStep, BatchDerivation, CurveData, DerivationTarget, PsdResult, WorkspaceCurve},
    };
    use vna_ui::runtime::{Request, Runtime, WorkspaceRequest};

    let folder = tempfile::tempdir().unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let request = |request| {
        let before = runtime.snapshot().revision;
        runtime.request(request);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = runtime.snapshot();
            if !state.busy && state.revision > before {
                assert!(state.error.is_none(), "{:?}", state.error);
                return state;
            }
            assert!(Instant::now() < deadline, "{}", state.status);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let spectrum = |name: &str, unit: &str| WorkspaceCurve {
        id: 0, name: name.into(), trace: TraceKind::Psd, unit: unit.into(),
        data: CurveData::Real { x: vec![4., 8., 16.], y: vec![Some(1.); 3] },
        provenance: Default::default(), nonpositive_clipped: false,
    };
    request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
        WorkspaceCurve {
            trace: TraceKind::Frf,
            data: CurveData::Complex { x: vec![4., 16.], y: vec![Some(2.0.into()); 2] },
            ..spectrum("传递率", "1")
        },
        spectrum("未知单位", "1^2/Hz"),
        spectrum("力输入", "N^2/Hz"),
    ])));

    for allow in [false, true] {
        let batch = BatchDerivation {
            targets: vec![DerivationTarget::Curve(2), DerivationTarget::Curve(3)],
            transfer: 1, name_template: "{name}结果".into(), output_unit: "N^2/Hz".into(),
            trace: TraceKind::Psd, result: PsdResult::Psd,
            options: DerivationOptions { allow_dimensionless: allow, ..Default::default() },
            coherence_id: None,
        };
        let calculated = request(Request::Workspace(WorkspaceRequest::RunBatch(batch)));
        let report = calculated.derivation_report.as_ref().unwrap();
        assert!(report.finished);
        assert_eq!(report.rows[1].status, BatchStep::Complete);
        let status = &report.rows[0].status;
        if allow {
            assert!(matches!(status, BatchStep::Warning(message) if message.contains("按无量纲数据继续")));
        } else {
            assert!(matches!(status, BatchStep::Failed(message) if message.contains("请确认后勾选")));
        }
        assert_eq!(calculated.last_derivation_ids.len(), if allow { 2 } else { 1 });

        let (ready, receiver) = mpsc::channel();
        request(Request::PrepareDerivationExport {
            expected: calculated.workspace.clone(), mode: PsdResult::Psd,
            template: "{name}".into(), interpolation: Default::default(), ready,
        });
        let prepared = receiver.try_recv().unwrap();
        assert_eq!(prepared.names().len(), if allow { 2 } else { 1 });
        let calibrated_output = prepared.names().find(|name| name.starts_with("力输入结果")).unwrap();
        let directory = folder.path().join(if allow { "allowed" } else { "blocked" });
        std::fs::create_dir(&directory).unwrap();
        request(Request::ExportDerivation { directory: directory.clone(), prepared });
        let metadata: serde_json::Value = serde_json::from_slice(
            &std::fs::read(directory.join(format!("{calibrated_output}.json"))).unwrap(),
        ).unwrap();
        assert_eq!(metadata["recipe"]["allow_dimensionless"], allow);
        let issue = &metadata["validation"]["issues"][0];
        assert_eq!(issue["code"], if allow { "dimensionless_override" } else { "unit_confirmation_required" });
    }
}

#[test]
fn processing_batch_exports_the_chosen_mode_with_sidecars_and_rejects_stale_results() {
    use std::{fs, sync::{atomic::AtomicBool, mpsc, Arc}};
    use vna_core::{ground::RealCurve, traces::TraceKind,
        workspace::{BatchDerivation, Command, CurveData, PsdResult, WorkspaceCurve}};
    use vna_ui::runtime::{Request, Runtime, WorkspaceRequest};

    let folder = tempfile::tempdir().unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let request = |request| {
        let before = runtime.snapshot().revision;
        runtime.request(request);
        let start = Instant::now();
        loop {
            let state = runtime.snapshot();
            if !state.busy && state.revision > before {
                return state;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "{}", state.status);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let curve = |name: &str, trace, unit: &str, data| WorkspaceCurve {
        id: 0, name: name.into(), trace, unit: unit.into(), data,
        provenance: Default::default(), nonpositive_clipped: false,
    };
    let added = request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
        curve("传递率", TraceKind::Frf, "1", CurveData::Complex {
            x: vec![4., 64.], y: vec![Some(num_complex::Complex64::from(2.)); 2],
        }),
        curve("一号", TraceKind::Psd, "(m/s^2)^2/Hz",
            CurveData::real(RealCurve { x: (1..=64).map(f64::from).collect(), y: vec![1.; 64] })),
        curve("二号", TraceKind::Psd, "(m/s^2)^2/Hz",
            CurveData::real(RealCurve { x: (1..=64).map(f64::from).collect(), y: vec![2.; 64] })),
    ])));
    assert!(added.error.is_none(), "{:?}", added.error);
    let batch = BatchDerivation {
        targets: vec![2, 3], transfer: 1, name_template: "{name}结果".into(),
        output_unit: "(m/s^2)^2/Hz".into(), trace: TraceKind::Psd, result: PsdResult::Psd,
        options: vna_core::curves::DerivationOptions {
            frequency_min_hz: Some(8.), frequency_max_hz: Some(60.), ..Default::default()
        },
        coherence_id: None,
    };
    let calculated = request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(batch.clone()))));
    assert!(calculated.fresh_derivation().is_some());
    let saved = request(Request::Workspace(WorkspaceRequest::Save { path: folder.path().join("work.vnaworkspace") }));
    assert!(Arc::ptr_eq(&saved.workspace, &calculated.workspace));
    let plotted = request(Request::Workspace(WorkspaceRequest::Plot {
        ids: calculated.last_derivation_ids.clone(), slot: vna_ui::runtime::PlotSlot::Upper,
    }));
    assert!(Arc::ptr_eq(&plotted.workspace, &calculated.workspace));
    let prepare = |mode, template: &str| {
        let (ready, receiver) = mpsc::channel();
        let state = request(Request::PrepareDerivationExport {
            expected: calculated.workspace.clone(), mode, template: template.into(),
            interpolation: Default::default(), ready,
        });
        assert!(state.error.is_none(), "{:?}", state.error);
        receiver.try_recv().unwrap()
    };
    for (mode, key, export_name, trace) in [
        (PsdResult::Psd, "psd", "psd", TraceKind::Psd),
        (PsdResult::Cumulative, "cumulative", "cumpsd", TraceKind::Cumulative),
        (PsdResult::Foundation, "foundation", "地基振动", TraceKind::ThirdOctave),
        (PsdResult::ApproximateTime, "time", "近似时域", TraceKind::Time),
    ] {
        let directory = folder.path().join(key);
        fs::create_dir(&directory).unwrap();
        let existing = directory.join(format!("{export_name}.json"));
        fs::write(&existing, "保留").unwrap();
        let prepared = prepare(mode, "{mode}");
        assert_eq!(prepared.names().collect::<Vec<_>>(), [export_name, export_name]);
        let after = request(Request::ExportDerivation { directory: directory.clone(), prepared });
        assert_eq!(after.status, "已导出 2 条结果及 JSON 处理元数据");
        assert!(Arc::ptr_eq(&after.workspace, &calculated.workspace));
        assert_eq!(fs::read_to_string(existing).unwrap(), "保留");
        assert!(!directory.join(format!("{export_name}.csv")).exists());
        for (index, label) in [(2, "一号结果"), (3, "二号结果")] {
            let csv = directory.join(format!("{export_name}#{index}.csv"));
            let bytes = fs::read(&csv).unwrap();
            assert!(bytes.starts_with(b"\xef\xbb\xbf# python_vna_plot_export=1\n"));
            let text = String::from_utf8(bytes).unwrap();
            assert!(text.contains(&format!("# plot_kind={key}\n{label}_x,{label}_y\n")));
            let reimported = vna_formats::external_import::load(&csv, &Default::default(), &AtomicBool::new(false)).unwrap();
            assert_eq!(reimported.curves[0].trace, trace);
            if trace == TraceKind::Psd {
                assert_eq!(reimported.curves[0].data.as_real().unwrap().y, vec![4. * f64::from(index - 1); 53]);
            }
            let json: serde_json::Value = serde_json::from_slice(&fs::read(csv.with_extension("json")).unwrap()).unwrap();
            assert_eq!(json["format"], "vianalysis_processing_metadata_v1");
            assert_eq!(json["recipe"]["output_name_template"], "{mode}");
            assert_eq!(json["validation"]["valid_points"], 106);
            assert_eq!(json["validation"]["discarded_points"], 22);
            assert_eq!(json["exported_curves"], serde_json::json!([label]));
            assert_eq!(json["statistical_time"].is_object(), trace == TraceKind::Time);
        }
    }
    let prepared = prepare(PsdResult::Psd, "{name}_{mode}");
    let changed = request(Request::Workspace(WorkspaceRequest::Execute(Command::Rename { id: 2, name: "新目标".into() })));
    assert!(changed.fresh_derivation().is_none());
    let rejected = request(Request::ExportDerivation { directory: folder.path().to_path_buf(), prepared });
    assert!(rejected.error.as_deref().unwrap().contains("结果待更新"));
    assert!(!folder.path().join("一号结果_psd.csv").exists());
    let calculated = request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(batch.clone()))));
    assert!(calculated.fresh_derivation().is_some());
    let failed = request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
        targets: vec![999], ..batch
    }))));
    assert!(failed.error.is_some());
    assert!(failed.fresh_derivation().is_none());
    assert_eq!(failed.last_derivation_ids, calculated.last_derivation_ids);
}

#[test]
fn ordinary_workspace_result_switches_four_modes_after_project_reopen() {
    use vna_core::{
        ground::RealCurve, traces::TraceKind,
        workspace::{BatchDerivation, Command, CurveData, PsdResult, WorkspaceCurve},
    };
    use vna_ui::runtime::{Request, Runtime, Snapshot, WorkspaceRequest};

    let workspace = Runtime::start(vna_ui::Product::Analysis);
    let wait = |runtime: &Runtime, ready: &dyn Fn(&Snapshot) -> bool| {
        let start = Instant::now();
        loop {
            let state = runtime.snapshot();
            assert!(state.error.is_none(), "{:?}", state.error);
            if !state.busy && ready(&state) { return state; }
            assert!(start.elapsed() < Duration::from_secs(10), "{}", state.status);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let curve = |name: &str, trace, unit: &str, data| WorkspaceCurve {
        id: 0, name: name.into(), trace, unit: unit.into(), data,
        provenance: Default::default(), nonpositive_clipped: false,
    };
    workspace.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
        curve("参考传递率", TraceKind::Frf, "V/V", CurveData::Complex {
            x: vec![5., 256.], y: vec![Some(num_complex::Complex64::from(2.)); 2],
        }),
        curve("输入 PSD", TraceKind::Psd, "(m/s^2)^2/Hz", CurveData::real(RealCurve {
            x: (5..=256).map(f64::from).collect(), y: vec![1.; 252],
        })),
    ])));
    wait(&workspace, &|state| state.workspace.curves.len() == 2);
    workspace.request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
        targets: vec![2], transfer: 1, name_template: "响应".into(), output_unit: "(m/s^2)^2/Hz".into(),
        trace: TraceKind::Psd, result: PsdResult::Cumulative, options: Default::default(), coherence_id: None,
    }))));
    let calculated = wait(&workspace, &|state| state.last_derivation_ids.len() == 1);
    let id = calculated.last_derivation_ids[0];
    assert!(calculated.derivation_psd.contains_key(&id));
    assert_eq!(calculated.workspace.curves[2].trace, TraceKind::Cumulative);

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("换算四模式.vnaproject");
    workspace.request(Request::SaveProject { path: path.clone(), display: Default::default(), modal_draft: None });
    wait(&workspace, &|state| state.status == "分析工程已保存");
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load { path });
    let saved = wait(&reopened, &|state| state.status == "分析工程已恢复");
    assert_eq!(saved.last_derivation_ids, [id]);

    let mut reference_time = None;
    for mode in [PsdResult::Psd, PsdResult::ApproximateTime, PsdResult::Foundation,
                 PsdResult::Cumulative, PsdResult::ApproximateTime, PsdResult::Psd] {
        let options = vna_ui::workspace_display::Options { mode, show_sources: true, display: None };
        reopened.request(Request::PreviewWorkspaceResult {
            expected: saved.workspace.clone(), ids: vec![id], options,
        });
        let state = wait(&reopened, &|state| state.workspace_result_plot.as_ref()
            .is_some_and(|plot| plot.matches(&saved.workspace, &[id], options)));
        assert!(std::sync::Arc::ptr_eq(&saved.workspace, &state.workspace));
        assert_eq!(state.workspace.curves.len(), 3);
        assert_eq!(state.last_derivation_ids, [id]);
        let plot = state.workspace_result_plot.as_ref().unwrap();
        assert_eq!(plot.visible, [id]);
        assert!(plot.issue.is_none(), "{:?}", plot.issue);
        let curve = &plot.document.curves[0];
        assert_eq!(curve.trace, mode.trace());
        assert_eq!(plot.sources.len(), 1);
        let input = &plot.document.curves[1];
        assert_eq!(input.id, plot.sources[0]);
        assert_eq!(input.trace, mode.trace());
        assert!(input.name.starts_with("待换算: 输入 PSD"));
        let data = curve.data.as_real().unwrap();
        match mode {
            PsdResult::Psd => {
                assert_eq!(curve.unit, "(m/s^2)^2/Hz");
                assert_eq!(data.x, (5..=256).map(f64::from).collect::<Vec<_>>());
                assert!(data.y.iter().all(|v| (*v - 4.).abs() < 1e-12));
            }
            PsdResult::Cumulative => {
                assert_eq!(data.y[0], 0.);
                assert!((data.y.last().unwrap() - 3. * (4_f64 * 251.).sqrt()).abs() < 1e-10);
            }
            PsdResult::Foundation => {
                assert_eq!(curve.unit, "um/s");
                assert!(data.x.len() > 6 && data.y.iter().all(|v| *v > 0.));
            }
            PsdResult::ApproximateTime => {
                assert_eq!(curve.unit, "m/s^2");
                assert_eq!(data.x.len(), 514);
                assert!((data.x[1] - (1. / 514.)).abs() < 1e-15);
                assert!(curve.name.ends_with("PSD合成"));
                if let Some(previous) = &reference_time {
                    assert_eq!(previous, &data.y);
                } else {
                    reference_time = Some(data.y);
                }
            }
        }
    }

    let display = vna_ui::mimo_display::MimoDisplay {
        quantity: vna_core::ground::Quantity::Velocity,
        highpass: Some(10.),
    };
    for mode in [PsdResult::Psd, PsdResult::Cumulative, PsdResult::ApproximateTime] {
        let options = vna_ui::workspace_display::Options::with_display(mode, true, display);
        reopened.request(Request::PreviewWorkspaceResult {
            expected: saved.workspace.clone(), ids: vec![id], options,
        });
        let state = wait(&reopened, &|state| state.workspace_result_plot.as_ref()
            .is_some_and(|plot| plot.matches(&saved.workspace, &[id], options)));
        let plot = state.workspace_result_plot.as_ref().unwrap();
        let result = &plot.document.curves[0];
        let source = &plot.document.curves[1];
        let expected_unit = if mode == PsdResult::Psd { "(um/s)^2/Hz" } else { "um/s" };
        assert_eq!(result.unit, expected_unit);
        assert_eq!(source.unit, expected_unit);
        let result = result.data.as_real().unwrap();
        let source = source.data.as_real().unwrap();
        assert_eq!(source.x, result.x);
        if mode == PsdResult::ApproximateTime {
            let original = reference_time.as_ref().unwrap();
            let expected = vna_core::ground::convert_time(original, 514., display.quantity, display.highpass).unwrap();
            assert_eq!(result.x.len(), expected.len());
            for ((actual, input), expected) in result.y.iter().zip(&source.y).zip(expected) {
                assert!((actual - expected).abs() < 1e-8);
                assert!((actual - 2. * input).abs() < 1e-8);
            }
            assert!(std::sync::Arc::ptr_eq(&state.workspace, &saved.workspace));
            continue;
        }
        assert_eq!(result.x, (10..=256).map(f64::from).collect::<Vec<_>>());
        let velocity_power = |f: f64| (1e6 / (std::f64::consts::TAU * f)).powi(2);
        let relative_error = |actual: f64, expected: f64| (actual / expected - 1.).abs();
        if mode == PsdResult::Psd {
            assert!(relative_error(result.y[0], 4. * velocity_power(10.)) < 1e-12);
            assert!(relative_error(source.y[0], velocity_power(10.)) < 1e-12);
        } else {
            let variance: f64 = (10..256).map(|f| (velocity_power(f.into()) + velocity_power((f + 1).into())) / 2.).sum();
            assert_eq!(result.y[0], 0.);
            assert!(relative_error(*result.y.last().unwrap(), 6. * variance.sqrt()) < 1e-12);
            assert!(relative_error(*source.y.last().unwrap(), 3. * variance.sqrt()) < 1e-12);
        }
        assert!(std::sync::Arc::ptr_eq(&state.workspace, &saved.workspace));
        assert_eq!(state.workspace.curves[2].unit, "m/s^2");
    }

    let axis: Vec<_> = (0..32).map(|i| 0.125 + f64::from(i) / 64.).collect();
    let phase = |frequency: f64, t: f64| std::f64::consts::TAU * frequency * (t - 0.125);
    let amplitude: Vec<_> = axis.iter().map(|&t| 5. + phase(4., t).cos() + phase(16., t).cos()).collect();
    reopened.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
        curve("时程", TraceKind::Time, "m/s^2", CurveData::real(RealCurve { x: axis.clone(), y: amplitude })),
        curve("相位传递率", TraceKind::Frf, "1", CurveData::Complex {
            x: vec![1., 32.], y: vec![Some(num_complex::Complex64::new(0., 3.)); 2],
        }),
    ])));
    let ready = wait(&reopened, &|state| state.workspace.curves.len() == 5);
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
        targets: vec![ready.workspace.curves[3].id], transfer: ready.workspace.curves[4].id,
        name_template: "相位换算".into(), output_unit: "(m/s^2)^2/Hz".into(),
        trace: TraceKind::Psd, result: PsdResult::ApproximateTime,
        options: vna_core::curves::DerivationOptions { input_factor: 2., ..Default::default() }, coherence_id: None,
    }))));
    let calculated = wait(&reopened, &|state| state.last_derivation_ids.first().is_some_and(|&found| found != id));
    let time_id = calculated.last_derivation_ids[0];
    let mode = PsdResult::ApproximateTime;
    let display = vna_ui::mimo_display::MimoDisplay { highpass: Some(16.), ..display };
    let options = vna_ui::workspace_display::Options::with_display(mode, true, display);
    reopened.request(Request::PreviewWorkspaceResult {
        expected: calculated.workspace.clone(), ids: vec![time_id], options,
    });
    let velocity = wait(&reopened, &|state| state.workspace_result_plot.as_ref()
        .is_some_and(|plot| plot.matches(&calculated.workspace, &[time_id], options)));
    let preview = velocity.workspace_result_plot.as_ref().unwrap();
    assert!(preview.issue.is_none(), "{:?}", preview.issue);
    assert_eq!(preview.document.curves.len(), 2);
    assert!(preview.document.curves.iter().all(|curve| curve.unit == "um/s" && !curve.name.contains("PSD合成")));
    let converted = preview.document.curves[0].data.as_real().unwrap();
    let source = preview.document.curves[1].data.as_real().unwrap();
    assert_eq!(converted.x, axis);
    assert_eq!(source.x, axis);
    let velocity_scale = 1e6 / (std::f64::consts::TAU * 16.);
    for (i, &t) in axis.iter().enumerate() {
        let omega_t = phase(16., t);
        assert!((converted.y[i] - 6. * velocity_scale * omega_t.cos()).abs() < 1e-8);
        assert!((source.y[i] - 2. * velocity_scale * omega_t.sin()).abs() < 1e-8);
    }

    let force = vna_ui::mimo_display::MimoDisplay { quantity: vna_core::ground::Quantity::Force, ..display };
    let options = vna_ui::workspace_display::Options::with_display(mode, true, force);
    reopened.request(Request::PreviewWorkspaceResult {
        expected: calculated.workspace.clone(), ids: vec![time_id], options,
    });
    let force_preview = wait(&reopened, &|state| state.workspace_result_plot.as_ref()
        .is_some_and(|plot| plot.matches(&calculated.workspace, &[time_id], options)));
    let plot = force_preview.workspace_result_plot.as_ref().unwrap();
    assert_eq!(plot.visible, [time_id]);
    assert!(plot.sources.is_empty());
    assert_eq!(plot.document.curves[0].unit, "m/s^2");

    reopened.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
        curve("超过采样带的传递率", TraceKind::Frf, "1", CurveData::Complex {
            x: vec![35., 40.],
            y: vec![Some(num_complex::Complex64::new(0., 3.)); 2],
        }),
    ])));
    let ready = wait(&reopened, &|state| state.workspace.curves.len() == 7);
    reopened.request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
        targets: vec![ready.workspace.curves[3].id], transfer: ready.workspace.curves[6].id,
        name_template: "无有效频点的实测换算".into(), output_unit: "(m/s^2)^2/Hz".into(),
        trace: TraceKind::Psd, result: PsdResult::ApproximateTime,
        options: Default::default(), coherence_id: None,
    }))));
    let calculated = wait(&reopened, &|state| state.last_derivation_ids.first()
        .is_some_and(|&found| found != time_id));
    let zero_id = calculated.last_derivation_ids[0];
    let options = vna_ui::workspace_display::Options::with_display(mode, true, display);
    reopened.request(Request::PreviewWorkspaceResult {
        expected: calculated.workspace.clone(), ids: vec![zero_id], options,
    });
    let plotted = wait(&reopened, &|state| state.workspace_result_plot.as_ref()
        .is_some_and(|plot| plot.matches(&calculated.workspace, &[zero_id], options)));
    let preview = plotted.workspace_result_plot.as_ref().unwrap();
    assert!(preview.issue.is_none(), "{:?}", preview.issue);
    assert_eq!(preview.visible, [zero_id]);
    assert_eq!(preview.sources.len(), 1);
    let zero = preview.document.curves[0].data.as_real().unwrap();
    assert_eq!(zero.x, axis);
    assert_eq!(zero.y, vec![0.; 32]);
    assert!(!preview.document.curves[0].name.contains("PSD合成"));
}

#[test]
fn ordinary_workspace_sources_follow_saved_bands_and_input_factors() {
    use vna_core::{
        curves::{DerivationOptions, Direction}, ground::{Quantity, RealCurve}, traces::TraceKind,
        workspace::{BatchDerivation, Command, CurveData, PsdResult, WorkspaceCurve},
    };
    use vna_ui::{mimo_display::MimoDisplay, runtime::{Request, Runtime, Snapshot, WorkspaceRequest}, workspace_display::Options};

    let wait = |runtime: &Runtime, ready: &dyn Fn(&Snapshot) -> bool| {
        let start = Instant::now();
        loop {
            let state = runtime.snapshot();
            assert!(state.error.is_none(), "{:?}", state.error);
            if !state.busy && ready(&state) { return state; }
            assert!(start.elapsed() < Duration::from_secs(10), "{}", state.status);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let curve = |name: &str, trace, unit: &str, data| WorkspaceCurve {
        id: 0, name: name.into(), trace, unit: unit.into(), data,
        provenance: Default::default(), nonpositive_clipped: false,
    };
    runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
        curve("传递率", TraceKind::Frf, "1", CurveData::Complex {
            x: vec![10., 25.], y: vec![Some(num_complex::Complex64::from(2.)); 2],
        }),
        curve("输入", TraceKind::Psd, "(m/s^2)^2/Hz", CurveData::real(RealCurve {
            x: vec![4., 8., 12., 16., 20., 24., 28.], y: vec![1., 2., 4., 8., 16., 32., 64.],
        })),
    ])));
    wait(&runtime, &|state| state.workspace.curves.len() == 2);
    let mut ids = Vec::new();
    for (low, high, gain, direction) in [
        (8., 20., 2.5, Direction::BaseToTop),
        (16., 28., 2.5, Direction::BaseToTop),
        (8., 20., 2.5, Direction::BaseToTop),
        (8., 20., -2., Direction::BaseToTop),
        (8., 20., 2.5, Direction::TopToBase),
    ] {
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::DeriveBatch(BatchDerivation {
            targets: vec![2], transfer: 1, name_template: "响应".into(), output_unit: "(m/s^2)^2/Hz".into(),
            trace: TraceKind::Psd, result: PsdResult::Psd,
            options: DerivationOptions {
                frequency_min_hz: Some(low), frequency_max_hz: Some(high), input_factor: gain, direction,
                ..Default::default()
            }, coherence_id: None,
        }))));
        let state = wait(&runtime, &|state| state.workspace.curves.len() == ids.len() + 3);
        ids.push(state.last_derivation_ids[0]);
    }

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("源谱范围.vnaproject");
    runtime.request(Request::SaveProject { path: path.clone(), display: Default::default(), modal_draft: None });
    wait(&runtime, &|state| state.status == "分析工程已保存");
    let reopened = Runtime::start(vna_ui::Product::Analysis);
    reopened.request(Request::Load { path });
    let saved = wait(&reopened, &|state| state.status == "分析工程已恢复");
    let preview = |mode, quantity| {
        let options = Options::with_display(mode, true, MimoDisplay { quantity, highpass: None });
        reopened.request(Request::PreviewWorkspaceResult {
            expected: saved.workspace.clone(), ids: ids.clone(), options,
        });
        let state = wait(&reopened, &|state| state.workspace_result_plot.as_ref()
            .is_some_and(|plot| plot.matches(&saved.workspace, &ids, options)));
        assert!(std::sync::Arc::ptr_eq(&saved.workspace, &state.workspace));
        state.workspace_result_plot.unwrap()
    };
    let spectrum = preview(PsdResult::Psd, Quantity::Original);
    assert!(spectrum.issue.is_none(), "{:?}", spectrum.issue);
    assert_eq!(spectrum.visible, ids);
    assert_eq!(spectrum.sources.len(), 3);
    assert_eq!(spectrum.document.curves[0].data.axis()[0], 12.);
    for (index, name, x, y) in [
        (0, "待换算: 输入 (x2.5)", [8., 12., 16., 20.], [12.5, 25., 50., 100.]),
        (1, "待换算: 输入 (x2.5)#2", [16., 20., 24., 28.], [50., 100., 200., 400.]),
        (2, "待换算: 输入 (x-2)", [8., 12., 16., 20.], [8., 16., 32., 64.]),
    ] {
        let source = &spectrum.document.curves[spectrum.visible.len() + index];
        assert_eq!(source.name, name);
        assert_eq!(source.id, spectrum.sources[index]);
        let actual = source.data.as_real().unwrap();
        assert_eq!(actual.x, x);
        assert_eq!(actual.y, y);
    }
    let time = preview(PsdResult::ApproximateTime, Quantity::Original);
    assert_eq!(time.sources.len(), 3);
    let sources = &time.document.curves[ids.len()..];
    assert_eq!(sources[0].name, "待换算: 输入 (x2.5) | PSD合成");
    assert_eq!(sources[1].name, "待换算: 输入 (x2.5)#2 | PSD合成");
    for (curve, fs) in sources.iter().zip([48., 64.]) {
        assert_eq!(curve.data.axis()[1], 1. / fs);
    }
    let force = preview(PsdResult::Psd, Quantity::Force);
    assert_eq!(force.visible, ids);
    assert!(force.sources.is_empty());
    let foundation = preview(PsdResult::Foundation, Quantity::Force);
    assert!(foundation.issue.is_none(), "{:?}", foundation.issue);
    assert_eq!(foundation.sources.len(), 1);
    let overlay = foundation.document.curves.last().unwrap();
    assert_eq!(overlay.name, "待换算: 输入 (x2.5)");
    assert_eq!(overlay.trace, TraceKind::ThirdOctave);
}

#[test]
fn workspace_and_coupling_runtime_publish_save_reload_and_retain_results_on_failure() {
    use vna_ui::runtime::{MimoRequest,MimoTarget,PlotSlot,Request,Runtime,WorkspaceRequest};
    use vna_core::{coupling::{Direction, Evaluation, MatrixGroup},mimo::EstimateOptions,traces::TraceKind};
    let directory=tempfile::tempdir().unwrap();
    let mut seed=33u32;
    let mut noise=||{seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);seed as f64/u32::MAX as f64-0.5};
    let a:Vec<_>=(0..4096).map(|_|noise()).collect();
    let b:Vec<_>=(0..4096).map(|_|noise()).collect();
    let c:Vec<_>=(0..4096).map(|_|noise()).collect();
    let d=a.iter().zip(&b).map(|(a,b)|2.*a+0.1*b).collect();
    let e=b.iter().zip(&c).map(|(b,c)|3.*b-0.2*c).collect();
    let f=c.iter().zip(&a).map(|(c,a)|4.*c+0.3*a).collect();
    let source=directory.path().join("six.npz");
    vna_formats::write_npz(&source,&vna_core::Frame{sample_rate:1024.,channel_names:vec![
        "X".into(),"Y".into(),"Z".into(),"TX".into(),"TY".into(),"TZ".into()],volts:vec![a,b,c,d,e,f],
        frame_index:0,start_unix_ns:0,metadata:Default::default()},None).unwrap();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    let wait=|predicate:&dyn Fn(&vna_ui::runtime::Snapshot)->bool|{
        let started=Instant::now();
        loop{
            let snapshot=runtime.snapshot();
            if predicate(&snapshot){return snapshot;}
            assert!(started.elapsed()<Duration::from_secs(10),"runtime timed out: {} {:?}",snapshot.status,snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load{path:source});
    wait(&|s|s.analysis.is_some()&&!s.busy);
    runtime.request(Request::Workspace(WorkspaceRequest::AddAnalysis{channel:5,trace:TraceKind::Psd}));
    let snapshot=wait(&|s|s.workspace.curves.len()==1&&!s.busy);
    let id=snapshot.workspace.curves[0].id;
    runtime.request(Request::Workspace(WorkspaceRequest::Plot{ids:vec![id],slot:PlotSlot::Lower}));
    wait(&|s|s.workspace_lower==vec![id]&&!s.busy);
    runtime.request(Request::Mimo(MimoRequest::Estimate{inputs:vec![0,1,2],outputs:vec![3,4,5],
        options:EstimateOptions{block_size:128,overlap_percent:50.,regularization_floor:0.}}));
    let snapshot=wait(&|s|s.mimo_model.is_some()&&!s.busy);
    assert!(snapshot.error.is_none(),"{:?}",snapshot.error);
    assert_eq!(snapshot.workspace.curves.len(),10);
    assert_eq!(snapshot.mimo_model.as_ref().unwrap().transfer().unwrap().dimensions().unwrap(),(3,3));
    runtime.request(Request::Mimo(MimoRequest::Evaluate{
        target:MimoTarget::Channels(vec![0,1,2]),direction:Direction::Forward,floor:0.}));
    let snapshot=wait(&|s|s.workspace.curves.len()==13&&!s.busy);
    let model=snapshot.mimo_model.as_ref().unwrap();
    let estimated = model.estimate.as_ref().unwrap();
    for (result,expected) in snapshot.mimo_result.as_ref().unwrap().spectrum.values.iter().zip(&estimated.output_psd.values) {
        for (row_a,row_b) in result.iter().zip(expected) {
            for (a,b) in row_a.iter().zip(row_b){assert!((*a-*b).norm()<1e-10);}
        }
    }
    let saved_model=directory.path().join("model.json");
    runtime.request(Request::Mimo(MimoRequest::Save{path:saved_model.clone()}));
    wait(&|s|s.status=="耦合模型已保存"&&!s.busy);
    assert!(saved_model.is_file());
    let saved_result=directory.path().join("matrix.json");
    runtime.request(Request::Mimo(MimoRequest::SaveResult{path:saved_result.clone()}));
    wait(&|s|s.status=="完整复数 PSD 矩阵已导出"&&!s.busy);
    let matrix:vna_core::mimo::MatrixSpectrum=serde_json::from_slice(&std::fs::read(saved_result).unwrap()).unwrap();
    assert_eq!(matrix.dimensions().unwrap(),(3,3));
    runtime.request(Request::Mimo(MimoRequest::Open{path:saved_model}));
    wait(&|s|s.status=="耦合模型已打开"&&!s.busy);

    use vna_core::workspace::{Command, CurveData, Provenance, WorkspaceCurve};
    let mut parents = Vec::new();
    for axis in 0..3 {
        let count = runtime.snapshot().workspace.curves.len();
        let frequencies = if axis == 1 { vec![10., 450.] } else { vec![11., 451.] };
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add {
            curve: WorkspaceCurve {
                id: 0, name: format!("Input PSD {axis}"), trace: TraceKind::Psd, unit: "V²/Hz".into(),
                data: CurveData::Real { x: frequencies, y: vec![Some(2.), Some(2.)] },
                provenance: Provenance::default(), nonpositive_clipped: false,
            },
        })));
        let ready = wait(&|s| !s.busy && s.workspace.curves.len() == count + 1);
        parents.push(ready.workspace.curves.last().unwrap().id);
    }
    let count = runtime.snapshot().workspace.curves.len();
    runtime.request(Request::Mimo(MimoRequest::Evaluate{
        target:MimoTarget::workspace_psd(parents.clone()),direction:Direction::Forward,floor:0.}));
    let modeled = wait(&|s| !s.busy && s.workspace.curves.len() == count + 3);
    let matrix = modeled.mimo_result.as_ref().unwrap();
    assert_eq!(matrix.spectrum.frequencies[0], 11.);
    assert_eq!(matrix.spectrum.frequencies.last(), Some(&450.));
    assert!((matrix.spectrum.values[0][0][0].re - 8.02).abs() < 1e-10);
    for curve in &modeled.workspace.curves[count..] {
        assert_eq!(curve.provenance.parent_ids, parents);
    }
    runtime.request(Request::Mimo(MimoRequest::Evaluate{
        target:MimoTarget::workspace_psd(parents),direction:Direction::Inverse,floor:0.}));
    let rejected = wait(&|s| s.error.is_some() && !s.busy);
    assert!(rejected.error.as_ref().unwrap().contains("互谱"));
    assert!(std::sync::Arc::ptr_eq(matrix, rejected.mimo_result.as_ref().unwrap()));
    assert_eq!(rejected.workspace.curves.len(), modeled.workspace.curves.len());

    let before=runtime.snapshot();
    runtime.request(Request::Mimo(MimoRequest::Estimate{inputs:vec![0,0],outputs:vec![5],options:Default::default()}));
    let failed=wait(&|s|s.error.as_ref().map_or(false, |error| error.contains("不同通道"))&&!s.busy);
    assert!(std::sync::Arc::ptr_eq(before.mimo_model.as_ref().unwrap(),failed.mimo_model.as_ref().unwrap()));
    assert_eq!(before.workspace.curves.len(),failed.workspace.curves.len());
    assert_eq!(failed.workspace_lower,vec![id]);

    let ids = failed.workspace.curves.iter().filter(|curve| curve.trace == TraceKind::Frf)
        .take(9).map(|curve| curve.id).collect();
    runtime.request(Request::Mimo(MimoRequest::Assemble {
        title: "Assembled matrix".into(), input_units: vec!["V".into(); 3], output_units: vec!["V".into(); 3],
        ids, path: vna_core::curves::Direction::BaseToTop,
        options: EstimateOptions { block_size: 128, overlap_percent: 50., regularization_floor: 0. },
    }));
    let assembled = wait(&|s| !s.busy && s.mimo_model.as_ref().is_some_and(|model| model.version == 2));
    assert!(assembled.error.is_none());
    assert!(assembled.mimo_result.is_none());
    assert_eq!(assembled.workspace.curves.len(), failed.workspace.curves.len());
    let path = directory.path().join("assembled.json");
    runtime.request(Request::Mimo(MimoRequest::Save{path:path.clone()}));
    wait(&|s| s.status=="耦合模型已保存"&&!s.busy);
    runtime.request(Request::Mimo(MimoRequest::Open{path}));
    let restored = wait(&|s| s.status=="耦合模型已打开"&&!s.busy);
    let restored_model = restored.mimo_model.as_ref().unwrap();
    assert!(restored_model.estimate.is_none());
    assert_eq!(restored_model.transfer_sources.len(), 9);
    assert_eq!(restored_model.transfer().unwrap().values, estimated.transfer.values);
    let before_inverse = restored.workspace.curves.len();
    runtime.request(Request::Mimo(MimoRequest::Evaluate{
        target:MimoTarget::Channels(vec![3,4,5]),direction:Direction::Inverse,floor:0.}));
    let inverse = wait(&|s| !s.busy && s.mimo_result.is_some());
    let evaluation = inverse.mimo_result.as_ref().unwrap();
    let verification = evaluation.verification.as_ref().unwrap();
    for (result, expected) in evaluation.spectrum.values.iter().zip(&estimated.input_psd.values) {
        for (a, b) in result.iter().flatten().zip(expected.iter().flatten()) {
            assert!((*a - *b).norm() < 1e-10);
        }
    }
    for (predicted, target) in verification.reconstructed.values.iter().zip(&verification.target.values) {
        for (a, b) in predicted.iter().flatten().zip(target.iter().flatten()) {
            assert!((*a - *b).norm() < 1e-10);
        }
    }
    assert_eq!(inverse.workspace.curves.len() - before_inverse, 18);
    for group in ["inferred_input", "target_response", "reconstructed_response"] {
        let curves: Vec<_> = inverse.workspace.curves[before_inverse..].iter()
            .filter(|curve| curve.provenance.metadata["mimo_group"] == group).collect();
        assert_eq!(curves.iter().filter(|curve| curve.trace == TraceKind::Psd).count(), 3);
        assert_eq!(curves.iter().filter(|curve| curve.trace == TraceKind::Cumulative).count(), 3);
    }
    let curve = inverse.workspace.curves[before_inverse..].iter().find(|curve| {
        curve.trace == TraceKind::Psd && curve.provenance.metadata["mimo_group"] == "reconstructed_response"
    }).unwrap();
    let csv = directory.path().join("reconstruction.csv");
    runtime.request(Request::Workspace(WorkspaceRequest::ExportCurve { id: curve.id, path: csv.clone() }));
    wait(&|s| !s.busy && csv.exists());
    let csv_curve = vna_formats::workspace::import_curve(&csv).unwrap();
    assert_eq!(csv_curve.data.as_real().unwrap().y, curve.data.as_real().unwrap().y);

    let project = directory.path().join("inverse.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    wait(&|s| !s.busy && s.status == "分析工程已保存");
    runtime.request(Request::Load { path: project });
    let reopened = wait(&|s| !s.busy && s.status == "分析工程已恢复");
    assert_eq!(reopened.workspace.curves.len(), inverse.workspace.curves.len());
    let reconstructed = &reopened.mimo_result.as_ref().unwrap().verification.as_ref().unwrap().reconstructed;
    assert_eq!(reconstructed.values, verification.reconstructed.values);
    let result_path = directory.path().join("inverse.json");
    runtime.request(Request::Mimo(MimoRequest::SaveResult { path: result_path.clone() }));
    wait(&|s| !s.busy && s.status == "完整复数 PSD 矩阵已导出");
    let exported: Evaluation = serde_json::from_slice(&std::fs::read(result_path).unwrap()).unwrap();
    assert_eq!(exported.verification.unwrap().reconstructed.values, verification.reconstructed.values);

    let count = inverse.workspace.curves.len();
    runtime.request(Request::Mimo(MimoRequest::Synthesize {
        group: MatrixGroup::Reconstructed, sample_rate: 2048., count: 4096, seed: 5,
    }));
    let synthetic = wait(&|s| !s.busy && s.workspace.curves.len() == count + 3);
    for curve in &synthetic.workspace.curves[count..] {
        assert_eq!((curve.trace, curve.unit.as_str()), (TraceKind::Time, "V"));
        assert_eq!(curve.data.axis().len(), 4096);
        assert_eq!(curve.data.axis()[1], 1. / 2048.);
        assert!(curve.name.contains("重建响应"));
        assert_eq!(curve.provenance.metadata.get("synthetic"), Some(&serde_json::Value::Bool(true)));
    }
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    wait(&|s| !s.busy && s.workspace.curves.len() == count);
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    wait(&|s| !s.busy && s.workspace.curves.len() == before_inverse);
}

#[test]
fn reversed_three_axis_mimo_combines_vc_and_measured_psd_and_reopens_results() {
    use num_complex::Complex64;
    use vna_core::{coupling::{Direction, MatrixGroup}, ground::Quantity, traces::TraceKind, units, vc::Level,
        workspace::{Command, CurveData, WorkspaceCurve}};
    use vna_ui::mimo_display::{MimoDisplay, PlotOptions, ResultMode, ResultScope};
    use vna_ui::runtime::{MimoPsdSource, MimoRequest, MimoTarget, Request, Runtime, Snapshot, WorkspaceRequest};

    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |after, ready: &dyn Fn(&Snapshot) -> bool| {
        let started = Instant::now();
        loop {
            let view = runtime.snapshot();
            if view.revision > after && !view.busy && ready(&view) { return view; }
            assert!(started.elapsed() < Duration::from_secs(10), "{} {:?}", view.status, view.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let mut revision = 0;
    let mut add = |curve| {
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add { curve })));
        let view = wait(revision, &|view| view.error.is_none());
        revision = view.revision;
        view.workspace.curves.last().unwrap().id
    };
    let frequencies = vec![10., 16., 32., 64.];
    let axis_units = ["m/s^2", "mm/s", "m/s^2"];
    let mut ids = Vec::new();
    for (row, output) in axis_units.iter().enumerate() {
        for (column, input) in axis_units.iter().enumerate() {
            let gain = if row == column { Complex64::new(0., 2.) } else { Complex64::default() };
            ids.push(add(WorkspaceCurve {
                id: 0, name: format!("基底 {row} ← 顶部 {column}"), trace: TraceKind::Frf,
                unit: format!("{output}/{input}"),
                data: CurveData::Complex { x: frequencies.clone(), y: vec![Some(gain); frequencies.len()] },
                provenance: Default::default(), nonpositive_clipped: false,
            }));
        }
    }
    let measured = add(WorkspaceCurve {
        id: 0, name: "基底实测 Z".into(), trace: TraceKind::Psd, unit: units::density(axis_units[2]),
        data: CurveData::Real { x: vec![16., 32.], y: vec![Some(8.), Some(8.)] },
        provenance: Default::default(), nonpositive_clipped: false,
    });
    runtime.request(Request::Mimo(MimoRequest::Assemble {
        title: "顶部到底部".into(), ids, input_units: axis_units.map(String::from).to_vec(),
        output_units: axis_units.map(String::from).to_vec(),
        path: vna_core::curves::Direction::TopToBase, options: Default::default(),
    }));
    let model = wait(revision, &|view| view.mimo_model.is_some());
    let (input, output) = (&model.mimo_model.as_ref().unwrap().input_names, &model.mimo_model.as_ref().unwrap().output_names);
    assert_eq!(input, &["顶部 X", "顶部 Y", "顶部 Z"]);
    assert_eq!(output, &["基底 X", "基底 Y", "基底 Z"]);
    runtime.request(Request::Mimo(MimoRequest::Evaluate {
        target: MimoTarget::Psd(vec![MimoPsdSource::Vc(Level::C), MimoPsdSource::Vc(Level::C), MimoPsdSource::Workspace(measured)]),
        direction: Direction::InverseIndependent, floor: 0.,
    }));
    let evaluated = wait(model.revision, &|view| view.mimo_result.is_some());
    let result = evaluated.mimo_result.as_ref().unwrap();
    assert_eq!(result.psd_sources, ["VC C", "VC C", "基底实测 Z"]);
    assert_eq!(result.spectrum.frequencies.first(), Some(&16.));
    assert_eq!(result.spectrum.frequencies.last(), Some(&32.));
    let verified = result.verification.as_ref().unwrap();
    let index = result.spectrum.frequencies.iter().position(|&frequency| frequency == 16.).unwrap();
    let reference = Level::C.acceleration_on_grid(&frequencies).unwrap();
    let acceleration = reference.y[reference.x.iter().position(|&frequency| frequency == 16.).unwrap()];
    let velocity_mm = acceleration * (1000. / (2. * std::f64::consts::PI * 16.)).powi(2);
    for (axis, expected) in [acceleration, velocity_mm, 8.].into_iter().enumerate() {
        assert!((verified.target.values[index][axis][axis].re - expected).abs() < 1e-10);
        assert!((verified.reconstructed.values[index][axis][axis].re - expected).abs() < 1e-10);
        assert!((result.spectrum.values[index][axis][axis].re - expected / 4.).abs() < 1e-10);
    }
    let preview_time = |view: &Snapshot, scope| {
        let options = PlotOptions {
            mode: ResultMode::Time,
            scope,
            display: MimoDisplay { quantity: Quantity::Original, highpass: None },
        };
        runtime.request(Request::PreviewMimo { expected: view.mimo_result.clone().unwrap(), options });
        wait(view.revision, &|view| view.mimo_plot.as_ref().is_some_and(|plot| plot.options == options))
    };
    let full_time = preview_time(&evaluated, ResultScope::All);
    let full_curves = &full_time.mimo_plot.as_ref().unwrap().curves;
    assert_eq!(full_curves.len(), 6);
    assert_eq!(full_curves[0].time_psd().unwrap().vc_level, None);
    assert_eq!(full_curves[3].time_psd().unwrap().vc_level, Some(Level::C));
    assert_eq!(full_curves[5].time_psd().unwrap().vc_level, None);
    let focused = preview_time(&full_time, ResultScope::Axis(MatrixGroup::Reconstructed, 0));
    let focused_curves = &focused.mimo_plot.as_ref().unwrap().curves;
    assert_eq!(focused_curves.len(), 2);
    assert_eq!(focused_curves[1].data, full_curves[3].data);
    let vibration = root.path().join("G地面振动.txt");
    std::fs::write(&vibration, concat!(
        "Data written for 1 signals in a group signal\n",
        "Channel Names\tI2\n\tG2, 2\nFrequency\t Mag\nUnits:\nHz\tg\n",
        "16\t0.1\n17\t0.2\n18\t0.4\n19\t0.8\n",
    )).unwrap();
    runtime.request(Request::Load { path: vibration.clone() });
    let loaded = wait(focused.revision, &|view| !vna_ui::foundation::sources(view, true).is_empty());
    let source = vna_ui::foundation::sources(&loaded, true).remove(0);
    runtime.request(Request::Foundation(vna_ui::foundation::Selection {
        vibration_source: Some(source.key), stiffness_source: None, reference_channel: 0,
        vibration_channels: vec![*source.channels.keys().next().unwrap()], response_channels: vec![],
    }));
    let foundation = wait(loaded.revision, &|view| view.foundation_report.is_some());
    let log = root.path().join("传感器.dat");
    std::fs::write(&log, concat!(
        "Time SN_PS_H1(um)\n",
        "2026-11-18 09:00:00.100 10\n2026-11-18 09:00:00.200 20\n2026-11-18 09:00:00.300 30\n",
    )).unwrap();
    runtime.request(Request::Load { path: log.clone() });
    let log_loaded = wait(foundation.revision, &|view| !view.workspace.log_sources.is_empty());
    let (key, definition) = log_loaded.workspace.log_sources.iter().next().unwrap();
    runtime.request(Request::PlotLog {
        source: key.clone(), slot: vna_ui::runtime::PlotSlot::Lower,
        options: vna_core::logs::Options { channels: definition.groups[0].indices.clone(),
            start: 3, end: Some(2), demean: true, ..Default::default() },
    });
    let plotted = wait(log_loaded.revision, &|view| view.log_lower.is_some());
    let project = root.path().join("三轴工程.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    let saved = wait(plotted.revision, &|view| view.status == "分析工程已保存");
    for source in [vibration, log] {
        std::fs::remove_file(source).unwrap();
    }
    runtime.request(Request::Load { path: project.clone() });
    let reopened = wait(saved.revision, &|view| view.status == "分析工程已恢复");
    assert_eq!(reopened.mimo_model.as_ref().unwrap().input_names, *input);
    assert_eq!(serde_json::to_value(reopened.mimo_result.as_ref().unwrap()).unwrap(), serde_json::to_value(result).unwrap());
    assert_eq!(serde_json::to_value(reopened.foundation_report.as_ref().unwrap()).unwrap(),
        serde_json::to_value(foundation.foundation_report.as_ref().unwrap()).unwrap());
    assert!(!reopened.foundation_report.as_ref().unwrap().vibration.is_empty());
    let log_plot = reopened.log_lower.as_ref().unwrap();
    let axis = log_plot.curves[0].data.axis();
    let timestamp = vna_core::logs::cursor_timestamp(&reopened.workspace.log_sources[&log_plot.source],
        &log_plot.options, axis, axis[0]);
    assert_eq!(timestamp, Some("2026-11-18 09:00:00.200"));
    assert_eq!(log_plot.curves[0].data.as_real().unwrap().y, [-5., 5.]);
    let reopened_time = preview_time(&reopened, ResultScope::All);
    assert_eq!(reopened_time.mimo_plot.as_ref().unwrap().curves[3].data, full_curves[3].data);
    let export = root.path().join("矩阵.json");
    runtime.request(Request::Mimo(MimoRequest::SaveResult { path: export.clone() }));
    wait(reopened_time.revision, &|view| view.status == "完整复数 PSD 矩阵已导出");
    let exported: serde_json::Value = serde_json::from_slice(&std::fs::read(export).unwrap()).unwrap();
    assert_eq!(exported["psd_sources"], serde_json::json!(["VC C", "VC C", "基底实测 Z"]));

    let report = root.path().join("egui-project.json");
    let mut process = Process(std::process::Command::new(env!("CARGO_BIN_EXE_VIanalysis"))
        .arg("--open").arg(&project).args(["--size", "960x600", "--smoke-ms", "2200", "--report"])
        .arg(&report).arg("--no-dialog").spawn().unwrap());
    wait_for_exit(&mut process);
    let view: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(view["frontend"], "egui");
    assert!(view["error"].is_null(), "{view}");
    assert_eq!(view["status"], "分析工程已恢复");
    assert_eq!(view["main_layout_fits"], true);
    assert_eq!(view["mimo_result_sources"], exported["psd_sources"]);
    assert_eq!(view["foundation_curve_counts"], serde_json::json!([1, 0, 0]));
    assert_eq!(view["bottom_trace"], "time");
    assert_eq!(view["plots"][1]["series_points"], serde_json::json!([2]));
}

#[test]
fn magnitude_only_mimo_preserves_power_constraints_after_save_and_reopen() {
    use num_complex::Complex64;
    use vna_core::{coupling::{Direction, MatrixGroup}, traces::TraceKind,
        workspace::{Command, CurveData, Provenance, WorkspaceCurve}};
    use vna_ui::runtime::{MimoRequest, MimoTarget, Request, Runtime, Snapshot, WorkspaceRequest};

    let folder = tempfile::tempdir().unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |predicate: &dyn Fn(&Snapshot) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = runtime.snapshot();
            if !state.busy && predicate(&state) { return state; }
            assert!(Instant::now() < deadline, "runtime timed out: {} {:?}", state.status, state.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let add = |curve| {
        let count = runtime.snapshot().workspace.curves.len();
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add { curve })));
        wait(&|s| s.workspace.curves.len() == count + 1).workspace.curves.last().unwrap().id
    };
    let gains = [Complex64::from(2.), Complex64::new(0., 0.5), Complex64::from(0.3),
        Complex64::from(0.1), Complex64::from(3.), Complex64::from(0.),
        Complex64::from(0.2), Complex64::from(0.3), Complex64::from(4.)];
    let mut transfer_ids = Vec::new();
    for (index, gain) in gains.into_iter().enumerate() {
        let x = vec![8., 64., 128.];
        let data = if index == 4 { CurveData::Real { x, y: vec![Some(gain.re); 3] } }
            else { CurveData::Complex { x, y: vec![Some(gain); 3] } };
        let mut provenance = Provenance::default();
        if index == 0 { provenance.metadata.insert("frf_encoding".into(), "magnitude_only_db".into()); }
        transfer_ids.push(add(WorkspaceCurve { id: 0, name: format!("H{index}"), trace: TraceKind::Frf,
            unit: "V/V".into(), data, provenance, nonpositive_clipped: false }));
    }
    let source_power = [2., 3., 5.];
    let expected = |row: &[Complex64]| row.iter().zip(source_power).map(|(gain, power)| gain.norm_sqr() * power).sum::<f64>();
    let target = gains.chunks_exact(3).enumerate().map(|(axis, row)| add(WorkspaceCurve {
        id: 0, name: format!("Target {axis}"), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
        data: CurveData::Real { x: vec![8., 64., 128.], y: vec![Some(expected(row)); 3] },
        provenance: Default::default(), nonpositive_clipped: false,
    })).collect::<Vec<_>>();
    runtime.request(Request::Mimo(MimoRequest::Assemble { title: "Mixed phase".into(),
        input_units: vec!["V".into(); 3], output_units: vec!["V".into(); 3],
        ids: transfer_ids, path: vna_core::curves::Direction::BaseToTop, options: Default::default() }));
    let assembled = wait(&|s| s.mimo_model.is_some());
    assert!(!assembled.mimo_model.as_ref().unwrap().has_complete_phase());
    let model_file = folder.path().join("mixed.json");
    runtime.request(Request::Mimo(MimoRequest::Save { path: model_file.clone() }));
    wait(&|s| s.status == "耦合模型已保存");
    runtime.request(Request::Mimo(MimoRequest::Open { path: model_file }));
    let reopened = wait(&|s| s.status == "耦合模型已打开");
    let restored_frfs: Vec<_> = reopened.workspace.curves.iter().rev()
        .take(9).map(WorkspaceCurve::has_transfer_phase).collect();
    assert_eq!(restored_frfs, [true, true, true, true, false, true, true, true, false]);

    let source = source_power.into_iter().enumerate().map(|(axis, power)| add(WorkspaceCurve {
        id: 0, name: format!("Source {axis}"), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
        data: CurveData::Real { x: vec![8., 64., 128.], y: vec![Some(power); 3] },
        provenance: Default::default(), nonpositive_clipped: false,
    })).collect::<Vec<_>>();
    runtime.request(Request::Mimo(MimoRequest::Evaluate {
        target: MimoTarget::workspace_psd(source), direction: Direction::Forward, floor: 0.,
    }));
    let forward = wait(&|s| s.mimo_result.is_some());
    check_power(&forward.mimo_result.unwrap().spectrum, &gains.chunks_exact(3).map(expected).collect::<Vec<_>>());

    runtime.request(Request::Mimo(MimoRequest::Evaluate {
        target: MimoTarget::workspace_psd(target), direction: Direction::InverseIndependent, floor: 0.,
    }));
    let inverse = wait(&|s| s.mimo_result.as_ref().is_some_and(|r| r.verification.is_some()));
    let result = inverse.mimo_result.as_ref().unwrap();
    let model = inverse.mimo_model.as_ref().unwrap();
    assert!(result.can_synthesize(model, MatrixGroup::Primary));
    assert!(!result.can_synthesize(model, MatrixGroup::Reconstructed));
    check_power(&result.spectrum, &source_power);
    check_power(&result.verification.as_ref().unwrap().reconstructed,
        &gains.chunks_exact(3).map(expected).collect::<Vec<_>>());
    let matrix_file = folder.path().join("result.json");
    runtime.request(Request::Mimo(MimoRequest::SaveResult { path: matrix_file.clone() }));
    wait(&|s| s.status == "独立 PSD 结果已导出");
    let exported: serde_json::Value = serde_json::from_slice(&std::fs::read(matrix_file).unwrap()).unwrap();
    assert_eq!(exported["transfer_phase_complete"], false);

    let project = folder.path().join("mixed.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    wait(&|s| s.status == "分析工程已保存");
    runtime.request(Request::Load { path: project });
    let restored = wait(&|s| s.status == "分析工程已恢复");
    let restored_result = restored.mimo_result.as_ref().unwrap();
    check_power(&restored_result.spectrum, &source_power);
    runtime.request(Request::Mimo(MimoRequest::Evaluate {
        target: MimoTarget::Channels(vec![0, 1, 2]), direction: Direction::Inverse, floor: 0.,
    }));
    let rejected = wait(&|s| s.error.as_ref().is_some_and(|error| error.contains("相位")));
    assert!(std::sync::Arc::ptr_eq(rejected.mimo_result.as_ref().unwrap(), restored_result));
    runtime.request(Request::Mimo(MimoRequest::Synthesize {
        group: MatrixGroup::Reconstructed, sample_rate: 512., count: 4096, seed: 0,
    }));
    assert!(wait(&|s| s.error.as_ref().is_some_and(|error| error.contains("重建响应时程"))).error.is_some());
    runtime.request(Request::Mimo(MimoRequest::Synthesize {
        group: MatrixGroup::Primary, sample_rate: 512., count: 4096, seed: 0,
    }));
    let synthesized = wait(&|s| s.error.is_none() && s.workspace.curves.len() == restored.workspace.curves.len() + 3);
    assert!(synthesized.workspace.curves.last().unwrap().name.contains("反推输入合成时程"));

    fn check_power(spectrum: &vna_core::mimo::MatrixSpectrum, expected: &[f64]) {
        for bin in &spectrum.values {
            for (i, row) in bin.iter().enumerate() {
                for (j, value) in row.iter().enumerate() {
                    let power = if i == j { expected[i] } else { 0. };
                    assert!((*value - Complex64::from(power)).norm() < 1e-10);
                }
            }
        }
    }
}

#[test]
fn archived_measurement_cross_spectra_drive_inverse_after_the_source_is_removed() {
    let bridge = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/format-bridge/Release/vna_formats.dll");
    if !bridge.is_file() { return; }
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    for extension in ["h5", "vna"] {
        check_archived_measurement_inverse(extension);
    }
}

fn check_archived_measurement_inverse(extension: &str) {
    use num_complex::Complex64;
    use vna_core::{coupling::Direction, dsp::Processor, traces::TraceKind,
        workspace::{Command, CurveData, WorkspaceCurve}};
    use vna_ui::runtime::{MimoRequest, MimoTarget, Request, Runtime, Snapshot, WorkspaceRequest};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join(format!("实测互谱.{extension}"));
    let project = directory.path().join("存档校核.vnaproject");
    let mut session = vna_core::SessionConfig::default();
    session.ai_channels.truncate(2);
    session.acquisition.sample_rate = 128.;
    session.acquisition.frame_size = 128;
    session.ai_channels[0].sensitivity = 2.;
    session.ai_channels[1].sensitivity = 3.;
    let frame = vna_core::Frame { sample_rate: 128., frame_index: 0, start_unix_ns: 0,
        channel_names: vec!["ai0".into(), "ai1".into()], volts: vec![vec![0.; 128]; 2], metadata: Default::default() };
    let mut measured = Processor::new(session.clone(), false).unwrap().process(&frame).unwrap();
    let bins = measured.frequencies.len();
    measured.autospectrum = vec![vec![2.; bins], vec![3.; bins]];
    measured.cross_spectrum = vec![vec![2.0.into(); bins], vec![Complex64::new(0., 1.); bins]];
    measured.frf = vec![vec![1.0.into(); bins], vec![Complex64::new(2., 1.); bins]];
    measured.coherence = vec![vec![1.; bins], vec![0.8; bins]];
    if extension == "vna" {
        vna_formats::legacy_vna::write(&source, &session, &frame, Some(&measured)).unwrap();
    } else {
        vna_formats::hdf5::write(&source, &session, &frame, Some(&measured)).unwrap();
    }
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |predicate: &dyn Fn(&Snapshot) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = runtime.snapshot();
            if !state.busy && predicate(&state) { return state; }
            assert!(Instant::now() < deadline, "runtime timed out: {} {:?}", state.status, state.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load { path: source.clone() });
    let loaded = wait(&|state| state.dataset.is_some());
    let entry = &loaded.datasets[0];
    let archived_ids = &entry.archived_spectra;
    assert!(archived_ids.len() >= 3);
    let selection = vna_ui::foundation::Selection {
        vibration_source: Some(vna_ui::foundation::SourceKey::Dataset(entry.id)),
        vibration_channels: vec![1],
        stiffness_source: Some(vna_ui::foundation::SourceKey::Dataset(entry.id)),
        reference_channel: 0,
        response_channels: vec![1],
    };
    runtime.request(Request::Foundation(selection.clone()));
    let baseline = wait(&|state| state.foundation_report.is_some());
    let baseline = baseline.foundation_report.unwrap();
    let mut calibration = entry.options.clone();
    calibration.calibrations = calibration.editable_calibrations(&entry.dataset).unwrap();
    calibration.calibrations[0].factor *= 2.;
    calibration.calibrations[1].factor *= -3.;
    runtime.request(Request::EditAnalysisChannel {
        id: entry.id, channel: entry.dataset.channel_names[1].clone(), alias: "响应轴".into(),
        options: Some(calibration),
    });
    wait(&|state| state.status == "已更新分析通道");
    let mut ids = vec![];
    for index in 0..4 {
        let gain = if matches!(index, 0 | 3) { 2. } else { 0. };
        let count = runtime.snapshot().workspace.curves.len();
        runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Add { curve: WorkspaceCurve {
            id: 0, name: format!("FRF {index}"), trace: TraceKind::Frf, unit: "V/V".into(),
            data: CurveData::Complex { x: vec![2., 63.], y: vec![Some(Complex64::from(gain)); 2] },
            provenance: Default::default(), nonpositive_clipped: false,
        } })));
        ids.push(wait(&|state| state.workspace.curves.len() == count + 1).workspace.curves.last().unwrap().id);
    }
    runtime.request(Request::Mimo(MimoRequest::Assemble { title: "Calibration".into(), ids,
        input_units: vec!["V".into(); 2], output_units: vec!["V".into(); 2],
        path: vna_core::curves::Direction::BaseToTop, options: Default::default() }));
    wait(&|state| state.mimo_model.is_some());
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    wait(&|state| state.status == "分析工程已保存");
    // A Windows scanner may briefly hold a new archive after the writer closes.
    let mut removed = false;
    for _ in 0..20 {
        match std::fs::remove_file(&source) {
            Ok(()) => { removed = true; break; }
            Err(error) if error.raw_os_error() == Some(32) => std::thread::sleep(Duration::from_millis(50)),
            Err(error) => panic!("cannot remove {}: {error}", source.display()),
        }
    }
    assert!(removed, "{} was still locked after import", source.display());
    runtime.request(Request::Load { path: project });
    wait(&|state| state.status == "分析工程已恢复");
    runtime.request(Request::Foundation(selection));
    let computed = wait(&|state| state.foundation_report.as_ref().is_some_and(|report| {
        report.stiffness.first().is_some_and(|curve| curve.name.contains("响应轴"))
    }));
    let computed = computed.foundation_report.unwrap();
    for (old, new, scale) in [
        (&baseline.vibration[0], &computed.vibration[0], 3.),
        (&baseline.stiffness[0], &computed.stiffness[0], 2. / 3.),
        (&baseline.coherence[0], &computed.coherence[0], 1.),
    ] {
        assert_eq!(old.provenance.parent_ids.len(), 1);
        assert_eq!(new.provenance.parent_ids, old.provenance.parent_ids);
        let (CurveData::Real { x, y }, CurveData::Real { x: new_x, y: new_y }) = (&old.data, &new.data)
            else { panic!("expected a real curve"); };
        assert_eq!(x, new_x);
        assert!(y.iter().flatten().any(|value| *value != 0.));
        for (old, new) in y.iter().zip(new_y) {
            match (old, new) {
                (Some(old), Some(new)) => assert!((old * scale - new).abs() <= 1e-10 + new.abs() * 1e-6),
                (None, None) => {}
                _ => panic!("calibration changed missing data"),
            }
        }
    }
    let request = || Request::Mimo(MimoRequest::Evaluate { target: MimoTarget::ArchivedChannels(vec![1, 0]),
        direction: Direction::Inverse, floor: 0. });
    runtime.request(request());
    let resolved = wait(&|state| state.mimo_result.is_some());
    let result = resolved.mimo_result.as_ref().unwrap();
    let names = &loaded.dataset.as_ref().unwrap().channel_names;
    assert_eq!(result.archived_channels, Some(vec!["响应轴".into(), names[0].clone()]));
    let target = &result.verification.as_ref().unwrap().target.values[0];
    assert_eq!(target[0][0], 243.0.into());
    assert_eq!(target[1][1], 32.0.into());
    assert_eq!(target[0][1], Complex64::new(0., -36.));
    assert!((result.spectrum.values[0][0][1] - Complex64::new(0., -9.)).norm() < 1e-10);
    if extension == "h5" {
        let entry = &resolved.datasets[0];
        let fft = resolved.workspace.curves.iter().find(|curve| entry.owns_archive_curve(curve)
            && curve.trace == TraceKind::Fft && curve.provenance.metadata["source_response_number"] == 2).unwrap();
        runtime.request(Request::Workspace(WorkspaceRequest::AddDatasetCurve {
            dataset: entry.id, source: vna_ui::runtime::DatasetCurveSource::Archived { id: fft.id },
        }));
        let copied = wait(&|state| state.revision > resolved.revision && state.status == "数据源曲线已加入工作区");
        let curve = copied.workspace.curves.last().unwrap();
        assert_eq!(curve.provenance.parent_ids, [fft.id]);
        assert_eq!(curve.provenance.metadata["archive_calibration_gain"], -3.);
    }
    let cross = resolved.workspace.curves.iter().find(|curve| archived_ids.contains(&curve.id)
        && curve.trace == TraceKind::CrossSpectrum && ["vna_channel_number", "source_response_number"].into_iter()
            .any(|key| curve.provenance.metadata.get(key).and_then(serde_json::Value::as_u64) == Some(2))).unwrap().id;
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Delete { ids: vec![cross] })));
    wait(&|state| !state.workspace.curves.iter().any(|curve| curve.id == cross));
    runtime.request(request());
    let failed = wait(&|state| state.error.as_ref().is_some_and(|error| error.contains("实测互谱")));
    assert!(std::sync::Arc::ptr_eq(failed.mimo_result.as_ref().unwrap(), result));
}

#[test]
fn measured_three_channel_mimo_preserves_axis_order_and_phase_after_project_reopen() {
    use num_complex::Complex64;
    use vna_core::{coupling::{Direction, MatrixGroup, Model}, ground::Quantity, mimo::MatrixSpectrum, traces::TraceKind,
        workspace::CurveData};
    use vna_ui::mimo_display::{MimoDisplay, PlotOptions, ResultMode, ResultScope};
    use vna_ui::runtime::{MimoRequest, MimoTarget, Request, Runtime};

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("实测三轴.vna");
    let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dsa/vna/sample.vna");
    std::fs::copy(sample, &source).unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |status: &str| {
        let start = Instant::now();
        loop {
            let view = runtime.snapshot();
            assert!(view.error.is_none(), "{:?}", view.error);
            if !view.busy && view.status.starts_with(status) { return view; }
            assert!(start.elapsed() < Duration::from_secs(15), "{}", view.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    runtime.request(Request::Load { path: source.clone() });
    let loaded = wait("已载入完整数组");
    let gains = [Complex64::new(2., 1.), Complex64::new(1., -1.), Complex64::new(0.5, 0.25)];
    let diagonal = gains.iter().enumerate().map(|(row, &gain)| {
        (0..3).map(|column| if row == column { gain } else { Complex64::default() }).collect::<Vec<_>>()
    }).collect::<Vec<_>>();
    let axes: Vec<_> = ["X", "Y", "Z"].into_iter().map(String::from).collect();
    let model = Model {
        format: "pythonvna-native-coupling".into(), version: 2, title: "已知传递矩阵".into(),
        input_names: axes.clone(), output_names: axes, input_units: vec!["m/s^2".into(); 3],
        output_units: vec!["m/s^2".into(); 3], source_analysis: None, options: Default::default(),
        estimate: None, imported_transfer: Some(MatrixSpectrum {
            frequencies: (1..=200).map(|bin| bin as f64 * 25.).collect(), values: vec![diagonal; 200],
        }), transfer_sources: (1..=9).map(|index| format!("参考模型 H{index}")).collect(),
        magnitude_only: vec![],
    };
    model.validate().unwrap();
    let model_path = directory.path().join("模型.vnamimo");
    std::fs::write(&model_path, serde_json::to_vec(&model).unwrap()).unwrap();
    runtime.request(Request::Mimo(MimoRequest::Open { path: model_path }));
    let started = Instant::now();
    loop {
        let view = runtime.snapshot();
        assert!(view.error.is_none(), "{:?}", view.error);
        if !view.busy && view.mimo_model.is_some() { break; }
        assert!(started.elapsed() < Duration::from_secs(15), "{}", view.status);
        std::thread::sleep(Duration::from_millis(10));
    }
    let entry = &loaded.datasets[0];
    let numbers = [5, 1, 4];
    let calibrated_gains = [-2., 3., 0.5];
    let labels = ["竖向", "纵向", "横向"];
    let mut options = entry.options.clone();
    options.calibrations = options.editable_calibrations(&entry.dataset).unwrap();
    for (&number, (&gain, label)) in numbers.iter().zip(calibrated_gains.iter().zip(labels)) {
        let archived_index = (0..entry.archived_channels().len())
            .find(|&index| entry.archived_channel_number(index) == Some(number)).unwrap();
        let channel = &entry.archived_channels()[archived_index];
        let sampled_index = entry.dataset.channel_names.iter().position(|name| name == channel).unwrap();
        options.calibrations[sampled_index].factor *= gain;
        for _ in 0..2 {
            let revision = runtime.snapshot().revision;
            runtime.request(Request::EditAnalysisChannel {
                id: entry.id, channel: channel.clone(), alias: label.into(), options: Some(options.clone()),
            });
            let started = Instant::now();
            loop {
                let view = runtime.snapshot();
                assert!(view.error.is_none(), "{:?}", view.error);
                if !view.busy && view.revision > revision && view.status == "已更新分析通道" { break; }
                assert!(started.elapsed() < Duration::from_secs(15), "{}", view.status);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
    let project = directory.path().join("三轴工程.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    wait("分析工程已保存");
    std::fs::remove_file(source).unwrap();
    runtime.request(Request::Load { path: project });
    let restored = wait("分析工程已恢复");
    let entry = &restored.datasets[0];
    let indices = numbers.iter().map(|&number| {
        (0..entry.archived_channels().len()).find(|&index| entry.archived_channel_number(index) == Some(number)).unwrap()
    }).collect::<Vec<_>>();
    runtime.request(Request::Mimo(MimoRequest::Evaluate {
        target: MimoTarget::ArchivedChannels(indices), direction: Direction::Inverse, floor: 0.,
    }));
    let calculated = wait("实测互谱反推及校核");
    let result = calculated.mimo_result.as_ref().unwrap();
    assert_eq!(result.archived_channels.as_deref().unwrap(), labels);
    let verified = result.verification.as_ref().unwrap();
    let archive = &loaded.workspace.curves;
    let mut exact_bins = 0;
    let mut adjusted_bins = 0;
    for (bin, &frequency) in verified.target.frequencies.iter().enumerate() {
        let measured = &verified.target.values[bin];
        let reconstructed = &verified.reconstructed.values[bin];
        let [a, b, c] = [measured[0][0].re, measured[1][1].re, measured[2][2].re];
        let [xy, xz, yz] = [measured[0][1], measured[0][2], measured[1][2]];
        let scale = a.max(b).max(c).max(1e-20);
        let determinant = a*b*c - a*yz.norm_sqr() - b*xz.norm_sqr() - c*xy.norm_sqr()
            + 2. * (xy * yz * xz.conj()).re;
        let physical = a*b - xy.norm_sqr() >= -1e-10*scale.powi(2)
            && a*c - xz.norm_sqr() >= -1e-10*scale.powi(2)
            && b*c - yz.norm_sqr() >= -1e-10*scale.powi(2)
            && determinant >= -1e-10*scale.powi(3);
        if physical { exact_bins += 1; } else { adjusted_bins += 1; }
        for (row, &left) in numbers.iter().enumerate() {
            for (column, &right) in numbers.iter().enumerate() {
                let curve = archive.iter().find(|curve| {
                    let data = &curve.provenance.metadata;
                    if left == right {
                        curve.trace == TraceKind::Psd && data["vna_channel_number"] == left
                    } else {
                        curve.trace == TraceKind::CrossSpectrum
                            && data["vna_channel_number"] == left.max(right)
                            && data["vna_reference_number"] == left.min(right)
                    }
                }).unwrap();
                let index = curve.data.axis().iter().position(|&value| value == frequency).unwrap();
                let expected = match &curve.data {
                    CurveData::Real { y, .. } => Complex64::from(y[index].unwrap()),
                    CurveData::Complex { y, .. } if left > right => y[index].unwrap(),
                    CurveData::Complex { y, .. } => y[index].unwrap().conj(),
                } * (calibrated_gains[row] * calibrated_gains[column]);
                let tolerance = 1e-10 + expected.norm() * 1e-6;
                assert!((measured[row][column] - expected).norm() <= tolerance);
                if physical {
                    assert!((reconstructed[row][column] - expected).norm() <= tolerance);
                }
                let gain = gains[row] * gains[column].conj();
                let inferred = result.spectrum.values[bin][row][column];
                assert!((inferred * gain - reconstructed[row][column]).norm() <= 1e-10 + scale * 1e-6);
                assert!((reconstructed[row][column] - reconstructed[column][row].conj()).norm() <= tolerance);
            }
        }
    }
    assert_eq!(exact_bins + adjusted_bins, 200);
    assert!(adjusted_bins > 0);
    assert!(verified.target_psd_adjusted_bins.is_some_and(|count| count > 0 && count <= adjusted_bins));

    let verified_project = directory.path().join("三轴反推校核.vnaproject");
    runtime.request(Request::SaveProject { path: verified_project.clone(), display: Default::default(), modal_draft: None });
    wait("分析工程已保存");
    runtime.request(Request::Load { path: verified_project });
    let restored = wait("分析工程已恢复");
    let restored_result = restored.mimo_result.as_ref().unwrap();
    assert_eq!(serde_json::to_value(restored_result).unwrap(), serde_json::to_value(result).unwrap());
    let options = |scope| PlotOptions {
        mode: ResultMode::Time,
        scope,
        display: MimoDisplay { quantity: Quantity::Original, highpass: None },
    };
    runtime.request(Request::PreviewMimo {
        expected: restored_result.clone(),
        options: options(ResultScope::All),
    });
    let full = wait("已显示 近似时域 · 6 条曲线");
    let curves = &full.mimo_plot.as_ref().unwrap().curves;
    assert!(curves[0..3].iter().all(|curve| curve.data.x == curves[0].data.x));
    assert!(curves[3..6].iter().all(|curve| curve.data.x == curves[3].data.x));
    runtime.request(Request::PreviewMimo {
        expected: restored_result.clone(),
        options: options(ResultScope::Axis(MatrixGroup::Reconstructed, 2)),
    });
    let focused = wait("已显示 近似时域 · 2 条曲线");
    assert_eq!(focused.mimo_plot.as_ref().unwrap().curves[1].data, curves[5].data);
    let matrix = directory.path().join("复数矩阵.json");
    runtime.request(Request::Mimo(MimoRequest::SaveResult { path: matrix.clone() }));
    wait("完整复数 PSD 矩阵已导出");
    let exported: serde_json::Value = serde_json::from_reader(std::fs::File::open(matrix).unwrap()).unwrap();
    assert_eq!(exported["archived_channels"], serde_json::json!(labels));
    assert_eq!(exported["verification"], serde_json::to_value(verified).unwrap());
    let mut previous_export = exported;
    previous_export["verification"].as_object_mut().unwrap().remove("target_psd_adjusted_bins");
    let previous: vna_core::coupling::Evaluation = serde_json::from_value(previous_export).unwrap();
    assert_eq!(previous.verification.unwrap().target_psd_adjusted_bins, None);
}

#[test]
fn modal_runtime_preserves_results_on_failure_and_suppresses_stale_pole_mass() {
    use vna_ui::runtime::{Request,Runtime};
    use vna_core::modal::{Measurement,Settings};
    use vna_formats::{modal::ReferenceGroup, project::ModalDraft};
    use num_complex::Complex64;
    let f:Vec<_>=(0..400).map(|i|0.5+39.5*i as f64/399.).collect();
    let measurements:Vec<_>=[1.,0.5,-0.3].iter().enumerate().map(|(i,shape)|Measurement {
        label:format!("测点 {i}, X"),file_name:"synthetic".into(),force_key:"force".into(),response_key:format!("ai{i}"),
        point:format!("P{i}"),axis:0,coordinates:[i as f64,0.,0.],frequency_hz:f.clone(),
        values:f.iter().map(|f|{
            let w=2.*std::f64::consts::PI*f;let wn=2.*std::f64::consts::PI*10.;
            Some(Complex64::new(-w*w*shape/12.,0.)/Complex64::new(wn*wn-w*w,2.*0.02*wn*w))
        }).collect(),response_unit:"m/s^2".into(),force_unit:"N".into(),response_factor:1.,force_factor:1.,
        coherence:vec![],force_axis:Some(0),mass_warning:String::new(),
    }).collect();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    let wait=|predicate:&dyn Fn(&vna_ui::runtime::Snapshot)->bool|{
        let started=Instant::now();
        loop {
            let snapshot=runtime.snapshot();if predicate(&snapshot){return snapshot;}
            assert!(started.elapsed()<Duration::from_secs(15),"modal runtime timed out: {} {:?}",snapshot.status,snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let settings=Settings{maximum_order:10,..Default::default()};
    let mut draft = ModalDraft {
        measurements: measurements.clone(),
        included: vec![true; measurements.len() + 1],
        reference_axis: Some(0),
        settings: settings.clone(),
        ..Default::default()
    };
    let mut other_direction = measurements[0].clone();
    other_direction.label = "独立 Y 敲击".into();
    other_direction.force_axis = Some(1);
    other_direction.axis = 1;
    draft.measurements.insert(0, other_direction);
    draft.driving = 1;
    let group = ReferenceGroup::new(draft.measurements.iter().zip(draft.included.iter().copied()),
        draft.driving, draft.reference_axis);
    runtime.request(Request::ModalCandidates { request: group.candidate_request(&settings, &draft.candidate_settings) });
    let searched = wait(&|s| s.modal_candidates.is_some() && !s.busy);
    assert_eq!(searched.modal_candidates.as_ref().unwrap().labels,
        measurements.iter().map(|measurement| measurement.label.clone()).collect::<Vec<_>>());
    runtime.request(Request::Modal { request: group.identification_request(&settings).unwrap() });
    let identified=wait(&|s|s.modal_result.is_some()&&!s.busy);
    let result=identified.modal_result.as_ref().unwrap();
    assert_eq!(result.modes.len(),1);
    assert!((result.modes[0].mass_kg.unwrap()/12.-1.).abs()<0.02);
    let directory=tempfile::tempdir().unwrap();let exported=directory.path().join("identification.json");
    runtime.request(Request::SaveModalResult{path:exported.clone()});
    wait(&|s|s.status=="模态识别结果已导出"&&!s.busy);
    let saved:serde_json::Value=serde_json::from_slice(&std::fs::read(&exported).unwrap()).unwrap();
    assert_eq!(saved["input"]["measurements"].as_array().unwrap().len(),3);
    assert_eq!(saved["identification"]["modes"].as_array().unwrap().len(),1);
    let csv = directory.path().join("模态汇总.CSV");
    runtime.request(Request::SaveModalResult { path: csv.clone() });
    wait(&|s| !s.busy && s.status == "模态识别结果已导出" && csv.is_file());
    check_modal_csv(&csv, identified.modal_input.as_ref().unwrap(), result);
    let comparison = directory.path().join("重构速度.csv");
    runtime.request(Request::ExportModalReconstruction {
        path: comparison.clone(), channel: 1, quantity: vna_formats::modal::ResponseQuantity::Velocity,
        expected: result.clone(),
    });
    wait(&|s| !s.busy && s.status == "重构 FRF 已导出");
    let text = std::fs::read_to_string(comparison).unwrap();
    assert_eq!(text.lines().count(), result.frequency_hz.len() + 1);
    for (index, record) in text.lines().skip(1).enumerate() {
        let cells: Vec<_> = record.split(',').collect();
        let parse = |column: usize| cells[column].parse::<f64>().unwrap();
        let frequency = result.frequency_hz[index];
        let gain = num_complex::Complex64::new(0., std::f64::consts::TAU * frequency);
        let measured = num_complex::Complex64::new(parse(1), parse(2));
        let reconstructed = num_complex::Complex64::new(parse(3), parse(4));
        assert_eq!(parse(0), frequency);
        assert_eq!(cells[5], "m/s/N");
        assert!((measured - result.measured[index][1] * gain).norm() < 1e-12);
        assert!((reconstructed - result.reconstructed.as_ref().unwrap()[index][1] * gain).norm() < 1e-12);
    }
    let project = directory.path().join("identified.vnaproject");
    runtime.request(Request::SaveProject {
        path: project.clone(),
        display: Default::default(),
        modal_draft: Some(std::sync::Arc::new(draft.clone())),
    });
    wait(&|snapshot| !snapshot.busy && snapshot.status == "分析工程已保存");
    let document = vna_formats::project::load(&project,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap();
    assert_eq!(document.modal_draft.as_ref().unwrap().included, [true; 4]);
    assert_eq!(document.modal_draft.as_ref().unwrap().measurements[0].force_axis, Some(1));
    assert_eq!(document.modal_draft.as_ref().unwrap().reference_axis, Some(0));
    assert!(!document.modal_results.candidates.as_ref().unwrap().stale);
    let cached = document.modal_results.identified.as_ref().unwrap();
    assert_eq!(cached.result.fingerprint, result.fingerprint);
    assert_eq!(cached.result.modes[0].mass_kg, result.modes[0].mass_kg);
    assert_eq!(cached.result.reconstructed, result.reconstructed);
    let legacy_candidates = ReferenceGroup::new(draft.measurements.iter().zip(draft.included.iter().copied()), usize::MAX, None)
        .candidate_request(&settings, &draft.candidate_settings);
    let legacy_candidates = vna_core::modal::candidates::execute(
        &legacy_candidates, &std::sync::atomic::AtomicBool::new(false), &mut |_, _| {}).unwrap();
    let legacy_project = directory.path().join("ungrouped-candidates.vnaproject");
    let mut legacy_document = document;
    legacy_document.modal_results.candidates = Some(legacy_candidates);
    vna_formats::project::save(&legacy_project, &legacy_document,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap();
    let legacy_document = vna_formats::project::load(&legacy_project,
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap();
    assert!(legacy_document.modal_results.candidates.unwrap().stale);
    let session = directory.path().join("通过质量校核.vnamodal");
    runtime.request(Request::SaveModalSession {
        path: session.clone(), lines: vec![["P0".into(), "P1".into()], ["P1".into(), "P2".into()]],
        source_paths: Vec::new(),
        draft: vna_formats::project::ModalDraft {
            preview_views: vna_formats::modal::PreviewViews {
                mode_selected: true,
                result_selection: Some(vna_formats::modal::PreviewResult::Fitted(0)),
                ..Default::default()
            },
            ..draft
        },
    });
    wait(&|snapshot| !snapshot.busy && snapshot.status == "模态会话已保存");
    let saved_session = vna_formats::modal::load(&session).unwrap();
    assert_eq!(saved_session.reference_axis, Some(0));
    assert!(!saved_session.candidates.unwrap().stale);
    let report = directory.path().join("通过质量校核.json");
    let mut preview = Process(std::process::Command::new(env!("CARGO_BIN_EXE_VIanalysis"))
        .arg("--open").arg(&session).args(["--size", "960x600", "--smoke-ms", "2000", "--report"])
        .arg(&report).arg("--no-dialog").spawn().unwrap());
    wait_for_exit(&mut preview);
    let view: serde_json::Value = serde_json::from_slice(&std::fs::read(report).unwrap()).unwrap();
    assert_eq!(view["frontend"], "egui");
    assert!(view["error"].is_null(), "{view}");
    assert_eq!(view["main_layout_fits"], true);
    assert_eq!(view["modal_result_modes"], 1);
    assert_eq!(view["modal_result_stale"], false);
    assert_eq!(view["modal_shape_points"], 3);
    assert!((view["modal_shape_frequency_hz"].as_f64().unwrap() / 10. - 1.).abs() < 0.002);
    assert!((view["modal_mode_masses_kg"][0].as_f64().unwrap() / 12. - 1.).abs() < 0.02);
    let pole=result.poles.iter().find(|p|p.stable).unwrap().clone();
    runtime.request(Request::Modal{request:vna_core::modal::Request{measurements:measurements.clone(),
        driving_index:0,settings:settings.clone(),selected_poles:Some(vec![pole.clone()])}});
    let manual=wait(&|s|!s.busy&&s.modal_result.as_ref().map_or(false,|r|!std::sync::Arc::ptr_eq(result,r)));
    let manual_result=manual.modal_result.as_ref().unwrap();
    assert_eq!(manual_result.poles.len(),result.poles.len());
    assert!((manual_result.modes[0].mass_kg.unwrap()/12.-1.).abs()<0.02);
    let request = || vna_core::modal::Request { measurements: measurements.clone(),
        driving_index: 0, settings: settings.clone(), selected_poles: None };
    runtime.request(Request::RemoveModalModes { request: request(), expected: result.clone(), rows: vec![0] });
    let rejected = wait(&|s| !s.busy && s.error.as_ref().is_some_and(|error| error.contains("结果已变化")));
    assert!(std::sync::Arc::ptr_eq(manual_result, rejected.modal_result.as_ref().unwrap()));
    runtime.request(Request::RemoveModalModes { request: request(), expected: manual_result.clone(), rows: vec![0] });
    let cleared = wait(&|s| !s.busy && s.status == "已清空拟合模态");
    let empty = cleared.modal_result.as_ref().unwrap();
    assert!(empty.modes.is_empty() && empty.automac.is_empty() && empty.reconstructed.is_none());
    assert!(empty.channel_errors.is_none() && empty.residual_coefficients.is_none());
    assert_eq!(empty.poles.len(), result.poles.len());
    assert_eq!(empty.measured, result.measured);
    runtime.request(Request::SaveModalResult { path: exported.clone() });
    wait(&|s| !s.busy && s.error.as_ref().is_some_and(|error| error.contains("没有可导出的拟合模态")));
    assert_eq!(serde_json::from_slice::<serde_json::Value>(&std::fs::read(&exported).unwrap()).unwrap(), saved);
    let previous_csv = std::fs::read(&csv).unwrap();
    runtime.request(Request::SaveModalResult { path: csv.clone() });
    wait(&|s| !s.busy && s.error.as_ref().is_some_and(|error| error.contains("没有可导出的拟合模态")));
    assert_eq!(std::fs::read(&csv).unwrap(), previous_csv);
    let cleared_project = directory.path().join("cleared.vnaproject");
    runtime.request(Request::SaveProject {
        path: cleared_project.clone(), display: Default::default(),
        modal_draft: Some(std::sync::Arc::new(vna_formats::project::ModalDraft {
            measurements: measurements.clone(), included: vec![true; measurements.len()], settings: settings.clone(),
            ..Default::default()
        })),
    });
    wait(&|s| !s.busy && s.status == "分析工程已保存");
    runtime.request(Request::Load { path: cleared_project });
    let reopened = wait(&|s| !s.busy && s.status == "分析工程已恢复");
    let reopened_result = reopened.modal_result.as_ref().unwrap();
    assert!(reopened_result.modes.is_empty() && reopened_result.reconstructed.is_none());
    assert_eq!(reopened_result.poles.len(), empty.poles.len());
    let mut invalid=measurements.clone();invalid[0].force_unit="V".into();
    runtime.request(Request::Modal{request:vna_core::modal::Request{measurements:invalid,
        driving_index:0,settings:settings.clone(),selected_poles:None}});
    let failed=wait(&|s|s.error.is_some()&&!s.busy);
    assert!(std::sync::Arc::ptr_eq(reopened_result,failed.modal_result.as_ref().unwrap()));
    let mut changed=measurements;changed[1].point="renamed point".into();
    runtime.request(Request::Modal{request:vna_core::modal::Request{measurements:changed,
        driving_index:0,settings,selected_poles:Some(vec![pole])}});
    let fitted=wait(&|s|!s.busy&&s.modal_result.as_ref().map_or(false,|r|r.fingerprint!=result.fingerprint));
    let mode=&fitted.modal_result.as_ref().unwrap().modes[0];
    assert!(mode.mass_kg.is_none());
    assert!(mode.status.contains("尚未连续稳定"));
    let unqualified = directory.path().join("未通过质量校核.csv");
    runtime.request(Request::SaveModalResult { path: unqualified.clone() });
    wait(&|s| !s.busy && s.status == "模态识别结果已导出" && unqualified.is_file());
    check_modal_csv(&unqualified, fitted.modal_input.as_ref().unwrap(), fitted.modal_result.as_ref().unwrap());
}

fn check_modal_csv(path: &std::path::Path, input: &vna_core::modal::Input, result: &vna_core::modal::Identification) {
    let bytes = std::fs::read(path).unwrap();
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap();
    let mut reader = csv::ReaderBuilder::new().has_headers(false).flexible(true).from_reader(bytes);
    let rows = reader.records().collect::<std::result::Result<Vec<_>, _>>().unwrap();
    let driver = &input.measurements[input.driving_index];
    assert_eq!(rows[0], ["fingerprint", &result.fingerprint, "normalization", "driving_point_unity",
        "driver", &driver.label, "force_axis", "X"][..]);
    assert_eq!(rows[1], ["mode", "frequency_hz", "damping_ratio", "mass_kg", "stiffness_n_m",
        "damping_n_s_m", "fit_error", "status", "coherence"][..]);
    assert_eq!(rows.len() - 2, result.modes.len());
    for (index, (row, mode)) in rows[2..].iter().zip(&result.modes).enumerate() {
        let number = |column| row.get(column).filter(|value| !value.is_empty()).map(|value| value.parse::<f64>().unwrap());
        assert_eq!(number(0), Some((index + 1) as f64));
        assert_eq!(number(1), Some(mode.frequency_hz));
        assert_eq!(number(2), Some(mode.damping_ratio));
        assert_eq!(number(3), mode.mass_kg);
        assert_eq!(number(4), mode.stiffness_n_m);
        assert_eq!(number(5), mode.damping_n_s_m);
        assert_eq!(number(6), Some(mode.fit_error));
        assert_eq!(&row[7], mode.status.as_str());
        assert_eq!(number(8), mode.coherence);
    }
}

#[test]
fn measured_force_reference_modal_fit_exports_without_qualifying_mass() {
    use vna_core::modal::{self, shape::{Camera, Shape}};
    use vna_formats::modal::{PreviewResult, PreviewViews, ResponseQuantity};
    use vna_ui::runtime::{Request, Runtime};

    let directory = tempfile::tempdir().unwrap();
    let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dsa/vna/default.vna");
    let source = directory.path().join("锤击.vna");
    std::fs::copy(sample, &source).unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |status: &str| {
        let start = Instant::now();
        loop {
            let view = runtime.snapshot();
            assert!(view.error.is_none(), "{:?}", view.error);
            if !view.busy && view.status.starts_with(status) { return view; }
            assert!(start.elapsed() < Duration::from_secs(25), "{}", view.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    runtime.request(Request::Load { path: source.clone() });
    let loaded = wait("已载入完整数组");
    let mut measurements = vna_ui::modal_inputs::workspace_measurements(&loaded.workspace.curves);
    assert_eq!(measurements.len(), 1);
    let driver = &mut measurements[0];
    assert_eq!(driver.force_unit, "N");
    assert!(!driver.mass_warning.is_empty());
    assert!(driver.coherence.iter().any(Option::is_some));
    driver.force_axis = Some(driver.axis);
    let settings = modal::Settings {
        minimum_hz: 195., maximum_hz: 242., maximum_order: 14, ..Default::default()
    };
    runtime.request(Request::Modal { request: modal::Request {
        measurements: measurements.clone(), driving_index: 0, settings: settings.clone(), selected_poles: None,
    }});
    let start = Instant::now();
    let fitted = loop {
        let view = runtime.snapshot();
        assert!(view.error.is_none(), "{:?}", view.error);
        if !view.busy && view.modal_result.is_some() { break view; }
        assert!(start.elapsed() < Duration::from_secs(25), "{}", view.status);
        std::thread::sleep(Duration::from_millis(10));
    };
    let result = fitted.modal_result.unwrap();
    let input = fitted.modal_input.unwrap();
    assert_eq!(result.modes.len(), 1);
    let mode = &result.modes[0];
    assert!((mode.frequency_hz - 218.849).abs() < 0.2);
    assert!((mode.damping_ratio / 0.006629 - 1.).abs() < 0.05);
    assert!(mode.mass_kg.is_none() && mode.stiffness_n_m.is_none() && mode.damping_n_s_m.is_none());
    assert!(mode.status.contains(&measurements[0].mass_warning));
    let reconstruction = directory.path().join("重构.csv");
    runtime.request(Request::ExportModalReconstruction {
        path: reconstruction.clone(), channel: 0, quantity: ResponseQuantity::Acceleration, expected: result.clone(),
    });
    wait("重构 FRF 已导出");
    assert_eq!(std::fs::read_to_string(reconstruction).unwrap().lines().count(), result.frequency_hz.len() + 1);

    let shape = Shape::from_mode(&input, mode, &[]).unwrap();
    let camera = Camera::fit_animation(&shape, 1.);
    let gif = directory.path().join("振型.gif");
    runtime.request(Request::ExportModalShape {
        path: gif.clone(), scene: vna_ui::ModalShapeScene {
            shape, camera: camera.clone(), amplitude: 1., original: true, labels: true,
        }, phase: 0., gif_frames: Some(8),
    });
    wait("模态图像已导出");
    let image = std::fs::read(gif).unwrap();
    assert!(&image[..6] == b"GIF89a" || &image[..6] == b"GIF87a");
    assert_eq!(image.last(), Some(&0x3b));

    let path = directory.path().join("锤击会话.vnamodal");
    runtime.request(Request::SaveModalSession {
        source_paths: Vec::new(),
        path: path.clone(), lines: vec![], draft: vna_formats::project::ModalDraft {
            measurements, included: vec![true], settings, preview_views: PreviewViews {
                mode_shape: Some(camera), mode_selected: true, result_selection: Some(PreviewResult::Fitted(0)),
                ..Default::default()
            }, ..Default::default()
        },
    });
    wait("模态会话已保存");
    std::fs::remove_file(source).unwrap();
    let reopened = vna_formats::modal::load(&path).unwrap();
    let identified = reopened.identified.unwrap();
    assert_eq!(identified.result.reconstructed, result.reconstructed);
    assert!(identified.result.modes[0].mass_kg.is_none());
    assert_eq!(reopened.preview_views.result_selection, Some(PreviewResult::Fitted(0)));
    let report = directory.path().join("模态界面.json");
    let mut preview = Process(Command::new(env!("CARGO_BIN_EXE_VIanalysis"))
        .arg("--open").arg(path).args(["--size", "960x600", "--smoke-ms", "1800", "--report"])
        .arg(&report).arg("--no-dialog").spawn().unwrap());
    wait_for_exit(&mut preview);
    let view: serde_json::Value = serde_json::from_reader(std::fs::File::open(report).unwrap()).unwrap();
    assert_eq!(view["frontend"], "egui");
    assert!(view["error"].is_null(), "{view}");
    assert_eq!(view["main_layout_fits"], true);
    assert_eq!(view["modal_result_modes"], 1);
    assert_eq!(view["modal_shape_points"], 1);
    assert!((view["modal_shape_frequency_hz"].as_f64().unwrap() - mode.frequency_hz).abs() < 1e-10);
}

#[test]
fn measured_vna_modal_candidates_and_operating_shape_keep_phase_without_assuming_force() {
    use vna_core::modal::{self, candidates, shape::Shape};
    use vna_formats::{modal::{Document, PreviewViews, SingleFrequencyPreview}, point_map::{self, Row}, project::ModalDraft};
    use vna_ui::runtime::{Request, Runtime, Snapshot};

    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("实测.vna");
    let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dsa/vna/floor_stiffness_bighammer_101_dsa.vna");
    std::fs::copy(sample, &source).unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |past_revision, done: &dyn Fn(&Snapshot) -> bool| {
        let started = Instant::now();
        loop {
            let view = runtime.snapshot();
            if view.revision > past_revision && !view.busy && done(&view) { return view; }
            assert!(started.elapsed() < Duration::from_secs(15), "{} {:?}", view.status, view.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load { path: source.clone() });
    let loaded = wait(0, &|view| view.dataset.is_some());
    let draft = vna_ui::modal_inputs::workspace_measurements(&loaded.workspace.curves);
    assert_eq!(draft.len(), 3);
    let map: Vec<_> = (0..3).map(|axis| Row {
        point: format!("测点{}", axis + 1), file_name: "实测.vna".into(), channels: [axis + 2, 0, 0],
        factors: [1., 1., 1.], coordinates: [axis as f64, (axis % 2) as f64, 0.],
        blank_coordinates: [false; 3], enabled: true,
    }).collect();
    let workbook = root.path().join("测点.xlsx");
    point_map::save(&workbook, &map).unwrap();
    let (measurements, included, _) = point_map::bind(&point_map::load(&workbook).unwrap(), &draft).unwrap();
    for (axis, measurement) in measurements.iter().enumerate() {
        assert_eq!(measurement.response_key, format!("ai{}", axis + 1));
        assert_eq!(measurement.force_unit, "m/s^2");
        assert!(measurement.coherence.iter().any(Option::is_some));
        assert!(measurement.values.iter().flatten().any(|value| value.im.abs() > 1e-9));
    }
    let curves = measurements.iter().map(|measurement| candidates::Curve {
        label: measurement.label.clone(), frequency_hz: measurement.frequency_hz.clone(), values: measurement.values.clone(),
    }).collect();
    let settings = modal::Settings { minimum_hz: 5., maximum_hz: 160., maximum_order: 10, ..Default::default() };
    let candidate_settings = candidates::Settings { minimum_hz: settings.minimum_hz, maximum_hz: settings.maximum_hz, ..Default::default() };
    let request = candidates::Request { curves, settings: candidate_settings.clone() };
    runtime.request(Request::ModalCandidates { request: request.clone() });
    let searched = wait(loaded.revision, &|view| view.modal_candidates.is_some());
    let candidates = searched.modal_candidates.as_ref().unwrap();
    assert!(!candidates.candidates.is_empty());
    let frequency = candidates.candidates[0].frequency_hz;
    let lines = vec![[map[0].point.clone(), map[1].point.clone()], [map[1].point.clone(), map[2].point.clone()]];
    let (shape, base_scale, quality) = Shape::from_frequency(&measurements, &included, frequency, [], &lines).unwrap();
    assert_eq!(shape.points.len(), 3);
    assert!(shape.preview_only);
    runtime.request(Request::Modal { request: modal::Request {
        measurements: measurements.clone(), driving_index: 0, settings: settings.clone(), selected_poles: None,
    } });
    let rejected = wait(searched.revision, &|view| view.error.is_some());
    assert!(rejected.error.as_deref().unwrap().contains("力单位"));
    assert!(rejected.modal_result.is_none());
    let path = root.path().join("实测会话.vnamodal");
    runtime.request(Request::SaveModalSession {
        source_paths: Vec::new(),
        path: path.clone(), lines, draft: ModalDraft {
            measurements, included, settings, candidate_settings,
            local_frequency_hz: Some(frequency),
            preview_views: PreviewViews {
                mode_selected: true,
                single_frequency: Some(SingleFrequencyPreview { shape, requested_frequency_hz: frequency, base_scale, historical_fit: None, quality }),
                ..Default::default()
            },
            ..Default::default()
        },
    });
    let saved = wait(rejected.revision, &|view| view.status == "模态会话已保存");
    let document: Document = vna_formats::modal::load(&path).unwrap();
    assert!(document.identified.is_none());
    assert_eq!(document.candidates.unwrap().fingerprint, candidates.fingerprint);
    std::fs::remove_file(&source).unwrap();
    runtime.request(Request::LoadModalSession { path, previous_dataset_ids: vec![] });
    let restored = wait(saved.revision, &|view| view.modal_document.is_some());
    assert_eq!(restored.modal_document.as_ref().unwrap().measurements.len(), 3);
    assert_eq!(restored.modal_document.as_ref().unwrap().preview_views.single_frequency.as_ref().unwrap().requested_frequency_hz, frequency);
    assert_eq!(restored.modal_candidates.as_ref().unwrap().fingerprint, candidates.fingerprint);

    let output = root.path().join("候选及来源.csv");
    runtime.request(Request::ExportModalCandidates { path: output.clone(), request: request.clone() });
    let exported = wait(restored.revision, &|view| view.status == "模态候选已导出");
    let bytes = std::fs::read(&output).unwrap();
    assert_eq!(&bytes[..3], b"\xEF\xBB\xBF");
    let mut reader = csv::ReaderBuilder::new().has_headers(false).flexible(true).from_reader(&bytes[3..]);
    let rows: Vec<_> = reader.records().collect::<Result<_, _>>().unwrap();
    assert_eq!(&rows[0][1], &candidates.fingerprint);
    assert_eq!(&rows[0][3], "modal_candidates_not_identified_modes");
    assert_eq!(rows.len(), candidates.candidates.len() + 2);
    assert_eq!(rows[2][0].parse::<f64>().unwrap(), frequency);
    let mut changed = request;
    changed.settings.prominence_db += 1.;
    runtime.request(Request::ExportModalCandidates { path: output.clone(), request: changed });
    let rejected = wait(exported.revision, &|view| view.error.is_some());
    assert!(rejected.error.as_deref().unwrap().contains("候选待更新"));
    assert_eq!(std::fs::read(output).unwrap(), bytes);
}

#[test]
fn modal_candidates_and_local_preview_are_independent_and_preserve_success_on_errors(){
    use vna_ui::runtime::{Request,Runtime};
    use vna_core::modal::{self,Measurement,Settings};
    use num_complex::Complex64;
    let f:Vec<_>=(0..800).map(|i|0.5+39.5*i as f64/799.).collect();
    let measurements:Vec<_>=[1.,0.5,-0.3].iter().enumerate().map(|(i,shape)|Measurement{
        label:format!("P{i}"),file_name:"synthetic".into(),force_key:"F".into(),response_key:format!("R{i}"),
        point:format!("P{i}"),axis:0,coordinates:[i as f64,0.,0.],frequency_hz:f.clone(),
        values:f.iter().map(|f|{let q=f/10.;Some(Complex64::new(-q*q*shape/12.,0.)/Complex64::new(1.-q*q,0.04*q))}).collect(),
        response_unit:"m/s^2".into(),force_unit:"N".into(),response_factor:1.,force_factor:1.,
        coherence:vec![],force_axis:Some(0),mass_warning:String::new(),
    }).collect();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    let wait=|predicate:&dyn Fn(&vna_ui::runtime::Snapshot)->bool|{
        let start=Instant::now();
        loop{
            let snapshot=runtime.snapshot();if predicate(&snapshot){return snapshot;}
            assert!(start.elapsed()<Duration::from_secs(15),"candidate/local timeout: {} {:?}",snapshot.status,snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let curves=measurements.iter().map(|m|modal::candidates::Curve{label:m.label.clone(),
        frequency_hz:m.frequency_hz.clone(),values:m.values.clone()}).collect();
    runtime.request(Request::ModalCandidates{request:modal::candidates::Request{curves,settings:Default::default()}});
    let searched=wait(&|s|!s.busy&&s.modal_candidates.is_some());
    let candidates=searched.modal_candidates.unwrap();
    assert!(candidates.candidates.iter().any(|c|(c.frequency_hz-10.).abs()<0.1));
    assert!(searched.modal_result.is_none());
    let settings=Settings{maximum_order:10,..Default::default()};
    runtime.request(Request::ModalLocal{request:modal::Request{measurements:measurements.clone(),settings:settings.clone(),
        driving_index:0,selected_poles:None},frequency:10.});
    let fitted=wait(&|s|!s.busy&&s.modal_local.is_some());
    let preview=fitted.modal_local.unwrap();
    let input=fitted.modal_local_input.unwrap();
    assert!(preview.preview_only&&preview.mass_kg.is_none());
    assert!(fitted.modal_result.is_none());
    let shape=modal::shape::Shape::from_local(&input,&preview,&[["P0".into(),"P1".into()]]).unwrap();
    assert_eq!(shape.points.len(),3);assert_eq!(shape.lines.len(),1);
    let mut wrong=preview.as_ref().clone();wrong.fingerprint.push('x');
    assert!(modal::shape::Shape::from_local(&input,&wrong,&[]).is_err());
    let mut excluded=preview.as_ref().clone();excluded.accepted[2]=false;excluded.coefficients[2]=None;
    assert_eq!(modal::shape::Shape::from_local(&input,&excluded,&[]).unwrap().points.len(),2);
    let filtered = modal::shape::Shape::from_local(&input, &excluded, &[
        ["P0".into(), "P1".into()], ["P0".into(), "P2".into()],
    ]).unwrap();
    assert_eq!(filtered.lines, [[0, 1]]);
    assert!(modal::shape::Shape::from_local(&input, &excluded, &[["P0".into(), "unknown".into()]]).is_err());
    let directory=tempfile::tempdir().unwrap();let path=directory.path().join("modal.vnamodal");
    let scene = vna_ui::ModalShapeScene {
        camera: modal::shape::Camera::fit_animation(&shape, 0.2),
        shape, amplitude: 0.2, original: true, labels: false,
    };
    let image = directory.path().join("振型.bmp");
    runtime.request(Request::ExportModalShape { path: image.clone(), scene: scene.clone(), phase: 0.4, gif_frames: None });
    let imaged = wait(&|s| !s.busy && s.status == "模态图像已导出");
    let image = std::fs::read(image).unwrap();
    assert_eq!(&image[..2], b"BM");
    assert!(image[54..].chunks_exact(4).any(|pixel| pixel[..3] != [255; 3]));
    let animation = directory.path().join("振型.gif");
    runtime.request(Request::ExportModalShape { path: animation.clone(), scene: scene.clone(), phase: 0., gif_frames: Some(12) });
    wait(&|s| !s.busy && s.revision > imaged.revision && s.status == "模态图像已导出");
    assert_eq!(&std::fs::read(animation).unwrap()[..6], b"GIF89a");

    let draft = vna_formats::project::ModalDraft {
        measurements: measurements.clone(), included: vec![true; 3], settings: settings.clone(),
        local_frequency_hz: Some(10.),
        preview_views: vna_formats::modal::PreviewViews {
            mode_shape: Some(scene.camera), mode_selected: true,
            result_selection: Some(vna_formats::modal::PreviewResult::Local),
            playback_speed: Some(1.6), show_labels: Some(false), ..Default::default()
        },
        lines: "P0 P1".into(), ..Default::default()
    };
    runtime.request(Request::SaveModalSession {
        path: path.clone(), draft: draft.clone(), lines: vec![["P0".into(), "P1".into()]],
        source_paths: Vec::new(),
    });
    wait(&|s|!s.busy&&s.status=="模态会话已保存");
    let restored_runtime=Runtime::start(vna_ui::Product::Analysis);
    restored_runtime.request(Request::Load{path});
    let started=Instant::now();
    let restored=loop{
        let snapshot=restored_runtime.snapshot();
        if snapshot.modal_document.is_some()&&!snapshot.busy{break snapshot;}
        assert!(started.elapsed()<Duration::from_secs(10),"{:?}",snapshot.error);
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(restored.modal_local.as_ref().unwrap().coefficients,preview.coefficients);
    assert_eq!(restored.modal_candidates.as_ref().unwrap().fingerprint,candidates.fingerprint);
    assert!(restored.modal_result.is_none());
    assert_eq!(serde_json::to_value(&restored.modal_document.unwrap().preview_views).unwrap(),
        serde_json::to_value(&draft.preview_views).unwrap());
    let project = directory.path().join("modal.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(),
        modal_draft: Some(std::sync::Arc::new(draft.clone())) });
    let saved = wait(&|snapshot| !snapshot.busy && snapshot.status == "分析工程已保存");
    let project_runtime = Runtime::start(vna_ui::Product::Analysis);
    project_runtime.request(Request::Load { path: project });
    let started = Instant::now();
    let restored = loop {
        let snapshot = project_runtime.snapshot();
        if !snapshot.busy && snapshot.status == "分析工程已恢复" { break snapshot; }
        assert!(started.elapsed() < Duration::from_secs(10), "{:?}", snapshot.error);
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(restored.modal_local.unwrap().coefficients, preview.coefficients);
    assert_eq!(restored.modal_candidates.unwrap().fingerprint, candidates.fingerprint);
    let changed_frequency = directory.path().join("changed-frequency.vnaproject");
    runtime.request(Request::SaveProject { path: changed_frequency.clone(), display: Default::default(),
        modal_draft: Some(std::sync::Arc::new(vna_formats::project::ModalDraft {
            local_frequency_hz: Some(10.25), ..draft.clone()
        })) });
    let frequency_saved = wait(&|snapshot| !snapshot.busy && snapshot.revision > saved.revision && snapshot.status == "分析工程已保存");
    let document = vna_formats::project::load(&changed_frequency, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap();
    assert!(document.modal_results.local.is_none() && document.modal_results.candidates.is_some());
    let mut edited_draft = draft;
    edited_draft.measurements[0].coordinates[0] = 1.5;
    edited_draft.candidate_settings.prominence_db += 1.;
    let stale = directory.path().join("edited-modal.vnaproject");
    runtime.request(Request::SaveProject { path: stale.clone(), display: Default::default(),
        modal_draft: Some(std::sync::Arc::new(edited_draft)) });
    wait(&|snapshot| !snapshot.busy && snapshot.revision > frequency_saved.revision && snapshot.status == "分析工程已保存");
    let document = vna_formats::project::load(&stale, std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))).unwrap();
    assert!(document.modal_results.local.is_none());
    let historical = document.modal_results.candidates.unwrap();
    assert!(historical.stale);
    assert_eq!(historical.fingerprint, candidates.fingerprint);
    let stale_export = directory.path().join("过期候选.csv");
    let request = vna_core::modal::candidates::Request { curves: Vec::new(), settings: Default::default() };
    assert!(vna_formats::modal::export_candidates(&stale_export, &request, &historical, || false).is_err());
    assert!(!stale_export.exists());
    runtime.request(Request::ModalLocal{request:modal::Request{measurements,settings,driving_index:0,selected_poles:None},frequency:200.});
    let failed=wait(&|s|!s.busy&&s.error.is_some());
    assert!(std::sync::Arc::ptr_eq(&preview,failed.modal_local.as_ref().unwrap()));
    assert!(std::sync::Arc::ptr_eq(&candidates,failed.modal_candidates.as_ref().unwrap()));
    runtime.request(Request::ModalCandidates{request:modal::candidates::Request{curves:vec![],settings:Default::default()}});
    wait(&|s|!s.busy&&s.error.as_ref().map_or(false,|e|e.contains("数据量")));
    assert!(std::sync::Arc::ptr_eq(&candidates,runtime.snapshot().modal_candidates.as_ref().unwrap()));
}

#[test]
fn table_import_runtime_publishes_frequency_curves_atomically_and_roundtrips_source_xlsx(){
    use vna_ui::runtime::{Request,Runtime,WorkspaceRequest};
    use vna_core::{traces::TraceKind,workspace::{CurveData,Command}};
    let root=tempfile::tempdir().unwrap();let source=root.path().join("frequency.csv");
    std::fs::write(&source,b"# plot_kind=psd\nfrequency_hz,A[V^2/Hz],B[V^2/Hz]\n1,4,1\n2,,2\n3,9,3\n").unwrap();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    let wait=|predicate:&dyn Fn(&vna_ui::runtime::Snapshot)->bool|{
        let started=Instant::now();
        loop{
            let snapshot=runtime.snapshot();if predicate(&snapshot){return snapshot;}
            assert!(started.elapsed()<Duration::from_secs(15),"import timeout: {} {:?}",snapshot.status,snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load{path:source});
    let imported=wait(&|s|!s.busy&&s.workspace.curves.len()==2);
    assert!(imported.dataset.is_none()&&imported.analysis.is_none()&&imported.measurement.is_none()&&imported.frame.is_none());
    assert_eq!(imported.workspace_lower.len(),2);
    assert_eq!(imported.workspace.curves[0].trace,TraceKind::Psd);
    assert!(matches!(&imported.workspace.curves[0].data,CurveData::Real{y,..}if y==&vec![Some(4.),None,Some(9.)]));
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    wait(&|s|!s.busy&&s.workspace.curves.is_empty());
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Redo)));
    let restored=wait(&|s|!s.busy&&s.workspace.curves.len()==2);
    let target=root.path().join("table.xlsx");
    runtime.request(Request::ExportImportedTable{path:target.clone()});
    wait(&|s|!s.busy&&s.status=="原始表格已导出");
    let table=vna_formats::tables::read_workbook(&target,None).unwrap();
    assert_eq!(table.headers,imported.imported.as_ref().unwrap().table.headers);
    assert!(matches!(table.rows[1][1],vna_formats::tables::Cell::Empty));
    runtime.request(Request::InspectImport { path: target.clone(), sheet: None });
    let inspected = wait(&|s| !s.busy && s.import_preview.is_some());
    assert_eq!(inspected.import_preview_source.as_ref(), Some(&target));
    let sheet = inspected.import_sheets[0].clone();
    runtime.request(Request::InspectImport { path: target.clone(), sheet: Some("Missing".into()) });
    let missing = wait(&|s| !s.busy && s.error.is_some());
    assert!(missing.import_preview.is_none());
    assert_eq!(missing.import_sheets, inspected.import_sheets);
    runtime.request(Request::InspectImport { path: target.clone(), sheet: Some(sheet) });
    wait(&|s| !s.busy && s.error.is_none() && s.import_preview.is_some());
    runtime.request(Request::Load{path:target});
    let spreadsheet=wait(&|s|!s.busy&&s.workspace.curves.len()==4);
    assert_eq!(spreadsheet.workspace.curves[2].trace,TraceKind::Psd);
    assert!(spreadsheet.dataset.is_none());
    let stable=spreadsheet.workspace.clone();
    let bad=root.path().join("invalid.csv");std::fs::write(&bad,b"f,real,imag\n1,1,\n2,2,3\n").unwrap();
    runtime.request(Request::Import{path:bad,options:vna_formats::external_import::Options{
        kind:vna_formats::external_import::Kind::Frf,..Default::default()}});
    let failed=wait(&|s|!s.busy&&s.error.is_some());
    assert!(std::sync::Arc::ptr_eq(&stable,&failed.workspace));
    assert_eq!(restored.workspace.curves.len(),2);
}

#[test]
fn compound_import_keeps_raw_time_and_measured_frf_in_one_transaction(){
    use vna_ui::runtime::{Request,Runtime,WorkspaceRequest};
    use vna_core::{traces::TraceKind,workspace::{Command,CurveData}};
    let root=tempfile::tempdir().unwrap();let path=root.path().join("hac.csv");
    let mut text=String::from("Sample frequency: 100Hz\nData:\nInput,Response,Frequency,Magnitude response,Phase response,Coherence\n");
    for index in 0..64{text.push_str(&format!("{},{},{},6.020599913279624,-90,0.8\n",
        (index as f64*0.2).sin(),2.*(index as f64*0.2).sin(),index as f64*0.5));}
    std::fs::write(&path,&text).unwrap();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    let wait=|predicate:&dyn Fn(&vna_ui::runtime::Snapshot)->bool|{
        let started=Instant::now();
        loop{
            let snapshot=runtime.snapshot();if predicate(&snapshot){return snapshot;}
            assert!(started.elapsed()<Duration::from_secs(10),"compound import: {} {:?}",snapshot.status,snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load{path:path.clone()});
    let imported=wait(&|s|!s.busy&&s.dataset.is_some());
    assert_eq!(imported.dataset.as_ref().unwrap().sample_rate,100.);
    assert!(imported.analysis.is_some());
    assert_eq!(imported.workspace.curves.len(),2);
    assert_eq!(imported.workspace_lower,vec![imported.workspace.curves[0].id]);
    assert_eq!(imported.workspace.curves[0].trace,TraceKind::Frf);
    let CurveData::Complex{x,y}=&imported.workspace.curves[0].data else{panic!("not complex")};
    assert_eq!(x[1],0.5);assert!((y[1].unwrap()-num_complex::Complex64::new(0.,-2.)).norm()<1e-12);
    let before=imported.dataset.unwrap();let workspace=imported.workspace.clone();
    std::fs::write(&path,text.replace(",6.020599913279624,-90,0.8",",inf,-90,0.8")).unwrap();
    runtime.request(Request::Load{path});
    let failed=wait(&|s|!s.busy&&s.error.is_some());
    assert!(std::sync::Arc::ptr_eq(&before,failed.dataset.as_ref().unwrap()));
    assert!(std::sync::Arc::ptr_eq(&workspace,&failed.workspace));
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let undone=wait(&|s|!s.busy&&s.workspace.curves.is_empty());
    assert!(std::sync::Arc::ptr_eq(&before,undone.dataset.as_ref().unwrap()));
}

#[test]
fn ide_batch_calibrates_only_selected_datasets_and_preserves_raw_values() {
    use vna_ui::runtime::{Request, Runtime, Snapshot};

    let root = tempfile::tempdir().unwrap();
    let paths: Vec<_> = (1..=3).map(|index| {
        let path = root.path().join(format!("trace-{index}.txt"));
        let mut data = String::from(
            "Sample frequency: 2048\nUndersample: 2\nSignal num: 2\nBuffer length: 64\nSensorPROX[um];SensorACC[m/s^2]\n",
        );
        for sample in 0..64 {
            data.push_str(&format!("{} {}\n", 2. + (sample as f64 / 2.).sin(), index));
        }
        std::fs::write(&path, data).unwrap();
        path
    }).collect();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |predicate: &dyn Fn(&Snapshot) -> bool| {
        let started = Instant::now();
        loop {
            let snapshot = runtime.snapshot();
            if predicate(&snapshot) { return snapshot; }
            assert!(started.elapsed() < Duration::from_secs(10), "{} {:?}", snapshot.status, snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::LoadMany { paths });
    let original = wait(&|state| !state.busy && state.datasets.len() == 3);
    let ids = vec![original.datasets[0].id, original.datasets[2].id];
    runtime.request(Request::ApplyIdeFactors { ids: ids.clone(), factors: [Some(-2.), None, Some(5.), None] });
    let adjusted = wait(&|state| !state.busy && state.status.starts_with("IDE 批量校准完成"));
    for (previous, current) in original.datasets.iter().zip(&adjusted.datasets) {
        assert!(std::sync::Arc::ptr_eq(&previous.dataset, &current.dataset));
        if ids.contains(&current.id) {
            let analysis = current.analysis.as_ref().unwrap();
            assert_eq!(analysis.options.calibrations[0].factor, -2.);
            assert_eq!(analysis.options.calibrations[1].factor, 5.);
            assert_eq!(analysis.channels[0].time[0], -4.);
        } else {
            assert!(std::sync::Arc::ptr_eq(previous.analysis.as_ref().unwrap(), current.analysis.as_ref().unwrap()));
        }
    }
    runtime.request(Request::ApplyIdeFactors { ids, factors: [Some(0.), None, None, None] });
    let failed = wait(&|state| !state.busy && state.error.is_some());
    for (previous, current) in adjusted.datasets.iter().zip(&failed.datasets) {
        assert!(std::sync::Arc::ptr_eq(previous.analysis.as_ref().unwrap(), current.analysis.as_ref().unwrap()));
    }
}

#[test]
fn sdm_sampling_updates_embedded_data_and_keeps_curve_ids_and_history() {
    use vna_core::{traces::TraceKind, workspace::{Command, CurveData, Provenance, WorkspaceCurve}};
    use vna_formats::{sdm::Sampling, tables::{Cell, Table}};
    use vna_ui::runtime::{Request, Runtime, Snapshot, WorkspaceRequest};

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("embedded-sdm.xlsx");
    let curve = WorkspaceCurve {
        id: 0, name: "Measured transfer".into(), trace: TraceKind::Frf, unit: "V/V".into(),
        data: CurveData::Complex {
            x: (0..32).map(|index| index as f64 * 8.).collect(),
            y: vec![Some(num_complex::Complex64::new(3., -2.)); 32],
        },
        provenance: Provenance {
            source_files: vec!["original.sdm".into()],
            metadata: [("import_kind".into(), "ide_sdm".into())].into(),
            ..Default::default()
        },
        nonpositive_clipped: false,
    };
    let table = Table {
        name: "Data".into(),
        headers: vec!["time_s".into(), "Input[V]".into(), "Response[V]".into()],
        rows: (0..64).map(|index| {
            let value = (index as f64 * 0.2).sin();
            vec![Cell::Number(index as f64 / 512.), Cell::Number(value), Cell::Number(2. * value)]
        }).collect(),
        metadata: [
            ("import_kind".into(), "ide_sdm".into()),
            ("plot_kind".into(), "time".into()),
            ("sample_rate".into(), "512".into()),
            ("header_sample_frequency_hz".into(), "512".into()),
            ("header_update_rate".into(), "1".into()),
            ("native_attached_curves".into(), serde_json::to_string(&[curve]).unwrap()),
        ].into(),
    };
    vna_formats::tables::write_workbook(&path, &[table]).unwrap();
    let runtime = Runtime::start(vna_ui::Product::Analysis);
    let wait = |predicate: &dyn Fn(&Snapshot) -> bool| {
        let started = Instant::now();
        loop {
            let snapshot = runtime.snapshot();
            if predicate(&snapshot) { return snapshot; }
            assert!(started.elapsed() < Duration::from_secs(10), "{} {:?}", snapshot.status, snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load { path: path.clone() });
    let original = wait(&|state| !state.busy && state.dataset.is_some());
    let id = original.active_dataset.unwrap();
    let curve_id = original.workspace.curves[0].id;
    assert_eq!(original.imported.as_ref().unwrap().curves[0].id, curve_id);
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Rename {
        id: curve_id, name: "Renamed transfer".into(),
    })));
    wait(&|state| !state.busy && state.workspace.curves[0].name == "Renamed transfer");
    std::fs::remove_file(&path).unwrap();
    runtime.request(Request::AdjustSdm { id, sampling: Sampling { sample_frequency_hz: 512., update_rate: 2 } });
    let adjusted = wait(&|state| !state.busy && state.status.starts_with("SDM 采样率已更新"));
    assert_eq!(adjusted.active_dataset, Some(id));
    assert_eq!(adjusted.datasets.len(), 1);
    assert_eq!(adjusted.workspace.curves.len(), 1);
    assert_eq!(adjusted.workspace.curves[0].id, curve_id);
    assert_eq!(adjusted.workspace.curves[0].name, "Renamed transfer");
    assert_eq!(adjusted.dataset.as_ref().unwrap().sample_rate, 256.);
    assert_eq!(adjusted.dataset.as_ref().unwrap().values, original.dataset.as_ref().unwrap().values);
    assert_eq!(adjusted.workspace.curves[0].data.axis()[1], 4.);
    assert_eq!(adjusted.workspace_lower, vec![curve_id]);
    runtime.request(Request::Workspace(WorkspaceRequest::Execute(Command::Undo)));
    let undone = wait(&|state| !state.busy && state.workspace.curves[0].name == "Measured transfer");
    assert_eq!(undone.workspace.curves[0].data.axis()[1], 4.);
    runtime.request(Request::AdjustSdm { id, sampling: Sampling { sample_frequency_hz: 512., update_rate: 0 } });
    let failed = wait(&|state| !state.busy && state.error.is_some());
    assert!(std::sync::Arc::ptr_eq(&undone.workspace, &failed.workspace));
    assert!(std::sync::Arc::ptr_eq(undone.dataset.as_ref().unwrap(), failed.dataset.as_ref().unwrap()));

    let project = root.path().join("embedded-sdm.vnaproject");
    runtime.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    wait(&|state| !state.busy && state.status == "分析工程已保存");
    runtime.request(Request::Load { path: project });
    let restored = wait(&|state| !state.busy && state.status == "分析工程已恢复");
    let imported = restored.imported.as_ref().unwrap();
    let automatic = vna_formats::sdm::automatic_sampling(&imported.table).unwrap();
    assert_eq!(automatic, Sampling { sample_frequency_hz: 512., update_rate: 1 });
    assert_eq!(restored.workspace.curves[0].id, curve_id);
    assert_eq!(restored.workspace.curves[0].data.axis()[1], 4.);
    runtime.request(Request::AdjustSdm { id, sampling: automatic });
    let reset = wait(&|state| !state.busy && state.status.starts_with("SDM 采样率已更新"));
    assert_eq!(reset.dataset.as_ref().unwrap().sample_rate, 512.);
    assert_eq!(reset.workspace.curves[0].id, curve_id);
    assert_eq!(reset.workspace.curves[0].data.axis()[1], 8.);
}

#[test]
fn sensor_logs_plot_ranges_without_mutating_raw_data_and_restore_sources_from_workspace(){
    use vna_ui::runtime::{Request,Runtime,WorkspaceRequest,PlotSlot};
    use vna_core::{logs::Options,workspace::CurveData};
    let directory=tempfile::tempdir().unwrap();let path=directory.path().join("sensor.dat");
    let original="Time SN_PS_H1(um) SN_PS_H2(um)\n2026-11-18 09:00:00 10 100\n2026-11-18 09:00:01 20 200\n2026-11-18 09:00:02 30 300\n2026-11-18 09:00:03 40 400\n";
    std::fs::write(&path,original).unwrap();
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    fn wait(runtime:&Runtime,predicate:impl Fn(&vna_ui::runtime::Snapshot)->bool)->vna_ui::runtime::Snapshot{
        let start=Instant::now();
        loop{
            let state=runtime.snapshot();if predicate(&state){return state;}
            assert!(start.elapsed()<Duration::from_secs(15),"sensor runtime: {} {:?}",state.status,state.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    runtime.request(Request::Load{path:path.clone()});
    let loaded=wait(&runtime,|s|!s.busy&&s.workspace.log_sources.len()==1);
    assert!(loaded.dataset.is_none()&&loaded.analysis.is_none());
    let key=loaded.workspace.log_sources.keys().next().unwrap().clone();
    assert_eq!(loaded.workspace.curves.len(),2);
    assert!(loaded.workspace.curves.iter().all(|c|!c.provenance.metadata.contains_key("log_source_document")));
    let document=serde_json::to_value(loaded.workspace.as_ref()).unwrap();
    let options=Options{channels:vec![0,1],start:2,end:Some(3),demean:true,..Default::default()};
    runtime.request(Request::PlotLog{source:key.clone(),options:options.clone(),slot:PlotSlot::Upper});
    let plotted=wait(&runtime,|s|!s.busy&&s.log_upper.is_some());
    let plot=plotted.log_upper.unwrap();
    assert!(matches!(&plot.curves[0].data,CurveData::Real{x,y}if x==&vec![2.,3.]&&y==&vec![Some(-5.),Some(5.)]));
    assert_eq!(serde_json::to_value(plotted.workspace.as_ref()).unwrap(),document);
    runtime.request(Request::PlotLogPage { selections: vec![(key.clone(), Options {
        channels: vec![1], start: 4, end: Some(2), ..Default::default()
    })], files: vec![path.file_name().unwrap().to_string_lossy().into_owned()], hold: false });
    let page = wait(&runtime, |state| !state.busy && state.log_page.is_some());
    assert!(std::sync::Arc::ptr_eq(&plot, page.log_upper.as_ref().unwrap()));
    let local = page.log_page.as_ref().unwrap();
    assert_eq!(local.curves[0].selection.1.start, 2);
    assert_eq!(local.curves[0].selection.1.end, Some(4));
    assert!(matches!(&local.curves[0].data.data, CurveData::Real { x, y }
        if x == &vec![2.,3.,4.] && y == &vec![Some(200.),Some(300.),Some(400.)]));
    assert_eq!(page.workspace.log_sources[&local.curves[0].selection.0].raw_time_text[1], "2026-11-18 09:00:01");
    runtime.request(Request::PlotLog{source:key.clone(),options:Options{end:Some(5),..options.clone()},slot:PlotSlot::Upper});
    let failed=wait(&runtime,|s|!s.busy&&s.error.is_some());
    assert!(std::sync::Arc::ptr_eq(&plot,failed.log_upper.as_ref().unwrap()));
    let workspace=directory.path().join("logs.vnawork");
    runtime.request(Request::Workspace(WorkspaceRequest::Save{path:workspace.clone()}));
    wait(&runtime,|s|!s.busy&&s.status=="工作区已保存");
    let restored=Runtime::start(vna_ui::Product::Analysis);
    restored.request(Request::Workspace(WorkspaceRequest::Open{path:workspace}));
    let reopened=wait(&restored,|s|!s.busy&&!s.workspace.log_sources.is_empty());
    assert_eq!(serde_json::to_value(reopened.workspace.as_ref()).unwrap(),document);
    restored.request(Request::PlotLog{source:key.clone(),options,slot:PlotSlot::Lower});
    let redrawn=wait(&restored,|s|!s.busy&&s.log_lower.is_some());
    assert_eq!(redrawn.workspace.log_sources[&key].raw_time_text[1],"2026-11-18 09:00:01");
    let portable=directory.path().join("single.csv");
    runtime.request(Request::Workspace(WorkspaceRequest::ExportCurve{id:loaded.workspace.curves[0].id,path:portable.clone()}));
    wait(&runtime,|s|!s.busy&&s.status=="曲线已导出");
    let curve=vna_formats::workspace::import_curve(&portable).unwrap();
    let mut fresh=vna_core::workspace::Workspace::default();fresh.add_curves(vec![curve]).unwrap();
    assert_eq!(fresh.document.log_sources[&key].raw_time_text.len(),4);
    std::fs::write(&path,original.replace("10 100","1000 10000")).unwrap();
    runtime.request(Request::Load{path});
    let changed=wait(&runtime,|s|!s.busy&&s.workspace.log_sources.len()==2);
    let next=changed.workspace.log_sources.keys().find(|k|*k!=&key).unwrap().clone();
    runtime.request(Request::PlotLog{source:next,options:Options{channels:vec![0],..Default::default()},slot:PlotSlot::Upper});
    let latest=wait(&runtime,|s|!s.busy&&s.log_upper.as_ref().map_or(false,|p|p.source!=key));
    assert!(matches!(&latest.log_upper.unwrap().curves[0].data,CurveData::Real{y,..}if y[0]==Some(1000.)));
}

#[test]
fn multiple_datasets_share_import_arrays_and_restore_independent_processing_without_reloading_files(){
    use vna_ui::runtime::{Request,Runtime};
    use vna_core::analysis::{AnalysisOptions,Calibration};
    let directory=tempfile::tempdir().unwrap();
    let first=directory.path().join("first.csv");let second=directory.path().join("second.csv");
    for (path,gain) in [(&first,1.),(&second,4.)]{
        let mut text=String::from("time_s,A[V],B[V]\n");
        for i in 0..2048{text.push_str(&format!("{},{},{}\n",i as f64/1024.,(i as f64*0.13).sin()*gain,(i as f64*0.13).cos()*gain));}
        std::fs::write(path,text).unwrap();
    }
    let runtime=Runtime::start(vna_ui::Product::Analysis);
    let wait=|predicate:&dyn Fn(&vna_ui::runtime::Snapshot)->bool|{
        let start=Instant::now();
        loop{
            let state=runtime.snapshot();if predicate(&state){return state;}
            assert!(start.elapsed()<Duration::from_secs(15),"dataset switch: {} {:?}",state.status,state.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    runtime.request(Request::Load{path:first.clone()});
    let a=wait(&|s|!s.busy&&s.datasets.len()==1);
    let a_id=a.active_dataset.unwrap();let raw_a=a.dataset.unwrap();
    assert!(std::sync::Arc::ptr_eq(&raw_a,a.imported.as_ref().unwrap().dataset.as_ref().unwrap()));
    assert!(std::sync::Arc::ptr_eq(&raw_a,&a.datasets[0].dataset));
    let options=AnalysisOptions{sample_start:5,sample_end:Some(1029),calibrations:vec![
        Calibration{factor:2.,unit:"N".into()},Calibration{factor:3.,unit:"m/s^2".into()}],..Default::default()};
    runtime.request(Request::Analyze{options:options.clone()});
    let processed=wait(&|s|!s.busy&&s.analysis.as_ref().map_or(false,|a|a.options==options));
    let result=processed.analysis.unwrap();
    runtime.request(Request::Load{path:second});
    let b=wait(&|s|!s.busy&&s.datasets.len()==2);
    let b_id=b.active_dataset.unwrap();let raw_b=b.dataset.unwrap();
    assert_ne!(a_id,b_id);
    std::fs::remove_file(first).unwrap();
    runtime.request(Request::SelectDataset{id:a_id});
    let selected=wait(&|s|s.active_dataset==Some(a_id));
    assert!(std::sync::Arc::ptr_eq(&raw_a,selected.dataset.as_ref().unwrap()));
    assert!(std::sync::Arc::ptr_eq(&result,selected.analysis.as_ref().unwrap()));
    assert_eq!(selected.analysis.as_ref().unwrap().time_axis[0],5./1024.);
    assert_eq!(selected.analysis.as_ref().unwrap().channels[1].time[0],raw_a.values[1][5]*3.);
    runtime.request(Request::SelectDataset{id:u64::MAX});
    let failed=wait(&|s|s.error.is_some());
    assert_eq!(failed.active_dataset,Some(a_id));assert!(std::sync::Arc::ptr_eq(&raw_a,failed.dataset.as_ref().unwrap()));
    runtime.request(Request::RemoveDataset{id:a_id});
    let remaining=wait(&|s|s.datasets.len()==1&&s.active_dataset==Some(b_id));
    assert!(remaining.error.is_none());assert!(std::sync::Arc::ptr_eq(&raw_b,remaining.dataset.as_ref().unwrap()));
    runtime.request(Request::RemoveDataset{id:b_id});
    let empty=wait(&|s|s.datasets.is_empty());
    assert!(empty.dataset.is_none()&&empty.analysis.is_none()&&empty.frame.is_none()&&empty.measurement.is_none());
}
