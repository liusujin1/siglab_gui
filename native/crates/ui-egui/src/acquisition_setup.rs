use crate::{acquisition_view, channel_hardware::{self, HardwareControls}, theme::Palette};
use egui::{Align2, Button, Color32, Context, DragValue, Id, ScrollArea, Ui, Vec2};
use vna_core::{ChannelConfig, Error, Result, SessionConfig};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupKind {
    Channels,
    Excitation,
    Modal,
    DcRemoval,
}

pub(crate) struct SetupDialog {
    kind: SetupKind,
    draft: SessionConfig,
    error: Option<String>,
    clear_baselines: bool,
}

pub(crate) enum SetupAction {
    Apply { session: SessionConfig, close: bool, clear_baselines: bool },
    Save,
    Close,
}

impl SetupDialog {
    pub(crate) fn new(ctx: &Context, kind: SetupKind, session: &SessionConfig) -> Self {
        ctx.memory_mut(|memory| {
            memory.close_popup();
            if let Some(id) = memory.focused() {
                memory.surrender_focus(id);
            }
        });
        let mut draft = session.clone();
        if kind == SetupKind::DcRemoval {
            for channel in &mut draft.ai_channels {
                channel.dc_removal_cutoff_hz = channel.dc_removal_cutoff_hz
                    .clamp(0.001, dc_cutoff_limit(session));
            }
        }
        Self { kind, draft, error: None, clear_baselines: false }
    }

    fn updated_session(&self, session: &SessionConfig, backend: &str) -> Result<SessionConfig> {
        let mut next = session.clone();
        match self.kind {
            SetupKind::Channels => {
                if !same_channels(&session.ai_channels, &self.draft.ai_channels) {
                    return Err(Error::Invalid("通道列表已变更，请先撤销并重读当前配置".into()));
                }
                next.ai_channels.clone_from(&self.draft.ai_channels);
                for channel in &mut next.ai_channels {
                    channel.label = channel.label.trim().to_owned();
                    channel.engineering_unit = channel.engineering_unit.trim().to_owned();
                    if channel.engineering_unit.is_empty() {
                        channel.engineering_unit = "V".into();
                    }
                }
                next.acquisition.reference_channel.clone_from(&self.draft.acquisition.reference_channel);
                sync_channel_selection(&mut next, backend);
                vna_core::impact::refresh_percentage_trigger(&mut next)?;
            }
            SetupKind::Modal => {
                next.acquisition.modal.clone_from(&self.draft.acquisition.modal);
                validate_modal_settings(&next)?;
            }
            SetupKind::Excitation => {
                next.acquisition.excitation.clone_from(&self.draft.acquisition.excitation);
                if next.acquisition.excitation.mode == "sine" {
                    next.acquisition.excitation.mode = "tone".into();
                }
                next.ao_channel.clone_from(&self.draft.ao_channel);
            }
            SetupKind::DcRemoval => {
                if !supports_dc_removal(backend) {
                    return Err(Error::Invalid("当前采集设备不使用软件自动去直流".into()));
                }
                if !same_channels(&session.ai_channels, &self.draft.ai_channels) {
                    return Err(Error::Invalid("通道列表已变更，请重新打开自动去直流设置".into()));
                }
                for (channel, draft) in next.ai_channels.iter_mut().zip(&self.draft.ai_channels) {
                    if channel.dc_removal_enabled != draft.dc_removal_enabled
                        || channel.dc_removal_cutoff_hz != draft.dc_removal_cutoff_hz
                    {
                        channel.dc_removal_enabled = draft.dc_removal_enabled;
                        channel.dc_removal_cutoff_hz = draft.dc_removal_cutoff_hz;
                        channel.dc_removal_configured = true;
                    }
                    if channel.enabled && channel.dc_removal_enabled {
                        vna_core::filter::DcRemoval::new(next.acquisition.sample_rate, channel.dc_removal_cutoff_hz, None)
                            .map_err(|_| Error::Invalid(format!("{} 的自动去直流截止频率必须低于采样率的一半", channel.name)))?;
                    }
                }
            }
        }
        next.validate()?;
        Ok(next)
    }

    pub(crate) fn render(
        &mut self,
        ctx: &Context,
        current: &SessionConfig,
        backend: &str,
        hardware: &HardwareControls,
        idle: bool,
        p: Palette,
    ) -> Option<SetupAction> {
        let (title, width): (&str, f32) = match self.kind {
            SetupKind::Channels => ("通道设置", 914.),
            SetupKind::Excitation => ("设置", 756.),
            SetupKind::Modal => ("模态参数", 530.),
            SetupKind::DcRemoval => ("自动去直流（软件 AC 耦合）", 590.),
        };
        let screen = ctx.screen_rect();
        let mut open = true;
        let mut action = None;
        let dialog_id = Id::new("acquisition_setup");
        modal_backdrop(ctx, dialog_id);
        egui::Window::new(title)
            .id(dialog_id)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .open(&mut open)
            .default_width(width.min((screen.width() - 48.).max(260.)))
            .collapsible(false)
            .show(ctx, |ui| {
                ScrollArea::both().max_height((screen.height() - 120.).max(140.)).show(ui, |ui| {
                    ui.add_enabled_ui(idle, |ui| match self.kind {
                        SetupKind::Channels => render_channels(ui, &mut self.draft, backend, hardware),
                        SetupKind::Excitation => render_excitation(ui, &mut self.draft, backend),
                        SetupKind::Modal => render_modal(ui, &mut self.draft),
                        SetupKind::DcRemoval => render_dc_removal(ui, &mut self.draft),
                    });
                });
                if let Some(error) = &self.error {
                    ui.colored_label(p.danger, error);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if self.kind != SetupKind::Excitation
                        && ui.add_enabled(idle, Button::new("应用")).clicked()
                    {
                        match self.updated_session(current, backend) {
                            Ok(next) => {
                                self.error = None;
                                self.draft = next.clone();
                                action = Some(SetupAction::Apply {
                                    session: next,
                                    close: self.kind == SetupKind::DcRemoval,
                                    clear_baselines: self.clear_baselines && backend == "usb",
                                });
                            }
                            Err(error) => self.error = Some(error.to_string()),
                        }
                    }
                    if self.kind == SetupKind::Channels {
                        if ui.button("撤销").clicked() {
                            self.draft = current.clone();
                            self.error = None;
                        }
                        if ui.add_enabled(idle, Button::new("另存为")).clicked() {
                            action = Some(SetupAction::Save);
                        }
                    }
                    if self.kind == SetupKind::DcRemoval && backend == "usb" {
                        let label = if self.clear_baselines { "待清除（应用后生效）" } else { "清除记忆基线" };
                        if ui.add_enabled(idle && !self.clear_baselines, Button::new(label)).clicked() {
                            self.clear_baselines = true;
                        }
                    }
                    let close_label = if matches!(self.kind, SetupKind::Modal | SetupKind::DcRemoval) { "取消" } else { "关闭" };
                    if ui.button(close_label).clicked() {
                        action = Some(SetupAction::Close);
                    }
                });
            });
        let close = !open
            || matches!(action, Some(SetupAction::Close))
            || (!ctx.memory(|memory| memory.any_popup_open())
                && ctx.input(|input| input.key_pressed(egui::Key::Escape)));
        if !close {
            return action;
        }
        if self.kind == SetupKind::Excitation && idle {
            if current.acquisition.excitation != self.draft.acquisition.excitation
                || current.ao_channel != self.draft.ao_channel
            {
                return match self.updated_session(current, backend) {
                    Ok(session) => Some(SetupAction::Apply { session, close: true, clear_baselines: false }),
                    Err(error) => {
                        self.error = Some(error.to_string());
                        None
                    }
                };
            }
        }
        Some(SetupAction::Close)
    }
}

pub(crate) fn modal_backdrop(ctx: &Context, dialog_id: Id) {
    let screen = ctx.screen_rect();
    egui::Area::new(dialog_id.with("backdrop"))
        .order(egui::Order::Middle)
        .movable(false)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
            ui.painter().rect_filled(rect, 0., Color32::from_black_alpha(64));
        });
    ctx.move_to_top(egui::LayerId::new(egui::Order::Middle, dialog_id));
}

pub(crate) fn supports_dc_removal(backend: &str) -> bool {
    matches!(backend, "usb" | "netdaq" | "replay")
}

fn dc_cutoff_limit(session: &SessionConfig) -> f64 {
    (session.acquisition.sample_rate * 0.49).max(0.001)
}

fn render_dc_removal(ui: &mut Ui, session: &mut SessionConfig) {
    let limit = dc_cutoff_limit(session);
    egui::Grid::new("dc_removal_channels").striped(true).show(ui, |ui| {
        for title in ["通道", "标签", "启用", "截止频率 (Hz)"] {
            ui.strong(title);
        }
        ui.end_row();
        for channel in &mut session.ai_channels {
            ui.label(&channel.name);
            ui.label(&channel.label);
            ui.checkbox(&mut channel.dc_removal_enabled, "");
            ui.add_enabled(channel.dc_removal_enabled,
                DragValue::new(&mut channel.dc_removal_cutoff_hz)
                    .speed(0.01).clamp_range(0.001..=limit).max_decimals(3));
            ui.end_row();
        }
    });
    ui.label("触发、显示和分析使用去直流信号。连续记录保留原始电压。");
}

fn same_channels(current: &[ChannelConfig], draft: &[ChannelConfig]) -> bool {
    current.iter().map(|c| (&c.name, &c.physical_name)).eq(draft.iter().map(|c| (&c.name, &c.physical_name)))
}

fn first_channel_locked(backend: &str) -> bool {
    !matches!(backend, "usb" | "netdaq" | "replay")
}

fn sync_channel_selection(session: &mut SessionConfig, backend: &str) {
    let channels = &mut session.ai_channels;
    if first_channel_locked(backend) {
        if let Some(channel) = channels.first_mut() {
            channel.enabled = true;
            session.acquisition.reference_channel.clone_from(&channel.name);
        }
    }
    let acq = &mut session.acquisition;
    if let Some(first) = channels.iter().find(|ch| ch.enabled) {
        let enabled = |name: &str| channels.iter().any(|ch| ch.enabled && ch.name == name);
        if !enabled(&acq.reference_channel) {
            acq.reference_channel.clone_from(&first.name);
        }
        if acq.trigger.source != "immediate"
            && !channels
                .iter()
                .any(|ch| ch.enabled && ch.name.rsplit('/').next() == acq.trigger.source.rsplit('/').next())
        {
            acq.trigger.source.clone_from(&first.name);
        }
        acq.response_channels = channels
            .iter()
            .filter(|ch| ch.enabled && ch.name != acq.reference_channel)
            .map(|ch| ch.name.clone())
            .collect();
    }
}

fn render_channels(ui: &mut Ui, session: &mut SessionConfig, backend: &str, hardware: &HardwareControls) {
    let usb = backend == "usb";
    let uses_profile = usb || backend == "netdaq";
    let lock_first = first_channel_locked(backend);
    let mut enabled_count = session.ai_channels.iter().filter(|ch| ch.enabled).count();
    egui::Grid::new("channel_setup_table").striped(true).spacing([8., 6.]).show(ui, |ui| {
        for label in [
            "On/Off",
            "Full Scale",
            if usb { "输入模式" } else { "Coupling" },
            "Offset",
            "Label",
            "EU/Volt",
            "EU",
            "Per EU",
            "Invert",
            "0 dB Vref",
        ] {
            ui.strong(label);
        }
        ui.end_row();
        for (index, ch) in session.ai_channels.iter_mut().enumerate() {
            ui.push_id(index, |ui| {
                let locked = (lock_first && index == 0) || (ch.enabled && enabled_count == 1);
                if ui
                    .add_enabled(!locked, egui::Checkbox::new(&mut ch.enabled, format!("Ch {}", index + 1)))
                    .changed()
                {
                    if ch.enabled {
                        enabled_count += 1;
                    } else {
                        enabled_count -= 1;
                    }
                }
                if uses_profile {
                    let input = hardware.input(ch);
                    channel_hardware::render_device_range(ui, ch, input, true, 82.);
                    channel_hardware::render_device_coupling(ui, ch, input, true, 62.);
                } else {
                    acquisition_view::render_full_scale_combo(ui, &mut ch.full_scale, 82.);
                    render_coupling(ui, ch);
                }
                ui.add_enabled(!uses_profile, DragValue::new(&mut ch.offset).speed(0.01));
                ui.add(egui::TextEdit::singleline(&mut ch.label).desired_width(95.));
                ui.add(DragValue::new(&mut ch.sensitivity).speed(0.01));
                ui.add(egui::TextEdit::singleline(&mut ch.engineering_unit).desired_width(65.));
                egui::ComboBox::from_id_source("per_eu").selected_text(&ch.per_eu_mode).width(56.).show_ui(
                    ui,
                    |ui| {
                        for mode in ["Off", "/Volt", "/mV", "/uV", "/kV"] {
                            ui.selectable_value(&mut ch.per_eu_mode, mode.into(), mode);
                        }
                    },
                );
                ui.label("");
                ui.add(DragValue::new(&mut ch.db_reference).speed(0.01));
            });
            ui.end_row();
        }
    });
    sync_channel_selection(session, backend);
    if !lock_first {
        ui.horizontal(|ui| {
            ui.label("传函参考通道");
            let reference = &mut session.acquisition.reference_channel;
            let selected = session.ai_channels.iter().position(|ch| ch.name == *reference);
            let label = |index: usize, ch: &ChannelConfig| format!("Ch{} ({})", index + 1, ch.display_name());
            egui::ComboBox::from_id_source("transfer_reference")
                .selected_text(selected.map_or_else(String::new, |i| label(i, &session.ai_channels[i])))
                .show_ui(ui, |ui| {
                    for (index, ch) in session.ai_channels.iter().enumerate().filter(|(_, ch)| ch.enabled) {
                        ui.selectable_value(reference, ch.name.clone(), label(index, ch));
                    }
                });
            ui.label("xfer / coh 使用此参考通道；触发通道独立设置");
        });
    }
    if usb {
        ui.label("USB2404 输入固定为 ±10 V。较小量程仅用于显示、百分比触发和软件过载剔除。");
    }
}

fn render_coupling(ui: &mut Ui, channel: &mut ChannelConfig) {
    let current = match channel.coupling.as_str() {
        "bias" => "Bias",
        "ac" => "AC",
        _ => "DC",
    };
    egui::ComboBox::from_id_source("coupling").selected_text(current).width(62.).show_ui(ui, |ui| {
        for (key, label) in [("ac", "AC"), ("dc", "DC"), ("bias", "Bias")] {
            if ui.selectable_value(&mut channel.coupling, key.into(), label).changed() {
                channel.iepe_enabled = key == "bias";
                if channel.iepe_enabled && channel.iepe_current_ma <= 0. {
                    channel.iepe_current_ma = 2.1;
                }
            }
        }
    });
}

fn render_excitation(ui: &mut Ui, session: &mut SessionConfig, backend: &str) {
    let config = &mut session.acquisition.excitation;
    let can_toggle = backend == "simulated" || config.enabled;
    ui.add_enabled(can_toggle, egui::Checkbox::new(&mut config.enabled, "启用 AO 激励"))
        .on_disabled_hover_text("当前 Rust 预览版尚未验证此后端的实体 AO 输出");
    ui.horizontal_wrapped(|ui| {
        ui.label("AO");
        let mut ao = session.ao_channel.as_deref().unwrap_or("ao0").to_owned();
        if ui.add(egui::TextEdit::singleline(&mut ao).desired_width(75.)).changed() {
            session.ao_channel = (!ao.is_empty()).then_some(ao);
        }
        ui.label("Mode");
        let mode = if config.mode == "sine" { "tone" } else { &config.mode };
        egui::ComboBox::from_id_source("excitation_mode").selected_text(mode).width(94.).show_ui(ui, |ui| {
            for mode in vna_core::excitation::MODES {
                ui.selectable_value(&mut config.mode, mode.into(), mode);
            }
        });
        ui.label("Amp");
        ui.add(DragValue::new(&mut config.amplitude).speed(0.1).clamp_range(0. ..=10.));
        ui.label("Offset");
        ui.add(DragValue::new(&mut config.offset).speed(0.1).clamp_range(-10. ..=10.));
    });
    ui.horizontal_wrapped(|ui| {
        for (label, value, min) in [
            ("Tone", &mut config.tone_hz, 1.),
            ("Chirp Start", &mut config.chirp_start_hz, 0.1),
            ("Chirp Stop", &mut config.chirp_stop_hz, 1.),
        ] {
            ui.label(label);
            ui.add(DragValue::new(value).speed(1.).clamp_range(min..=50000.));
        }
    });
}

fn modal_responses(session: &SessionConfig) -> impl Iterator<Item = &ChannelConfig> {
    session.ai_channels.iter().filter(|ch| ch.enabled && ch.name != session.acquisition.reference_channel)
}

fn validate_modal_settings(session: &SessionConfig) -> Result<()> {
    let modal = &session.acquisition.modal;
    if modal.smart_hit_force_limits && modal.smart_hit_force_min >= modal.smart_hit_force_max {
        return Err(Error::Invalid("力峰值下限必须小于上限".into()));
    }
    if modal.smart_hit_enabled {
        if !modal_responses(session).any(|ch| {
            modal.smart_hit_response_channels.as_ref().map_or(true, |selection| selection.contains(&ch.name))
        }) {
            return Err(Error::Invalid("请至少选择一个判定响应通道".into()));
        }
        let bandwidth = session.acquisition.bandwidth_hz;
        let upper =
            if modal.smart_hit_max_hz == 0. { bandwidth } else { bandwidth.min(modal.smart_hit_max_hz) };
        if modal.smart_hit_min_hz >= upper {
            return Err(Error::Invalid("判定频率下限必须小于有效频率上限".into()));
        }
    }
    Ok(())
}

fn render_modal(ui: &mut Ui, session: &mut SessionConfig) {
    let responses: Vec<_> =
        modal_responses(session).map(|ch| (ch.name.clone(), ch.display_name().to_owned())).collect();
    let unit = session
        .ai_channels
        .iter()
        .find(|ch| ch.name == session.acquisition.reference_channel)
        .map_or("V", |ch| ch.engineering_unit.as_str());
    let modal = &mut session.acquisition.modal;
    egui::Grid::new("modal_percentages").spacing([12., 6.]).show(ui, |ui| {
        for (label, fraction, minimum, maximum) in [
            ("双击幅值 %", &mut modal.double_hit_threshold, 10., 100.),
            ("双击延迟 %", &mut modal.double_hit_delay_fraction, 20., 50.),
            ("力窗宽度 %", &mut modal.force_window_fraction, 5., 100.),
            ("指数窗衰减 %", &mut modal.exponential_decay_fraction, 1., 100.),
        ] {
            ui.label(label);
            percent(ui, fraction, minimum, maximum);
            ui.end_row();
        }
    });
    ui.separator();
    ui.strong("智能选锤 · 平均采集");
    ui.checkbox(&mut modal.smart_hit_enabled, "启用智能选锤");
    ui.label("每帧触发＋线性平均≥3次时生效；自动检查过载和双击。");
    ui.checkbox(&mut modal.smart_hit_auto_range_enabled, "首锤自动量程/触发（仅参考通道，本次锁定）");
    egui::Grid::new("modal_smart_hit").spacing([12., 6.]).show(ui, |ui| {
        ui.label("首锤捕获阈值 V");
        ui.add_enabled(
            modal.smart_hit_enabled && modal.smart_hit_auto_range_enabled,
            DragValue::new(&mut modal.smart_hit_initial_trigger_v)
                .speed(0.001)
                .clamp_range(0.000001..=9.999999)
                .max_decimals(6),
        );
        ui.end_row();
        ui.label("FRF 一致性容差 %");
        percent(ui, &mut modal.smart_hit_tolerance, 0.1, 200.);
        ui.end_row();
        for (label, value) in [
            ("判定频率下限 Hz", &mut modal.smart_hit_min_hz),
            ("判定频率上限 Hz（0=跟随带宽）", &mut modal.smart_hit_max_hz),
        ] {
            ui.label(label);
            ui.add(DragValue::new(value).clamp_range(0. ..=1e6));
            ui.end_row();
        }
        ui.checkbox(&mut modal.smart_hit_force_limits, "限制敲击力范围（使用参考通道工程单位）");
        ui.end_row();
        for (label, value) in
            [("力峰值下限", &mut modal.smart_hit_force_min), ("力峰值上限", &mut modal.smart_hit_force_max)]
        {
            ui.label(format!("{label} {unit}"));
            ui.add_enabled(modal.smart_hit_force_limits, DragValue::new(value).clamp_range(0. ..=1e12));
            ui.end_row();
        }
    });
    ui.label("参与判定通道（勾选项均须通过）");
    ScrollArea::vertical().id_source("setup_smart_responses").max_height(76.).show(ui, |ui| {
        let mut selected: Vec<_> = responses
            .iter()
            .map(|(name, _)| {
                modal.smart_hit_response_channels.as_ref().map_or(true, |selection| selection.contains(name))
            })
            .collect();
        let mut edited = false;
        for ((name, label), selected) in responses.iter().zip(&mut selected) {
            edited |= ui.push_id(name, |ui| ui.checkbox(selected, label)).inner.changed();
        }
        if edited {
            modal.smart_hit_response_channels = (!selected.iter().all(|chosen| *chosen)).then(|| {
                responses
                    .iter()
                    .zip(selected)
                    .filter(|(_, chosen)| *chosen)
                    .map(|((name, _), _)| name.clone())
                    .collect()
            });
        }
    });
}

fn percent(ui: &mut Ui, fraction: &mut f64, minimum: f64, maximum: f64) {
    let mut value = (*fraction * 100.).clamp(minimum, maximum);
    if ui.add(DragValue::new(&mut value).speed(1.).clamp_range(minimum..=maximum).suffix(" %")).changed() {
        *fraction = value / 100.;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_setup_applies_calibration_and_recalculates_only_the_selected_trigger() {
        let ctx = Context::default();
        let mut current = SessionConfig::default();
        current.acquisition.trigger.enabled = true;
        current.acquisition.trigger.mode = "Every Frame".into();
        current.acquisition.trigger.source = "ai1".into();
        current.acquisition.trigger.level_percent = Some(35.);
        current.acquisition.trigger.level = 3.5;
        let mut dialog = SetupDialog::new(&ctx, SetupKind::Channels, &current);
        dialog.draft.ai_channels[1].label = "  测点  ".into();
        dialog.draft.ai_channels[1].full_scale = 1.25;
        dialog.draft.acquisition.reference_channel = "ai2".into();
        let committed = dialog.updated_session(&current, "usb").unwrap();
        assert_eq!(current.ai_channels[1].full_scale, 10.);
        assert_eq!(committed.ai_channels[1].label, "测点");
        assert_eq!(committed.acquisition.reference_channel, "ai2");
        assert_eq!(committed.acquisition.trigger.source, "ai1");
        assert!((committed.acquisition.trigger.level - 0.4375).abs() < 1e-12);
        assert!(committed.acquisition.response_channels.iter().all(|name| name != "ai2"));

        dialog.draft.ai_channels[1].enabled = false;
        let committed = dialog.updated_session(&current, "usb").unwrap();
        assert_eq!(committed.acquisition.trigger.source, "ai0");
        assert_eq!(committed.acquisition.trigger.level, 3.5);
        current.ai_channels.swap(1, 2);
        assert!(dialog.updated_session(&current, "usb").is_err());
    }

    #[test]
    fn modal_setup_uses_only_enabled_responses_and_rejects_invalid_ranges() {
        let ctx = Context::default();
        let mut current = SessionConfig::default();
        current.ai_channels[2].enabled = false;
        current.acquisition.modal.smart_hit_enabled = false;
        let mut dialog = SetupDialog::new(&ctx, SetupKind::Modal, &current);
        let modal = &mut dialog.draft.acquisition.modal;
        modal.smart_hit_enabled = true;
        modal.smart_hit_response_channels = Some(vec!["ai0".into(), "ai2".into()]);
        assert!(dialog.updated_session(&current, "usb").unwrap_err().to_string().contains("判定响应通道"));
        dialog.draft.acquisition.modal.smart_hit_response_channels = Some(vec!["ai1".into()]);
        dialog.draft.acquisition.modal.smart_hit_min_hz = current.acquisition.bandwidth_hz;
        assert!(dialog.updated_session(&current, "usb").unwrap_err().to_string().contains("有效频率上限"));
        dialog.draft.acquisition.modal.smart_hit_min_hz = 10.;
        dialog.draft.acquisition.modal.smart_hit_force_limits = true;
        dialog.draft.acquisition.modal.smart_hit_force_min = 1000.;
        dialog.draft.acquisition.modal.smart_hit_force_max = 1000.;
        assert!(dialog.updated_session(&current, "usb").unwrap_err().to_string().contains("力峰值下限"));
        dialog.draft.acquisition.modal.smart_hit_force_min = 1.;
        dialog.draft.acquisition.modal.force_window_fraction = 0.35;
        let committed = dialog.updated_session(&current, "usb").unwrap();
        assert!(!current.acquisition.modal.smart_hit_enabled);
        assert_eq!(committed.acquisition.modal.smart_hit_response_channels, Some(vec!["ai1".into()]));
        assert_eq!(committed.acquisition.modal.force_window_fraction, 0.35);
        assert_eq!(committed.ai_channels, current.ai_channels);
    }

    #[test]
    fn dc_removal_applies_only_per_channel_filter_settings() {
        let ctx = Context::default();
        let mut current = SessionConfig::default();
        current.acquisition.sample_rate = 100.;
        current.ai_channels[1].dc_removal_enabled = true;
        current.ai_channels[1].dc_removal_configured = true;
        let mut dialog = SetupDialog::new(&ctx, SetupKind::DcRemoval, &current);
        dialog.draft.ai_channels[0].dc_removal_enabled = true;
        dialog.draft.ai_channels[0].dc_removal_cutoff_hz = 1.25;
        dialog.draft.ai_channels[1].dc_removal_enabled = false;
        current.ai_channels[0].label = "Updated sensor".into();
        let committed = dialog.updated_session(&current, "usb").unwrap();
        let mut expected = current.clone();
        expected.ai_channels[0].dc_removal_enabled = true;
        expected.ai_channels[0].dc_removal_configured = true;
        expected.ai_channels[0].dc_removal_cutoff_hz = 1.25;
        expected.ai_channels[1].dc_removal_enabled = false;
        assert_eq!(committed, expected);
        assert!(dialog.updated_session(&current, "ni").is_err());
        dialog.draft.ai_channels[0].dc_removal_cutoff_hz = 50.;
        assert!(dialog.updated_session(&current, "usb").is_err());
    }

    #[test]
    fn compact_dialogs_keep_background_in_place_and_commit_on_the_original_buttons() {
        use egui::{epaint::ClippedShape, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape};

        fn text_position(shapes: &[ClippedShape], name: &str) -> Option<Pos2> {
            shapes.iter().find_map(|clipped| match &clipped.shape {
                Shape::Text(text) if text.galley.job.text == name => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
        }
        for (kind, controls, button) in [
            (SetupKind::Channels, &["传函参考通道", "撤销", "另存为"][..], "应用"),
            (SetupKind::Modal, &["双击延迟 %", "参与判定通道（勾选项均须通过）", "取消"][..], "应用"),
            (SetupKind::Excitation, &["启用 AO 激励", "Chirp Start", "Chirp Stop"][..], "关闭"),
            (SetupKind::DcRemoval, &["截止频率 (Hz)", "清除记忆基线", "取消"][..], "应用"),
        ] {
            let current = SessionConfig::default();
            let ctx = Context::default();
            let mut dialog = SetupDialog::new(&ctx, kind, &current);
            dialog.draft.ai_channels[0].label = "Edited".into();
            dialog.draft.acquisition.excitation.tone_hz = 123.;
            if kind == SetupKind::DcRemoval {
                dialog.draft.ai_channels[0].dc_removal_enabled = true;
            }
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.));
            let mut action = None;
            let mut background = 0;
            let mut paint = |events| {
                ctx.run(RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if ui.button("UI behind the dialog").clicked() {
                            background += 1;
                        }
                    });
                    let backend = if kind == SetupKind::Excitation { "simulated" } else { "usb" };
                    action = dialog.render(ctx, &current, backend, &HardwareControls::default(), true, Palette::of(false));
                })
                .shapes
            };
            let pointer = |pos, pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            paint(vec![]);
            let shapes = paint(vec![]);
            for label in controls {
                assert!(
                    text_position(&shapes, label).is_some_and(|pos| screen.contains(pos)),
                    "{kind:?}: {label}"
                );
            }
            let behind = text_position(&shapes, "UI behind the dialog").unwrap();
            paint(vec![Event::PointerMoved(behind), pointer(behind, true)]);
            let mut shapes = paint(vec![pointer(behind, false)]);
            if kind == SetupKind::DcRemoval {
                let clear = text_position(&shapes, "清除记忆基线").unwrap();
                paint(vec![Event::PointerMoved(clear), pointer(clear, true)]);
                shapes = paint(vec![pointer(clear, false)]);
            }
            let button = text_position(&shapes, button).expect("expected action button");
            paint(vec![Event::PointerMoved(button), pointer(button, true)]);
            paint(vec![pointer(button, false)]);
            assert_eq!(background, 0);
            let Some(SetupAction::Apply { session, close, clear_baselines }) = action else {
                panic!("{kind:?} action is not clickable")
            };
            assert_eq!(close, matches!(kind, SetupKind::Excitation | SetupKind::DcRemoval));
            assert_eq!(clear_baselines, kind == SetupKind::DcRemoval);
            assert_eq!(session.ai_channels[0].dc_removal_enabled, kind == SetupKind::DcRemoval);
            assert_eq!(session.acquisition.excitation.tone_hz, if kind == SetupKind::Excitation { 123. } else { 100. });
            assert_eq!(session.ai_channels[0].label == "Edited", kind == SetupKind::Channels);
        }
    }
}
