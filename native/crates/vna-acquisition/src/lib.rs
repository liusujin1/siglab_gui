pub mod protocol;
#[cfg(windows)]
pub mod qualification;

use std::{
    collections::BTreeMap,
    f64::consts::PI,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, TrySendError},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use vna_core::RawFrame;
use vna_dsp::{Measurement, Processor, Window};

pub const SAMPLE_RATE: f64 = 4096.0;
pub const FRAME_SIZE: usize = 2048;

pub fn simulated_frame(sequence: u64, size: usize) -> Result<RawFrame, String> {
    if !(2..=vna_core::MAX_FRAME_VALUES / 4).contains(&size) {
        return Err("Invalid simulation frame size".into());
    }
    let first_sample = sequence
        .checked_mul(size as u64)
        .ok_or("Simulation sample index overflow")?;
    let frame = RawFrame {
        actual_sample_rate: SAMPLE_RATE,
        sequence,
        first_sample,
        channel_names: (0..4).map(|ch| format!("ai{ch}")).collect(),
        volts: (0..4)
            .map(|ch| {
                (0..size)
                    .map(|i| {
                        let time = (first_sample + i as u64) as f64 / SAMPLE_RATE;
                        let phase = 2.0 * PI * (48.0 + ch as f64 * 24.0) * time + ch as f64 * 0.3;
                        (1.0 - ch as f64 * 0.12) * (phase.sin() + 0.15 * (2.0 * phase).sin())
                    })
                    .collect()
            })
            .collect(),
        metadata: BTreeMap::from([
            ("source".into(), "simulated".into()),
            ("device_continuity_verified".into(), "false".into()),
        ]),
    };
    frame.validate()?;
    Ok(frame)
}

/// Executed only by PythonVNATest --acquisition-host; no UI or Python process.
pub fn host() -> Result<(), String> {
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut writer = stdout.lock();
    let mut sequence = 0;
    loop {
        let mut line = String::new();
        (&mut reader)
            .take(32)
            .read_line(&mut line)
            .map_err(|e| e.to_string())?;
        match line.as_str() {
            "" | "VNAIPC01 QUIT\n" => break,
            "VNAIPC01 NEXT\n" => {
                protocol::write_frame(&mut writer, &simulated_frame(sequence, FRAME_SIZE)?)?;
                sequence += 1;
            }
            _ => return Err("Unsupported acquisition host command".into()),
        }
    }
    Ok(())
}

pub struct ProcessedFrame {
    pub raw: RawFrame,
    pub measurement: Measurement,
}

pub struct Acquisition {
    pub results: Receiver<ProcessedFrame>,
    pub finished: Receiver<Result<(), String>>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Acquisition {
    pub fn start(executable: &Path, average: bool) -> Result<Self, String> {
        let executable = executable.to_path_buf();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (results_tx, results) = mpsc::sync_channel(2);
        let (finish_tx, finished) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("vna-processing".into())
            .spawn(move || {
                let result = run_session(&executable, average, flag.clone(), results_tx);
                let _ = finish_tx.send(if flag.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    result
                });
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            results,
            finished,
            stop,
            worker: Some(worker),
        })
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub fn is_finished(&self) -> bool {
        self.worker
            .as_ref()
            .map(|w| w.is_finished())
            .unwrap_or(true)
    }
}

fn run_session(
    executable: &Path,
    average: bool,
    flag: Arc<AtomicBool>,
    results_tx: mpsc::SyncSender<ProcessedFrame>,
) -> Result<(), String> {
    if flag.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut command = Command::new(executable);
    command
        .arg("--acquisition-host")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().map_err(|e| e.to_string())?;
    let mut input = child.stdin.take().ok_or("Host stdin is unavailable")?;
    let mut output = BufReader::new(child.stdout.take().ok_or("Host stdout is unavailable")?);
    let alive = Arc::new(AtomicBool::new(true));
    let alive_monitor = alive.clone();
    let monitor_stop = flag.clone();
    let clock = Instant::now();
    // Allow executable loading from SMB before the first protocol reply.
    let progress = Arc::new(AtomicU64::new(30_000));
    let progress_monitor = progress.clone();
    // This thread owns the process and can terminate a blocked protocol read.
    let monitor = thread::spawn(move || loop {
        if !alive_monitor.load(Ordering::Acquire)
            || monitor_stop.load(Ordering::Acquire)
            || clock.elapsed().as_millis() as u64 > progress_monitor.load(Ordering::Acquire)
        {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    });
    let result = (|| {
        let mut processor = None;
        while !flag.load(Ordering::Acquire) {
            let started = Instant::now();
            input
                .write_all(b"VNAIPC01 NEXT\n")
                .map_err(|e| e.to_string())?;
            input.flush().map_err(|e| e.to_string())?;
            let raw = protocol::read_frame(&mut output)?;
            progress.store(clock.elapsed().as_millis() as u64 + 5000, Ordering::Release);
            if processor.is_none() {
                processor = Some(Processor::new(&raw, Window::HannPeriodic)?);
            }
            let measurement = processor.as_mut().unwrap().process(&raw, average)?;
            // Only display delivery may drop frames; every received frame was processed.
            match results_tx.try_send(ProcessedFrame { raw, measurement }) {
                Ok(()) | Err(TrySendError::Full(_)) => {}
                Err(TrySendError::Disconnected(_)) => break,
            }
            while started.elapsed() < Duration::from_millis(500) && !flag.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(5));
            }
        }
        Ok(())
    })();
    alive.store(false, Ordering::Release);
    let _ = monitor.join();
    result
}

impl Drop for Acquisition {
    fn drop(&mut self) {
        self.request_stop();
        // Joining is safe only after the UI has observed completion.
        if self.is_finished() {
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }
}
