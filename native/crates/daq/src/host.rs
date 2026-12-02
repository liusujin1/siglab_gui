use crate::Backend;
use std::{io, sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc}, thread::JoinHandle, time::Duration};
use vna_core::{protocol::{self, Command, Event}, Error, Frame, Result};

// A USB frame is about 25 ms. Keep roughly 1.6 s available while the pipe or disk stalls.
const USB_OUTPUT_FRAMES: usize = 64;

enum OutputMessage {
    Event(Event),
    Frame(Frame),
}

impl OutputMessage {
    fn write(self, output: &mut impl io::Write) -> Result<()> {
        match self {
            Self::Event(event) => protocol::write_message(output, &event),
            Self::Frame(frame) => {
                protocol::write_message(output, &Event::Data)?;
                protocol::write_frame(output, &frame)
            }
        }
    }
}

#[derive(Default)]
struct HostOutput {
    usb: Option<(mpsc::SyncSender<OutputMessage>, JoinHandle<Result<()>>)>,
}

impl HostOutput {
    fn configure(&mut self, usb: bool) -> Result<()> {
        if usb && self.usb.is_none() {
            let (sender, receiver) = mpsc::sync_channel::<OutputMessage>(USB_OUTPUT_FRAMES);
            let worker = std::thread::spawn(move || {
                let mut output = io::stdout().lock();
                for message in receiver {
                    message.write(&mut output)?;
                }
                Ok(())
            });
            self.usb = Some((sender, worker));
        } else if !usb {
            self.finish()?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<()> {
        if let Some((sender, worker)) = self.usb.take() {
            drop(sender);
            worker.join().map_err(|_| Error::Backend("USB 数据输出线程异常退出".into()))??;
        }
        Ok(())
    }

    fn event(&mut self, event: Event) -> Result<()> {
        let message = OutputMessage::Event(event);
        if let Some((sender, _)) = &self.usb {
            sender.send(message).map_err(|_| Error::Backend("USB 数据输出已断开".into()))
        } else {
            message.write(&mut io::stdout().lock())
        }
    }

    fn frame(&mut self, frame: Frame) -> Result<()> {
        let Some((sender, _)) = &self.usb else {
            return OutputMessage::Frame(frame).write(&mut io::stdout().lock());
        };
        match sender.try_send(OutputMessage::Frame(frame)) {
            Ok(()) => Ok(()),
            Err(mpsc::TrySendError::Full(OutputMessage::Frame(frame))) => {
                let sample = frame.metadata.get("sample_start_index").and_then(serde_json::Value::as_u64);
                let position = sample.map_or_else(|| format!("帧 {}", frame.frame_index), |sample| format!("样本序号 {sample}"));
                Err(Error::Backend(format!("USB 采集输出积压，队列已满（{USB_OUTPUT_FRAMES} 帧，首个未输出{position}）")))
            }
            Err(_) => Err(Error::Backend("USB 数据输出已断开".into())),
        }
    }
}

pub fn run() -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let (sender, commands) = mpsc::sync_channel(16);
    let read_stop = stop.clone();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            match protocol::read_message::<Command>(&mut input) {
                Ok(command) => {
                    match command {
                        Command::Start => read_stop.store(false, Ordering::Release),
                        Command::RequestStop | Command::Close => read_stop.store(true, Ordering::Release),
                        _ => {}
                    }
                    if sender.send(Ok(command)).is_err() { break; }
                }
                Err(error) => {
                    read_stop.store(true, Ordering::Release);
                    let _ = sender.send(Err(error)); break;
                }
            }
        }
    });
    let mut output = HostOutput::default();
    let result = run_commands(&stop, commands, &mut output);
    let output_result = output.finish();
    result.and(output_result)
}

fn run_commands(
    stop: &AtomicBool, commands: mpsc::Receiver<Result<Command>>, output: &mut HostOutput,
) -> Result<()> {
    output.event(Event::Ready)?;
    let mut backend: Option<Box<dyn Backend>> = None;
    let mut running = false;
    loop {
        let command = if running {
            match commands.try_recv() {
                Ok(command) => Some(command?),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => break,
            }
        } else {
            match commands.recv_timeout(Duration::from_secs(1)) {
                Ok(Ok(command)) => Some(command),
                Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
            }
        };
        if let Some(command) = command {
            let result: Result<Event> = match command {
                Command::Enumerate => Ok(Event::Devices { devices: crate::enumerate() }),
                Command::DiscoverHardware => {
                    let devices = crate::usb::enumerate().unwrap_or_default();
                    output.event(Event::UsbCandidates { devices })?;
                    let mut devices = crate::ni::enumerate().unwrap_or_default();
                    devices.retain(|device| device.product_type.contains("4431"));
                    output.event(Event::Devices { devices })?;
                    return Ok(());
                }
                Command::ProbeNetDaq { device, channels } => {
                    if running || backend.is_some() {
                        Err(Error::Backend("Stop before probing NetDAQ".into()))
                    } else {
                        crate::netdaq::probe(&device, &channels).map(|report| Event::NetDaqProbed { report })
                    }
                }
                Command::ProbeUsb { index, channels, timeout_ms } => {
                    if running || backend.is_some() {
                        Err(Error::Backend("Stop before probing USB".into()))
                    } else {
                        let result = crate::usb::probe(index, &channels, timeout_ms, stop);
                        if stop.load(Ordering::Acquire) { Ok(Event::UsbProbed { report: None }) }
                        else { result.map(|report| Event::UsbProbed { report }) }
                    }
                }
                Command::Configure { backend: name, device, profile, session } => {
                    if running { Err(Error::Backend("Stop before reconfiguring".into())) }
                    else {
                        backend = None;
                        output.configure(name == "usb")?;
                        match crate::create(&name, profile.as_deref()).and_then(|mut value| {
                            let rate = value.configure(&session, device.as_deref())?;
                            let replay_channels = value.replay_channels();
                            backend = Some(value);
                            Ok((rate, replay_channels))
                        }) {
                            Ok((actual_sample_rate, replay_channels)) =>
                                Ok(Event::Configured { actual_sample_rate, replay_channels }),
                            Err(error) => Err(error),
                        }
                    }
                }
                Command::Start => {
                    match backend.as_mut() {
                        Some(value) => value.start_cancellable(stop).map(|started| {
                            running = started;
                            if started { Event::Started } else { Event::Stopped }
                        }),
                        None => Err(Error::Backend("No configured acquisition backend".into())),
                    }
                }
                Command::RequestStop => {
                    running = false;
                    match backend.as_mut() { Some(value) => value.stop().map(|_| Event::Stopped), None => Ok(Event::Stopped) }
                }
                Command::Close => {
                    if let Some(value) = backend.as_mut() {
                        if let Err(error) = value.stop() {
                            output.event(Event::Error { message: error.to_string(), device_state_uncertain: true })?;
                        }
                    }
                    output.event(Event::Closed)?;
                    return Ok(());
                }
                Command::Read => Ok(Event::Started),
            };
            let event = match result {
                Ok(event) => event,
                Err(error) => Event::Error { message: error.to_string(),
                    device_state_uncertain: backend.as_ref().is_some_and(|value| value.state_uncertain()) },
            };
            output.event(event)?;
        }
        if running {
            let backend = backend.as_mut().unwrap();
            let result = backend.read(stop).and_then(|frame| match frame {
                Some(frame) => output.frame(frame).map(|()| true),
                None => Ok(false),
            });
            match result {
                Ok(true) => {}
                Ok(false) => {
                    if backend.is_complete(){
                        backend.stop()?;
                        output.event(Event::Stopped)?;
                        output.event(Event::Closed)?;
                        return Ok(());
                    }
                    // A short read timeout and a requested stop do not create fake frames.
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => {
                    running = false; stop.store(true, Ordering::Release);
                    let stopped = backend.stop();
                    output.event(Event::Error {
                        message: match &stopped { Ok(_) => error.to_string(),
                            Err(stop_error) => format!("{error}; stop: {stop_error}") },
                        device_state_uncertain: stopped.is_err(),
                    })?;
                }
            }
        }
    }
    if let Some(value) = backend.as_mut() { value.stop()?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_usb_output_bounds_the_backlog_and_preserves_frame_order() {
        let (sender, receiver) = mpsc::sync_channel(USB_OUTPUT_FRAMES);
        let (resume, stalled) = mpsc::channel();
        let (encoded, observed) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            stalled.recv().unwrap();
            let mut wire = Vec::new();
            for message in receiver {
                OutputMessage::write(message, &mut wire)?;
            }
            encoded.send(wire).unwrap();
            Ok(())
        });
        let mut output = HostOutput { usb: Some((sender, worker)) };
        let frame = |index: u64| Frame {
            sample_rate: 32_000., channel_names: vec!["ai0".into()],
            volts: vec![vec![index as f64]], frame_index: index, start_unix_ns: index,
            metadata: [("sample_start_index".into(), index.into())].into(),
        };
        output.event(Event::Started).unwrap();
        for index in 0..USB_OUTPUT_FRAMES as u64 - 1 {
            output.frame(frame(index)).unwrap();
        }
        let error = output.frame(frame(USB_OUTPUT_FRAMES as u64 - 1)).unwrap_err().to_string();
        assert!(error.contains("队列已满") && error.contains("样本序号 63"), "{error}");
        resume.send(()).unwrap();
        output.event(Event::Stopped).unwrap();
        output.finish().unwrap();
        let bytes = observed.recv().unwrap();
        let mut wire = bytes.as_slice();
        assert!(matches!(protocol::read_message(&mut wire).unwrap(), Event::Started));
        for index in 0..USB_OUTPUT_FRAMES as u64 - 1 {
            assert!(matches!(protocol::read_message(&mut wire).unwrap(), Event::Data));
            let frame = protocol::read_frame(&mut wire).unwrap();
            assert_eq!(frame.frame_index, index);
            assert_eq!(frame.volts, [vec![index as f64]]);
        }
        assert!(matches!(protocol::read_message(&mut wire).unwrap(), Event::Stopped));
        assert!(wire.is_empty());
    }
}
