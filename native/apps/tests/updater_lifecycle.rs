use std::{
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use vna_core::SessionConfig;
use vna_formats::updater::{
    self, create_zip_archive, launch_updater, LaunchOptions, UPDATE_LOCK_NAME, UPDATE_LOG_NAME,
    UPDATE_REMOVED_FILES_NAME, UPDATER_EXE_NAME,
};
use vna_ui::{
    runtime::{Mode, Request, Runtime, Snapshot},
    Product,
};

fn make_zip(path: &Path, entries: &[(&str, &[u8])]) -> String {
    create_zip_archive(path, entries).unwrap()
}

fn file_uri(path: &Path) -> String {
    let canon = fs::canonicalize(path).unwrap();
    let text = canon.to_string_lossy();
    let stripped = text.strip_prefix(r"\\?\").unwrap_or(&text);
    format!("file:///{}", stripped.replace('\\', "/"))
}

fn updater_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_VNAUpdater"))
}

fn wait_for(runtime: &Runtime, predicate: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let snap = runtime.snapshot();
        if predicate(&snap) {
            return snap;
        }
        assert!(
            Instant::now() < deadline,
            "runtime wait timeout: status={} error={:?}",
            snap.status,
            snap.error
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn standalone_updater_executes_cross_version_full_and_incremental_over_http_and_isolates_self_update() {
    let tmp = tempfile::tempdir().unwrap();
    let target = tmp.path().join("install");
    fs::create_dir_all(&target).unwrap();

    // Place current updater + dummy app + obsolete file in target directory.
    let installed_updater = target.join(UPDATER_EXE_NAME);
    fs::copy(updater_bin(), &installed_updater).unwrap();
    fs::write(target.join("VERSION.txt"), "0.94.0").unwrap();
    fs::write(target.join("obsolete.dll"), "old-dll").unwrap();
    fs::write(
        target.join("update_config.json"),
        serde_json::json!({
            "manifest_url": "http://127.0.0.1/placeholder",
            "channel": "native-extended-preview"
        })
        .to_string(),
    )
    .unwrap();

    // Build full ZIP (cross-version fallback from 0.94.0 -> 0.96.0) that also updates PythonVNAUpdater.exe!
    let full_zip = tmp.path().join("PythonVNA_Native_Extended_Preview_v0.96.0.zip");
    let full_sha = make_zip(
        &full_zip,
        &[
            ("PythonVNA_Native_Extended_Preview_v0.96.0/VERSION.txt", b"0.96.0-full"),
            ("PythonVNA_Native_Extended_Preview_v0.96.0/UPDATE_REMOVED_FILES.txt", b"obsolete.dll\n"),
            ("PythonVNA_Native_Extended_Preview_v0.96.0/UPDATE_INFO.txt", b"do-not-copy"),
            ("PythonVNA_Native_Extended_Preview_v0.96.0/VIanalysis.exe", b"v0.96.0-analysis"),
            ("PythonVNA_Native_Extended_Preview_v0.96.0/VNAUpdater.exe", b"updated-updater-payload"),
        ],
    );
    let full_bytes = fs::read(&full_zip).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let manifest_json = serde_json::json!({
        "latest": "0.96.0",
        "channel": "native-extended-preview",
        "full": {
            "url": "PythonVNA_Native_Extended_Preview_v0.96.0.zip",
            "sha256": full_sha,
            "size": full_bytes.len(),
            "archive_type": "zip"
        },
        "updates": [{
            "from": "0.95.0",
            "to": "0.96.0",
            "url": "inc_095_to_096.zip",
            "sha256": "0".repeat(64),
            "size": 10,
            "archive_type": "zip"
        }]
    })
    .to_string();

    let server = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req = [0u8; 2048];
            let n = stream.read(&mut req).unwrap();
            let req_text = String::from_utf8_lossy(&req[..n]);
            let (ct, body): (&str, &[u8]) = if req_text.contains("GET /manifest.json") {
                ("application/json", manifest_json.as_bytes())
            } else {
                ("application/zip", &full_bytes)
            };
            let hdr = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(hdr.as_bytes()).unwrap();
            stream.write_all(body).unwrap();
        }
    });

    // Launch isolated runner (copies PythonVNAUpdater.exe to temp dir as PythonVNAUpdaterRunner.exe),
    // waits for --ready-file handshake, and allows replacing PythonVNAUpdater.exe itself inside target!
    launch_updater(&LaunchOptions {
        manifest_url: format!("http://{addr}/manifest.json"),
        current_version: "0.94.0".into(),
        target_dir: target.clone(),
        restart_executable: String::new(),
        ready_timeout: Duration::from_secs(15),
        isolate_runner: true,
        no_dialog: true,
        wait_seconds: 0.1,
    })
    .unwrap();

    // Wait for background isolated runner to finish applying the update and writing UPDATE_LOG.txt.
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let log_done = fs::read_to_string(target.join(UPDATE_LOG_NAME))
            .ok()
            .is_some_and(|text| text.contains("0.96.0"));
        if log_done && !target.join(UPDATE_LOCK_NAME).exists() {
            break;
        }
        assert!(Instant::now() < deadline, "isolated updater did not finish in time");
        thread::sleep(Duration::from_millis(25));
    }
    server.join().unwrap();

    assert_eq!(fs::read_to_string(target.join("VIanalysis.exe")).unwrap(), "v0.96.0-analysis");
    assert_eq!(fs::read_to_string(&installed_updater).unwrap(), "updated-updater-payload");
    assert!(!target.join("obsolete.dll").exists());
    assert!(!target.join("UPDATE_INFO.txt").exists());
    assert!(fs::read_to_string(target.join(UPDATE_LOG_NAME)).unwrap().contains("0.96.0"));

    // Now test incremental ZIP directly via updater binary (0.96.0 -> 0.96.1) + residual lock rejection.
    let inc_zip = tmp.path().join("inc_096_to_0961.zip");
    let inc_sha = make_zip(
        &inc_zip,
        &[
            ("VERSION.txt", b"0.96.1-inc"),
            (UPDATE_REMOVED_FILES_NAME, b"VIanalysis.exe\n"),
        ],
    );
    let inc_manifest = tmp.path().join("inc_manifest.json");
    fs::write(
        &inc_manifest,
        serde_json::json!({
            "latest": "0.96.1",
            "updates": [{
                "from": "0.96.0",
                "to": "0.96.1",
                "url": file_uri(&inc_zip),
                "sha256": inc_sha,
                "size": fs::metadata(&inc_zip).unwrap().len(),
                "archive_type": "zip"
            }]
        })
        .to_string(),
    )
    .unwrap();

    // Residual lock must block second client cleanly (exit code 1) and preserve existing files.
    let lock = target.join(UPDATE_LOCK_NAME);
    fs::write(&lock, "stale-client").unwrap();
    let blocked = Command::new(updater_bin())
        .args([
            "--manifest-url",
            &file_uri(&inc_manifest),
            "--current-version",
            "0.96.0",
            "--target-dir",
            &target.to_string_lossy(),
            "--wait-seconds",
            "0",
            "--no-dialog",
        ])
        .status()
        .unwrap();
    assert_eq!(blocked.code(), Some(1));
    assert_eq!(fs::read_to_string(target.join("VERSION.txt")).unwrap(), "0.96.0-full");
    assert_eq!(fs::read_to_string(&lock).unwrap(), "stale-client");
    fs::remove_file(&lock).unwrap();

    // After clearing lock, incremental ZIP applies cleanly.
    let ok = Command::new(updater_bin())
        .args([
            "--manifest-url",
            &file_uri(&inc_manifest),
            "--current-version",
            "0.96.0",
            "--target-dir",
            &target.to_string_lossy(),
            "--wait-seconds",
            "0",
            "--no-dialog",
        ])
        .status()
        .unwrap();
    assert_eq!(ok.code(), Some(0));
    assert_eq!(fs::read_to_string(target.join("VERSION.txt")).unwrap(), "0.96.1-inc");
    assert!(!target.join("VIanalysis.exe").exists());
}

#[test]
fn recording_cancel_update_keeps_state_and_confirm_stops_recording_before_launching_updater() {
    let tmp = tempfile::tempdir().unwrap();
    let record_dir = tmp.path().join("rec");
    let install_dir = tmp.path().join("suite");
    fs::create_dir_all(&install_dir).unwrap();
    fs::copy(updater_bin(), install_dir.join(UPDATER_EXE_NAME)).unwrap();
    fs::write(install_dir.join("VERSION.txt"), "0.95.0").unwrap();

    let inc_zip = tmp.path().join("patch.zip");
    let inc_sha = make_zip(&inc_zip, &[("VERSION.txt", b"0.95.1")]);
    let manifest_path = tmp.path().join("manifest.json");
    fs::write(
        &manifest_path,
        serde_json::json!({
            "latest": "0.95.1",
            "updates": [{
                "from": "0.95.0",
                "to": "0.95.1",
                "url": file_uri(&inc_zip),
                "sha256": inc_sha,
                "size": fs::metadata(&inc_zip).unwrap().len(),
                "archive_type": "zip"
            }]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        install_dir.join("update_config.json"),
        serde_json::json!({
            "manifest_url": file_uri(&manifest_path),
            "channel": "native-extended-preview"
        })
        .to_string(),
    )
    .unwrap();

    // Start live simulated continuous recording via real PythonVNATest host executable.
    let runtime = Runtime::with_host_executable(
        Product::Test,
        Some(PathBuf::from(env!("CARGO_BIN_EXE_VNATest"))),
    );
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 2560.0;
    session.acquisition.frame_size = 128;
    runtime.request(Request::Start {
        session,
        backend: "simulated".into(),
        device: None,
        profile: None,
        mode: Mode::Record,
        record_directory: Some(record_dir.clone()),
    });
    let active = wait_for(&runtime, |s| s.running && s.samples >= 256);
    assert!(active.error.is_none());

    // 1. Check update while recording is running -> find available update -> user CANCELS.
    let settings = updater::load_update_settings(&install_dir).unwrap().unwrap();
    let manifest = updater::fetch_manifest(&settings.manifest_url, 8_000, &AtomicBool::new(false)).unwrap();
    let decision = updater::select_update(&manifest, "0.95.0", &settings.manifest_url, true).unwrap();
    assert!(decision.available);

    // Cancelling update does not touch acquisition/recording: samples keep advancing!
    let still_running = wait_for(&runtime, |s| s.running && s.samples > active.samples + 128);
    assert!(still_running.running && still_running.error.is_none());

    // 2. User CONFIRMS update: first stop acquisition & seal recording via Request::Shutdown!
    runtime.request(Request::Shutdown);
    let shutdown_deadline = Instant::now() + Duration::from_secs(10);
    while !runtime.shutdown_finished() {
        assert!(Instant::now() < shutdown_deadline, "shutdown timed out before updater launch");
        thread::sleep(Duration::from_millis(10));
    }

    // Verify recording manifest is cleanly sealed (`completed: true`) and readable BEFORE launching updater!
    let manifest_text = fs::read_to_string(record_dir.join("manifest.json")).unwrap();
    let rec_manifest: serde_json::Value = serde_json::from_str(&manifest_text).unwrap();
    assert_eq!(rec_manifest["completed"], serde_json::json!(true));
    let mut reader = vna_formats::recording::RecordingReader::open(&record_dir).unwrap();
    let recorded = reader.read(256).unwrap().unwrap();
    assert_eq!(recorded.volts[0].len(), 256);

    // Now launch isolated updater cleanly (simulating post-shutdown handover).
    launch_updater(&LaunchOptions {
        manifest_url: settings.manifest_url,
        current_version: "0.95.0".into(),
        target_dir: install_dir.clone(),
        restart_executable: String::new(),
        ready_timeout: Duration::from_secs(15),
        isolate_runner: true,
        no_dialog: true,
        wait_seconds: 0.0,
    })
    .unwrap();

    let apply_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if fs::read_to_string(install_dir.join("VERSION.txt")).ok().as_deref() == Some("0.95.1")
            && !install_dir.join(UPDATE_LOCK_NAME).exists()
        {
            break;
        }
        assert!(Instant::now() < apply_deadline, "update did not finish");
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(fs::read_to_string(install_dir.join("VERSION.txt")).unwrap(), "0.95.1");
}
