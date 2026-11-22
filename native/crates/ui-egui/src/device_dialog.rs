use std::path::PathBuf;
use vna_core::{Error, Result};
use vna_ui::runtime::{Request, Runtime, Snapshot};

use crate::{acquisition_view, dialogs};

const JSON: &[(&str, &str)] = &[("设备配置 (*.json)", "*.json")];

#[derive(Clone)]
struct TcpAddress {
    host: String,
    control: u16,
    stream: u16,
    timeout: f64,
}

impl TcpAddress {
    fn from_endpoint(endpoint: &str) -> Self {
        let mut fields = endpoint.split(',').map(str::trim);
        Self {
            host: fields.next().unwrap_or_default().into(),
            control: fields
                .next()
                .and_then(|port| port.parse().ok())
                .unwrap_or(60000),
            stream: fields
                .next()
                .and_then(|port| port.parse().ok())
                .unwrap_or(60003),
            timeout: fields
                .next()
                .and_then(|timeout| timeout.parse().ok())
                .unwrap_or(2.),
        }
    }

    fn endpoint(&self) -> Result<String> {
        let host = self.host.trim();
        if host.contains(',') {
            return Err(Error::Invalid("请在端口栏单独填写 NetDAQ 端口".into()));
        }
        if host.is_empty() {
            return Err(Error::Invalid("请填写设备 IP 或主机名".into()));
        }
        let endpoint = format!("{host},{},{},{}", self.control, self.stream, self.timeout);
        vna_ui::validate_netdaq_address(&endpoint)?;
        Ok(endpoint)
    }
}

#[derive(Clone, Default)]
pub(super) struct Preferences {
    pub tcp_endpoint: String,
    pub tcp_profile: Option<PathBuf>,
    pub usb_profile: Option<PathBuf>,
    pub usb_probe_timeout: Option<f64>,
}

pub(super) struct Draft {
    index: usize,
    ni_device: String,
    tcp: TcpAddress,
    usb_index: u8,
    usb_timeout: f64,
    profiles: Preferences,
    usb_interface: bool,
    report: String,
    probe_channels: String,
    probe: Option<u64>,
    pending_close: bool,
    dasp_source: Option<PathBuf>,
}

pub(super) struct Applied {
    pub index: usize,
    pub device: String,
    pub profiles: Preferences,
}

#[derive(PartialEq, Eq)]
enum Decision {
    Stay,
    Apply,
    Discard,
    WaitForProbe,
}

fn decision(probing: bool, confirm: bool, valid: bool) -> Decision {
    match (probing, confirm, valid) {
        (true, false, _) => Decision::WaitForProbe,
        (false, false, _) => Decision::Discard,
        (false, true, true) => Decision::Apply,
        _ => Decision::Stay,
    }
}

pub(super) enum Action {
    Apply(Applied),
    Discard,
}

impl Draft {
    pub fn show_error(&mut self, error: Error) {
        self.report = error.to_string();
    }

    pub fn new(
        index: usize,
        backend: &str,
        device: &str,
        saved_usb_index: &str,
        profiles: Preferences,
    ) -> Self {
        let tcp = TcpAddress::from_endpoint(if backend == "netdaq" {
            device
        } else {
            &profiles.tcp_endpoint
        });
        let usb_index = if backend == "usb" && !device.is_empty() {
            device
        } else {
            saved_usb_index
        };
        Self {
            index,
            ni_device: if backend == "ni" {
                device.into()
            } else {
                String::new()
            },
            tcp,
            usb_index: usb_index.parse::<u8>().unwrap_or(0).min(15),
            usb_timeout: profiles.usb_probe_timeout.unwrap_or(2.),
            profiles,
            usb_interface: backend == "usb",
            report: String::new(),
            probe_channels: String::new(),
            probe: None,
            pending_close: false,
            dasp_source: None,
        }
    }

    fn start_usb_probe(&mut self, snapshot: &Snapshot, runtime: &Runtime, source: Option<PathBuf>) {
        let channels = if source.is_some() {
            Ok(vec![0, 1, 2, 3])
        } else {
            parse_usb_channels(&self.probe_channels)
        };
        match channels {
            Ok(channels) => {
                self.dasp_source = source;
                self.probe = Some(snapshot.device_query_revision);
                self.report = "正在读取 USB 描述、固件和所选通道当前设置…".into();
                runtime.request(Request::ProbeUsb {
                    index: self.usb_index,
                    channels,
                    timeout_ms: (self.usb_timeout * 1000.).round() as u16,
                });
            }
            Err(error) => self.show_error(error),
        }
    }

    fn finish_usb_probe(&mut self, report: &vna_core::protocol::UsbProbe) -> Result<()> {
        let mut details = serde_json::to_value(report)?;
        details["transport"] = serde_json::json!("usb");
        details["usb"] = serde_json::json!({ "product": "USB2404V10", "index": report.index });
        self.report = serde_json::to_string_pretty(&details)?;
        let Some(source) = self.dasp_source.take() else {
            return Ok(());
        };
        let profile = vna_ui::build_dasp_usb_profile(&source, report)?;
        let Some(mut target) =
            dialogs::save_file("保存 USB 兼容配置", "USB2404_DASP.json", "json", JSON)
        else {
            return Ok(());
        };
        if !target
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            target.set_extension("json");
        }
        vna_ui::save_dasp_usb_profile(&profile, &target)?;
        self.profiles.usb_profile = Some(target.clone());
        self.report = format!(
            "已生成 USB 兼容配置\n{}\n电压按标称值换算，独立电气标定未验证。",
            target.display()
        );
        Ok(())
    }

    fn preview(&self, backend: &str) -> Result<String> {
        match backend {
            "usb" => {
                let path = match &self.profiles.usb_profile {
                    Some(path) => path.clone(),
                    None => acquisition_view::usb_profile_path()?,
                };
                let (_, profile) = vna_ui::read_usb_profile(&path)?;
                let mode = |channel: usize| {
                    let entry = &profile["channels"][channel];
                    if entry["input_mode"] == "device_fixed_unknown" {
                        "只读（模式未确认）"
                    } else if entry["options"][0]["coupling"] == "bias" {
                        "IEPE"
                    } else {
                        "DC"
                    }
                };
                Ok(format!(
                    "{}\nCH1 {} · CH2 {} · CH3 {} · CH4 {}",
                    profile["model"].as_str().unwrap_or("USB2404"),
                    mode(0),
                    mode(1),
                    mode(2),
                    mode(3)
                ))
            }
            "netdaq" => match &self.profiles.tcp_profile {
                Some(path) => vna_ui::preview_netdaq_profile(path),
                None => Ok("尚未选择配置，仅可只读探测。".into()),
            },
            _ => Ok(String::new()),
        }
    }

    fn validate(&self, backend: &str) -> Result<Applied> {
        let mut profiles = self.profiles.clone();
        let device = match backend {
            "ni" => self.ni_device.trim().to_owned(),
            "usb" => {
                self.preview(backend)?;
                profiles.usb_probe_timeout = Some(self.usb_timeout);
                self.usb_index.to_string()
            }
            "netdaq" => {
                let endpoint = self.tcp.endpoint()?;
                self.preview(backend)?;
                profiles.tcp_endpoint.clone_from(&endpoint);
                endpoint
            }
            _ => String::new(),
        };
        Ok(Applied {
            index: self.index,
            device,
            profiles,
        })
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        backends: &[(&str, &str)],
        snapshot: &Snapshot,
        runtime: &Runtime,
    ) -> Option<Action> {
        if self
            .probe
            .is_some_and(|revision| revision != snapshot.device_query_revision)
        {
            self.probe = None;
            self.report = snapshot
                .error
                .clone()
                .unwrap_or_else(|| snapshot.status.clone());
            if self.pending_close {
                return Some(Action::Discard);
            }
            if let Some(report) = snapshot.usb_probe.as_deref() {
                if let Err(error) = self.finish_usb_probe(report) {
                    self.show_error(error);
                }
            } else {
                self.dasp_source = None;
                if let Some(report) = snapshot.netdaq_probe.as_deref() {
                    self.report = serde_json::to_string_pretty(report)
                        .unwrap_or_else(|error| error.to_string());
                }
            }
        }
        let screen = ctx.screen_rect();
        let mut close = !ctx.memory(|memory| memory.any_popup_open())
            && ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut confirm = false;
        egui::Area::new(egui::Id::new("device_dialog_backdrop"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (backdrop, _) =
                    ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
                ui.painter()
                    .rect_filled(backdrop, 0., egui::Color32::from_black_alpha(70));
                let size = egui::vec2(550., 490.).min(screen.size() - egui::vec2(16., 16.));
                let bounds = egui::Rect::from_center_size(screen.center(), size);
                ui.allocate_ui_at_rect(bounds, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.set_width((size.x - 16.).max(1.));
                        ui.heading("设备连接");
                        egui::ScrollArea::vertical()
                            .max_height((size.y - 76.).max(1.))
                            .show(ui, |ui| {
                                let idle =
                                    !snapshot.busy && !snapshot.running && self.probe.is_none();
                                ui.add_enabled_ui(idle, |ui| {
                                    self.fields(ui, backends, snapshot, runtime)
                                });
                                if !self.report.is_empty() {
                                    ui.separator();
                                    ui.label(&self.report);
                                    if ui.button("复制报告").clicked() {
                                        ui.output_mut(|output| {
                                            output.copied_text.clone_from(&self.report)
                                        });
                                    }
                                }
                            });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            close |= ui.button("取消").clicked();
                            confirm = ui
                                .add_enabled(
                                    !snapshot.busy && !snapshot.running && self.probe.is_none(),
                                    egui::Button::new("应用"),
                                )
                                .clicked();
                        });
                    });
                });
            });
        if close {
            return match decision(self.probe.is_some(), false, false) {
                Decision::WaitForProbe => {
                    if !self.pending_close {
                        self.pending_close = true;
                        self.report = "正在停止查询…".into();
                        runtime.request(Request::Stop);
                    }
                    None
                }
                Decision::Discard => Some(Action::Discard),
                _ => None,
            };
        }
        if confirm {
            let result = self.validate(backends[self.index].0);
            if decision(self.probe.is_some(), true, result.is_ok()) == Decision::Apply {
                return result.ok().map(Action::Apply);
            }
            if let Err(error) = result {
                self.report = error.to_string();
            }
        }
        None
    }

    fn fields(
        &mut self,
        ui: &mut egui::Ui,
        backends: &[(&str, &str)],
        snapshot: &Snapshot,
        runtime: &Runtime,
    ) {
        let backend_index = |backend| backends.iter().position(|(key, _)| *key == backend);
        let family = match backends[self.index].0 {
            "usb" | "netdaq" => "NetDAQ / USBDAQ",
            "ni" => "NI USB-4431",
            _ => "模拟信号源",
        };
        ui.horizontal(|ui| {
            ui.label("设备类型");
            egui::ComboBox::from_id_source("draft_acq_backend")
                .selected_text(family)
                .show_ui(ui, |ui| {
                    let network = if self.usb_interface { "usb" } else { "netdaq" };
                    for (backend, label) in [
                        ("ni", "NI USB-4431"),
                        (network, "NetDAQ / USBDAQ"),
                        ("simulated", "模拟信号源"),
                    ] {
                        if let Some(index) = backend_index(backend) {
                            ui.selectable_value(&mut self.index, index, label);
                        }
                    }
                });
        });
        if matches!(backends[self.index].0, "usb" | "netdaq") {
            ui.horizontal(|ui| {
                ui.label("NetDAQ / USBDAQ 接口");
                egui::ComboBox::from_id_source("draft_transport")
                    .selected_text(if self.usb_interface {
                        "USB2404V10（0547:1003）"
                    } else {
                        "TCP 网络采集仪"
                    })
                    .show_ui(ui, |ui| {
                        for (backend, label) in [
                            ("netdaq", "TCP 网络采集仪"),
                            ("usb", "USB2404V10（0547:1003）"),
                        ] {
                            if let Some(index) = backend_index(backend) {
                                if ui.selectable_value(&mut self.index, index, label).changed() {
                                    self.usb_interface = backend == "usb";
                                }
                            }
                        }
                    });
            });
        }
        let backend = backends[self.index].0;
        match backend {
            "ni" => {
                ui.horizontal(|ui| {
                    ui.label("设备名");
                    ui.text_edit_singleline(&mut self.ni_device);
                    if ui.button("查询设备").clicked() {
                        self.probe = Some(snapshot.device_query_revision);
                        self.report = "正在查询设备…".into();
                        runtime.request(Request::Probe);
                    }
                });
                for device in snapshot
                    .devices
                    .iter()
                    .filter(|device| device.backend == "ni")
                {
                    ui.selectable_value(
                        &mut self.ni_device,
                        device.name.clone(),
                        format!("{} ({})", device.name, device.product_type),
                    );
                }
            }
            "usb" | "netdaq" => {
                egui::Grid::new("connection_fields")
                    .num_columns(2)
                    .show(ui, |ui| {
                        if backend == "usb" {
                            ui.label("USB 设备序号（从 0 开始）");
                            ui.add(egui::DragValue::new(&mut self.usb_index).clamp_range(0..=15));
                            ui.end_row();
                        } else {
                            ui.label("NetDAQ 地址");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.tcp.host)
                                    .hint_text("设备 IP 或主机名"),
                            );
                            ui.end_row();
                            ui.label("控制端口");
                            ui.add(
                                egui::DragValue::new(&mut self.tcp.control).clamp_range(1..=65535),
                            );
                            ui.end_row();
                            ui.label("数据端口");
                            ui.add(
                                egui::DragValue::new(&mut self.tcp.stream).clamp_range(1..=65535),
                            );
                            ui.end_row();
                        }
                        ui.label("只读查询通道");
                        let example = if backend == "usb" { "可选，如 0,1,2,3" } else { "可选，如 1,2,3,4" };
                        ui.add(egui::TextEdit::singleline(&mut self.probe_channels).hint_text(example));
                        ui.end_row();
                        let (label, timeout) = if backend == "usb" {
                            ("探测超时（秒）", &mut self.usb_timeout)
                        } else {
                            ("超时（秒）", &mut self.tcp.timeout)
                        };
                        ui.label(label);
                        ui.add(
                            egui::DragValue::new(timeout)
                                .speed(0.1)
                                .clamp_range(0.1..=10.),
                        );
                        ui.end_row();
                    });
                let profile = if backend == "usb" {
                    &mut self.profiles.usb_profile
                } else {
                    &mut self.profiles.tcp_profile
                };
                ui.horizontal_wrapped(|ui| {
                    if ui.button("选择配置").clicked() {
                        if let Some(path) = dialogs::open_file("选择设备配置", JSON) {
                            *profile = Some(path);
                        }
                    }
                    if backend == "usb" && ui.button("使用随包 USB2404 配置").clicked() {
                        *profile = None;
                    }
                    if backend == "netdaq" && profile.is_some() && ui.button("清除配置").clicked()
                    {
                        *profile = None;
                    }
                });
                if let Some(path) = profile {
                    ui.label(path.display().to_string());
                }
                ui.horizontal(|ui| {
                    if ui.button("配置预览 / 校验").clicked() {
                        self.report = self
                            .preview(backend)
                            .unwrap_or_else(|error| error.to_string());
                    }
                    if backend == "netdaq" && ui.button("只读探测").clicked() {
                        match self.tcp.endpoint().and_then(|device| {
                            parse_tcp_channels(&self.probe_channels).map(|channels| (device, channels))
                        }) {
                            Ok((device, channels)) => {
                                self.probe = Some(snapshot.device_query_revision);
                                self.report = "正在读取设备描述、固件及所选通道的当前配置…".into();
                                runtime.request(Request::ProbeNetDaq { device, channels });
                            }
                            Err(error) => self.report = error.to_string(),
                        }
                    }
                    if backend == "usb" && ui.button("只读探测").clicked() {
                        self.start_usb_probe(snapshot, runtime, None);
                    }
                });
                if backend == "usb" && ui.button("从 DASP 参数建立 USB 兼容配置…").clicked()
                {
                    if let Some(path) = dialogs::open_file(
                        "选择 DASP 原通道参数",
                        &[("DASP 参数 (*.ini;*.par)", "*.ini;*.par")],
                    ) {
                        self.start_usb_probe(snapshot, runtime, Some(path));
                    }
                }
            }
            _ => {}
        }
    }
}

fn parse_usb_channels(text: &str) -> Result<Vec<u8>> {
    parse_probe_channels(text, 3, 4, "USB 查询通道必须是不重复的 0 至 3")
}

fn parse_tcp_channels(text: &str) -> Result<Vec<u8>> {
    parse_probe_channels(text, u8::MAX, 64, "通道号必须是互不重复的 0 至 255 整数，最多 64 个")
}

fn parse_probe_channels(text: &str, max_number: u8, max_count: usize, error: &str) -> Result<Vec<u8>> {
    let mut channels = Vec::new();
    let text = text.trim();
    if text.is_empty() {
        return Ok(channels);
    }
    for value in text.split(',') {
        let channel = value
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|channel| *channel <= max_number && channels.len() < max_count && !channels.contains(channel))
            .ok_or_else(|| Error::Invalid(error.into()))?;
        channels.push(channel);
    }
    Ok(channels)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_ui::Product;

    const BACKENDS: &[(&str, &str)] = &[
        ("ni", "NI USB-4431"),
        ("netdaq", "NetDAQ TCP"),
        ("usb", "USB2404"),
        ("simulated", "模拟信号源"),
    ];

    #[test]
    fn usb_dialog_accepts_optional_unique_physical_channels() {
        assert_eq!(parse_usb_channels(" 3, 0, 2 ").unwrap(), [3, 0, 2]);
        assert!(parse_usb_channels(" ").unwrap().is_empty());
        for invalid in ["3,3", "4", "-1", "0,", "ai0"] {
            assert!(parse_usb_channels(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn tcp_dialog_validates_channel_count_and_preserves_request_order() {
        assert_eq!(parse_tcp_channels(" 255, 0, 129 ").unwrap(), [255, 0, 129]);
        assert!(parse_tcp_channels("").unwrap().is_empty());
        for invalid in ["1,1", "256", "-1", "2,", "ai2"] {
            assert!(parse_tcp_channels(invalid).is_err(), "{invalid}");
        }
        let channel_list = |count| (0..count).map(|number: u8| number.to_string()).collect::<Vec<_>>().join(",");
        assert_eq!(parse_tcp_channels(&channel_list(64)).unwrap().len(), 64);
        assert!(parse_tcp_channels(&channel_list(65)).is_err());
    }

    #[test]
    fn tcp_draft_round_trips_ports_and_timeout_and_rejects_bad_fields() {
        let mut draft = Draft::new(
            1,
            "netdaq",
            " sensor.local,25000,25003,0.8 ",
            "0",
            Preferences::default(),
        );
        let applied = draft.validate("netdaq").unwrap();
        assert_eq!(applied.device, "sensor.local,25000,25003,0.8");
        assert_eq!(applied.profiles.tcp_endpoint, applied.device);
        assert!(applied.profiles.tcp_profile.is_none());
        draft.tcp.control = 0;
        assert!(draft.validate("netdaq").is_err());
        draft.tcp.control = 25000;
        draft.tcp.timeout = f64::NAN;
        assert!(draft.validate("netdaq").is_err());
    }

    #[test]
    fn custom_usb_profile_is_validated_before_apply() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../profiles/USB2404_DASP_modes.json");
        let profiles = Preferences {
            usb_profile: Some(path.clone()),
            ..Default::default()
        };
        let draft = Draft::new(0, "usb", "3", "0", profiles);
        let applied = draft.validate("usb").unwrap();
        assert_eq!(applied.device, "3");
        assert_eq!(
            applied.profiles.usb_profile.as_deref(),
            Some(path.as_path())
        );
        let wrong_transport = Preferences {
            tcp_profile: Some(path),
            ..Default::default()
        };
        let draft = Draft::new(1, "netdaq", "localhost", "0", wrong_transport);
        assert!(draft.validate("netdaq").is_err());
    }

    #[test]
    fn connection_dialog_escape_discards_draft_and_waits_for_pending_query() {
        let ctx = egui::Context::default();
        let runtime = Runtime::start(Product::Test);
        let mut draft = Draft::new(1, "netdaq", "before", "0", Preferences::default());
        draft.tcp.host = "edited".into();
        let escape = egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        let snapshot = Snapshot::default();
        let draw = |draft: &mut Draft, events, snapshot: &Snapshot| {
            let mut action = None;
            let _ = ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960., 600.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| action = draft.show(ctx, BACKENDS, snapshot, &runtime),
            );
            action
        };
        assert!(matches!(
            draw(&mut draft, vec![escape.clone()], &snapshot),
            Some(Action::Discard)
        ));
        draft.probe = Some(snapshot.device_query_revision);
        assert!(draw(&mut draft, vec![escape], &snapshot).is_none());
        assert!(draft.pending_close);
        let mut finished = snapshot;
        finished.revision += 1;
        assert!(draw(&mut draft, Vec::new(), &finished).is_none());
        finished.device_query_revision += 1;
        assert!(matches!(
            draw(&mut draft, Vec::new(), &finished),
            Some(Action::Discard)
        ));
    }

    #[test]
    fn click_apply_commits_the_draft_at_compact_window_size() {
        let ctx = egui::Context::default();
        let runtime = Runtime::start(Product::Test);
        let mut draft = Draft::new(1, "netdaq", "before", "0", Preferences::default());
        let snapshot = Snapshot::default();
        let mut action = None;
        let mut draw = |events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960., 600.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| action = draft.show(ctx, BACKENDS, &snapshot, &runtime),
            )
        };
        let _ = draw(Vec::new());
        let frame = draw(Vec::new());
        let position = frame
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "应用" => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .unwrap();
        assert!(frame.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(text) if text.galley.job.text == "NetDAQ / USBDAQ 接口")));
        let click = |pressed| egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let _ = draw(vec![egui::Event::PointerMoved(position), click(true)]);
        let _ = draw(vec![click(false)]);
        let Some(Action::Apply(applied)) = action else {
            panic!("Apply should commit the connection draft");
        };
        assert_eq!(applied.device, "before,60000,60003,2");
    }
}
