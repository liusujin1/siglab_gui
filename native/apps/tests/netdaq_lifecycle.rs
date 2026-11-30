use std::{
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    sync::{mpsc, Arc, atomic::{AtomicBool, Ordering}},
    thread,
    time::{Duration, Instant},
};
use vna_core::SessionConfig;
use vna_ui::{Product, runtime::{Mode, Request, Runtime, Snapshot}};

fn checksum(bytes: &[u8]) -> u8 { bytes.iter().copied().fold(0, u8::wrapping_add) }

struct Fixture {
    endpoint: String,
    commands: mpsc::Receiver<(u8, Vec<u8>)>,
    control: thread::JoinHandle<()>,
    data: thread::JoinHandle<()>,
}

impl Fixture {
    fn new(profile: &Path, bad_type: bool, reject_stop: bool, start_ack_lost: bool) -> Self {
        Self::with_stream(profile, bad_type, reject_stop, start_ack_lost, None)
    }

    fn with_stream(
        profile: &Path, bad_type: bool, reject_stop: bool, start_ack_lost: bool,
        samples: Option<mpsc::Receiver<Vec<i32>>>,
    ) -> Self {
        let control = TcpListener::bind("127.0.0.1:0").unwrap();
        let data = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("127.0.0.1,{},{}", control.local_addr().unwrap().port(), data.local_addr().unwrap().port());
        let mut descriptor = [0u8; 33];
        descriptor[..3].copy_from_slice(b"!D!");
        descriptor[7] = 3;
        descriptor[32] = 13;
        let descriptor_hex = descriptor.iter().map(|byte| format!("{byte:02x}")).collect::<String>();
        let channels: Vec<_> = (0..4).map(|index| serde_json::json!({
            "wire_number": index + 1, "channel_type": 6,
            "input_mode": "voltage_single_ended_ac",
            "options": [{"full_scale_v": 10., "coupling": "ac", "coupling_index": 1, "gain_index": 2,
                "volts_per_count": 0.001 * f64::from(index + 1), "zero_count": index}],
        })).collect();
        std::fs::write(profile, serde_json::to_vec(&serde_json::json!({
            "schema_version": 1, "verified": true, "model": "Loopback test double",
            "evidence": "synthetic test data for local TCP listeners",
            "descriptor_hex": descriptor_hex, "stream_format": "packed24",
            "init_ad_payload_hex": "00000000ffffffffffffffffff",
            "divisor_offset": 0, "max_sample_rate": 64000., "channels": channels
        })).unwrap()).unwrap();
        let (sender, commands) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_control = stopped.clone();
        let control = thread::spawn(move || {
            'connections: loop {
                let (mut stream, _) = control.accept().unwrap();
                stream.set_nodelay(true).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                loop {
                    let mut head = [0; 3];
                    if stream.read_exact(&mut head).is_err() { break 'connections; }
                    let length = usize::from(head[2]);
                    let mut rest = vec![0; length - 3 + length % 2];
                    stream.read_exact(&mut rest).unwrap();
                    let payload = rest[..length - 5].to_vec();
                    assert_eq!(rest[length - 5], checksum(&head).wrapping_add(checksum(&payload)));
                    assert_eq!(rest[length - 4], 13);
                    sender.send((head[1], payload.clone())).unwrap();
                    let code = head[1];
                    let mut reply = match code {
                        b'D' => descriptor.to_vec(),
                        b'V' => vec![b'!', b'V', 7, 2, 0],
                        b'A' => vec![b'!', b'A', 8, payload[0], if bad_type && payload[0] == 2 { 7 } else { 6 }, 1],
                        b'B' => vec![b'!', b'B', 8, payload[0], 0xaa, 0b1111_0000],
                        b'S' if start_ack_lost => continue 'connections,
                        _ => vec![b'!', if code == b'P' && reject_stop { b'C' } else { code }, b'O', b'K'],
                    };
                    if code != b'D' { reply.extend([checksum(&reply), 13]); }
                    stream.write_all(&reply[..2]).unwrap();
                    stream.write_all(&reply[2..]).unwrap();
                    if code == b'P' { break 'connections; }
                }
            }
            stopped_control.store(true, Ordering::Release);
        });
        let data = thread::spawn(move || {
            data.set_nonblocking(true).unwrap();
            let mut stream = loop {
                match data.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        if stopped.load(Ordering::Acquire) { return; }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            if start_ack_lost {
                let start = Instant::now();
                while !stopped.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(5) {
                    thread::sleep(Duration::from_millis(2));
                }
                return;
            }
            if let Some(samples) = samples {
                while !stopped.load(Ordering::Acquire) {
                    match samples.recv_timeout(Duration::from_millis(10)) {
                        Ok(counts) => write_packed24(&mut stream, &counts),
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => return,
                    }
                }
                return;
            }
            write_packed24(&mut stream, &[i32::MIN >> 8, -1, 0, 0x7f_ffff].repeat(8));
            let start = Instant::now();
            while !stopped.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(5) {
                thread::sleep(Duration::from_millis(2));
            }
        });
        Self { endpoint, commands, control, data }
    }

    fn wait(self) -> Vec<(u8, Vec<u8>)> {
        self.control.join().unwrap();
        self.data.join().unwrap();
        self.commands.into_iter().collect()
    }
}

fn write_packed24(stream: &mut impl Write, counts: &[i32]) {
    // A hardware packet may split a multi-channel sample.
    for chunk in counts.chunks(5) {
        let mut packet = 0xffff_aaaau32.to_le_bytes().to_vec();
        packet.extend(((chunk.len() * 3) as u16).to_le_bytes());
        for count in chunk {
            packet.extend_from_slice(&count.to_le_bytes()[..3]);
        }
        stream.write_all(&packet[..4]).unwrap();
        stream.write_all(&packet[4..]).unwrap();
    }
}

fn exercise(
    fixture: &Fixture, profile: &Path, record_directory: Option<PathBuf>,
) -> Runtime {
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 3000.;
    session.acquisition.frame_size = 4;
    session.ai_channels.swap(0, 3);
    session.ai_channels[2].enabled = false;
    let mode = if record_directory.is_some() { Mode::Record } else { Mode::Instant };
    start(fixture, profile, session, mode, record_directory)
}

fn start(fixture: &Fixture, profile: &Path, session: SessionConfig, mode: Mode, record_directory: Option<PathBuf>) -> Runtime {
    let runtime = Runtime::with_host_executable(Product::Test, Some(PathBuf::from(env!("CARGO_BIN_EXE_VNATest"))));
    runtime.request(Request::Start { session, backend: "netdaq".into(), device: Some(fixture.endpoint.clone()),
        profile: Some(profile.to_string_lossy().into_owned()), mode, record_directory });
    runtime
}

fn wait(runtime: &Runtime, ready: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = runtime.snapshot();
        if ready(&state) { return state; }
        assert!(Instant::now() < deadline, "{} {:?}", state.status, state.error);
        thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn packed_tcp_recording_preserves_rate_order_and_counts_and_stops_during_idle_read() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("fixture.json");
    let recorded = directory.path().join("recorded");
    let fixture = Fixture::new(&profile, false, false, false);
    let runtime = exercise(&fixture, &profile, Some(recorded.clone()));
    let state = wait(&runtime, |state| state.samples >= 8 || state.error.is_some());
    assert!(state.error.is_none(), "{:?}", state.error);
    assert_eq!(state.hardware_connection("netdaq", &fixture.endpoint), Some(true));
    let stopping = Instant::now();
    runtime.request(Request::Stop);
    let idle = wait(&runtime, |state| !state.running && !state.busy && state.status == "已停止");
    assert_eq!(idle.hardware_connection("netdaq", &fixture.endpoint), Some(true));
    assert!(stopping.elapsed() < Duration::from_millis(500));
    let mut reader = vna_formats::recording::RecordingReader::open(&recorded).unwrap();
    let frame = reader.read(8).unwrap().unwrap();
    assert_eq!(frame.sample_rate, 64000. / 21.);
    assert_eq!(frame.channel_names, ["ai3", "ai1", "ai0"]);
    assert_eq!(frame.volts[0], vec![(0x7f_ffff as f64 - 3.) * 0.004; 8]);
    assert_eq!(frame.volts[1], vec![-0.004; 8]);
    assert_eq!(frame.volts[2], vec![-8388.608; 8]);
    let commands = fixture.wait();
    assert_eq!(commands.last().unwrap().0, b'P');
    assert_eq!(commands.iter().find(|v| v.0 == b'C').unwrap().1, [4, 0b1111_1001]);
    let setup = &commands.iter().find(|v| v.0 == b'I').unwrap().1;
    assert_eq!(&setup[..4], &(21u32.to_le_bytes()));
    assert_eq!(&setup[4..], &[255; 9]);
}

fn trigger_session(mode: &str) -> SessionConfig {
    let mut session = SessionConfig::default();
    session.acquisition.sample_rate = 3000.;
    session.acquisition.frame_size = 256;
    session.acquisition.averaging.count = 3;
    session.acquisition.modal.smart_hit_auto_range_enabled = false;
    session.acquisition.modal.smart_hit_enabled = false;
    let trigger = &mut session.acquisition.trigger;
    trigger.enabled = true;
    trigger.mode = mode.into();
    trigger.source = "ai1".into();
    trigger.level = 1.;
    trigger.pretrigger_samples = -25;
    trigger.timeout_seconds = 0.05;
    session
}

#[test]
fn software_trigger_arms_and_captures_pretrigger_across_short_tcp_reads() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("fixture.json");
    let (send, samples) = mpsc::channel();
    let fixture = Fixture::with_stream(&profile, false, false, false, Some(samples));
    let runtime = start(&fixture, &profile, trigger_session("Manual Arm"), Mode::Average, None);
    send.send([0, 1, 2, 3].repeat(304)).unwrap();
    let disarmed = wait(&runtime, |state| state.samples == 304 && state.trigger.as_ref().is_some_and(|report| report.can_arm));
    assert_eq!(disarmed.average_count, 0);
    runtime.request(Request::Arm);
    let waiting = wait(&runtime, |state| state.trigger.as_ref().is_some_and(|report| report.timeouts > 0));
    assert!(waiting.running && waiting.error.is_none());
    assert_eq!(waiting.average_count, 0);
    assert!(waiting.measurement.is_none());

    let mut signal = [0, 1, 2, 3].repeat(304);
    signal[1] = -999; // -2 V on ai1 at sample 304, at the next raw block boundary.
    send.send(signal).unwrap();
    let captured = wait(&runtime, |state| state.samples == 608 && state.average_count == 1);
    let frame = captured.frame.as_ref().unwrap();
    assert_eq!(frame.sample_rate, 64000. / 21.);
    assert_eq!(frame.channel_names, ["ai0", "ai1", "ai2", "ai3"]);
    assert_eq!(frame.metadata["trigger_source"], "ai1");
    assert_eq!(frame.metadata["trigger_sample_index"], 304);
    assert_eq!(frame.metadata["sample_start_index"], 240);
    assert_eq!(frame.metadata["trigger_delay_samples"], -64);
    let mut expected = vec![0.; 256];
    expected[64] = -2.;
    assert_eq!(frame.volts[1], expected);
    assert!(captured.trigger.unwrap().can_arm);

    let stopping = Instant::now();
    runtime.request(Request::Stop);
    let stopped = wait(&runtime, |state| !state.running && !state.busy);
    assert!(stopping.elapsed() < Duration::from_millis(500));
    assert!(stopped.error.is_none());
    assert_eq!((stopped.samples, stopped.average_count), (608, 1));
    assert_eq!(fixture.wait().last().unwrap().0, b'P');
}

#[test]
fn transport_disconnect_while_waiting_is_an_error_and_stops_the_device() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("fixture.json");
    let (send, samples) = mpsc::channel();
    let fixture = Fixture::with_stream(&profile, false, false, false, Some(samples));
    let runtime = start(&fixture, &profile, trigger_session("Every Frame"), Mode::Average, None);
    send.send([0, 1, 2, 3].repeat(152)).unwrap();
    wait(&runtime, |state| state.samples == 152 && state.trigger.as_ref().is_some_and(|report| report.timeouts > 0));
    drop(send);
    let failed = wait(&runtime, |state| !state.running && state.error.is_some());
    assert!(failed.error.as_deref().unwrap().contains("断开连接"));
    assert_eq!((failed.samples, failed.average_count), (152, 0));
    assert_eq!(failed.hardware_connection("netdaq", &fixture.endpoint), Some(false));
    assert!(!failed.hardware_stop_uncertain);
    assert_eq!(fixture.wait().last().unwrap().0, b'P');
}

#[test]
fn failed_preflight_writes_no_settings_and_unconfirmed_stop_is_reported() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("fixture.json");
    let fixture = Fixture::new(&profile, true, false, false);
    let runtime = exercise(&fixture, &profile, None);
    let state = wait(&runtime, |state| state.error.is_some());
    assert!(state.error.unwrap().contains("设备类型"));
    assert!(fixture.wait().iter().all(|v| matches!(v.0, b'D' | b'A' | b'B')));

    let fixture = Fixture::new(&profile, false, true, true);
    let runtime = exercise(&fixture, &profile, None);
    let state = wait(&runtime, |state| state.error.is_some());
    assert_eq!(state.hardware_connection("netdaq", &fixture.endpoint), Some(false));
    assert!(state.error.unwrap().contains("设备停止状态未确认"));
    let commands = fixture.wait();
    assert_eq!(commands[commands.len()-2].0, b'S');
    assert_eq!(commands.last().unwrap().0, b'P');
}

#[test]
fn read_only_probe_reports_firmware_and_selected_channel_configurations() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&directory.path().join("unused.json"), false, false, false);
    let runtime = Runtime::with_host_executable(Product::Test, Some(PathBuf::from(env!("CARGO_BIN_EXE_VNATest"))));
    let device = format!("{},0.5", fixture.endpoint);
    runtime.request(Request::ProbeNetDaq { device: device.clone(), channels: vec![4, 1] });
    let state = wait(&runtime, |state| !state.busy && state.status.starts_with("NetDAQ 设备描述"));
    let report = state.netdaq_probe.as_ref().unwrap();
    assert!(report.descriptor_hex.ends_with("0d"));
    assert_eq!(report.firmware_hex, "2156070200800d");
    assert_eq!(report.channels.keys().copied().collect::<Vec<_>>(), [1, 4]);
    assert_eq!(report.channels[&4].channel_type, 6);
    assert_eq!(report.channels[&4].config_bytes, 1);
    assert_eq!(report.channels[&4].current_configuration_hex, "aaf0");
    assert_eq!(state.hardware_connection("netdaq", &device), Some(true));
    assert_eq!(state.hardware_connection("netdaq", "127.0.0.1:1"), None);
    assert_eq!(fixture.wait(), vec![
        (b'D', vec![]), (b'V', vec![]),
        (b'A', vec![4]), (b'B', vec![4]), (b'A', vec![1]), (b'B', vec![1]),
    ]);
}

#[test]
fn cancelling_silent_descriptor_query_releases_the_host_and_allows_retry() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let device = format!("127.0.0.1,{},60003,10", listener.local_addr().unwrap().port());
    let (ready, waiting) = mpsc::channel();
    let peer = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut request = [0; 6];
        stream.read_exact(&mut request).unwrap();
        assert_eq!(&request[..3], b"!D\x05");
        ready.send(()).unwrap();
        match stream.read(&mut request) {
            Ok(0) => {},
            Err(error) if matches!(error.kind(), std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted) => {},
            other => panic!("Expected cancelled probe to disconnect, got {other:?}"),
        }
    });
    let runtime = Runtime::with_host_executable(Product::Test, Some(PathBuf::from(env!("CARGO_BIN_EXE_VNATest"))));
    runtime.request(Request::ProbeNetDaq { device, channels: vec![1] });
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    runtime.request(Request::Stop);
    let cancelled = wait(&runtime, |state| !state.busy && state.device_query_revision == 1);
    assert_eq!(cancelled.status, "已取消设备查询");
    assert!(cancelled.netdaq_probe.is_none());
    peer.join().unwrap();

    let directory = tempfile::tempdir().unwrap();
    let fixture = Fixture::new(&directory.path().join("retry.json"), false, false, false);
    runtime.request(Request::ProbeNetDaq { device: fixture.endpoint.clone(), channels: vec![] });
    let retried = wait(&runtime, |state| !state.busy && state.device_query_revision == 2);
    assert!(retried.netdaq_probe.unwrap().channels.is_empty());
    assert_eq!(fixture.wait(), vec![(b'D', vec![]), (b'V', vec![])]);
}
