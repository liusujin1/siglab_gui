use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use vna_acquisition::Acquisition;

#[test]
fn isolated_host_processes_every_frame_and_stops_without_ui_waiting() {
    let executable = Path::new(env!("CARGO_BIN_EXE_PythonVNATest"));
    let acquisition = Acquisition::start(executable, true).unwrap();
    for sequence in 0..3 {
        let result = acquisition
            .results
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert_eq!(result.raw.sequence, sequence);
        assert_eq!(result.raw.first_sample, sequence * 2048);
        assert_eq!(result.raw.actual_sample_rate, 4096.0);
        assert_eq!(result.raw.channel_names, ["ai0", "ai1", "ai2", "ai3"]);
        assert_eq!(result.measurement.average_count, sequence + 1);
    }
    let stop = Instant::now();
    acquisition.request_stop();
    while !acquisition.is_finished() && stop.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(acquisition.is_finished(), "Host did not stop");
    acquisition
        .finished
        .recv_timeout(Duration::from_secs(1))
        .unwrap()
        .unwrap();
    assert!(
        stop.elapsed() < Duration::from_millis(500),
        "Simulated stop took {:?}",
        stop.elapsed()
    );
}

#[test]
fn repeated_host_start_stop_and_drop_cleanup_do_not_leave_busy_state() {
    for _ in 0..5 {
        let acquisition =
            Acquisition::start(Path::new(env!("CARGO_BIN_EXE_PythonVNATest")), false).unwrap();
        let frame = acquisition
            .results
            .recv_timeout(Duration::from_secs(10))
            .unwrap();
        assert_eq!(frame.measurement.average_count, 1);
        acquisition.request_stop();
        acquisition
            .finished
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
    }
}

#[test]
fn missing_host_is_reported_asynchronously_without_blocking_caller() {
    let path = std::env::temp_dir()
        .join("vna-no-such-directory")
        .join("missing-host.exe");
    let acquisition = Acquisition::start(&path, false).unwrap();
    assert!(acquisition
        .finished
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .is_err());
}
