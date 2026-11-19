pub mod host;
pub mod netdaq;
pub mod ni;
pub mod simulated;
pub mod usb;

use std::sync::atomic::AtomicBool;
use vna_core::{protocol::Device, Error, Frame, Result, SessionConfig};

pub trait Backend {
    fn configure(&mut self, session: &SessionConfig, device: Option<&str>) -> Result<f64>;
    fn start(&mut self) -> Result<()>;
    fn start_cancellable(&mut self, stop: &AtomicBool) -> Result<bool> {
        if stop.load(std::sync::atomic::Ordering::Acquire) { return Ok(false); }
        self.start()?;
        Ok(true)
    }
    fn read(&mut self, stop: &AtomicBool) -> Result<Option<Frame>>;
    fn stop(&mut self) -> Result<()>;
    fn replay_channels(&self) -> Option<Vec<vna_core::ChannelConfig>> { None }
    fn is_complete(&self)->bool{false}
    fn state_uncertain(&self) -> bool { false }
}

pub fn enumerate() -> Vec<Device> {
    let mut devices = ni::enumerate().unwrap_or_default();
    devices.extend(usb::enumerate().unwrap_or_default());
    devices.push(Device { name: "simulated".into(), backend: "simulated".into(),
        product_type: "Four-channel signal generator (simulation)".into(),
        ai_channels: (0..4).map(|i| format!("ai{i}")).collect(), supports_output: false,
        supports_iepe: false, calibration_verified: false, is_simulated: Some(true) });
    devices
}

pub fn create(name: &str, profile: Option<&str>) -> Result<Box<dyn Backend>> {
    match name {
        "simulated" => Ok(Box::new(simulated::Simulated::new())),
        "ni" => Ok(Box::new(ni::Ni::new()?)),
        "usb" => Ok(Box::new(usb::Usb::new(profile.ok_or_else(||
            Error::Invalid("USB acquisition requires the explicit qualified/DASP profile".into()))?)?)),
        "netdaq" => Ok(Box::new(netdaq::NetDaq::open(std::path::Path::new(profile.ok_or_else(||
            Error::Invalid("NetDAQ TCP 需要已核实的设备配置".into()))?))?)),
        "replay" => Ok(Box::new(simulated::Replay::open(profile.ok_or_else(||
            Error::Invalid("Replay needs a data file or recording folder".into()))?)?)),
        _ => Err(Error::Invalid(format!("Backend '{name}' has not been migrated yet"))),
    }
}
