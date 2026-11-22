use crate::Backend;
use std::{io, sync::{atomic::{AtomicBool, Ordering}, mpsc, Arc}, time::Duration};
use vna_core::{protocol::{self, Command, Event}, Error, Result};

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
    let mut output = io::stdout().lock();
    protocol::write_message(&mut output, &Event::Ready)?;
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
                    protocol::write_message(&mut output, &Event::UsbCandidates { devices })?;
                    let mut devices = crate::ni::enumerate().unwrap_or_default();
                    devices.retain(|device| device.product_type.contains("4431"));
                    protocol::write_message(&mut output, &Event::Devices { devices })?;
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
                        let result = crate::usb::probe(index, &channels, timeout_ms, &stop);
                        if stop.load(Ordering::Acquire) { Ok(Event::UsbProbed { report: None }) }
                        else { result.map(|report| Event::UsbProbed { report }) }
                    }
                }
                Command::Configure { backend: name, device, profile, session } => {
                    if running { Err(Error::Backend("Stop before reconfiguring".into())) }
                    else {
                        backend = None;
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
                        Some(value) => value.start_cancellable(&stop).map(|started| {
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
                            protocol::write_message(&mut output, &Event::Error { message: error.to_string(), device_state_uncertain: true })?;
                        }
                    }
                    protocol::write_message(&mut output, &Event::Closed)?;
                    return Ok(());
                }
                Command::Read => Ok(Event::Started),
            };
            let event = match result {
                Ok(event) => event,
                Err(error) => Event::Error { message: error.to_string(),
                    device_state_uncertain: backend.as_ref().is_some_and(|value| value.state_uncertain()) },
            };
            protocol::write_message(&mut output, &event)?;
        }
        if running {
            let result = backend.as_mut().unwrap().read(&stop);
            match result {
                Ok(Some(frame)) => {
                    protocol::write_message(&mut output, &Event::Data)?;
                    protocol::write_frame(&mut output, &frame)?;
                }
                Ok(None) => {
                    if backend.as_ref().unwrap().is_complete(){
                        backend.as_mut().unwrap().stop()?;
                        protocol::write_message(&mut output,&Event::Stopped)?;
                        protocol::write_message(&mut output,&Event::Closed)?;
                        return Ok(());
                    }
                    // A short read timeout and a requested stop do not create fake frames.
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => {
                    running = false; stop.store(true, Ordering::Release);
                    let stopped = backend.as_mut().unwrap().stop();
                    protocol::write_message(&mut output, &Event::Error {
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
