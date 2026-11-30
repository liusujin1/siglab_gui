use std::{path::{Path,PathBuf},time::{Duration,Instant},sync::atomic::AtomicBool};
use vna_core::{Frame,SessionConfig};
use vna_ui::{Product,runtime::{AveragePhase,Mode,Request,Runtime,Snapshot}};

fn runtime()->Runtime{
    Runtime::with_host_executable(Product::Test,Some(PathBuf::from(env!("CARGO_BIN_EXE_VNATest"))))
}
fn wait(runtime:&Runtime,predicate:impl Fn(&Snapshot)->bool)->Snapshot{
    let start=Instant::now();
    loop{
        let state=runtime.snapshot();if predicate(&state){return state;}
        assert!(state.error.is_none(),"acquisition error: {} {:?}",state.status,state.error);
        assert!(start.elapsed()<Duration::from_secs(15),"acquisition timeout: {} {:?}",state.status,state.error);
        std::thread::sleep(Duration::from_millis(5));
    }
}
fn start(runtime:&Runtime,session:SessionConfig,backend:&str,profile:Option<&Path>,mode:Mode,directory:Option<PathBuf>){
    runtime.request(Request::Start{session,backend:backend.into(),device:None,profile:profile.map(|v|v.to_string_lossy().into_owned()),mode,record_directory:directory});
}
fn stop(runtime:&Runtime){
    let before=Instant::now();runtime.request(Request::Stop);
    let stopped = wait(runtime,|s|!s.running&&!s.busy&&s.status=="已停止");
    assert!(!stopped.acquisition_can_stop);
    assert!(before.elapsed()<Duration::from_millis(500),"simulated/native host stop exceeded 500 ms");
}

#[test]
fn stopping_during_startup_does_not_start_a_late_capture() {
    let runtime = runtime();
    for _ in 0..5 {
        start(&runtime, SessionConfig::default(), "simulated", None, Mode::Instant, None);
        runtime.request(Request::Stop);
        let stopped = wait(&runtime, |state| !state.running && !state.busy && state.status == "已停止");
        assert_eq!(stopped.samples, 0);
        assert!(!stopped.acquisition_can_stop);
    }
}

#[test]
fn passive_discovery_does_not_block_start_or_change_active_capture() {
    let runtime = runtime();
    runtime.request(Request::DiscoverHardware);
    start(&runtime, SessionConfig::default(), "simulated", None, Mode::Instant, None);
    let initial = wait(&runtime, |state| state.running && state.samples > 0);
    assert!(initial.acquisition_can_stop);

    runtime.request(Request::DiscoverHardware);
    let progressed = wait(&runtime, |state| state.samples > initial.samples);
    assert!(progressed.running);
    let previous = initial.detected_hardware.as_ref();
    let same_snapshot = |candidate: Option<&std::sync::Arc<[_]>>| match (previous, candidate) {
        (Some(previous), Some(candidate)) => std::sync::Arc::ptr_eq(previous, candidate),
        (None, None) => true,
        _ => false,
    };
    assert!(same_snapshot(progressed.detected_hardware.as_ref()));
    stop(&runtime);

    runtime.request(Request::DiscoverHardware);
    let detected = wait(&runtime, |state| !same_snapshot(state.detected_hardware.as_ref()));
    assert!(!detected.busy);
    assert_eq!(detected.status, "已停止");
    for device in detected.detected_hardware.unwrap().iter() {
        assert!(device.backend == "usb" ||
            (device.backend == "ni" && device.product_type.contains("4431")));
    }
}

#[test]
fn dasp_usb_profile_uses_readback_modes_and_preserves_the_source() {
    use vna_core::protocol::{ChannelProbe, UsbProbe};
    let bundled: serde_json::Value = serde_json::from_str(include_str!("../../../profiles/USB2404_DASP_modes.json")).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("Channel.ini");
    let contents = "[Channel 1]\nLabel=Sensor Y\nUnit=m/s^2\nSensitivity Physical Unit=m/s^2\nVoltage Unit=mV\nSensitivity=50\nGain=2\nExternal gain=5\n";
    std::fs::write(&source, contents).unwrap();
    let mut probe = UsbProbe {
        index: 1,
        descriptor_hex: bundled["descriptor_hex"].as_str().unwrap().into(),
        firmware_hex: bundled["firmware_hex"].as_str().unwrap().into(),
        channels: ["07", "01", "00", "01"].into_iter().enumerate().map(|(index, code)| (
            index as u8, ChannelProbe { channel_type: 0, config_bytes: 1, current_configuration_hex: code.into() }
        )).collect(),
    };
    let profile = vna_ui::build_dasp_usb_profile(&source, &probe).unwrap();
    assert_eq!(profile["verified"], false);
    assert_eq!(profile["channels"][0]["input_mode"], "device_fixed_unknown");
    assert_eq!(profile["channels"][0]["options"][0]["configuration_hex"], "07");
    assert_eq!(profile["channels"][1]["options"][0]["coupling"], "bias");
    assert_eq!(profile["channels"][2]["options"][0]["coupling"], "dc");
    let sensor = &profile["vendor_parameters"]["sensor_defaults"][0];
    assert_eq!(sensor["label"], "Sensor Y");
    assert_eq!(sensor["eu_per_volt"], 2.);
    assert_eq!(profile["vendor_parameters"]["sha256"].as_str().unwrap().len(), 64);
    assert!(vna_ui::save_dasp_usb_profile(&profile, &source).is_err());
    let output = directory.path().join("USB2404_DASP.json");
    vna_ui::save_dasp_usb_profile(&profile, &output).unwrap();
    assert_eq!(vna_ui::read_usb_profile(&output).unwrap().1, profile);
    assert_eq!(std::fs::read_to_string(&source).unwrap(), contents);

    probe.channels.remove(&3);
    assert!(vna_ui::build_dasp_usb_profile(&source, &probe).is_err());
    let mut invalid = profile;
    invalid["channels"][1]["options"][0]["configuration_hex"] = serde_json::json!("02");
    assert!(vna_ui::save_dasp_usb_profile(&invalid, &output).is_err());
    assert_eq!(vna_ui::read_usb_profile(&output).unwrap().1["channels"][1]["options"][0]["configuration_hex"], "01");
}

#[test]
fn isolated_replay_keeps_full_frame_when_legacy_padding_is_enabled() {
    let directory = tempfile::tempdir().unwrap();
    let input = directory.path().join("padding.npz");
    let output = directory.path().join("padding.vna");
    let mut session = SessionConfig::default();
    session.ai_channels.truncate(2);
    session.acquisition.sample_rate = 1024.;
    session.acquisition.frame_size = 128;
    session.acquisition.averaging.count = 2;
    session.acquisition.processing_window = "flattop".into();
    session.acquisition.zero_padding = true;
    let mut volts = vec![vec![0.; 256]; 2];
    for offset in [0, 128] {
        volts[0][offset + 23] = 1.;
        volts[1][offset + 25] = 2.;
        volts[0][offset + 90] = -4.;
        volts[1][offset + 94] = 3.;
    }
    let frame = Frame {
        sample_rate: 1024.,
        channel_names: vec!["ai0".into(), "ai1".into()],
        volts,
        frame_index: 0,
        start_unix_ns: 0,
        metadata: Default::default(),
    };
    vna_formats::write_npz(&input, &frame, None).unwrap();
    let run = runtime();
    start(&run, session, "replay", Some(&input), Mode::Average, None);
    let done = wait(&run, |view| !view.running && !view.busy && view.acquisition_quality.is_some());
    assert_eq!(done.average_count, 2);
    assert_eq!(done.samples, 256);
    let capture = done.frame.unwrap();
    let measurement = done.measurement.unwrap();
    assert_eq!(capture.volts[0], frame.volts[0][128..]);
    assert_eq!(capture.volts[1], frame.volts[1][128..]);
    assert_eq!(measurement.frequencies[1], 8.);
    assert_eq!(measurement.metadata["processing_window"], "flattop");
    assert_eq!(measurement.metadata["zero_padding"], true);
    let correlation = vna_core::dsp::padded_correlation(&measurement, 1, false).unwrap().unwrap();
    assert_eq!(correlation.len(), 128);
    assert!(correlation[66].abs() > 1e-6);
    assert!(correlation[70].abs() < 1e-12);
    run.request(Request::Save { path: output.clone(), vna_display: None, notes: None });
    wait(&run, |view| !view.busy && output.is_file() && view.status.contains("已保存"));
    let stored = vna_formats::legacy_vna::read_acquisition_settings(&output).unwrap();
    assert!(stored.session.acquisition.zero_padding);
    assert_eq!(stored.session.acquisition.processing_window, "flattop");
    let archive = vna_formats::load_dataset(&output, 0.).unwrap();
    assert_eq!(archive.values, capture.volts);
}

#[test]
fn isolated_max_overlap_replay_keeps_four_channel_samples_and_vna_settings() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("max-overlap.npz");
    let output = directory.path().join("Measurement072.vna");
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 1024.;
    session.acquisition.frame_size = 128;
    session.acquisition.overlap_percent = 100;
    session.acquisition.averaging.count = 3;
    let frame = Frame {
        sample_rate: 1024.,
        channel_names: (0..4).map(|channel| format!("ai{channel}")).collect(),
        volts: (1..=4).map(|channel| (0..300).map(|sample| {
            (f64::from(sample) / 9.).sin() * f64::from(channel)
        }).collect()).collect(),
        frame_index: 0,
        start_unix_ns: 0,
        metadata: Default::default(),
    };
    vna_formats::write_npz(&source, &frame, None).unwrap();
    let run = runtime();
    start(&run, session, "replay", Some(&source), Mode::Average, None);
    let done = wait(&run, |view| !view.running && !view.busy && view.acquisition_quality.is_some());
    assert_eq!(done.average_count, 3);
    // The packet that completes the third frame also contains a fourth overlapping frame.
    assert_eq!(done.samples, 182);
    assert_eq!(done.trigger.as_ref().unwrap().frames, 3);
    let expected: Vec<_> = frame.volts.iter().map(|channel| channel[32..160].to_vec()).collect();
    assert_eq!(done.frame.as_ref().unwrap().volts, expected);
    assert_eq!(*done.time, expected);
    assert_eq!(done.acquisition_quality.unwrap().channels["ai0"].samples, done.samples);
    run.request(Request::Save { path: output.clone(), vna_display: None, notes: None });
    wait(&run, |view| !view.busy && output.is_file() && view.status.contains("已保存"));
    let stored = vna_formats::legacy_vna::read_acquisition_settings(&output).unwrap();
    assert_eq!(stored.session.acquisition.overlap_percent, 100);
    assert_eq!(stored.session.acquisition.averaging.count, 3);
    let reopened = vna_formats::load_dataset(&output, 0.).unwrap();
    assert_eq!(reopened.values, expected);
    assert_eq!(reopened.sample_rate, 1024.);
}

#[test]
fn peak_hold_stops_at_target_but_exponential_average_keeps_running() {
    let run = runtime();
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 1024.;
    session.acquisition.frame_size = 128;
    session.acquisition.averaging.count = 2;
    session.acquisition.averaging.mode = "peak".into();
    start(&run, session.clone(), "simulated", None, Mode::Average, None);
    let peak = wait(&run, |view| !view.running && !view.busy && view.acquisition_quality.is_some());
    assert_eq!(peak.average_count, 2);
    assert_eq!(peak.average_progress.unwrap().phase, AveragePhase::Complete);
    assert_eq!(peak.trigger.as_ref().unwrap().frames, 2);

    session.acquisition.averaging.mode = "exponential".into();
    start(&run, session, "simulated", None, Mode::Average, None);
    let exponential = wait(&run, |view| view.running && view.average_count > 2);
    assert!(exponential.acquisition_quality.is_none());
    let progress = exponential.average_progress.unwrap();
    assert_eq!(progress.phase, AveragePhase::Capturing);
    assert_eq!(progress.count, exponential.average_count);
    stop(&run);
    start(&run, SessionConfig::default(), "simulated", None, Mode::Instant, None);
    let instant = wait(&run, |view| view.running && view.measurement.is_some());
    assert!(instant.average_progress.is_none());
    stop(&run);
}

#[test]
fn dasp_raw_record_can_be_analyzed_and_replayed_through_the_isolated_host() {
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("原始记录");
    let output = folder.path().join("回放记录");
    std::fs::create_dir(&source).unwrap();
    let codes: Vec<_> = (0..65).map(|index| (index - 32) * 131072_i32).collect();
    for (number, label, scale) in [(1, "力锤", 1), (4, "响应", -1)] {
        let header = format!("[Setup]\nChannel no={number}\nName={label}\nAD Bit=24\nRange from=-8388608\n\
            Range to=8388607\nVoltage from=-8000\nVoltage to=8000\nfsamp=1024\nSensitivity=23\nOffset comp=1000\n");
        std::fs::write(source.join(format!("CH {number}.par")), header).unwrap();
        std::fs::write(source.join(format!("CH {number}.sts")), codes.iter()
            .flat_map(|code| (code * scale).to_le_bytes()).collect::<Vec<_>>()).unwrap();
    }
    let original = vna_formats::load_dataset(&source, 0.).unwrap();
    assert_eq!(original.channel_names, ["ai0", "ai3"]);
    assert_eq!(original.values[0][0], -4.);
    assert_eq!(original.values[1][0], 4.);
    let analysis = Runtime::start(Product::Analysis);
    analysis.request(Request::LoadRecordingRange { path: source.clone(), start: 50, end: 65 });
    let loaded = wait(&analysis, |snapshot| !snapshot.busy && snapshot.dataset.is_some());
    assert_eq!(loaded.dataset.unwrap().values[0], original.values[0][50..]);
    assert_eq!(loaded.session.ai_channels[1].label, "响应");
    assert!(loaded.status.contains("时钟未验证"));

    let run = runtime();
    let mut session = SessionConfig::default();
    session.acquisition.frame_size = 32;
    session.acquisition.recording.format = vna_core::RecordingFormat::Text;
    start(&run, session, "replay", Some(&source), Mode::Record, Some(output.clone()));
    let completed = wait(&run, |state| !state.running && !state.busy && state.status == "已停止" && state.samples == 65);
    assert_eq!(completed.session.acquisition.sample_rate, 1024.);
    assert_eq!(completed.session.ai_channels[0].label, "力锤");
    assert_eq!(completed.session.ai_channels[1].sensitivity, 1.);
    let mut reader = vna_formats::recording::RecordingReader::open(&output).unwrap();
    let replayed = reader.read(100).unwrap().unwrap();
    assert_eq!(replayed.volts, original.values);
    assert_eq!(replayed.start_unix_ns, 0);
    assert_eq!(replayed.metadata["sample_rate_basis"], "file_declared_unverified");
    assert_eq!(replayed.metadata["dasp_conversion"], original.metadata["dasp_conversion"]);
    assert!(reader.read(1).unwrap().is_none());
    let segment = output.join("segment_0001.dat");
    assert_eq!(vna_formats::load_dataset(&segment, 0.).unwrap().metadata["dasp_conversion"],
        original.metadata["dasp_conversion"]);
}

#[test]
fn test_notes_survive_capture_and_save_without_replacing_other_conditions() {
    let folder = tempfile::tempdir().unwrap();
    let runtime = runtime();
    let notes = "四通道激励\n候选配置";
    runtime.request(Request::SetNotes { notes: notes.into() });
    let configured = wait(&runtime, |snapshot| snapshot.notes == notes);
    let mut session = configured.session;
    session.ai_channels[1].engineering_unit = "m/s^2".into();
    session.ai_channels[1].sensitivity = 2.5;
    start(&runtime, session, "simulated", None, Mode::Instant, None);
    wait(&runtime, |snapshot| snapshot.frame.is_some());
    stop(&runtime);
    let json = folder.path().join("capture006.json");
    runtime.request(Request::Save { path: json.clone(), vna_display: None, notes: None });
    wait(&runtime, |snapshot| json.exists() && !snapshot.busy);
    assert_eq!(vna_formats::session::read_session(&json).unwrap().notes, notes);

    let csv = folder.path().join("export.csv");
    runtime.request(Request::ExportTestMeasurement { path: csv.clone() });
    let exported = wait(&runtime, |snapshot| !snapshot.busy && snapshot.status.starts_with("已导出到"));
    assert_eq!(exported.source_path.as_deref(), Some(json.as_path()));
    assert_eq!(exported.notes, notes);
    let frame = exported.frame.as_ref().unwrap();
    assert_eq!(vna_formats::text::read_numeric_table(&csv, frame.sample_rate).unwrap().values, frame.volts);

    // The preview build generates the optional format bridge before cargo test.
    let bridge = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/format-bridge/Release/vna_formats.dll");
    if !bridge.is_file() { return; }
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let readme = folder.path().join("readme.txt");
    std::fs::write(&readme, "003：原有工况\n006：待替换\n007：下一组\n").unwrap();
    let vna = folder.path().join("capture006.vna");
    let display = vna_formats::legacy_vna::LegacyDisplay {
        single: false,
        panels: [Some(vna_formats::legacy_vna::LegacyPanel {
            trace: vna_core::traces::TraceKind::Psd,
            value_mode: Some(vna_core::traces::ValueMode::DbPerSqrtHz),
            log_axes: [true, false], x: Some([5., 100.]), y: Some([-100., 20.]), channels: Some(vec!["ai1".into()]),
            reference: None, integration_index: 2, window_correction: None, x_unit: vna_core::traces::XAxisUnit::Kilohertz,
            history: vna_formats::project::ViewHistory { previous: vec![[None, None]], next: vec![[Some([10., 50.]), None]] },
            original_display_units: false,
            xy_channel: None, xy_x_mode: None,
        }), Some(vna_formats::legacy_vna::LegacyPanel {
            trace: vna_core::traces::TraceKind::Time,
            value_mode: Some(vna_core::traces::ValueMode::Real),
            log_axes: [false, false], x: Some([0., 0.5]), y: Some([-1.5625, 1.5625]),
            channels: Some(vec!["ai0".into(), "ai3".into()]),
            reference: None, integration_index: 1, window_correction: None,
            x_unit: vna_core::traces::XAxisUnit::Milliseconds,
            history: Default::default(), original_display_units: false,
            xy_channel: None, xy_x_mode: None,
        })],
    };
    let captured = runtime.snapshot();
    let edited_notes = "四通道激励\n已调整测点";
    runtime.request(Request::Save { path: vna.clone(), vna_display: Some(display.clone()), notes: Some(edited_notes.into()) });
    wait(&runtime, |snapshot| vna.exists() && !snapshot.busy && snapshot.error.is_none());
    let recorded = vna_formats::load_dataset(&vna, 0.).unwrap();
    assert_eq!(recorded.metadata["notes"], edited_notes);
    assert_eq!(recorded.values, captured.frame.unwrap().volts);
    let mut expected_display = display;
    expected_display.panels[0].as_mut().unwrap().channels = Some(vec![recorded.channel_names[1].clone()]);
    expected_display.panels[1].as_mut().unwrap().channels = Some(vec![
        recorded.channel_names[0].clone(), recorded.channel_names[3].clone(),
    ]);
    assert_eq!(recorded.metadata["legacy_display"], serde_json::to_value(&expected_display).unwrap());
    assert_eq!(std::fs::read_to_string(&readme).unwrap(), "\u{feff}003：原有工况\n006：四通道激励\n已调整测点\n007：下一组\n");
    assert_eq!(runtime.snapshot().test_condition_file.as_deref(), Some(vna.as_path()));
    let editor = vna_formats::text::ReadmeEditor::open(&vna).unwrap();
    runtime.request(Request::WriteTestCondition {
        vna: vna.clone(), editor, text: "003：原有工况\n006：完成复测\n007：下一组\n".into(),
        notes: edited_notes.into(), edited: false,
    });
    let updated = wait(&runtime, |snapshot| !snapshot.busy && snapshot.notes == "完成复测");
    assert_eq!(updated.session.notes, "完成复测");
    assert_eq!(updated.readme.unwrap().condition.as_deref(), Some("完成复测"));
    let next = folder.path().join("capture007.vna");
    let editor = vna_formats::text::ReadmeEditor::open(&vna).unwrap();
    runtime.request(Request::SaveTestWithReadme {
        path: next.clone(), vna_display: None, notes: None, fallback_notes: "完成复测".into(),
        editor, text: "003：不应写入此改动\n006：完成复测\n007：下一组草稿\n".into(),
    });
    wait(&runtime, |snapshot| next.exists() && !snapshot.busy && snapshot.error.is_none());
    assert_eq!(vna_formats::load_dataset(&next, 0.).unwrap().metadata["notes"], "下一组草稿");
    assert_eq!(std::fs::read_to_string(&readme).unwrap(), "\u{feff}003：原有工况\n006：完成复测\n007：下一组草稿\n");
    let analysis = Runtime::start(Product::Analysis);
    analysis.request(Request::Load { path: vna.clone() });
    let reopened = wait(&analysis, |snapshot| !snapshot.busy && snapshot.dataset.is_some());
    assert_eq!(reopened.notes, "完成复测");
    assert_eq!(reopened.readme.as_ref().unwrap().number.as_deref(), Some("006"));

    let reopened_test = Runtime::start(Product::Test);
    reopened_test.request(Request::Load { path: vna });
    wait(&reopened_test, |snapshot| !snapshot.busy && snapshot.dataset.is_some());
    let saved_session = folder.path().join("capture007.json");
    let mut json_display = expected_display.clone();
    json_display.single = true;
    reopened_test.request(Request::Save {
        path: saved_session.clone(), vna_display: Some(json_display.clone()), notes: Some("JSON 复测".into()),
    });
    wait(&reopened_test, |snapshot| !snapshot.busy && snapshot.source_path.as_ref() == Some(&saved_session));
    assert_eq!(vna_formats::session::read_session(&saved_session).unwrap().notes, "JSON 复测");
    let restored = vna_formats::session::read_dataset(&saved_session).unwrap();
    assert_eq!(restored.values, recorded.values);
    assert_eq!(restored.metadata["channel_calibrations"], recorded.metadata["channel_calibrations"]);
    assert_eq!(restored.metadata["channel_calibrations"][1]["factor"], 2.5);
    assert_eq!(restored.metadata["notes"], "JSON 复测");
    assert_eq!(restored.metadata["legacy_display"], serde_json::to_value(json_display).unwrap());
    let document: serde_json::Value = serde_json::from_slice(&std::fs::read(&saved_session).unwrap()).unwrap();
    let display = &document["measurement"]["metadata"]["legacy_display_state"];
    assert_eq!(display["layout"], "single");
    assert_eq!(display["top"]["mode"], "autospectrum");
    assert_eq!(display["top"]["value_mode"], "dB_per_sqrt_hz");
    reopened_test.request(Request::Load { path: saved_session });
    let loaded = wait(&reopened_test, |snapshot| !snapshot.busy && snapshot.dataset.as_ref().is_some_and(|data|
        data.metadata.get("legacy_display") == restored.metadata.get("legacy_display")));
    assert_eq!(loaded.notes, "JSON 复测");
    assert_eq!(loaded.readme.as_ref().unwrap().condition.as_deref(), Some("下一组草稿"));
}

#[test]
fn acquisition_configuration_saves_and_reopens_without_a_measurement() {
    let folder = tempfile::tempdir().unwrap();
    let mut session = SessionConfig::default();
    session.title = "采集配置".into();
    session.notes = "传感器记录".into();
    session.acquisition.sample_rate = 2560.;
    session.acquisition.frame_size = 1024;
    session.acquisition.anti_alias_filters_enabled = false;
    session.acquisition.averaging.count = 7;
    session.ai_channels[1].coupling = "dc".into();
    session.ai_channels[1].sensitivity = 2.5;
    session.ai_channels[1].label = "Shared label".into();
    session.ai_channels[2].label = session.ai_channels[1].label.clone();
    session.acquisition.trigger.enabled = true;
    session.acquisition.trigger.mode = "Every Frame".into();
    session.acquisition.trigger.source = "ai1".into();
    session.acquisition.trigger.level_percent = Some(35.);
    session.acquisition.trigger.level = 3.5;
    session.acquisition.trigger.pretrigger_samples = -5;
    let display: vna_formats::legacy_vna::LegacyDisplay = serde_json::from_value(serde_json::json!({
        "single": true,
        "panels": [{
            "trace": "time", "value_mode": "real", "log_axes": [false, false],
            "x": [0.0, 0.25], "channels": ["ai1"], "reference": "ai1", "integration_index": 1
        }, null],
    })).unwrap();
    let run = Runtime::start(Product::Test);
    let json = folder.path().join("capture008.json");
    run.request(Request::SaveTestConfiguration {
        path: json.clone(), session: session.clone(), vna_display: Some(display.clone()), notes: None, readme: None,
    });
    let saved = wait(&run, |state| !state.busy && state.source_path.as_ref() == Some(&json));
    assert_eq!(saved.session, session);
    let (json_session, json_display) = vna_formats::session::read_configuration_only(&json).unwrap().unwrap();
    assert_eq!(json_session, session);
    assert_eq!(serde_json::to_value(json_display).unwrap(), serde_json::to_value(&display).unwrap());

    let reopened = runtime();
    start(&reopened, SessionConfig::default(), "simulated", None, Mode::Instant, None);
    wait(&reopened, |state| state.frame.is_some());
    stop(&reopened);
    reopened.request(Request::Load { path: json.clone() });
    let loaded = wait(&reopened, |state| !state.busy && state.source_path.as_ref() == Some(&json));
    assert_eq!(loaded.session, session);
    assert!(loaded.measurement.is_none() && loaded.frame.is_none() && loaded.dataset.is_none());
    assert_eq!(loaded.notes, "传感器记录");
    assert_eq!(serde_json::to_value(loaded.test_configuration_display.as_deref()).unwrap(),
        serde_json::to_value(&display).unwrap());

    let bridge = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/format-bridge/Release/vna_formats.dll");
    assert!(bridge.is_file(), "build the release format bridge before exercising VNA configuration");
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let vna = folder.path().join("capture009.vna");
    run.request(Request::SaveTestConfiguration {
        path: vna.clone(), session: session.clone(), vna_display: Some(display), notes: None, readme: None,
    });
    wait(&run, |state| !state.busy && state.source_path.as_ref() == Some(&vna));
    let settings = vna_formats::legacy_vna::read_configuration_only(&vna).unwrap().unwrap();
    assert_eq!(settings.session, session);
    assert!(settings.display.single);
    assert_eq!(settings.display.panels[0].as_ref().unwrap().x, Some([0., 0.25]));
    let panel = settings.display.panels[0].as_ref().unwrap();
    assert_eq!(panel.channels.as_deref(), Some(&["ai1".into()][..]));
    assert_eq!(panel.reference.as_deref(), Some("ai1"));

    reopened.request(Request::Load { path: vna.clone() });
    let loaded = wait(&reopened, |state| !state.busy && state.source_path.as_ref() == Some(&vna));
    assert_eq!(loaded.session, session);
    let display = loaded.test_configuration_display.unwrap();
    assert!(display.single);
    let panel = display.panels[0].as_ref().unwrap();
    assert_eq!(panel.channels.as_deref(), Some(&["ai1".into()][..]));
    assert_eq!(panel.reference.as_deref(), Some("ai1"));
    assert!(loaded.measurement.is_none() && loaded.frame.is_none() && loaded.dataset.is_none());

    let invalid = folder.path().join("broken.vna");
    std::fs::write(&invalid, b"not a VNA").unwrap();
    reopened.request(Request::Load { path: invalid });
    let failed = wait(&reopened, |state| !state.busy && state.error.is_some());
    assert_eq!(failed.source_path.as_ref(), Some(&vna));
    assert_eq!(failed.session, session);
}

#[cfg(windows)]
#[test]
fn numbered_vna_readme_conflict_and_blocked_replacement_preserve_draft_for_retry() {
    use std::os::windows::fs::OpenOptionsExt;
    use vna_formats::text::ReadmeEditor;

    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("capture001.vna");
    let target = directory.path().join("capture002.vna");
    let readme = directory.path().join("readme.txt");
    std::fs::write(&readme, b"001: old\n002: original\n").unwrap();
    let old_editor = ReadmeEditor::open(&source).unwrap();
    let existing = "001: changed outside\n002: original\n";
    std::fs::write(&readme, existing).unwrap();
    let draft = "001: changed outside\n002: draft\n".to_owned();
    let runtime = runtime();
    let save = |editor| {
        runtime.request(Request::SaveTestConfiguration {
            path: target.clone(), session: SessionConfig::default(), vna_display: None, notes: None,
            readme: Some((editor, draft.clone(), "old".into())),
        });
    };
    save(old_editor);
    let conflict = wait(&runtime, |snapshot| !snapshot.busy && snapshot.error.is_some());
    assert!(conflict.error.unwrap().contains("readme 已被其他程序修改"));
    assert!(!target.exists());
    assert_eq!(std::fs::read_to_string(&readme).unwrap(), existing);

    let editor = ReadmeEditor::open(&source).unwrap();
    // Simulate an external reader that permits reads and writes but blocks atomic replacement.
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
    let handle = std::fs::OpenOptions::new().read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE).open(&readme).unwrap();
    // The previous failure remains visible until this request is processed.
    save(editor.clone());
    let wait_for_result = |accepted: &dyn Fn(&Snapshot) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let snapshot = runtime.snapshot();
            if !snapshot.busy && accepted(&snapshot) { break snapshot; }
            assert!(Instant::now() < deadline, "{} {:?}", snapshot.status, snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let failed = wait_for_result(&|snapshot| snapshot.error.as_ref().is_some_and(|error| error.contains("VNA 已保存")));
    assert_ne!(failed.source_path.as_deref(), Some(target.as_path()));
    assert!(target.exists());
    assert_eq!(std::fs::read_to_string(&readme).unwrap(), existing);
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 2);

    drop(handle);
    save(editor);
    let saved = wait_for_result(&|snapshot| snapshot.source_path.as_deref() == Some(target.as_path()));
    assert!(saved.error.is_none());
    assert_eq!(saved.notes, "draft");
    assert_eq!(std::fs::read_to_string(&readme).unwrap(), "\u{feff}001: changed outside\n002：draft\n");
}

#[test]
fn test_spectral_vna_saves_as_json_and_reopens_without_time_data() {
    use vna_formats::mat::{load_for_analysis, AnalysisSource};
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bridge = root.join("../target/format-bridge/Release/vna_formats.dll");
    assert!(bridge.is_file(), "build the release format bridge before exercising VNA archives");
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("存档.vna");
    let saved = folder.path().join("保存.json");
    let fixture = root.join("../../dsa/vna/sample.vna");
    let AnalysisSource::Legacy(dataset, _, Some(archive)) =
        load_for_analysis(&fixture, 1000., &Default::default()).unwrap() else { panic!("Missing VNA archive"); };
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = dataset.sample_rate;
    session.ai_channels = dataset.channel_names.iter().map(|name| vna_core::ChannelConfig {
        name: name.clone(), ..Default::default()
    }).collect();
    let display = serde_json::from_value(dataset.metadata["legacy_display"].clone()).unwrap();
    vna_formats::legacy_vna::write_archived_spectra(&source, &session, Some(&display), &archive).unwrap();
    let runtime = Runtime::start(Product::Test);
    runtime.request(Request::Load { path: source.clone() });
    let snapshot = wait(&runtime, |state| !state.busy && state.source_path.as_ref() == Some(&source));
    let original = snapshot.dataset.as_ref().unwrap();
    let channel_names = original.channel_names.clone();
    assert!(snapshot.frame.is_none());

    runtime.request(Request::Save { path: saved.clone(), vna_display: Some(display), notes: Some("状态确认".into()) });
    wait(&runtime, |state| !state.busy && state.source_path.as_ref() == Some(&saved));
    std::fs::remove_file(source).unwrap();
    let reopened = Runtime::start(Product::Test);
    reopened.request(Request::Load { path: saved.clone() });
    let restored = wait(&reopened, |state| !state.busy && state.source_path.as_ref() == Some(&saved));
    assert!(restored.frame.is_none());
    assert_eq!(restored.channels, channel_names);
    assert_eq!(restored.notes, "状态确认");
    let restored_data = restored.dataset.as_ref().unwrap();
    assert_eq!(original.sample_rate, restored_data.sample_rate);
    assert_eq!(original.metadata["legacy_display"], restored_data.metadata["legacy_display"]);
    assert_eq!(original.metadata["channel_calibrations"], restored_data.metadata["channel_calibrations"]);
    let raw: serde_json::Value = serde_json::from_reader(std::fs::File::open(saved).unwrap()).unwrap();
    assert_eq!(raw["measurement"]["time_data"]["channels"], serde_json::json!({}));
    assert!(raw["measurement"]["frf"]["ai0->ai1"]["imag"].is_array());

    let original: Vec<_> = snapshot.workspace.curves.iter().map(|curve| (&curve.trace, &curve.unit, &curve.data)).collect();
    let restored: Vec<_> = restored.workspace.curves.iter().map(|curve| (&curve.trace, &curve.unit, &curve.data)).collect();
    assert_eq!(original.len(), restored.len());
    for expected in original {
        assert!(restored.contains(&expected), "Missing archived trace {:?}", expected.0);
    }
}

#[test]
fn offline_vna_reexport_retains_recorded_settings_without_reconfiguring_the_session() {
    let bridge = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/format-bridge/Release/vna_formats.dll");
    if !bridge.is_file() { return; }
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("input.vna");
    let output = folder.path().join("output.vna");
    let mut session = SessionConfig::default();
    session.acquisition.processing_window = "hann".into();
    session.acquisition.averaging.count = 20;
    session.acquisition.frame_size = 1024;
    session.ai_channels.truncate(1);
    let channel = &mut session.ai_channels[0];
    channel.label = "参考力".into();
    channel.coupling = "dc".into();
    channel.full_scale = 1.4;
    channel.offset = -0.125;
    channel.iepe_enabled = true;
    channel.iepe_current_ma = 4.;
    channel.dc_removal_enabled = true;
    channel.dc_removal_configured = true;
    channel.dc_removal_cutoff_hz = 3.25;
    channel.sensitivity = 0.003;
    channel.per_eu_mode = "/mV".into();
    channel.engineering_unit = "N".into();
    let frame = Frame { sample_rate: session.acquisition.sample_rate, channel_names: vec![channel.name.clone()],
        volts: vec![(0..1024).map(|i| (i as f64 * 0.13).sin()).collect()],
        frame_index: 0, start_unix_ns: 0, metadata: Default::default() };
    vna_formats::legacy_vna::write(&source, &session, &frame, None).unwrap();
    let acquisition = Runtime::start(Product::Test);
    acquisition.request(Request::Load { path: source.clone() });
    let test_view = wait(&acquisition, |snapshot| !snapshot.busy && snapshot.dataset.is_some());
    let configuration = test_view.test_measurement_configuration.as_ref().unwrap();
    assert_eq!(configuration.ai_channels.len(), 4);
    assert!(configuration.ai_channels[1..].iter().all(|channel| !channel.enabled));
    assert_eq!(configuration.ai_channels[0].coupling, "dc");
    assert_eq!(configuration.ai_channels[0].full_scale, 1.4);
    assert_eq!(configuration.acquisition.frame_size, 1024);
    assert_eq!(configuration.acquisition.processing_window, "hann");
    assert_eq!(configuration.acquisition.averaging.count, 20);
    assert!(!configuration.acquisition.trigger.enabled);
    assert_eq!(test_view.dataset.as_ref().unwrap().values, frame.volts);

    let runtime = Runtime::start(Product::Analysis);
    runtime.request(Request::Load { path: source });
    let loaded = wait(&runtime, |snapshot| !snapshot.busy && snapshot.dataset.is_some());
    assert!(loaded.test_measurement_configuration.is_none());
    assert!(!loaded.session.ai_channels[0].iepe_enabled);
    assert!(!loaded.session.ai_channels[0].dc_removal_enabled);
    let original = loaded.dataset.unwrap();
    assert_eq!(original.metadata["legacy_recorded_channel_settings"][0]["full_scale"], 1.4);
    assert_eq!(original.metadata["legacy_recorded_channel_settings"][0]["iepe_current_ma"], 4.);
    runtime.request(Request::Save { path: output.clone(), vna_display: None, notes: None });
    wait(&runtime, |snapshot| !snapshot.busy && snapshot.status.contains("完整原始数据"));
    let restored = vna_formats::load_dataset(&output, 0.).unwrap();
    assert_eq!(restored.values, frame.volts);
    assert_eq!(restored.channel_names, ["参考力"]);
    for key in ["legacy_recorded_channel_settings", "channel_calibrations"] {
        assert_eq!(restored.metadata[key], original.metadata[key]);
    }
    assert_eq!(restored.metadata["channel_calibrations"][0]["factor"], 3.);
}

#[test]
fn vna_reexport_from_portable_project_uses_original_spectra_without_the_source_file() {
    use vna_formats::mat::{load_for_analysis, AnalysisSource};
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let bridge = root.join("../target/format-bridge/Release/vna_formats.dll");
    if !bridge.is_file() { return; }
    std::env::set_var("VNA_FORMATS_DLL", bridge);
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("原测量.vna");
    let output = folder.path().join("另存.vna");
    let project = folder.path().join("便携工程.vnaproject");
    std::fs::copy(root.join("../../dsa/vna/sample.vna"), &source).unwrap();
    let AnalysisSource::Legacy(expected, curves, Some(spectra)) =
        load_for_analysis(&source, 0., &AtomicBool::new(false)).unwrap() else { panic!("missing VNA archive") };
    assert!(curves.iter().any(|curve| curve.trace == vna_core::traces::TraceKind::Frf));
    let analysis = Runtime::start(Product::Analysis);
    analysis.request(Request::Load { path: source.clone() });
    wait(&analysis, |s| !s.busy && s.dataset.is_some());
    analysis.request(Request::SaveProject { path: project.clone(), display: Default::default(), modal_draft: None });
    wait(&analysis, |s| !s.busy && s.status == "分析工程已保存");
    std::fs::remove_file(source).unwrap();

    let restored = Runtime::start(Product::Analysis);
    restored.request(Request::Load { path: project });
    wait(&restored, |s| !s.busy && s.status == "分析工程已恢复");
    restored.request(Request::Save { path: output.clone(), vna_display: None, notes: None });
    wait(&restored, |s| !s.busy && s.status.contains("完整原始数据"));
    let AnalysisSource::Legacy(actual, actual_curves, Some(actual_spectra)) =
        load_for_analysis(&output, 0., &AtomicBool::new(false)).unwrap() else { panic!("missing re-exported spectra") };
    assert_eq!(actual.channel_names, expected.channel_names);
    assert_eq!(actual.sample_rate, expected.sample_rate);
    for (before, after) in expected.values.iter().flatten().zip(actual.values.iter().flatten()) {
        assert!((before - after).abs() <= 1e-15, "raw time data changed");
    }
    assert!(*actual_spectra == *spectra, "the VNA archive changed after reopening the portable project");
    let payload = |curves: Vec<vna_core::workspace::WorkspaceCurve>| curves.into_iter().map(|curve|
        serde_json::json!([curve.name, curve.trace, curve.unit, curve.data])).collect::<Vec<_>>();
    assert_eq!(payload(actual_curves), payload(curves));
}

#[test]
fn simulated_excitation_reaches_acquisition_and_recording_without_changing_replay() {
    let folder = tempfile::tempdir().unwrap();
    let recorded = folder.path().join("excitation");
    let runtime = runtime();
    let mut session = SessionConfig::default();
    let config = &mut session.acquisition;
    config.sample_rate = 1024.;
    config.frame_size = 128;
    config.reference_channel = "ai1".into();
    config.excitation.enabled = true;
    config.excitation.mode = "tone".into();
    config.excitation.tone_hz = 32.;
    config.excitation.amplitude = 1.5;
    config.excitation.offset = 0.25;
    let expected = vna_core::excitation::generate(&config.excitation, config.sample_rate, config.frame_size).unwrap();
    start(&runtime, session.clone(), "simulated", None, Mode::Record, Some(recorded.clone()));
    wait(&runtime, |snapshot| snapshot.samples >= 2 * expected.len() as u64);
    stop(&runtime);
    let mut recording = vna_formats::recording::RecordingReader::open(&recorded).unwrap();
    let mut reference = Vec::new();
    while reference.len() < 2 * expected.len() {
        let packet = recording.read(2 * expected.len() - reference.len()).unwrap().unwrap();
        assert_eq!(packet.channel_names[1], "ai1");
        reference.extend_from_slice(&packet.volts[1]);
    }
    assert_eq!(reference, expected.repeat(2));

    session.acquisition.excitation.tone_hz = 50.;
    start(&runtime, session, "replay", Some(&recorded), Mode::Instant, None);
    let replay = wait(&runtime, |snapshot| snapshot.samples >= expected.len() as u64 && snapshot.frame.is_some());
    assert_eq!(replay.frame.unwrap().volts[1], expected);
    wait(&runtime, |snapshot| !snapshot.running && !snapshot.busy);
}

#[test]
fn recording_settings_select_text_in_the_isolated_capture_workflow() {
    let folder = tempfile::tempdir().unwrap();
    let recorded = folder.path().join("text");
    let runtime = runtime();
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 1024.;
    session.acquisition.frame_size = 128;
    session.acquisition.recording = vna_core::RecordingConfig {
        format: vna_core::RecordingFormat::Text, segment_seconds: 0.125,
    };
    start(&runtime, session.clone(), "simulated", None, Mode::Record, Some(recorded.clone()));
    wait(&runtime, |snapshot| snapshot.samples >= 256);
    stop(&runtime);
    let mut recording = vna_formats::recording::RecordingReader::open(&recorded).unwrap();
    assert_eq!(recording.session.acquisition.recording, session.acquisition.recording);
    assert!(recorded.join("segment_0001.dat").is_file());
    assert!(recorded.join("segment_0002.dat").is_file());
    let frame = recording.read(128).unwrap().unwrap();
    assert_eq!(frame.volts.len(), 4);
    assert_eq!(frame.metadata["sample_unix_ns"].as_array().unwrap().len(), 128);

    start(&runtime, session, "replay", Some(&recorded), Mode::Instant, None);
    wait(&runtime, |snapshot| !snapshot.running && !snapshot.busy && snapshot.samples == recording.total_samples);
}

#[test]
fn closing_the_runtime_finalizes_the_recording_before_exit() {
    let folder = tempfile::tempdir().unwrap();
    let output = folder.path().join("recording");
    let runtime = runtime();
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 1024.;
    session.acquisition.frame_size = 128;
    start(&runtime, session, "simulated", None, Mode::Record, Some(output.clone()));
    let running = wait(&runtime, |snapshot| snapshot.running && snapshot.samples >= 256);

    runtime.request(Request::Shutdown);
    start(&runtime, SessionConfig::default(), "simulated", None, Mode::Instant, None);
    wait(&runtime, |_| runtime.shutdown_finished());

    let stopped = runtime.snapshot();
    assert!(!stopped.running && !stopped.busy);
    let recording = vna_formats::recording::RecordingReader::open(&output).unwrap();
    assert!(recording.total_samples >= running.samples);
    assert_eq!(recording.total_samples, stopped.samples);
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(output.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["completed"], true);
    assert!(manifest["error"].is_null());
}

#[test]
fn standalone_dat_replay_keeps_segment_time_origin_and_does_not_require_a_manifest() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("segment.dat");
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 1024.;
    session.acquisition.frame_size = 32;
    let header = serde_json::json!({
        "session": session, "channel_names": ["ai0"], "sample_rate": 1024.,
        "segment_start_sample": 128,
    });
    let mut source = format!("# Python VNA continuous DAT\n# header_json={header}\ntime_s\tunix_ns\tai0\n");
    let start_ns = 1_700_000_000_000_000_000u64;
    for index in 0..65 {
        source.push_str(&format!("{}\t{}\t{index}\n", (128 + index) as f64 / 1024.,
            start_ns + (index as f64 * 1e9 / 1024.).round() as u64));
    }
    std::fs::write(&path, source).unwrap();
    let runtime = runtime();
    start(&runtime, session, "replay", Some(&path), Mode::Instant, None);
    let completed = wait(&runtime, |snapshot| !snapshot.running && !snapshot.busy && snapshot.samples == 65);
    let frame = completed.frame.unwrap();
    assert_eq!(frame.volts[0], (32..64).map(f64::from).collect::<Vec<_>>());
    assert_eq!(frame.metadata["sample_start_index"], 32);
    assert_eq!(frame.metadata["time_origin_seconds"], 160. / 1024.);
    assert_eq!(frame.start_unix_ns, start_ns + 31_250_000);
}
#[test]
fn manual_arm_waits_rearms_and_stops_without_blocking_the_native_host(){
    let runtime=runtime();let mut session=SessionConfig::default();
    session.acquisition.sample_rate=4096.;session.acquisition.frame_size=128;
    session.acquisition.trigger.enabled=true;session.acquisition.trigger.mode="Manual Arm".into();
    session.acquisition.trigger.source="ai1".into();session.acquisition.trigger.level=0.5;
    session.acquisition.trigger.pretrigger_samples=-25;
    start(&runtime,session,"simulated",None,Mode::Average,None);
    let waiting=wait(&runtime,|s|s.running&&s.samples>=256&&s.trigger.as_ref().map_or(false,|v|v.can_arm));
    assert_eq!(waiting.average_count,0);assert!(waiting.measurement.is_none());
    runtime.request(Request::Arm);
    let first=wait(&runtime,|s|s.average_count==1&&s.trigger.as_ref().map_or(false,|v|v.can_arm));
    assert_eq!(first.frame.as_ref().unwrap().metadata["trigger_source"],"ai1");
    let idle=wait(&runtime,|s|s.samples>=first.samples+512);
    assert_eq!(idle.average_count,1);
    runtime.request(Request::Arm);
    wait(&runtime,|s|s.average_count==2);stop(&runtime);
}
#[test]
fn waiting_trigger_times_out_without_failing_or_adding_fake_average_frames(){
    let runtime=runtime();let mut session=SessionConfig::default();
    session.acquisition.sample_rate=4096.;session.acquisition.frame_size=128;
    session.acquisition.trigger.enabled=true;session.acquisition.trigger.mode="Every Frame".into();
    session.acquisition.trigger.source="ai0".into();session.acquisition.trigger.level=100.;
    session.acquisition.trigger.timeout_seconds=0.05;session.acquisition.modal.smart_hit_enabled=false;
    start(&runtime,session.clone(),"simulated",None,Mode::Average,None);
    let waiting=wait(&runtime,|s|s.running&&s.trigger.as_ref().map_or(false,|v|v.timeouts>=2));
    assert!(waiting.samples>0);assert_eq!(waiting.average_count,0);assert!(waiting.measurement.is_none());
    let progress = waiting.average_progress.unwrap();
    assert_eq!(progress.count, 0);
    assert_eq!(progress.target, session.acquisition.averaging.count);
    assert_eq!(progress.phase, AveragePhase::WaitingForTrigger);
    assert!(waiting.status.contains("等待触发"));stop(&runtime);
    let stopped = runtime.snapshot();
    assert_eq!(stopped.average_progress.unwrap().phase, AveragePhase::Incomplete);
    let report = stopped.acquisition_quality.unwrap();
    assert_eq!(report.backend, "simulated");
    assert_eq!(report.channels["ai0"].samples, stopped.samples);
    assert_eq!(report.channels["ai0"].rail_basis, "reported_hardware_limits");
    let folder=tempfile::tempdir().unwrap();let path=folder.path().join("触发参数.json");
    runtime.request(Request::SaveConfiguration{path:path.clone(),session:session.clone()});
    wait(&runtime,|s|!s.busy&&s.status=="采集参数已保存");
    assert_eq!(vna_formats::session::read_session(&path).unwrap(),session);
}
#[test]
fn isolated_replay_establishes_a_good_pair_rejects_outliers_and_applies_software_first_range(){
    let folder=tempfile::tempdir().unwrap();let path=folder.path().join("hammer.npz");
    let mut volts=vec![vec![0.;4608];4];
    for (index,gain) in [8.,2.,2.,8.,2.].into_iter().enumerate(){
        let at=128+index*768;volts[0][at]=1.;volts[1][at+3]=gain + if index == 4 { 3. } else { 0. };
        volts[2][at+5]=gain * 0.75;volts[3][at+8]=gain;
    }
    let frame=Frame{sample_rate:1024.,channel_names:(0..4).map(|i|format!("ai{i}")).collect(),volts,
        frame_index:0,start_unix_ns:0,metadata:Default::default()};
    vna_formats::write_npz(&path,&frame,None).unwrap();
    let mut session=SessionConfig::default();session.acquisition.sample_rate=1000.;session.acquisition.frame_size=512;
    session.acquisition.bandwidth_hz=400.;session.acquisition.averaging.count=3;
    session.acquisition.trigger.enabled=true;session.acquisition.trigger.source="ai0".into();
    session.acquisition.trigger.mode="Every Frame".into();session.acquisition.trigger.level=0.5;
    session.acquisition.trigger.pretrigger_samples=-10;
    let runtime=runtime();start(&runtime,session,"replay",Some(&path),Mode::Average,None);
    let complete=wait(&runtime,|s|!s.busy&&!s.running&&s.acquisition_quality.is_some());
    assert_eq!(complete.average_count,3);assert_eq!(complete.session.acquisition.sample_rate,1024.);
    assert_eq!(complete.time[0].iter().copied().fold(0.,f64::max),1.);
    let report=complete.impact.as_ref().unwrap();assert_eq!(report.attempted,5);assert_eq!(report.accepted,3);assert!(report.complete);
    assert_eq!(report.reasons["FRF 不一致"],2);
    let csv=folder.path().join("选锤记录.csv");
    runtime.request(Request::ExportImpacts{path:csv.clone()});
    wait(&runtime,|s|!s.busy&&s.status=="选锤记录已导出");
    let table=vna_formats::tables::parse_text("history",&vna_formats::tables::read_text(&csv).unwrap()).unwrap();
    assert_eq!(table.rows.len(),5);assert_eq!(table.rows[0][6].text(),"FRF 不一致");
    assert_eq!(table.rows[2][2].text(),"accepted");assert_eq!(table.rows[3][2].text(),"rejected");
    let first=complete.first_hit.unwrap();assert_eq!(first.full_scale_v,1.25);assert_eq!(first.trigger_level_v,0.35);
    assert!(!first.hardware_reconfigured);assert_eq!(complete.session.ai_channels[0].full_scale,1.25);
    let measure=complete.measurement.unwrap();
    for value in &measure.frf[1]{assert!((value.norm()-3.).abs()<1e-10);}
    for value in &measure.frf[3]{assert!((value.norm()-2.).abs()<1e-10);}
    let raw=complete.frame.unwrap();assert_eq!(raw.volts[0].iter().copied().fold(0.,f64::max),1.);
    let frame_end = raw.metadata["sample_start_index"].as_u64().unwrap() + raw.volts[0].len() as u64;
    assert!((frame_end..=4608).contains(&complete.samples));
}
#[test]
fn replay_recording_keeps_single_sample_tail_and_never_averages_a_partial_frame(){
    let folder=tempfile::tempdir().unwrap();let source=folder.path().join("tail.npz");let recorded=folder.path().join("recorded");
    let volts:Vec<Vec<_>>=(0..4).map(|channel|(0..65).map(|i|i as f64/100.+channel as f64/10.).collect()).collect();
    let frame=Frame{sample_rate:1280.,channel_names:(0..4).map(|i|format!("ai{i}")).collect(),volts:volts.clone(),
        frame_index:0,start_unix_ns:0,metadata:Default::default()};
    vna_formats::write_npz(&source,&frame,None).unwrap();
    let mut session=SessionConfig::default();session.acquisition.sample_rate=1280.;session.acquisition.frame_size=16;
    let runtime=runtime();start(&runtime,session,"replay",Some(&source),Mode::Record,Some(recorded.clone()));
    let done=wait(&runtime,|s|!s.busy&&!s.running&&s.samples==65);
    assert_eq!(done.frame.unwrap().volts[0].len(),16);assert_eq!(done.average_count,0);
    assert_eq!(done.time[0], volts[0][48..64]);
    let report = done.acquisition_quality.unwrap();
    assert_eq!(report.backend, "replay");
    assert_eq!(report.frames, 3);
    assert_eq!(report.bytes_read, 65 * 4 * 8);
    assert_eq!(report.channels.len(), 4);
    for channel in report.channels.values() {
        assert_eq!(channel.samples, 65);
        assert_eq!(channel.rail_basis, "configured_input_limits");
    }
    assert!((report.channels["ai0"].mean_v.unwrap() - 0.32).abs() < 1e-12);
    let report_file = folder.path().join("采集质量报告.json");
    vna_formats::session::write_acquisition_quality(&report_file, &report).unwrap();
    let bytes = std::fs::read(report_file).unwrap();
    let document: serde_json::Value = serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap()).unwrap();
    assert_eq!(document["format"], "python_vna_acquisition_quality");
    assert_eq!(document["channels"]["ai3"]["samples"], 65);
    let restored=vna_formats::recording::load_recording_range(&recorded,0,65,&AtomicBool::new(false),&mut|_,_|{}).unwrap();
    assert_eq!(restored.values,volts);
    let reader=vna_formats::recording::RecordingReader::open(&recorded).unwrap();
    assert_eq!(reader.total_samples,65);
}

#[test]
fn replay_dc_removal_keeps_raw_recording_and_never_filters_a_saved_capture_twice() {
    let folder = tempfile::tempdir().unwrap();
    let source = folder.path().join("raw");
    let recorded = folder.path().join("再记录");
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 1280.0;
    session.acquisition.frame_size = 64;
    session.acquisition.recording.format = vna_core::RecordingFormat::Text;
    session.ai_channels.truncate(1);
    session.ai_channels[0].dc_removal_enabled = true;
    session.ai_channels[0].dc_removal_configured = true;
    session.ai_channels[0].dc_removal_cutoff_hz = 7.0;
    let mut volts = vec![0.0; 33];
    volts.extend([2.0, 2.0, 2.25, 2.25, 1.25, 1.5, 1.75, 2.5]);
    volts.resize(65, 2.0);
    let metadata = [
        ("startup_zero_prefix".into(), serde_json::json!({
            "policy": "usb2404_all_adc_zero_v1", "channels": ["ai0"], "samples": 0, "complete": false
        })),
        ("dc_removal".into(), serde_json::json!({
            "channels": {"ai0": {"initialization": "cached_baseline_steady_state", "initial_baseline_v": 1.5}}
        })),
    ].into();
    let raw = Frame {
        sample_rate: 1280.0, channel_names: vec!["ai0".into()], volts: vec![volts.clone()],
        frame_index: 0, start_unix_ns: 0, metadata,
    };
    let mut writer = vna_formats::recording::RecordingWriter::create_from_frame(
        &source, session.clone(), &raw, None).unwrap();
    writer.write(&raw).unwrap();
    writer.finish(None).unwrap();

    let run = runtime();
    start(&run, session.clone(), "replay", Some(&source), Mode::Record, Some(recorded.clone()));
    let done = wait(&run, |view| !view.running && !view.busy && view.samples == 65);
    let capture = done.frame.unwrap();
    assert!(capture.volts[0][..33].iter().all(|value| *value == 0.0));
    assert_eq!(capture.metadata["dc_removed"], true);
    assert_eq!(capture.metadata["raw_voltage_available"], false);
    // Python 3.2.41's SciPy Butterworth/sosfilt with the archived 1.5 V baseline.
    let expected = [0.49155398405433637, 0.4749472929044265, 0.7046786352947121,
        0.6808717273336415, -0.325238854639077, -0.06847397240218478,
        0.17961634867607046, 0.9108791545774948];
    for (&measured, expected) in capture.volts[0][33..41].iter().zip(expected) {
        assert!((measured - expected).abs() < 1e-10, "{measured} versus {expected}");
    }
    let report = done.acquisition_quality.unwrap();
    let channel = &report.channels["ai0"];
    assert_eq!(channel.samples, 65);
    let raw_mean = volts.iter().sum::<f64>() / 65.0;
    assert!((channel.mean_v.unwrap() - raw_mean).abs() < 1e-12);
    let processed = channel.processed_voltage.as_ref().unwrap();
    assert_eq!(processed.samples, 65);
    assert_eq!(done.time[0], capture.volts[0]);
    // The quality report still includes the final sample, outside the complete preview frame.
    assert!((processed.last_frame_mean_v - 0.17626075635141158).abs() < 1e-10);
    assert!((processed.mean_v - raw_mean).abs() > 0.1);

    let reread = vna_formats::recording::RecordingReader::open(&recorded).unwrap().read(65).unwrap().unwrap();
    assert_eq!(reread.volts, raw.volts);
    assert_eq!(reread.metadata["dc_removed"], false);
    assert_eq!(reread.metadata["stored_data"], "raw_voltage");
    assert_eq!(reread.metadata["startup_zero_prefix"]["samples"], 33);
    assert_eq!(reread.metadata["startup_zero_prefix"]["complete"], true);
    let first_segment = recorded.join("segment_0001.dat");
    let text = std::fs::read_to_string(&first_segment).unwrap();
    let prefix_at_start: serde_json::Value = serde_json::from_str(text.lines().nth(1).unwrap()
        .strip_prefix("# header_json=").unwrap()).unwrap();
    assert_eq!(prefix_at_start["daq_provenance"]["startup_zero_prefix"]["complete"], false);
    let standalone = vna_formats::recording::RecordingReader::open(&first_segment).unwrap().read(65).unwrap().unwrap();
    assert_eq!(standalone.volts, raw.volts);
    assert_eq!(standalone.metadata["startup_zero_prefix"], reread.metadata["startup_zero_prefix"]);
    let manifest = recorded.join("manifest.json");
    start(&run, session.clone(), "replay", Some(&manifest), Mode::Instant, None);
    let replayed = wait(&run, |view| !view.busy && view.samples == 65
        && view.acquisition_quality.as_ref().is_some_and(|current| !std::sync::Arc::ptr_eq(current, &report)));
    assert_eq!(replayed.frame.unwrap().volts, capture.volts);

    let snapshot_format_available =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/format-bridge/Release/vna_formats.dll").is_file();
    let mut formats = vec!["npz", "json"];
    if snapshot_format_available { formats.extend(["vna", "h5"]); }
    for extension in formats {
        let archive = folder.path().join(format!("已去直流.{extension}"));
        run.request(Request::Save { path: archive.clone(), vna_display: None, notes: None });
        wait(&run, |view| !view.busy && archive.is_file());
        let dataset = vna_formats::load_dataset(&archive, 0.0).unwrap();
        assert_eq!(dataset.metadata["dc_removed"], true, "{extension}");
        assert_eq!(dataset.values, capture.volts, "{extension}");
        let previous = run.snapshot().acquisition_quality.unwrap();
        start(&run, session.clone(), "replay", Some(&archive), Mode::Instant, None);
        let replayed = wait(&run, |view| !view.running && !view.busy && view.samples == 64
            && view.acquisition_quality.as_ref().is_some_and(|current| !std::sync::Arc::ptr_eq(current, &previous)));
        assert_eq!(replayed.frame.unwrap().volts, capture.volts, "{extension}");
        assert!(replayed.acquisition_quality.unwrap().channels["ai0"].processed_voltage.is_none());
    }
}

#[test]
fn acquisition_defaults_are_backend_specific_and_preserve_existing_measurements() {
    use vna_ui::acquisition_defaults::{self, Settings};
    let folder = tempfile::tempdir().unwrap();
    let directory = folder.path().join("默认配置");
    let run = runtime();
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 2560.0;
    session.acquisition.frame_size = 128;
    session.notes = "本次采集工况".into();
    start(&run, session, "simulated", None, Mode::Instant, None);
    wait(&run, |view| view.frame.is_some());
    stop(&run);
    let measurement = run.snapshot().measurement.unwrap();

    let mut usb = SessionConfig::default();
    usb.acquisition.sample_rate = 6400.0;
    usb.acquisition.frame_size = 2048;
    usb.ai_channels[0].coupling = "bias".into();
    usb.notes = "旧测量备注".into();
    let display = vna_formats::project::Display {
        bottom: vna_core::traces::TraceKind::Frf,
        dark: true,
        visible_channels: vec!["ai1".into()],
        ..Default::default()
    };
    let settings = Settings { backend: "usb".into(), device: "0".into(), session: usb, display };
    run.request(Request::SaveAcquisitionDefault { directory: directory.clone(), settings: settings.clone() });
    wait(&run, |view| !view.busy && view.status == "已保存为默认配置");
    let mut ni = settings.clone();
    ni.backend = "ni".into();
    ni.device = "Dev1".into();
    ni.session.acquisition.sample_rate = 4096.0;
    acquisition_defaults::save(&directory, ni).unwrap();
    let saved = acquisition_defaults::load(&directory, Some("usb")).unwrap().unwrap();
    assert!(saved.session.notes.is_empty());
    assert!(saved.display.dark);
    assert_eq!(saved.display.visible_channels, ["ai1"]);
    assert_eq!(saved.session.acquisition.sample_rate, 6400.0);
    assert_eq!(acquisition_defaults::load(&directory, Some("ni")).unwrap().unwrap().device, "Dev1");
    assert!(acquisition_defaults::load(&directory, Some("simulated")).unwrap().is_none());

    let mut invalid = settings;
    invalid.session.ai_channels[0].name = "ai5".into();
    assert!(acquisition_defaults::save(&directory, invalid).is_err());
    assert_eq!(acquisition_defaults::load(&directory, Some("usb")).unwrap().unwrap().session.acquisition.sample_rate, 6400.0);
    run.request(Request::LoadAcquisitionDefault { directory: directory.clone(), backend: Some("usb".into()), quiet: false });
    let restored = wait(&run, |view| !view.busy && view.status == "已恢复默认采集配置");
    assert_eq!(restored.backend, "usb");
    assert_eq!(restored.restored_acquisition_default.unwrap().session.acquisition.sample_rate, 6400.0);
    assert!(std::sync::Arc::ptr_eq(&measurement, restored.measurement.as_ref().unwrap()));
    assert_eq!(restored.session.acquisition.sample_rate, 2560.0);
    assert_eq!(restored.notes, "本次采集工况");
    let capture = folder.path().join("旧测量.json");
    run.request(Request::Save { path: capture.clone(), vna_display: None, notes: None });
    wait(&run, |view| !view.busy && capture.is_file());
    let saved_config = vna_formats::session::read_session(&capture).unwrap();
    assert_eq!(saved_config.acquisition.sample_rate, 2560.0);
    assert_eq!(saved_config.notes, "本次采集工况");

    let fresh = runtime();
    fresh.request(Request::LoadAcquisitionDefault { directory, backend: None, quiet: true });
    let startup = wait(&fresh, |view| !view.busy && view.restored_acquisition_default.is_some());
    assert!(startup.measurement.is_none());
    assert_eq!(startup.samples, 0);
    assert_eq!(startup.session.acquisition.sample_rate, startup.restored_acquisition_default.unwrap().session.acquisition.sample_rate);
}

#[test]
fn multichannel_vna_measurement_retains_the_first_four_acquisition_settings() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dsa/vna/sample.vna");
    let runtime = Runtime::start(Product::Test);
    runtime.request(Request::Load { path: source.clone() });
    let loaded = wait(&runtime, |snapshot| snapshot.source_path.as_ref() == Some(&source) && !snapshot.busy);
    assert!(loaded.error.is_none(), "{:?}", loaded.error);
    assert_eq!(loaded.dataset.as_ref().unwrap().channel_names.len(), 8);
    let config = loaded.test_measurement_configuration.unwrap();
    assert_eq!(config.acquisition.sample_rate, 12800.);
    assert_eq!(config.acquisition.bandwidth_hz, 5000.);
    assert_eq!(config.acquisition.frame_size, 512);
    assert_eq!(config.ai_channels.iter().map(|channel| (channel.full_scale, channel.coupling.as_str(), channel.enabled))
        .collect::<Vec<_>>(), [(0.625, "dc", true), (2.5, "ac", true), (2.5, "ac", true), (0.625, "ac", true)]);
}

#[test]
fn legacy_default_files_restore_supported_settings_without_loading_a_measurement() {
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dsa/vna");
    let source = sources.join("default.vna");
    let run = runtime();
    run.request(Request::ImportLegacyAcquisitionDefault { path: source, backend: "simulated".into(), device: String::new() });
    let restored = wait(&run, |view| !view.busy && view.restored_acquisition_default.is_some());
    assert!(restored.dataset.is_none() && restored.measurement.is_none() && restored.samples == 0);
    let configuration = restored.restored_acquisition_default.unwrap();
    let acq = &configuration.session.acquisition;
    assert_eq!((acq.sample_rate, acq.frame_size, acq.averaging.count), (2560.0, 4096, 3));
    assert_eq!(acq.processing_window, "hann");
    assert_eq!(acq.reference_channel, "ai0");
    assert_eq!(acq.response_channels, ["ai1"]);
    assert_eq!(acq.trigger.mode, "Every Frame");
    assert!((acq.trigger.level - 3.5355339059327378).abs() < 1e-12);
    assert_eq!(acq.trigger.pretrigger_samples, -5);
    assert_eq!(configuration.session.ai_channels.iter().map(|c| c.label.as_str()).collect::<Vec<_>>(), ["f", "x", "y", "z"]);
    assert!(configuration.session.ai_channels.iter().all(|c| c.enabled && c.coupling == "bias"));
    assert_eq!(configuration.display.top, vna_core::traces::TraceKind::Time);
    assert_eq!(configuration.display.bottom, vna_core::traces::TraceKind::Frf);
    assert_eq!(configuration.display.views[1].log_axes, [true, false]);
    assert_eq!(configuration.display.views[0].x, Some([0.0, 1.599609375]));

    let legacy = vna_formats::legacy_vna::read_acquisition_settings(&sources.join("default_original.vna")).unwrap();
    assert_eq!(legacy.session.acquisition.sample_rate, 12800.0);
    assert_eq!(legacy.session.acquisition.frame_size, 512);
    assert_eq!(legacy.session.ai_channels.len(), 4);
    assert!(legacy.session.ai_channels[0].enabled && legacy.session.ai_channels[1].enabled);
    assert!(!legacy.session.ai_channels[2].enabled && !legacy.session.ai_channels[3].enabled);
    assert!(!legacy.session.acquisition.trigger.enabled);
    assert!(legacy.notices.iter().any(|notice| notice.contains("外部/AO")));

    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("损坏.vna");
    std::fs::write(&path, b"not a VNA").unwrap();
    run.request(Request::ImportLegacyAcquisitionDefault { path, backend: "usb".into(), device: "0".into() });
    let failed = wait(&run, |view| !view.busy && view.error.is_some());
    assert!(std::sync::Arc::ptr_eq(&configuration, failed.restored_acquisition_default.as_ref().unwrap()));
    assert_eq!(failed.backend, "simulated");
}

#[test]
fn ni_unqualified_ao_and_missing_device_errors_recover_cleanly_in_isolated_host() {
    let run = runtime();
    let wait_any = |predicate: &dyn Fn(&Snapshot) -> bool| -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let state = run.snapshot();
            if predicate(&state) {
                return state;
            }
            assert!(Instant::now() < deadline, "timeout: {} {:?}", state.status, state.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    // 1. Unqualified NI AO excitation must be rejected without wedging the host.
    let mut ao_session = SessionConfig::default();
    ao_session.acquisition.excitation.enabled = true;
    run.request(Request::Start {
        session: ao_session,
        backend: "ni".into(),
        device: Some("DevDoesNotExist".into()),
        profile: None,
        mode: Mode::Instant,
        record_directory: None,
    });
    let ao_failed = wait_any(&|s| !s.running && !s.busy && s.error.is_some());
    let ao_msg = ao_failed.error.as_deref().unwrap().to_string();
    assert!(
        ao_msg.contains("NI AO") || ao_msg.contains("nicaiu"),
        "unexpected NI AO error: {ao_msg}"
    );
    assert!(!ao_failed.hardware_stop_uncertain);

    // 2. Recover cleanly to simulated capture (clears previous error) and stop within 500 ms.
    let mut sim = SessionConfig::default();
    sim.acquisition.sample_rate = 2560.0;
    sim.acquisition.frame_size = 128;
    start(&run, sim.clone(), "simulated", None, Mode::Instant, None);
    let running = wait_any(&|s| s.running && s.samples >= 128 && s.error.is_none());
    assert!(running.error.is_none());
    stop(&run);

    // 3. Nonexistent NI device fails cleanly without uncertain stop state, then recovers again.
    run.request(Request::Start {
        session: SessionConfig::default(),
        backend: "ni".into(),
        device: Some("DevDoesNotExist".into()),
        profile: None,
        mode: Mode::Instant,
        record_directory: None,
    });
    let missing_failed = wait_any(&|s| !s.running && !s.busy && s.error.is_some());
    assert!(!missing_failed.hardware_stop_uncertain);

    start(&run, sim, "simulated", None, Mode::Instant, None);
    let recovered = wait_any(&|s| s.running && s.samples >= 128 && s.error.is_none());
    assert!(recovered.error.is_none());
    stop(&run);
}
