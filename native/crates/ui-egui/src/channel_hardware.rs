use std::path::{Path, PathBuf};

use egui::{ComboBox, Ui};
use vna_core::{ChannelConfig, Error, Result, SessionConfig};

use crate::{acquisition_view, channel_range};

#[derive(Default)]
pub(super) struct HardwareControls {
    key: Option<(&'static str, Option<PathBuf>)>,
    model: Option<String>,
    inputs: Vec<Input>,
}

enum InputKind {
    Usb {
        selectable: bool,
        nominal: bool,
        unknown_mode: bool,
        fixed_iepe: bool,
        iepe_current: f64,
    },
    Tcp {
        writable: bool,
        iepe_current: Option<f64>,
    },
}

pub(super) struct Input {
    kind: InputKind,
    choices: Vec<(String, f64)>,
}

impl HardwareControls {
    pub fn refresh(&mut self, backend: &'static str, path: Option<&Path>) -> Result<()> {
        if self.key.as_ref().is_some_and(|(cached, cached_path)| {
            *cached == backend && cached_path.as_deref() == path
        }) {
            return Ok(());
        }
        self.key = Some((backend, path.map(Path::to_path_buf)));
        self.model = None;
        self.inputs.clear();
        self.inputs = match backend {
            "usb" => {
                let bundled;
                let path = match path {
                    Some(path) => path,
                    None => {
                        bundled = acquisition_view::usb_profile_path()?;
                        &bundled
                    }
                };
                let (_, profile) = vna_ui::read_usb_profile(path)?;
                let nominal = profile["qualification"] == "dasp_parameters";
                let inputs = profile["channels"]
                    .as_array()
                    .ok_or_else(|| Error::Invalid("USB 配置缺少通道".into()))?;
                self.model = profile["model"].as_str().map(str::to_owned);
                inputs
                    .iter()
                    .map(|input| {
                        let mut choices: Vec<_> = input["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|value| {
                                Some((
                                    value["coupling"].as_str()?.to_owned(),
                                    value["full_scale_v"].as_f64()?,
                                ))
                            })
                            .collect();
                        let selectable = input["mode_control"] == "usb2404_coupling";
                        if selectable {
                            choices.sort_by_key(|(mode, _)| mode != "dc");
                        }
                        Input {
                            kind: InputKind::Usb {
                                selectable,
                                nominal,
                                unknown_mode: input["input_mode"] == "device_fixed_unknown",
                                fixed_iepe: input["input_mode"] == "iepe",
                                iepe_current: input["iepe_current_ma"]
                                    .as_f64()
                                    .filter(|current| *current > 0.)
                                    .unwrap_or(0.),
                            },
                            choices,
                        }
                    })
                    .collect()
            }
            "netdaq" => match path {
                Some(path) => {
                    let (model, channels) = vna_ui::netdaq_channel_controls(path)?;
                    self.model = Some(model);
                    channels.into_iter().map(|input| Input {
                        kind: InputKind::Tcp {
                            writable: input.writable,
                            iepe_current: input.iepe_current_ma,
                        },
                        choices: input.choices,
                    }).collect()
                }
                None => Vec::new(),
            },
            _ => Vec::new(),
        };
        Ok(())
    }

    pub fn model(&self, backend: &str) -> Option<&str> {
        self.key.as_ref().filter(|(configured, _)| *configured == backend)?;
        self.model.as_deref()
    }

    pub fn input(&self, channel: &ChannelConfig) -> Option<&Input> {
        let name = if self
            .key
            .as_ref()
            .is_some_and(|(backend, _)| *backend == "usb")
        {
            channel
                .physical_name
                .rsplit('/')
                .next()
                .unwrap_or(&channel.name)
        } else {
            &channel.name
        };
        self.inputs
            .get(name.strip_prefix("ai")?.parse::<usize>().ok()?)
    }

    pub fn sync_readback_modes(&self, session: &mut SessionConfig) {
        let mut trigger_range_changed = false;
        for channel in &mut session.ai_channels {
            if let Some(input) = self.input(channel) {
                if input.hardware_range_writable() {
                    input.sync_iepe(channel);
                } else {
                    let range = channel.full_scale;
                    input.sync_channel(channel);
                    trigger_range_changed |=
                        range != channel.full_scale && matches!(input.kind, InputKind::Usb { .. });
                }
            }
        }
        if trigger_range_changed {
            let _ = vna_core::impact::refresh_percentage_trigger(session);
        }
    }
}

impl Input {
    pub fn software_range(&self) -> bool {
        matches!(
            self.kind,
            InputKind::Usb {
                selectable: true,
                ..
            }
        ) && self.choices.iter().all(|(_, range)| *range == 10.)
    }

    fn coupling_writable(&self) -> bool {
        matches!(
            self.kind,
            InputKind::Usb {
                selectable: true,
                ..
            } | InputKind::Tcp { writable: true, .. }
        )
    }

    fn hardware_range_writable(&self) -> bool {
        matches!(self.kind, InputKind::Tcp { writable: true, .. })
    }

    fn selected_option(&self, channel: &ChannelConfig) -> Option<&(String, f64)> {
        self.choices.iter().find(|(mode, scale)| {
            mode == &channel.coupling
                && (self.software_range() || (*scale - channel.full_scale).abs() <= 1e-8 * scale)
        })
    }

    fn sync_channel(&self, channel: &mut ChannelConfig) {
        let software_range = self.software_range();
        let option = if self.coupling_writable() {
            let legacy_usb_mode = if channel.iepe_enabled { "bias" } else { "dc" };
            self.selected_option(channel)
                .or_else(|| {
                    self.choices
                        .iter()
                        .find(|(mode, _)| mode == &channel.coupling)
                })
                .or_else(|| match self.kind {
                    InputKind::Usb { .. } => self
                        .choices
                        .iter()
                        .find(|(mode, _)| mode == legacy_usb_mode),
                    InputKind::Tcp { .. } => None,
                })
                .or_else(|| self.choices.first())
        } else {
            self.choices.first()
        };
        if let Some((mode, scale)) = option {
            if channel.coupling != *mode {
                channel.coupling.clone_from(mode);
            }
            if !software_range
                || ChannelConfig::threshold_full_scale(channel.full_scale)
                    .map_or(true, |value| value > 10.)
            {
                channel.full_scale = *scale;
            }
        }
        self.sync_iepe(channel);
    }

    fn sync_iepe(&self, channel: &mut ChannelConfig) {
        match self.kind {
            InputKind::Usb {
                selectable: true, ..
            } => {
                channel.iepe_enabled = channel.coupling == "bias";
                channel.iepe_current_ma = 0.;
            }
            InputKind::Usb {
                fixed_iepe,
                iepe_current,
                ..
            } => {
                channel.iepe_enabled = fixed_iepe;
                channel.iepe_current_ma = if fixed_iepe { iepe_current } else { 0. };
            }
            InputKind::Tcp { iepe_current, .. } => {
                channel.iepe_enabled = iepe_current.is_some();
                channel.iepe_current_ma = iepe_current.unwrap_or(0.);
            }
        }
    }

    pub fn iepe_label(&self, channel: &ChannelConfig) -> String {
        match self.kind {
            InputKind::Usb {
                unknown_mode: true, ..
            } => "未确认".into(),
            InputKind::Usb { .. } if channel.iepe_enabled => {
                if channel.iepe_current_ma > 0. {
                    channel.iepe_current_ma.to_string()
                } else {
                    "设备固定".into()
                }
            }
            InputKind::Tcp {
                iepe_current: Some(current),
                ..
            } => current.to_string(),
            _ => "—".into(),
        }
    }

    fn mode_label(&self, mode: &str) -> &str {
        match self.kind {
            InputKind::Usb {
                unknown_mode: true, ..
            } => "设备",
            InputKind::Usb {
                selectable,
                fixed_iepe,
                ..
            } => {
                if (selectable && mode == "bias") || (!selectable && fixed_iepe) {
                    "IEPE"
                } else {
                    "DC"
                }
            }
            InputKind::Tcp {
                writable: false,
                iepe_current: Some(_),
                ..
            } => "IEPE",
            _ => match mode {
                "bias" => "bias",
                "dc" => "dc",
                _ => "ac",
            },
        }
    }
}

pub(super) fn render_device_coupling(
    ui: &mut Ui,
    channel: &mut ChannelConfig,
    input: Option<&Input>,
    idle: bool,
    width: f32,
) {
    let selected = input.map_or_else(
        || channel.coupling.clone(),
        |input| input.mode_label(&channel.coupling).into(),
    );
    let response = ui
        .add_enabled_ui(idle && input.is_some_and(Input::coupling_writable), |ui| {
            ComboBox::from_id_source("coupling")
                .width(width)
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    let Some(input) = input else { return };
                    let mut seen = Vec::new();
                    for (mode, _) in &input.choices {
                        if seen.contains(&mode) {
                            continue;
                        }
                        seen.push(mode);
                        if ui
                            .selectable_label(channel.coupling == *mode, input.mode_label(mode))
                            .clicked()
                        {
                            channel.coupling.clone_from(mode);
                            input.sync_channel(channel);
                        }
                    }
                })
                .response
        })
        .inner;
    if let Some(input) = input {
        if !input.coupling_writable() {
            let description = match input.kind {
                InputKind::Usb {
                    unknown_mode: true, ..
                } => "设备当前模式未确认，保留设备现状",
                _ => "设备输入模式只读",
            };
            response.on_disabled_hover_text(description);
        }
    } else {
        response.on_disabled_hover_text("当前通道缺少已核实的设备配置");
    }
}

pub(super) fn render_device_range(
    ui: &mut Ui,
    channel: &mut ChannelConfig,
    input: Option<&Input>,
    idle: bool,
    width: f32,
) {
    if input.is_some_and(Input::software_range) {
        ui.add_enabled_ui(idle, |ui| {
            acquisition_view::render_full_scale_combo(ui, &mut channel.full_scale, width)
        });
        return;
    }
    let label = channel_range::label(channel.full_scale);
    let nominal =
        input.is_some_and(|input| matches!(input.kind, InputKind::Usb { nominal: true, .. }));
    ui.add_enabled_ui(
        idle && input.is_some_and(Input::hardware_range_writable),
        |ui| {
            ComboBox::from_id_source("full_scale")
                .width(width)
                .selected_text(if nominal { format!("{label}*") } else { label })
                .show_ui(ui, |ui| {
                    let Some(input) = input else { return };
                    let mut seen = Vec::new();
                    for (mode, scale) in &input.choices {
                        if *mode != channel.coupling || seen.contains(scale) {
                            continue;
                        }
                        seen.push(*scale);
                        ui.selectable_value(
                            &mut channel.full_scale,
                            *scale,
                            channel_range::label(*scale),
                        );
                    }
                });
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_modes_distinguish_usb_software_range_and_fixed_readback() {
        let selectable = Input {
            kind: InputKind::Usb {
                selectable: true,
                nominal: true,
                unknown_mode: false,
                fixed_iepe: false,
                iepe_current: 0.,
            },
            choices: vec![("bias".into(), 10.), ("dc".into(), 10.)],
        };
        let fixed = Input {
            kind: InputKind::Usb {
                selectable: false,
                nominal: true,
                unknown_mode: true,
                fixed_iepe: false,
                iepe_current: 0.,
            },
            choices: vec![("dc".into(), 10.)],
        };
        let mut channel = ChannelConfig {
            full_scale: -1.,
            ..Default::default()
        };
        selectable.sync_channel(&mut channel);
        assert_eq!(selectable.mode_label(&channel.coupling), "DC");
        assert_eq!(channel.full_scale, -1.);
        assert!(selectable.coupling_writable() && selectable.software_range());
        assert_eq!(channel.iepe_current_ma, 0.);

        fixed.sync_channel(&mut channel);
        assert_eq!(fixed.mode_label(&channel.coupling), "设备");
        assert_eq!(fixed.iepe_label(&channel), "未确认");
        assert_eq!(channel.full_scale, 10.);
        assert!(!fixed.coupling_writable() && !fixed.software_range());
    }

    #[test]
    fn hardware_modes_keep_tcp_iepe_fixed_and_use_only_qualified_pairs() {
        let fixed = Input {
            kind: InputKind::Tcp {
                writable: false,
                iepe_current: Some(4.),
            },
            choices: vec![("bias".into(), 5.)],
        };
        let writable = Input {
            kind: InputKind::Tcp {
                writable: true,
                iepe_current: None,
            },
            choices: vec![("ac".into(), 10.), ("dc".into(), 5.), ("dc".into(), 2.)],
        };
        let mut channel = ChannelConfig::default();
        fixed.sync_channel(&mut channel);
        assert_eq!(fixed.mode_label(&channel.coupling), "IEPE");
        assert_eq!(channel.iepe_current_ma, 4.);
        assert_eq!(channel.full_scale, 5.);
        assert!(channel.iepe_enabled);
        assert!(!fixed.coupling_writable() && !fixed.hardware_range_writable());

        channel.coupling = "dc".into();
        channel.full_scale = 10.;
        writable.sync_channel(&mut channel);
        assert_eq!(channel.full_scale, 5.);
        assert!(!channel.iepe_enabled);
        assert!(writable.coupling_writable() && writable.hardware_range_writable());
        channel.full_scale = 2.;
        writable.sync_channel(&mut channel);
        assert_eq!(channel.full_scale, 2.);
    }
}
