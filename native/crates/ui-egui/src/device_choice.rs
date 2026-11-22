use std::{collections::HashMap, io::Write, path::{Path, PathBuf}, sync::Arc, time::Instant};
use vna_core::{protocol::Device, Error, Result, SessionConfig};
use super::device_dialog::Preferences;

pub(super) struct Detection {
    pub enabled: bool,
    preferred: String,
    usb_name: String,
    pub next_probe: Instant,
    pub last_applied: Option<Arc<[Device]>>,
    pub hardware_present: Option<bool>,
    pub profiles: Preferences,
    sessions: HashMap<(&'static str, String, Option<PathBuf>), SessionConfig>,
}

impl Detection {
    pub fn load() -> Self {
        let saved = Self::path().ok().and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .unwrap_or_default();
        Self {
            enabled: saved["auto_device_detection"].as_bool().unwrap_or(true),
            preferred: saved["last_hardware_backend"].as_str().unwrap_or_default().into(),
            usb_name: saved["usb_index"].as_str().unwrap_or("0").into(),
            next_probe: Instant::now(),
            last_applied: None,
            hardware_present: None,
            profiles: Preferences {
                tcp_endpoint: saved["tcp_endpoint"].as_str().unwrap_or_default().into(),
                tcp_profile: saved["tcp_profile"].as_str().map(PathBuf::from),
                usb_profile: saved["usb_profile"].as_str().map(PathBuf::from),
                usb_probe_timeout: saved["usb_probe_timeout"].as_f64()
                    .filter(|timeout| (0.1..=10.).contains(timeout)),
            },
            sessions: HashMap::new(),
        }
    }

    fn path() -> Result<PathBuf> {
        Ok(vna_ui::acquisition_defaults::directory()?.with_file_name("DeviceDetection.json"))
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        if let Some(directory) = path.parent() { std::fs::create_dir_all(directory)?; }
        let json = serde_json::json!({
            "auto_device_detection": self.enabled,
            "last_hardware_backend": self.preferred,
            "usb_index": self.usb_name,
            "tcp_endpoint": self.profiles.tcp_endpoint,
            "tcp_profile": self.profiles.tcp_profile,
            "usb_profile": self.profiles.usb_profile,
            "usb_probe_timeout": self.profiles.usb_probe_timeout,
        });
        vna_formats::session::atomic_write(&path, |file| {
            file.write_all(&serde_json::to_vec_pretty(&json)?)?;
            Ok(())
        })
    }

    pub fn usb_index(&self) -> &str { &self.usb_name }

    pub fn save_dialog(&mut self, backend: &str, device: &str, profiles: Preferences) -> Result<()> {
        let original_profiles = std::mem::replace(&mut self.profiles, profiles);
        let original_preferred = self.preferred.clone();
        let original_index = self.usb_name.clone();
        if matches!(backend, "ni" | "usb") { self.preferred = backend.into(); }
        if backend == "usb" { self.usb_name = device.into(); }
        if let Err(error) = self.save() {
            self.profiles = original_profiles;
            self.preferred = original_preferred;
            self.usb_name = original_index;
            return Err(error);
        }
        Ok(())
    }

    pub fn remember(&mut self, backend: &str, device: &str) -> Result<()> {
        let usb_changed = backend == "usb" && !device.is_empty() && self.usb_name != device;
        if !matches!(backend, "ni" | "usb") || (self.preferred == backend && !usb_changed) {
            return Ok(());
        }
        self.preferred = backend.into();
        if usb_changed { self.usb_name = device.into(); }
        self.save()
    }

    pub fn select<'a>(&self, devices: &'a [Device], backend: &str, device: &str) -> Option<&'a Device> {
        let requested_usb = if backend == "usb" && !device.is_empty() { device } else { &self.usb_name };
        let usb = devices.iter().find(|d| d.backend == "usb" && d.name == requested_usb);
        let ni = devices.iter().find(|d| d.backend == "ni" && d.name == device && backend == "ni")
            .or_else(|| devices.iter().find(|d| d.backend == "ni"));
        match choose_backend(ni.is_some(), usb.is_some(), &self.preferred, backend) {
            "ni" => ni,
            "usb" => usb,
            _ => None,
        }
    }

    pub fn switch_session(
        &mut self, previous: (&'static str, &str), next: (&'static str, &str), current: &SessionConfig,
        next_usb_profile: Option<&Path>,
    ) -> Result<SessionConfig> {
        fn key((backend, device): (&'static str, &str), profile: Option<&Path>) -> (&'static str, String, Option<PathBuf>) {
            if backend == "usb" { (backend, device.into(), profile.map(Path::to_path_buf)) }
            else { (backend, String::new(), None) }
        }
        let profile_changed = next.0 == "usb" && next_usb_profile != self.profiles.usb_profile.as_deref();
        let mut session = if let Some(previous) = self.sessions.get(&key(next, next_usb_profile)) {
            previous.clone()
        } else if let Some(settings) = if profile_changed {
            None
        } else {
            vna_ui::acquisition_defaults::load(&vna_ui::acquisition_defaults::directory()?, Some(next.0))?
        } {
            settings.session
        } else {
            let mut session = SessionConfig::default();
            if next.0 == "usb" {
                let path = match next_usb_profile {
                    Some(path) => path.to_path_buf(),
                    None => crate::acquisition_view::usb_profile_path()?,
                };
                let (_, profile) = vna_ui::read_usb_profile(&path)?;
                apply_usb_profile(&mut session, &profile)?;
            }
            session
        };
        session.title.clone_from(&current.title);
        session.notes.clone_from(&current.notes);
        self.sessions.insert(key(previous, self.profiles.usb_profile.as_deref()), current.clone());
        Ok(session)
    }
}

fn apply_usb_profile(session: &mut SessionConfig, profile: &serde_json::Value) -> Result<()> {
    let sensors = if profile["qualification"] == "dasp_parameters" {
        profile["vendor_parameters"]["sensor_defaults"].as_array()
    } else { None };
    for (index, channel) in session.ai_channels.iter_mut().enumerate() {
        let mode = profile["channels"][index]["options"][0]["coupling"].as_str()
            .filter(|mode| matches!(*mode, "dc" | "bias"))
            .ok_or_else(|| Error::Invalid("随包 USB 配置缺少有效输入模式".into()))?;
        channel.coupling = mode.into();
        channel.iepe_enabled = mode == "bias";
        channel.iepe_current_ma = 0.;
        if let Some(sensor) = sensors.and_then(|list| list.iter().find(|entry| entry["index"].as_u64() == Some(index as u64))) {
            if let Some(label) = sensor["label"].as_str() { channel.label = label.into(); }
            if let Some(enabled) = sensor["enabled"].as_bool() { channel.enabled = enabled; }
            if let Some(unit) = sensor["unit"].as_str() { channel.engineering_unit = unit.into(); }
            if let Some(sensitivity) = sensor["eu_per_volt"].as_f64() { channel.sensitivity = sensitivity; }
            channel.per_eu_mode = "/Volt".into();
        }
    }
    vna_core::dc_baselines::apply_usb_defaults(session);
    session.validate()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(backend: &str, name: &str) -> Device {
        Device {
            name: name.into(),
            backend: backend.into(),
            product_type: String::new(),
            ai_channels: Vec::new(),
            supports_output: false,
            supports_iepe: false,
            calibration_verified: false,
            is_simulated: None,
        }
    }

    #[test]
    fn detection_prefers_saved_backend_and_retains_selected_device() {
        let mut detection = Detection {
            enabled: true,
            preferred: "ni".into(),
            usb_name: "1".into(),
            next_probe: Instant::now(),
            last_applied: None,
            hardware_present: None,
            profiles: Preferences::default(),
            sessions: HashMap::new(),
        };
        let devices = [device("usb", "0"), device("usb", "1"), device("ni", "Dev1"), device("ni", "Dev2")];
        assert_eq!(detection.select(&devices, "ni", "Dev2").unwrap().name, "Dev2");
        detection.preferred = "usb".into();
        assert_eq!(detection.select(&devices, "ni", "Dev2").unwrap().name, "1");
        assert_eq!(detection.select(&devices, "usb", "0").unwrap().name, "0");
        assert!(detection.select(&devices[..1], "ni", "Dev2").is_none());
    }

    #[test]
    fn applies_bundled_usb_electrical_modes_and_dasp_sensor_scaling() {
        let profile = serde_json::from_str(include_str!("../../../../profiles/USB2404_DASP_modes.json")).unwrap();
        let mut session = SessionConfig::default();
        apply_usb_profile(&mut session, &profile).unwrap();
        assert_eq!(session.ai_channels.iter().map(|channel| channel.coupling.as_str()).collect::<Vec<_>>(),
            ["bias", "bias", "dc", "dc"]);
        assert_eq!(session.ai_channels[0].label, "CH 1");
        assert_eq!(session.ai_channels[0].sensitivity, 1.9569471624266144);
        assert!(session.ai_channels[0].iepe_enabled && session.ai_channels[0].dc_removal_enabled);
        assert!(!session.ai_channels[2].iepe_enabled && !session.ai_channels[2].dc_removal_enabled);
    }

    #[test]
    fn detected_backend_switch_keeps_separate_drafts_and_current_notes() {
        let mut detection = Detection::load();
        let mut usb = SessionConfig::default();
        usb.ai_channels[0].coupling = "dc".into();
        detection.sessions.insert(("usb", "0".into(), None), usb);
        let mut ni = SessionConfig::default();
        ni.ai_channels[0].label = "NI reference".into();
        ni.notes = "工况 A".into();
        let mut selected = detection.switch_session(("ni", "Dev2"), ("usb", "0"), &ni, None).unwrap();
        assert_eq!(selected.ai_channels[0].coupling, "dc");
        assert_eq!(selected.notes, "工况 A");
        selected.notes = "工况 B".into();
        let selected = detection.switch_session(("usb", "0"), ("ni", "Dev2"), &selected, None).unwrap();
        assert_eq!(selected.ai_channels[0].label, "NI reference");
        assert_eq!(selected.notes, "工况 B");
    }
}

pub(super) fn choose_backend(ni: bool, usb: bool, preferred: &str, current: &str) -> &'static str {
    [preferred, current, "ni", "usb"]
        .into_iter()
        .find_map(|choice| match choice {
            "ni" if ni => Some("ni"),
            "usb" if usb => Some("usb"),
            _ => None,
        })
        .unwrap_or_default()
}
