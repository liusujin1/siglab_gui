use crate::{channel_hardware::{self, HardwareControls, Input}, dialogs, theme::{self, Palette}};
use egui::Color32;
use std::{collections::{BTreeMap, HashSet}, path::{Path, PathBuf}};
use vna_core::{
    dsp::{acquisition_window_index, ACQUISITION_WINDOWS},
    excitation,
    model::RecordingFormat,
    SessionConfig,
};
use vna_ui::{
    acquisition_defaults,
    runtime::{Mode, Request, Runtime, Snapshot},
};

pub(crate) fn usb_profile_path() -> vna_core::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let directory = exe.parent().ok_or_else(|| vna_core::Error::Invalid("找不到程序安装目录".into()))?;
    Ok(directory.join("profiles").join("USB2404_DASP_modes.json"))
}

pub(crate) fn start_request(
    backend: &str,
    device: &str,
    source: Option<&Path>,
    session: SessionConfig,
    mode: Mode,
    record_parent: Option<PathBuf>,
) -> vna_core::Result<Request> {
    let invalid = |message: &str| vna_core::Error::Invalid(message.into());
    let device = device.trim();
    let profile = match backend {
        "usb" => Some(match source {
            Some(path) => path.to_path_buf(),
            None => usb_profile_path()?,
        }),
        "replay" => Some(source.ok_or_else(|| invalid("请先选择回放文件或记录目录"))?.to_path_buf()),
        "netdaq" => {
            if device.is_empty() {
                return Err(invalid("请输入 NetDAQ 设备地址"));
            }
            Some(source.ok_or_else(|| invalid("请选择已核实的 NetDAQ 配置"))?.to_path_buf())
        }
        _ => None,
    };
    let record_directory = if mode == Mode::Record {
        let parent = record_parent.ok_or_else(|| invalid("请选择记录保存目录"))?;
        Some(parent.join(format!("recording_{}", vna_formats::recording::unix_ns())))
    } else {
        None
    };
    Ok(Request::Start {
        session,
        backend: backend.into(),
        device: (!device.is_empty() && backend != "replay").then(|| device.into()),
        profile: profile.map(|path| path.to_string_lossy().into_owned()),
        mode,
        record_directory,
    })
}

pub(crate) fn plot_visibility(channels: &[String], hidden: &HashSet<String>) -> Vec<bool> {
    channels.iter().map(|name| !hidden.contains(name)).collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum UsbAxisRange {
    Auto,
    Fixed([f64; 2]),
}

#[derive(Default)]
pub(crate) struct UsbDisplayRanges {
    focus: Option<String>,
    pending: BTreeMap<String, f64>,
}

impl UsbDisplayRanges {
    fn full_scale(&self, channel: &vna_core::ChannelConfig) -> f64 {
        self.pending.get(&channel.name).copied().unwrap_or(channel.full_scale)
    }

    pub fn axis_range(
        &self,
        draft: &SessionConfig,
        captured: &SessionConfig,
    ) -> Option<(&str, UsbAxisRange)> {
        let name = self.focus.as_deref()?;
        let channel = draft.ai_channels.iter().find(|channel| channel.name == name)?;
        let scale = captured.ai_channels.iter().find(|channel| channel.name == name)?.eu_per_volt();
        let full_scale = self.full_scale(channel);
        let extent = (1.25 * scale * full_scale).abs();
        let range = if full_scale > 0. && extent.is_finite() && extent > 0. {
            UsbAxisRange::Fixed([-extent, extent])
        } else {
            UsbAxisRange::Auto
        };
        Some((name, range))
    }

    fn set_range(
        &mut self,
        name: String,
        range: f64,
        session: &mut SessionConfig,
        active: bool,
    ) {
        self.focus = Some(name.clone());
        self.pending.insert(name, range);
        if !active { self.commit(session, None); }
    }

    pub fn commit(&mut self, session: &mut SessionConfig, first_hit: Option<&vna_core::impact::FirstHit>) {
        if self.pending.is_empty() { return; }
        for channel in &mut session.ai_channels {
            if let Some(value) = self.pending.get(&channel.name) {
                channel.full_scale = *value;
            }
        }
        let trigger = &mut session.acquisition.trigger;
        let source = trigger.source.rsplit('/').next().unwrap_or("");
        if self.pending.keys().any(|name| name.rsplit('/').next() == Some(source)) {
            if let Some(hit) = first_hit.filter(|hit| hit.channel.rsplit('/').next() == Some(source)) {
                trigger.level_percent.get_or_insert(100. * hit.trigger_level_v / hit.full_scale_v);
            }
            // An invalid source remains a start validation error.
            let _ = vna_core::impact::refresh_percentage_trigger(session);
        }
        self.pending.clear();
    }

    pub fn render(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut SessionConfig,
        hardware: &HardwareControls,
        active: bool,
    ) {
        ui.horizontal_wrapped(|ui| {
            let selectable = |channel: &&vna_core::ChannelConfig| {
                channel.enabled && hardware.input(channel).is_some_and(Input::software_range)
            };
            let selected = self.focus.as_ref()
                .and_then(|name| session.ai_channels.iter().filter(selectable).find(|channel| &channel.name == name))
                .or_else(|| session.ai_channels.iter().find(selectable));
            let Some(channel) = selected else { return };
            let mut name = channel.name.clone();
            ui.label("显示量程");
            egui::ComboBox::from_id_source("usb_range_channel")
                .selected_text(channel.display_name())
                .width(75.)
                .show_ui(ui, |ui| {
                    for channel in session.ai_channels.iter().filter(selectable) {
                        if ui.selectable_value(&mut name, channel.name.clone(), channel.display_name()).clicked() {
                            self.focus = Some(name.clone());
                        }
                    }
                });
            self.render_channel(ui, session, &name, active, 82.);
        });
    }

    pub(crate) fn render_channel(&mut self, ui: &mut egui::Ui, session: &mut SessionConfig, name: &str, active: bool, width: f32) {
        let Some(channel) = session.ai_channels.iter().find(|channel| channel.name == name) else { return };
        let mut value = self.full_scale(channel);
        if render_full_scale_combo(ui, &mut value, width)
            .on_hover_text("采集中只改变时域图显示，停止后用于下一轮。Auto 按数据缩放，触发基准为 10 V。")
            .changed() {
            self.set_range(name.to_owned(), value, session, active);
        }
    }
}

pub(crate) fn render_full_scale_combo(ui: &mut egui::Ui, value: &mut f64, width: f32) -> egui::Response {
    use crate::channel_range;
    let mut changed = false;
    let mut response = egui::ComboBox::from_id_source("full_scale")
        .selected_text(channel_range::label(*value))
        .width(width)
        .show_ui(ui, |ui| {
            for step in channel_range::choices() {
                changed |= ui.selectable_value(value, step, channel_range::label(step)).clicked();
            }
        }).response;
    if changed { response.mark_changed(); }
    response
}

pub(crate) const TRIGGER_PERCENT_PRESETS: [f64; 8] = [71., 62., 53., 44., 35., 27., 18., 9.];

pub(crate) fn trigger_percent_preset(percent: f64) -> Option<f64> {
    TRIGGER_PERCENT_PRESETS.iter().copied().zip((1..=8).rev()).find_map(|(nominal, step)| {
        let legacy = (f64::from(step) * 100. * std::f64::consts::SQRT_2 / 16. * 1e6).round() / 1e6;
        ((percent - nominal).abs() <= 1e-10 || (percent - legacy).abs() <= 1e-6).then_some(nominal)
    })
}

pub(crate) fn render_trigger_volts(
    ui: &mut egui::Ui,
    trigger: &mut vna_core::TriggerConfig,
    channels: &[vna_core::ChannelConfig],
) {
    if ui.is_enabled() {
        if let Some(percent) = trigger.level_percent {
            match vna_core::impact::percentage_trigger_level(channels, &trigger.source, percent) {
                Ok(level) => trigger.level = level,
                Err(_) => {
                    ui.label("请选择有效通道");
                    return;
                }
            }
        }
    }
    let range = trigger.level.min(0.0001)..=trigger.level.max(100.);
    if ui.add(egui::DragValue::new(&mut trigger.level).speed(0.05)
        .clamp_range(range).max_decimals(10).suffix(" V"))
        .on_hover_text("手动修改电压后使用绝对阈值").changed() {
        trigger.level_percent = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_readout_uses_actual_channel_range_without_rounding_historical_percent() {
        let mut session = SessionConfig::default();
        session.ai_channels = vec![
            vna_core::ChannelConfig::default(),
            vna_core::ChannelConfig { name: "ai1".into(), full_scale: 1.25, ..Default::default() },
        ];
        let trigger = &mut session.acquisition.trigger;
        trigger.source = "ai0".into();
        trigger.level_percent = Some(35.);
        let ctx = egui::Context::default();
        let paint = |trigger: &mut vna_core::TriggerConfig| {
            let _ = ctx.run(Default::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_trigger_volts(ui, trigger, &session.ai_channels);
                });
            });
        };
        paint(trigger);
        assert_eq!(trigger.level, 3.5);
        trigger.source = "Dev1/ai1".into();
        paint(trigger);
        assert_eq!(trigger.level, 0.4375);
        trigger.level_percent = Some(35.355339);
        paint(trigger);
        assert_eq!(trigger_percent_preset(35.355339), Some(35.));
        assert_eq!(trigger_percent_preset(35.5), None);
        assert_eq!(trigger.level_percent, Some(35.355339));
        assert!((trigger.level - 0.4419417375).abs() < 1e-12);
        trigger.level_percent = None;
        trigger.level = 0.2;
        paint(trigger);
        assert_eq!(trigger.level, 0.2);
    }

    #[test]
    fn start_routes_usb_netdaq_and_replay_profiles_independently() {
        let start = |backend, device, path| {
            start_request(backend, device, path, SessionConfig::default(), Mode::Instant, None)
        };
        let profile_path = Path::new(r"D:\设备配置\verified.json");
        let Request::Start { profile, device, .. } =
            start("usb", " USB2404 ", Some(profile_path)).unwrap() else { unreachable!() };
        assert_eq!(profile.as_deref().map(Path::new), Some(profile_path));
        let Request::Start { profile, .. } = start("usb", "0", None).unwrap() else { unreachable!() };
        assert!(Path::new(profile.as_deref().unwrap()).ends_with(r"profiles\USB2404_DASP_modes.json"));
        assert_eq!(device.as_deref(), Some("USB2404"));

        assert!(start("netdaq", "", Some(profile_path)).is_err());
        assert!(start("netdaq", "192.0.2.1", None).is_err());
        let Request::Start { profile, device, .. } =
            start("netdaq", " 192.0.2.1 ", Some(profile_path)).unwrap() else { unreachable!() };
        assert_eq!(profile.as_deref().map(Path::new), Some(profile_path));
        assert_eq!(device.as_deref(), Some("192.0.2.1"));

        let recording = Path::new(r"D:\历史记录\测试工况");
        assert!(start("replay", "", None).is_err());
        let Request::Start { profile, device, .. } =
            start("replay", "unused", Some(recording)).unwrap() else { unreachable!() };
        assert_eq!(profile.as_deref().map(Path::new), Some(recording));
        assert!(device.is_none());
    }

    #[test]
    fn recording_request_uses_a_new_child_of_the_selected_directory() {
        let parent = PathBuf::from(r"D:\连续记录");
        let Request::Start { record_directory: Some(path), session, .. } = start_request(
            "simulated", "", None, SessionConfig { notes: "四通道测量".into(), ..Default::default() },
            Mode::Record, Some(parent.clone()),
        ).unwrap() else { unreachable!() };
        assert_eq!(path.parent(), Some(parent.as_path()));
        assert!(path.file_name().unwrap().to_string_lossy().starts_with("recording_"));
        assert_eq!(session.notes, "四通道测量");
        assert!(start_request("simulated", "", None, SessionConfig::default(), Mode::Record, None).is_err());
    }

    #[test]
    fn live_visibility_matches_names_when_channels_are_missing_or_reordered() {
        let hidden = HashSet::from(["ai2".into()]);
        assert_eq!(plot_visibility(&["ai0".into(), "ai2".into(), "ai3".into()], &hidden),
            [true, false, true]);
        assert_eq!(plot_visibility(&["ai3".into(), "ai0".into(), "ai2".into()], &hidden),
            [true, true, false]);
    }

    #[test]
    fn usb_range_edits_keep_live_session_and_recalculate_next_trigger() {
        let mut captured = SessionConfig::default();
        let trigger = &mut captured.acquisition.trigger;
        trigger.enabled = true;
        trigger.mode = "Every Frame".into();
        trigger.source = "ai1".into();
        trigger.level = 3.5;
        trigger.level_percent = Some(35.);

        for (scale, extent, next_level) in [
            (1.25, UsbAxisRange::Fixed([-1.5625, 1.5625]), 0.4375),
            (-1., UsbAxisRange::Auto, 3.5),
        ] {
            let mut draft = captured.clone();
            let mut ranges = UsbDisplayRanges::default();
            ranges.set_range("ai1".into(), scale, &mut draft, true);
            assert_eq!(draft, captured);
            assert_eq!(ranges.axis_range(&draft, &captured), Some(("ai1", extent)));
            ranges.commit(&mut draft, None);
            assert_eq!(draft.ai_channels[1].full_scale, scale);
            assert_eq!(draft.acquisition.trigger.level, next_level);
            let next = vna_core::impact::prepare_session(draft, false).unwrap();
            assert_eq!(next.acquisition.trigger.level, next_level);
            assert_eq!(ranges.axis_range(&next, &captured), Some(("ai1", extent)));
        }
    }

    #[test]
    fn usb_first_hit_keeps_pending_range_and_uses_live_calibration() {
        let mut draft = SessionConfig::default();
        draft.acquisition.trigger.enabled = true;
        draft.acquisition.trigger.mode = "Every Frame".into();
        draft.acquisition.trigger.source = "ai0".into();
        let mut ranges = UsbDisplayRanges::default();
        ranges.set_range("ai0".into(), 1.25, &mut draft, true);
        let hit = vna_core::impact::FirstHit {
            state: "applied_software".into(), channel: "ai0".into(), peak_v: 0.5,
            full_scale_v: 0.625, trigger_level_v: 0.175, hardware_reconfigured: false,
        };
        let mut captured = draft.clone();
        captured.ai_channels[0].sensitivity = 2.;
        captured.ai_channels[0].full_scale = hit.full_scale_v;
        captured.acquisition.trigger.level = hit.trigger_level_v;
        assert_eq!(ranges.axis_range(&draft, &captured), Some(("ai0", UsbAxisRange::Fixed([-3.125, 3.125]))));
        draft = captured.clone();
        ranges.commit(&mut draft, Some(&hit));
        assert_eq!(draft.ai_channels[0].full_scale, 1.25);
        assert!((draft.acquisition.trigger.level - 0.35).abs() < 1e-12);
        assert_eq!(captured.acquisition.trigger.level, 0.175);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AcqTab {
    Channels,
    TriggerAvg,
    SmartHit,
    ExcitationRecord,
    DefaultsDasp,
}

pub struct AcquisitionViewState {
    pub tab: AcqTab,
    dasp_preview: Option<DaspPreview>,
    pub(crate) usb_ranges: UsbDisplayRanges,
}

pub(crate) struct QualityDialog(String);

impl QualityDialog {
    pub(crate) fn open(report: Option<&vna_core::quality::Report>) -> Result<Self, String> {
        let report = report.filter(|report| report.frames > 0)
            .ok_or_else(|| "尚无采集统计，请先完成一次采集或离线回放".to_owned())?;
        serde_json::to_string_pretty(report).map(Self).map_err(|error| error.to_string())
    }

    pub(crate) fn render(
        &self, ctx: &egui::Context, directory: &mut Option<PathBuf>, status: &mut Option<String>,
    ) -> bool {
        let id = egui::Id::new("acquisition_quality_report");
        let mut open = true;
        let p = Palette::of(ctx.style().visuals.dark_mode);
        let (window, body) = crate::acquisition_setup::file_menu_window(
            ctx, id, "采集质量报告（电压统计）", egui::vec2(640., 460.), p, &mut open);
        window
            .min_size(body.min(egui::vec2(360., 180.)))
            .resizable(true)
            .show(ctx, |ui| {
                ui.set_min_size(ui.available_size());
                ui.label("DC 均值 / RMS / AC RMS / 峰峰值 / 接近量程比例 / 吞吐率");
                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    if ui.add_sized([ui.available_width(), 26.], egui::Button::new("导出 JSON 报告")).clicked() {
                        if let Some(path) = dialogs::save_file_in("导出采集质量报告", "acquisition_quality.json",
                            "json", &[("JSON (*.json)", "*.json")], directory.as_deref()) {
                            use std::io::Write;
                            let result = vna_formats::session::atomic_write(&path, |file| {
                                file.write_all(b"\xef\xbb\xbf")?;
                                file.write_all(self.0.as_bytes())?;
                                Ok(())
                            });
                            *status = Some(match result {
                                Ok(()) => {
                                    *directory = path.parent().map(Path::to_owned);
                                    format!("已导出质量报告：{}", path.display())
                                }
                                Err(error) => format!("导出失败：{error}"),
                            });
                        }
                    }
                    let height = ui.available_height();
                    egui::ScrollArea::vertical().max_height(height).auto_shrink([false, false]).show(ui, |ui| {
                        ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                            let mut text = self.0.as_str();
                            ui.add(egui::TextEdit::multiline(&mut text).font(egui::TextStyle::Monospace)
                                .desired_width(f32::INFINITY));
                        });
                    });
                });
            });
        open && !ctx.input(|input| input.key_pressed(egui::Key::Escape))
    }
}

#[cfg(test)]
#[test]
fn quality_report_opens_only_after_acquisition_and_can_be_dismissed() {
    use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2};
    use vna_core::quality::Report;

    assert!(QualityDialog::open(None).is_err());
    let report = Report {
        format: "test", backend: "replay".into(), frames: 1, elapsed_seconds: 1.,
        bytes_read: 8, bytes_per_second: 8., channels: Default::default(), note: "",
    };
    let mut dialog = QualityDialog::open(Some(&report)).unwrap();
    assert_eq!(serde_json::from_str::<serde_json::Value>(&dialog.0).unwrap()["frames"], 1);
    dialog.0 = dialog.0.repeat(20);
    let ctx = egui::Context::default();
    crate::theme::install_cjk_fonts(&ctx);
    crate::theme::apply_theme(&ctx, false);
    let mut open = false;
    let mut directory = None;
    let mut paint = |events| {
        ctx.run(RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.))),
            events, ..Default::default()
        }, |ctx| {
            open = dialog.render(ctx, &mut directory, &mut None);
        })
    };
    paint(vec![]);
    assert!(paint(vec![]).shapes.iter().any(|shape| matches!(&shape.shape,
        Shape::Text(text) if text.galley.job.text == "导出 JSON 报告")));
    let bounds = || ctx.read_response(egui::Id::new("acquisition_quality_report").with("move")).unwrap().rect;
    let original = bounds();
    for _ in 0..30 { paint(vec![]); }
    assert!((bounds().height() - 460.).abs() < 12., "{:?}", bounds());
    assert!((bounds().height() - original.height()).abs() < 2., "{:?}", bounds());
    assert!((original.width() - 640.).abs() < 12. && (original.height() - 460.).abs() < 12., "{original:?}");
    let drag = |from, to| {
        let button = |pos, pressed| Event::PointerButton {
            pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
        };
        [vec![Event::PointerMoved(from), button(from, true)],
            vec![Event::PointerMoved(to)], vec![button(to, false)]]
    };
    let title = original.left_top() + egui::vec2(100., 14.);
    for events in drag(title, title + egui::vec2(28., 18.)) { paint(events); }
    paint(vec![]);
    let moved = bounds();
    assert!(moved.left() > original.left() + 20. && moved.top() > original.top() + 10.);
    let corner = moved.right_bottom() - egui::vec2(1., 1.);
    for events in drag(corner, corner + egui::vec2(30., 20.)) { paint(events); }
    let output = paint(vec![]);
    let resized = bounds();
    assert!(resized.width() > moved.width() + 20. && resized.height() > moved.height() + 10.);
    assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
        Shape::Text(text) if text.galley.job.text == "导出 JSON 报告"
            && resized.contains(text.pos + text.galley.size()))));
    paint(vec![Event::Key { key: Key::Escape, physical_key: None, pressed: true,
        repeat: false, modifiers: Modifiers::NONE }]);
    assert!(!open);
}

struct DaspPreview {
    path: PathBuf,
    import: vna_formats::dasp::Import,
    rows: Vec<(bool, Option<String>)>,
    error: Option<String>,
}

impl DaspPreview {
    fn new(path: PathBuf, import: vna_formats::dasp::Import, session: &SessionConfig) -> Self {
        let targets = dasp_targets(session);
        let rows = import.channels.iter().map(|channel| {
            let target = targets.iter().find(|&&(number, _)| number == channel.index)
                .or_else(|| targets.first());
            (true, target.map(|(_, name)| (*name).to_owned()))
        }).collect();
        Self { path, import, rows, error: None }
    }

    fn apply(&self, session: &SessionConfig) -> vna_core::Result<(SessionConfig, usize)> {
        let selection = self.rows.iter().enumerate().filter(|(_, (selected, _))| *selected)
            .map(|(source, (_, target))| {
                let name = target.as_deref().ok_or_else(|| {
                    vna_core::Error::Invalid("请为每个选中的 DASP 参数选择目标通道".into())
                })?;
                session.ai_channels.iter().position(|channel| channel.name == name)
                    .map(|index| (source, index))
                    .ok_or_else(|| vna_core::Error::Invalid(format!("DASP 目标通道 {name} 已不存在，请重新选择")))
            }).collect::<vna_core::Result<Vec<_>>>()?;
        Ok((vna_formats::dasp::apply(session, &self.import, &selection)?, selection.len()))
    }
}

fn dasp_targets(session: &SessionConfig) -> Vec<(usize, &str)> {
    let mut targets: Vec<_> = session.ai_channels.iter().filter_map(|channel| {
        Some((vna_formats::dasp::channel_index(&channel.name)?, channel.name.as_str()))
    }).collect();
    targets.sort_unstable_by_key(|&(number, _)| number);
    targets
}

impl Default for AcquisitionViewState {
    fn default() -> Self {
        Self {
            tab: AcqTab::Channels,
            dasp_preview: None,
            usb_ranges: UsbDisplayRanges::default(),
        }
    }
}

impl AcquisitionViewState {
    pub(crate) fn has_dasp_preview(&self) -> bool {
        self.dasp_preview.is_some()
    }

    pub(crate) fn choose_dasp(
        &mut self, session: &SessionConfig, directory: Option<&Path>, status: &mut Option<String>,
    ) {
        let Some(path) = dialogs::open_files_in(
            "导入 DASP 参数", &[("DASP 参数 (*.ini *.par)", "*.ini;*.par")], false, directory,
        ).into_iter().next() else {
            return;
        };
        match vna_formats::dasp::load_channels(&path) {
            Ok(import) => self.dasp_preview = Some(DaspPreview::new(path, import, session)),
            Err(error) => *status = Some(format!("读取 DASP 失败：{error}")),
        }
    }

    pub(crate) fn render_dasp_dialog(
        &mut self, ctx: &egui::Context, session: &SessionConfig, idle: bool,
        p: Palette, status: &mut Option<String>,
    ) -> Option<(SessionConfig, PathBuf)> {
        let preview = self.dasp_preview.as_mut()?;
        let id = egui::Id::new("dasp_import_preview");
        let targets = dasp_targets(session);
        let mut open = true;
        let mut cancel = false;
        let mut result = None;
        let (window, body) = crate::acquisition_setup::file_menu_window(
            ctx, id, "导入 DASP 通道参数（预览）", egui::vec2(720., 390.), p, &mut open);
        window
            .min_size(body.min(egui::vec2(470., 265.)))
            .resizable(true)
            .show(ctx, |ui| {
                ui.set_min_size(ui.available_size());
                let path = preview.path.display().to_string();
                ui.add(egui::Label::new(&path).truncate(true)).on_hover_text(path);
                let note = "按原灵敏度换算为 EU/Volt，Gain 和 External gain 在工程量换算中各除一次。\n\
                    可按传感器选择导入目标通道；多个源参数不能同时导入同一目标。\n\
                    仅导入标签、启用状态、单位与灵敏度；保留当前零漂、量程、耦合和 IEPE。";
                let note_size = ui.painter().layout(note.into(), egui::TextStyle::Body.resolve(ui.style()),
                    p.text, ui.available_width()).size();
                let warning_height = if preview.import.rejected.is_empty() { 0. } else { 74. };
                let error_height = preview.error.as_ref().map_or(0., |_| {
                    ui.text_style_height(&egui::TextStyle::Body) + ui.spacing().item_spacing.y
                });
                let footer_height = note_size.y + warning_height + error_height + 24. + 3. * ui.spacing().item_spacing.y;
                let review_height = (ui.available_height() - footer_height).max(40.);
                const TITLES: [&str; 7] = ["导入", "源通道", "标签 / 传感器", "原灵敏度", "EU/Volt", "单位", "目标通道"];
                const WIDTHS: [f32; 7] = [32., 54., 156., 66., 78., 46., 88.];
                let row_height = ui.spacing().interact_size.y;
                egui::Frame::none().fill(p.control_bg).stroke(egui::Stroke::new(1., p.border))
                    .inner_margin(egui::Margin::same(4.)).show(ui, |ui| {
                    ui.add_enabled_ui(idle, |ui| {
                        egui::ScrollArea::horizontal()
                            .max_height((review_height - 10.).max(30.))
                            .auto_shrink([false, true]).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                for (title, width) in TITLES.into_iter().zip(WIDTHS) {
                                    ui.add_sized([width, row_height],
                                        egui::Label::new(egui::RichText::new(title).color(p.text).strong()));
                                }
                            });
                            ui.separator();
                            egui::ScrollArea::vertical().max_height(ui.available_height().max(24.))
                                .auto_shrink([false, false]).show(ui, |ui| {
                                egui::Grid::new("dasp_preview_grid").striped(true).show(ui, |ui| {
                                for (ch, (selected, target)) in preview.import.channels.iter().zip(&mut preview.rows) {
                                    ui.add_sized([WIDTHS[0], row_height], egui::Checkbox::new(selected, ""));
                                    let label = if ch.transducer.is_empty() {
                                        ch.label.clone()
                                    } else {
                                        format!("{}\n{}", ch.label, ch.transducer)
                                    };
                                    let cells = [
                                        format!("CH {}", ch.index + 1),
                                        label,
                                        vna_core::units::format_significant(ch.source_sensitivity, 6),
                                        vna_core::units::format_significant(ch.eu_per_volt, 10),
                                        ch.unit.clone(),
                                    ];
                                    for (index, text) in cells.into_iter().enumerate() {
                                        let cell = ui.add_sized([WIDTHS[index + 1], row_height],
                                            egui::Label::new(&text).wrap(index == 1).truncate(index != 1));
                                        if index == 3 {
                                            cell.on_hover_text(format!(
                                                "灵敏度：{} {}/({})\nGain={}；External gain={}\n\
                                                 EU/Volt = 1 / (灵敏度 × 电压单位换算 × Gain × External gain)\n\
                                                 仅用于工程量折算，不写入硬件增益。",
                                                ch.source_sensitivity, ch.voltage_unit, ch.unit, ch.gain, ch.external_gain));
                                        } else {
                                            cell.on_hover_text(text);
                                        }
                                    }
                                    let current = targets.iter().find(|(_, name)| target.as_deref() == Some(name))
                                        .map_or_else(|| "请选择".into(), |(index, _)| format!("CH {}", index + 1));
                                    egui::ComboBox::from_id_source(("dasp_target", ch.index))
                                        .width(WIDTHS[6]).selected_text(current).show_ui(ui, |ui| {
                                        for (index, name) in &targets {
                                            ui.selectable_value(target, Some((*name).to_owned()), format!("CH {}", index + 1));
                                        }
                                    });
                                    ui.end_row();
                                }
                                });
                            });
                        });
                    });
                });
                if let Some(error) = &preview.error {
                    ui.add(egui::Label::new(egui::RichText::new(error).color(p.danger)).truncate(true))
                        .on_hover_text(error);
                }
                ui.label(note);
                if !preview.import.rejected.is_empty() {
                    egui::ScrollArea::vertical().id_source("dasp_rejected")
                        .max_height(warning_height - ui.spacing().item_spacing.y)
                        .auto_shrink([false, false]).show(ui, |ui| {
                            ui.colored_label(p.danger, "以下通道未导入：");
                            for notice in &preview.import.rejected { ui.label(notice); }
                        });
                }
                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), 24.),
                    egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    cancel = ui.add_sized([72., 24.], egui::Button::new("取消")).clicked();
                    if ui.add_enabled(idle && preview.rows.iter().any(|(checked, _)| *checked),
                        egui::Button::new("应用选中").min_size(egui::vec2(85., 24.))).clicked()
                    {
                        match preview.apply(session) {
                            Ok((mapped, count)) => {
                                *status = Some(format!("已导入 {count} 个通道的传感器参数，硬件配置保持原值"));
                                result = Some((mapped, preview.path.clone()));
                            }
                            Err(error) => preview.error = Some(error.to_string()),
                        }
                    }
                });
            });
        if !open || cancel || result.is_some()
            || (!ctx.memory(|memory| memory.any_popup_open())
                && ctx.input(|input| input.key_pressed(egui::Key::Escape)))
        {
            self.dasp_preview = None;
        }
        result
    }
}

pub(crate) fn save_default(runtime: &Runtime, settings: acquisition_defaults::Settings, status: &mut Option<String>) {
    match acquisition_defaults::directory() {
        Ok(directory) => {
            runtime.request(Request::SaveAcquisitionDefault { directory, settings });
            *status = None;
        }
        Err(error) => *status = Some(error.to_string()),
    }
}

#[cfg(test)]
#[test]
fn dasp_preview_keeps_explicit_targets_and_rejects_duplicates_atomically() {
    use vna_formats::dasp::{Channel, Import};

    let session = SessionConfig::default();
    let make_source = |index| Channel {
        index,
        label: format!("Sensor {index}"),
        enabled: true,
        unit: "N".into(),
        eu_per_volt: 20.,
        source_sensitivity: 50.,
        gain: 1.,
        external_gain: 1.,
        voltage_unit: "mV",
        transducer: String::new(),
    };
    let import = Import { channels: vec![make_source(0), make_source(1)], rejected: vec![] };
    let mut preview = DaspPreview::new("Channel.ini".into(), import, &session);
    assert_eq!(preview.rows, [(true, Some("ai0".into())), (true, Some("ai1".into()))]);
    preview.rows[0].1 = Some("ai1".into());
    assert!(preview.apply(&session).is_err());
    preview.rows[0].0 = false;
    let mut session = session;
    session.ai_channels.swap(0, 1);
    let (mapped, count) = preview.apply(&session).unwrap();
    assert_eq!(count, 1);
    let mut expected = session.clone();
    let destination = &mut expected.ai_channels[0];
    destination.label = "Sensor 1".into();
    destination.enabled = true;
    destination.engineering_unit = "N".into();
    destination.sensitivity = 20.;
    destination.per_eu_mode = "/Volt".into();
    assert_eq!(mapped, expected);
    session.ai_channels.remove(0);
    assert!(preview.apply(&session).unwrap_err().to_string().contains("ai1"));

    let solo = SessionConfig { ai_channels: vec![SessionConfig::default().ai_channels[0].clone()], ..Default::default() };
    let directory = std::env::temp_dir().join(format!("vna-dasp-dialog-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("Channel.ini");
    std::fs::write(&path, "[DEFAULT]\nGain=2\nExternal gain=5\n\
        [Channel 2]\nLabel=Sensor 3\nSensitivity=10\nVoltage Unit=mV\nUnit=N\nTransducer=Force sensor\n\
        [Channel 0]\nLabel=Sensor 1\nSensitivity=20\nVoltage Unit=mV\nUnit=N\n\
        [Channel 3]\nInner gain=2\n").unwrap();
    let import = vna_formats::dasp::load_channels(&path).unwrap();
    assert_eq!(import.rejected.len(), 1);
    let original = SessionConfig::default();
    let default_preview = DaspPreview::new(path.clone(), vna_formats::dasp::load_channels(&path).unwrap(), &original);
    assert_eq!(default_preview.rows, [(true, Some("ai2".into())), (true, Some("ai0".into()))]);
    let (mapped, count) = default_preview.apply(&original).unwrap();
    assert_eq!(count, 2);
    assert_eq!(mapped.ai_channels[2].label, "Sensor 3");
    assert_eq!(mapped.ai_channels[2].sensitivity, 10.);
    assert_eq!(mapped.ai_channels[1], original.ai_channels[1]);
    let mut state = AcquisitionViewState {
        dasp_preview: Some(DaspPreview::new(path.clone(), import, &solo)),
        ..Default::default()
    };
    assert_eq!(state.dasp_preview.as_ref().unwrap().rows, [(true, Some("ai0".into())), (true, Some("ai0".into()))]);
    assert!(state.dasp_preview.as_ref().unwrap().apply(&solo).is_err());
    state.dasp_preview.as_mut().unwrap().rows[0].0 = false;

    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape, Vec2};
    let ctx = egui::Context::default();
    crate::theme::install_cjk_fonts(&ctx);
    crate::theme::apply_theme(&ctx, false);
    let mut action = None;
    let mut status = None;
    let mut frame = |events| {
        ctx.run(RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.))),
            events, ..Default::default()
        }, |ctx| {
            action = state.render_dasp_dialog(ctx, &solo, true, Palette::of(false), &mut status);
        })
    };
    for _ in 0..30 { frame(vec![]); }
    let output = frame(vec![]);
    let bounds = ctx.read_response(egui::Id::new("dasp_import_preview").with("move")).unwrap().rect;
    assert!((bounds.width() - 720.).abs() < 12. && (bounds.height() - 390.).abs() < 12., "{bounds:?}");
    let button = output.shapes.iter().find_map(|shape| match &shape.shape {
        Shape::Text(text) if text.galley.job.text == "应用选中"
            && bounds.contains(text.pos + text.galley.size()) => Some(text.pos + text.galley.size() * 0.5),
        _ => None,
    }).expect("DASP apply button fits in the preview dialog");
    let pointer = |pressed| Event::PointerButton { pos: button, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
    frame(vec![Event::PointerMoved(button), pointer(true)]);
    frame(vec![pointer(false)]);
    let (session, source) = action.unwrap();
    assert_eq!(session.ai_channels[0].label, "Sensor 1");
    assert_eq!(source, path);
    assert!(state.dasp_preview.is_none());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(directory).unwrap();
}

pub fn render_acquisition_settings_page(
    ui: &mut egui::Ui,
    state: &mut AcquisitionViewState,
    session: &mut SessionConfig,
    backend_id: &str,
    hardware: &HardwareControls,
    device_text: &str,
    snapshot: &Snapshot,
    runtime: &Runtime,
    display: &vna_formats::project::Display,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    let idle = !snapshot.running && !snapshot.busy;
    theme::card_frame(p).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            theme::section_title(ui, "采集参数与仪器配置", Some("所有参数在下次点击瞬时/平均/连续记录时生效"), p);
            ui.add_enabled_ui(idle, |ui| {
                if theme::primary_button(ui, "应用到当前会话", p).clicked() {
                    runtime.request(Request::ConfigureSession { session: session.clone() });
                }
                if ui.button("读取会话 JSON").clicked() {
                    if let Some(path) = dialogs::open_file("读取采集会话配置", &[("JSON 会话 (*.json)", "*.json")]) {
                        runtime.request(Request::LoadSession { path });
                    }
                }
                if ui.button("保存会话 JSON").clicked() {
                    if let Some(path) = dialogs::save_file("保存采集会话配置", "session.json", "json", &[("JSON 会话 (*.json)", "*.json")]) {
                        runtime.request(Request::SaveConfiguration { path, session: session.clone() });
                    }
                }
            });
        });

        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut state.tab, AcqTab::Channels, "通道与校准");
            ui.selectable_value(&mut state.tab, AcqTab::TriggerAvg, "触发与平均");
            ui.selectable_value(&mut state.tab, AcqTab::SmartHit, "智能选锤与模态窗");
            ui.selectable_value(&mut state.tab, AcqTab::ExcitationRecord, "模拟激励与连续记录");
            ui.selectable_value(&mut state.tab, AcqTab::DefaultsDasp, "默认配置 / DASP 导入");
        });
    });

    ui.add_space(8.0);

    ui.add_enabled_ui(idle, |ui| match state.tab {
        AcqTab::Channels => render_channels_tab(ui, session, backend_id, hardware, &state.usb_ranges, p),
        AcqTab::TriggerAvg => render_trigger_avg_tab(ui, session, p),
        AcqTab::SmartHit => render_smart_hit_tab(ui, session, p),
        AcqTab::ExcitationRecord => render_excitation_record_tab(ui, session, p, status_toast),
        AcqTab::DefaultsDasp => render_defaults_dasp_tab(ui, state, session, backend_id, device_text, snapshot, runtime, display, p, status_toast),
    });
}

fn render_channels_tab(
    ui: &mut egui::Ui, session: &mut SessionConfig, backend: &str,
    hardware: &HardwareControls, ranges: &UsbDisplayRanges, p: Palette,
) {
    let uses_profile = matches!(backend, "usb" | "netdaq");
    theme::card_frame(p).show(ui, |ui| {
        theme::section_title(ui, "输入通道与传感器校准", Some("显示名仅用于图例与归档，采集仍按原物理通道执行"), p);
        ui.add_space(6.0);
        egui::ScrollArea::horizontal().show(ui, |ui| {
            egui::Grid::new("acq_channels_table").striped(true).spacing([8.0, 6.0]).show(ui, |ui| {
                ui.strong("启用");
                ui.strong("参考");
                ui.strong("通道");
                ui.strong("显示名称");
                ui.strong("耦合");
                ui.strong("IEPE(mA)");
                ui.strong("量程(V)");
                ui.strong("灵敏度");
                ui.strong("单位");
                ui.strong("/EU 模式");
                ui.strong("去直流");
                ui.strong("截止Hz");
                ui.end_row();

                for (i, ch) in session.ai_channels.iter_mut().enumerate() {
                    ui.checkbox(&mut ch.enabled, "");
                    let is_ref = session.acquisition.reference_channel == ch.name;
                    if ui.radio(is_ref, "").clicked() {
                        session.acquisition.reference_channel = ch.name.clone();
                    }
                    ui.label(&ch.name);
                    ui.add(egui::TextEdit::singleline(&mut ch.label).desired_width(82.0).hint_text(&ch.name));
                    if uses_profile {
                        ui.push_id(("hardware_channel", i), |ui| {
                            let input = hardware.input(ch);
                            channel_hardware::render_device_coupling(ui, ch, input, true, 66.);
                            ui.label(input.map_or_else(|| "—".into(), |input| input.iepe_label(ch)));
                            if input.is_some_and(Input::software_range) {
                                ui.label(crate::channel_range::label(ranges.full_scale(ch)));
                            } else {
                                channel_hardware::render_device_range(ui, ch, input, true, 66.);
                            }
                        });
                    } else {
                        egui::ComboBox::from_id_source(("ch_coup", i))
                            .width(66.0)
                            .selected_text(&ch.coupling)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut ch.coupling, "ac".into(), "AC");
                                ui.selectable_value(&mut ch.coupling, "dc".into(), "DC");
                                ui.selectable_value(&mut ch.coupling, "bias".into(), "IEPE/Bias");
                            });
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut ch.iepe_enabled, "");
                            ui.add_enabled(ch.iepe_enabled, egui::DragValue::new(&mut ch.iepe_current_ma).speed(0.1).clamp_range(0.0..=10.0));
                        });
                        ui.add(egui::DragValue::new(&mut ch.full_scale).speed(0.5).clamp_range(0.01..=100.0));
                    }
                    ui.add(egui::DragValue::new(&mut ch.sensitivity).speed(0.1).clamp_range(1e-6..=1e6));
                    ui.add(egui::TextEdit::singleline(&mut ch.engineering_unit).desired_width(54.0));
                    egui::ComboBox::from_id_source(("ch_eu", i))
                        .width(72.0)
                        .selected_text(&ch.per_eu_mode)
                        .show_ui(ui, |ui| {
                            for m in ["/Volt", "/mV", "/uV", "/kV", "Off"] {
                                ui.selectable_value(&mut ch.per_eu_mode, m.into(), m);
                            }
                        });
                    if ui.checkbox(&mut ch.dc_removal_enabled, "").changed() {
                        ch.dc_removal_configured = true;
                    }
                    ui.add_enabled(
                        ch.dc_removal_enabled,
                        egui::DragValue::new(&mut ch.dc_removal_cutoff_hz).speed(0.1).clamp_range(0.01..=500.0),
                    );
                    ui.end_row();
                }
            });
        });
    });
}

fn render_trigger_avg_tab(ui: &mut egui::Ui, session: &mut SessionConfig, p: Palette) {
    ui.columns(2, |cols| {
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "软件触发配置", Some("支持正负脉冲检测、跨包预触发与手动 Arm"), p);
                ui.add_space(6.0);
                let trig = &mut session.acquisition.trigger;
                egui::Grid::new("trig_grid").spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("触发模式:");
                    egui::ComboBox::from_id_source("trig_mode")
                        .width(180.0)
                        .selected_text(&trig.mode)
                        .show_ui(ui, |ui| {
                            for mode in ["Off (Free Run)", "Every Frame", "First Frame", "Manual Arm", "1st-Manual Arm"] {
                                if ui.selectable_value(&mut trig.mode, mode.into(), mode).changed() {
                                    trig.enabled = mode != "Off (Free Run)";
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("触发源通道:");
                    egui::ComboBox::from_id_source("trig_src")
                        .width(120.0)
                        .selected_text(&trig.source)
                        .show_ui(ui, |ui| {
                            for ch in &session.ai_channels {
                                ui.selectable_value(&mut trig.source, ch.name.clone(), ch.display_name());
                            }
                        });
                    ui.end_row();

                    ui.label("按量程百分比:");
                    let mut use_pct = trig.level_percent.is_some();
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut use_pct, "启用").changed() {
                            trig.level_percent = if use_pct { Some(10.0) } else { None };
                        }
                        if let Some(pct) = &mut trig.level_percent {
                            let minimum = pct.min(0.1);
                            ui.add(egui::DragValue::new(pct).speed(1.0).clamp_range(minimum..=100.0).suffix(" %"));
                        }
                    });
                    ui.end_row();

                    ui.label("阈值 (V):");
                    render_trigger_volts(ui, trig, &session.ai_channels);
                    ui.end_row();

                    ui.label("Delay (% 帧长):");
                    ui.add(egui::DragValue::new(&mut trig.pretrigger_samples).speed(1.0).clamp_range(-99..=100).suffix(" %"));
                    ui.end_row();

                    ui.label("等待超时 (s):");
                    ui.add(egui::DragValue::new(&mut trig.timeout_seconds).speed(0.5).clamp_range(0.1..=3600.0));
                    ui.end_row();
                });
            });
        });

        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "时基、窗函数与平均", None, p);
                ui.add_space(6.0);
                let acq = &mut session.acquisition;
                egui::Grid::new("avg_grid").spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("采样率 (Hz):");
                    ui.add(egui::DragValue::new(&mut acq.sample_rate).speed(64.0).clamp_range(128.0..=102400.0));
                    ui.end_row();
                    ui.label("分析带宽 (Hz):");
                    ui.add(egui::DragValue::new(&mut acq.bandwidth_hz).speed(50.0).clamp_range(10.0..=51200.0));
                    ui.end_row();
                    ui.label("帧长点数:");
                    ui.add(egui::DragValue::new(&mut acq.frame_size).speed(128.0).clamp_range(128..=65536));
                    ui.end_row();
                    ui.label("窗函数:");
                    let window_name = acquisition_window_index(&acq.processing_window)
                        .map_or(acq.processing_window.as_str(), |index| ACQUISITION_WINDOWS[index].name);
                    egui::ComboBox::from_id_source("acq_win")
                        .width(140.0)
                        .selected_text(window_name)
                        .show_ui(ui, |ui| {
                            for window in ACQUISITION_WINDOWS {
                                ui.selectable_value(&mut acq.processing_window, window.name.into(), window.name);
                            }
                        });
                    ui.end_row();
                    ui.label("相关补零 (Zp):");
                    ui.checkbox(&mut acq.zero_padding, "启用");
                    ui.end_row();
                    ui.label("自由运行重叠:");
                    ui.horizontal_wrapped(|ui| {
                        ui.add(egui::DragValue::new(&mut acq.overlap_percent).clamp_range(0..=100).suffix(" %"))
                            .on_hover_text("100% 代表旧版最大重叠档，每次前进帧长的 1/8。");
                        ui.selectable_value(&mut acq.overlap_percent, 100, "最大重叠");
                    });
                    ui.end_row();
                    ui.label("平均模式:");
                    egui::ComboBox::from_id_source("avg_mode")
                        .width(140.0)
                        .selected_text(&acq.averaging.mode)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut acq.averaging.mode, "linear".into(), "线性平均 (Linear)");
                            ui.selectable_value(&mut acq.averaging.mode, "exponential".into(), "指数平均 (Exponential)");
                            ui.selectable_value(&mut acq.averaging.mode, "peak".into(), "峰值保持 (Peak)");
                        });
                    ui.end_row();
                    ui.label("目标平均次数:");
                    ui.add(egui::DragValue::new(&mut acq.averaging.count).clamp_range(1..=10000));
                    ui.end_row();
                    if acq.averaging.mode == "exponential" {
                        ui.label("指数衰减系数 α:");
                        ui.add(egui::DragValue::new(&mut acq.averaging.exponential_alpha).speed(0.02).clamp_range(0.01..=1.0));
                        ui.end_row();
                    }
                });
            });
        });
    });
}

fn render_smart_hit_tab(ui: &mut egui::Ui, session: &mut SessionConfig, p: Palette) {
    let m = &mut session.acquisition.modal;
    ui.columns(2, |cols| {
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "模态力窗、指数窗与剔除", None, p);
                ui.add_space(6.0);
                ui.checkbox(&mut m.enabled, "启用模态锤击处理");
                ui.add_enabled_ui(m.enabled, |ui| {
                    egui::Grid::new("modal_win_grid").spacing([10.0, 6.0]).show(ui, |ui| {
                        ui.checkbox(&mut m.force_window_enabled, "力窗占比:");
                        ui.add_enabled(m.force_window_enabled, egui::DragValue::new(&mut m.force_window_fraction).speed(0.02).clamp_range(0.01..=1.0));
                        ui.end_row();
                        ui.checkbox(&mut m.exponential_window_enabled, "响应指数窗末值:");
                        ui.add_enabled(m.exponential_window_enabled, egui::DragValue::new(&mut m.exponential_decay_fraction).speed(0.01).clamp_range(0.001..=1.0));
                        ui.end_row();
                        ui.checkbox(&mut m.reject_double_hit, "双击剔除阈值:");
                        ui.add_enabled(m.reject_double_hit, egui::DragValue::new(&mut m.double_hit_threshold).speed(0.05).clamp_range(0.05..=1.0));
                        ui.end_row();
                        ui.label("双击检测延时比例:");
                        ui.add_enabled(m.reject_double_hit, egui::DragValue::new(&mut m.double_hit_delay_fraction).speed(0.02).clamp_range(0.01..=0.9));
                        ui.end_row();
                        ui.checkbox(&mut m.reject_overload, "过载自动剔除");
                        ui.label("");
                        ui.end_row();
                    });
                });
            });
        });

        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "智能选锤与首锤软件量程", Some("仅更新软件量程与触发阈值，不自动改硬件"), p);
                ui.add_space(6.0);
                ui.checkbox(&mut m.smart_hit_enabled, "启用智能一致性选锤（需 Every Frame + 线性平均 ≥ 3）");
                ui.add_enabled_ui(m.smart_hit_enabled, |ui| {
                    egui::Grid::new("smart_hit_grid").spacing([10.0, 6.0]).show(ui, |ui| {
                        ui.checkbox(&mut m.smart_hit_auto_range_enabled, "首锤自动量程，初始触发 (V):");
                        ui.add_enabled(m.smart_hit_auto_range_enabled, egui::DragValue::new(&mut m.smart_hit_initial_trigger_v).speed(0.005).clamp_range(0.001..=9.5));
                        ui.end_row();
                        ui.label("幅值/相位一致性容差:");
                        ui.add(egui::DragValue::new(&mut m.smart_hit_tolerance).speed(0.02).clamp_range(0.01..=2.0));
                        ui.end_row();
                        ui.label("判定频带 (Hz):");
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut m.smart_hit_min_hz).prefix("起 ").clamp_range(0.0..=50000.0));
                            ui.add(egui::DragValue::new(&mut m.smart_hit_max_hz).prefix("止 ").clamp_range(0.0..=50000.0));
                        });
                        ui.end_row();
                        ui.checkbox(&mut m.smart_hit_force_limits, "力峰值限制 (EU):");
                        ui.horizontal(|ui| {
                            ui.add_enabled(m.smart_hit_force_limits, egui::DragValue::new(&mut m.smart_hit_force_min).prefix("下限 ").clamp_range(0.0..=1e6));
                            ui.add_enabled(m.smart_hit_force_limits, egui::DragValue::new(&mut m.smart_hit_force_max).prefix("上限 ").clamp_range(0.0..=1e6));
                        });
                        ui.end_row();
                    });
                });
            });
        });
    });
}

fn render_excitation_record_tab(
    ui: &mut egui::Ui,
    session: &mut SessionConfig,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    ui.columns(2, |cols| {
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "模拟激励源", Some("适用于模拟后端，真实设备 AO 仍待验收"), p);
                ui.add_space(6.0);
                let exc = &mut session.acquisition.excitation;
                ui.checkbox(&mut exc.enabled, "启用模拟激励输出");
                egui::Grid::new("exc_grid").spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("波形类型:");
                    egui::ComboBox::from_id_source("exc_mode")
                        .width(150.0)
                        .selected_text(&exc.mode)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut exc.mode, "external".into(), "外部 (external)");
                            ui.selectable_value(&mut exc.mode, "tone".into(), "正弦波 (tone)");
                            ui.selectable_value(&mut exc.mode, "chirp".into(), "对数扫频 (chirp)");
                            ui.selectable_value(&mut exc.mode, "random".into(), "高斯随机 (random)");
                        });
                    ui.end_row();
                    ui.label("幅值 (V) / 偏置 (V):");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut exc.amplitude).speed(0.1).clamp_range(0.0..=10.0));
                        ui.add(egui::DragValue::new(&mut exc.offset).speed(0.1).clamp_range(-10.0..=10.0));
                    });
                    ui.end_row();
                    ui.label("单频正弦 (Hz):");
                    ui.add(egui::DragValue::new(&mut exc.tone_hz).speed(1.0).clamp_range(0.1..=50000.0));
                    ui.end_row();
                    ui.label("扫频范围 (Hz):");
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut exc.chirp_start_hz).prefix("起 ").clamp_range(0.1..=50000.0));
                        ui.add(egui::DragValue::new(&mut exc.chirp_stop_hz).prefix("止 ").clamp_range(0.1..=50000.0));
                    });
                    ui.end_row();
                    ui.label("随机种子:");
                    ui.add(egui::DragValue::new(&mut exc.random_seed));
                    ui.end_row();
                });
                ui.add_space(6.0);
                if ui.button("导出单帧激励波形 CSV").clicked() {
                    if let Some(path) = dialogs::save_file("导出激励波形", "excitation.csv", "csv", dialogs::CSV_FILTERS) {
                        match excitation::generate(&session.acquisition.excitation, session.acquisition.sample_rate, session.acquisition.frame_size) {
                            Ok(values) => {
                                let fs = session.acquisition.sample_rate.max(1.0);
                                let res: Result<(), String> = (|| {
                                    let mut w = csv::Writer::from_path(&path).map_err(|e| e.to_string())?;
                                    w.write_record(["time_s", "voltage_v"]).map_err(|e| e.to_string())?;
                                    for (i, v) in values.iter().enumerate() {
                                        w.write_record([format!("{}", i as f64 / fs), format!("{v}")]).map_err(|e| e.to_string())?;
                                    }
                                    w.flush().map_err(|e| e.to_string())?;
                                    Ok(())
                                })();
                                *status_toast = Some(match res {
                                    Ok(()) => format!("已导出激励波形：{}", path.display()),
                                    Err(e) => format!("导出失败：{e}"),
                                });
                            }
                            Err(e) => *status_toast = Some(format!("生成激励失败：{e}")),
                        }
                    }
                }
            });
        });

        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "连续记录设置", Some("支持二进制或 Python 兼容 DAT 分段落盘"), p);
                ui.add_space(6.0);
                let rec = &mut session.acquisition.recording;
                egui::Grid::new("rec_cfg_grid").spacing([10.0, 6.0]).show(ui, |ui| {
                    ui.label("落盘格式:");
                    egui::ComboBox::from_id_source("rec_fmt")
                        .width(180.0)
                        .selected_text(match rec.format {
                            RecordingFormat::Binary => "原生二进制 (Binary)",
                            RecordingFormat::Text => "文本 DAT (Text)",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut rec.format, RecordingFormat::Binary, "原生二进制 (Binary)");
                            ui.selectable_value(&mut rec.format, RecordingFormat::Text, "文本 DAT (Text)");
                        });
                    ui.end_row();
                    ui.label("单分段时长 (秒):");
                    ui.add(egui::DragValue::new(&mut rec.segment_seconds).speed(10.0).clamp_range(5.0..=86400.0));
                    ui.end_row();
                });
            });
        });
    });
}

fn render_defaults_dasp_tab(
    ui: &mut egui::Ui,
    state: &mut AcquisitionViewState,
    session: &mut SessionConfig,
    backend_id: &str,
    device_text: &str,
    snapshot: &Snapshot,
    runtime: &Runtime,
    display: &vna_formats::project::Display,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    ui.columns(2, |cols| {
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "后端默认配置与设备维护", Some(&format!("当前后端: {backend_id}")), p);
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    if theme::primary_button(ui, "保存为当前后端默认", p).clicked() {
                        save_default(runtime, acquisition_defaults::Settings {
                            backend: backend_id.to_owned(),
                            device: device_text.to_owned(),
                            session: session.clone(),
                            display: display.clone(),
                        }, status_toast);
                    }
                    if ui.button("恢复当前后端默认").clicked() {
                        if let Ok(directory) = acquisition_defaults::directory() {
                            runtime.request(Request::LoadAcquisitionDefault {
                                directory,
                                backend: Some(backend_id.to_string()),
                                quiet: false,
                            });
                        }
                    }
                    if ui.button("导入旧版 VNA 采集配置").clicked() {
                        if let Some(path) = dialogs::open_file("选择旧版 VNA/default.vna", &[("VNA (*.vna;*.mat)", "*.vna;*.mat")]) {
                            runtime.request(Request::ImportLegacyAcquisitionDefault {
                                path,
                                backend: backend_id.to_string(),
                                device: device_text.to_string(),
                            });
                        }
                    }
                });
                ui.add_space(8.0);
                if !snapshot.acquisition_import_notices.is_empty() {
                    theme::soft_panel_frame(p).show(ui, |ui| {
                        ui.strong("最近一次导入提示:");
                        for note in &snapshot.acquisition_import_notices {
                            ui.label(egui::RichText::new(format!("• {note}")).size(11.5).color(p.warning));
                        }
                    });
                    ui.add_space(8.0);
                }
                ui.separator();
                if ui.button("清除 USB2404 去直流记忆基线").clicked() {
                    runtime.request(Request::ClearUsbDcBaselines);
                    *status_toast = Some("已请求清除 USB2404 记忆基线".into());
                }
            });
        });

        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                theme::section_title(ui, "导入 DASP 通道传感器参数", Some("支持 Channel.ini / CH n.par，仅映射工程单位灵敏度"), p);
                ui.add_space(6.0);
                if ui.button("选择 DASP 通道文件…").clicked() {
                    state.choose_dasp(session, None, status_toast);
                }
            });
        });
    });
}

pub fn render_quality_impact_page(
    ui: &mut egui::Ui,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    ui.columns(2, |cols| {
        // Left: Acquisition Quality Report
        cols[0].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::section_title(ui, "采集质量报告", Some("按宿主交付原始电压统计"), p);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(report) = &snapshot.acquisition_quality {
                            if ui.small_button("导出 JSON").clicked() {
                                if let Some(path) = dialogs::save_file("导出采集质量报告", "acquisition_quality.json", "json", &[("JSON (*.json)", "*.json")]) {
                                    let res = std::fs::File::create(&path)
                                        .map_err(|e| e.to_string())
                                        .and_then(|f| serde_json::to_writer_pretty(f, report.as_ref()).map_err(|e| e.to_string()));
                                    *status_toast = Some(match res {
                                        Ok(()) => format!("已导出质量报告：{}", path.display()),
                                        Err(e) => format!("导出失败：{e}"),
                                    });
                                }
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                if let Some(report) = &snapshot.acquisition_quality {
                    ui.horizontal_wrapped(|ui| {
                        theme::pill_badge(ui, &format!("后端: {}", report.backend), p.accent_soft, p.accent);
                        theme::pill_badge(ui, &format!("总帧数: {}", report.frames), p.accent_soft, p.accent);
                        theme::pill_badge(ui, &format!("吞吐: {:.1} KB/s", report.bytes_per_second / 1024.0), p.accent_soft, p.accent);
                    });
                    ui.add_space(6.0);
                    egui::ScrollArea::horizontal().show(ui, |ui| {
                        egui::Grid::new("quality_table").striped(true).spacing([8.0, 5.0]).show(ui, |ui| {
                            ui.strong("通道");
                            ui.strong("样本数");
                            ui.strong("均值 (V)");
                            ui.strong("RMS (V)");
                            ui.strong("AC RMS");
                            ui.strong("峰峰值 (V)");
                            ui.strong("近量程%");
                            ui.strong("去直流RMS");
                            ui.end_row();
                            let fmt = |v: Option<f64>| v.map_or("-".into(), |x| format!("{x:.4}"));
                            for (name, ch) in &report.channels {
                                ui.label(name);
                                ui.label(format!("{}", ch.samples));
                                ui.label(fmt(ch.mean_v));
                                ui.label(fmt(ch.rms_v));
                                ui.label(fmt(ch.ac_rms_v));
                                ui.label(fmt(ch.peak_to_peak_v));
                                let rail_str = ch.rail_fraction.map_or("-".into(), |f| format!("{:.2}%", f * 100.0));
                                ui.label(rail_str);
                                ui.label(fmt(ch.processed_voltage.as_ref().map(|pv| pv.rms_v)));
                                ui.end_row();
                            }
                        });
                    });
                    ui.add_space(4.0);
                    ui.label(egui::RichText::new(report.note).size(10.5).color(p.muted_text));
                } else {
                    ui.label(egui::RichText::new("尚未开始采集或回放，暂无质量统计。").color(p.muted_text));
                }
            });
        });

        // Right: Smart Impact Rejection History
        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::section_title(ui, "智能选锤与剔除历史", Some("最多保留最近 200 次敲击记录"), p);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if snapshot.impact.is_some() && ui.small_button("导出历史 CSV").clicked() {
                            if let Some(path) = dialogs::save_file("导出选锤历史", "impact_history.csv", "csv", dialogs::CSV_FILTERS) {
                                runtime.request(Request::ExportImpacts { path });
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                if let Some(fh) = &snapshot.first_hit {
                    theme::soft_panel_frame(p).show(ui, |ui| {
                        ui.label(format!(
                            "首锤状态: {} · 通道 {} · 峰值 {:.4} V · 软件量程 {:.3} V · 软件触发 {:.4} V（硬件未重配）",
                            fh.state, fh.channel, fh.peak_v, fh.full_scale_v, fh.trigger_level_v
                        ));
                    });
                    ui.add_space(6.0);
                }
                if let Some(rep) = &snapshot.impact {
                    ui.horizontal_wrapped(|ui| {
                        theme::pill_badge(ui, &format!("尝试 {}", rep.attempted), p.accent_soft, p.accent);
                        theme::pill_badge(ui, &format!("已接受 {}", rep.accepted), p.success, Color32::WHITE);
                        if rep.consecutive_rejections > 0 {
                            theme::pill_badge(ui, &format!("连拒 {}", rep.consecutive_rejections), p.warning, Color32::WHITE);
                        }
                    });
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(380.0).show(ui, |ui| {
                        egui::Grid::new("impact_hist_grid").striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
                            ui.strong("#");
                            ui.strong("判定");
                            ui.strong("力峰值");
                            ui.strong("偏差");
                            ui.strong("原因 / 备注");
                            ui.end_row();
                            for item in rep.history.iter().rev() {
                                ui.label(format!("{}", item.number));
                                let col = if item.state == "accepted" { p.success } else { p.danger };
                                theme::pill_badge(ui, &item.state, col, Color32::WHITE);
                                ui.label(format!("{:.3} {}", item.force_peak, rep.force_unit));
                                ui.label(item.deviation.map_or("-".into(), |d| format!("{d:.3}")));
                                ui.label(&item.reason);
                                ui.end_row();
                            }
                        });
                    });
                } else {
                    ui.label(egui::RichText::new("启用模态/智能选锤并执行平均采集后，将在此实时显示每次敲击判定记录。").color(p.muted_text));
                }
            });
        });
    });
}
