use crate::{acquisition_view, channel_hardware::{self, HardwareControls}, theme::{self, Palette}};
use egui::{Align, Button, Color32, Context, DragValue, Id, Layout, ScrollArea, Ui, Vec2};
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
        let (title, width, height): (&str, f32, f32) = match self.kind {
            SetupKind::Channels => ("通道设置", 930., 215.),
            SetupKind::Excitation => ("设置", 883., 216.),
            SetupKind::Modal => ("模态参数", 490., 630.),
            SetupKind::DcRemoval => ("自动去直流（软件 AC 耦合）", 590., 330.),
        };
        let screen = ctx.screen_rect();
        let body_width = width.min(screen.width() - 24.) - 20.;
        let height = height.min(screen.height() - 16.);
        let mut open = true;
        let mut action = None;
        let dialog_id = Id::new(("acquisition_setup", title));
        let compact_form = self.kind != SetupKind::DcRemoval;
        let (window, dialog_body) = if compact_form {
            modal_backdrop(ctx, dialog_id);
            let window = egui::Window::new(title).id(dialog_id).open(&mut open)
                .collapsible(false).default_width(body_width)
                .default_pos(screen.center() - Vec2::new(body_width + 20., height) * 0.5)
                .constrain_to(screen)
                .movable(true).resizable(false)
                .frame(egui::Frame::window(&ctx.style())
                    .fill(p.panel_bg).stroke(egui::Stroke::new(1., p.border))
                    .rounding(egui::Rounding::same(6.)).inner_margin(egui::Margin::symmetric(9., 5.)));
            let max_content_height = (screen.height() - 120.).min(if self.kind == SetupKind::Modal {
                // Keep the title, separator, and action row within the requested height.
                height - 86.
            } else {
                f32::INFINITY
            });
            (window, Vec2::new(body_width, max_content_height.max(100.)))
        } else {
            file_menu_window(ctx, dialog_id, title, Vec2::new(width, height), p, &mut open)
        };
        window.show(ctx, |ui| {
                ui.set_width(dialog_body.x);
                if compact_form {
                    ui.spacing_mut().interact_size.y = 24.;
                    ui.spacing_mut().item_spacing = Vec2::new(8., 6.);
                    ui.set_width(body_width);
                }
                let min_body_height = match self.kind {
                    SetupKind::Channels => 138.,
                    SetupKind::Excitation => 139.,
                    _ => 0.,
                };
                let scroll = if self.kind == SetupKind::Modal {
                    ScrollArea::vertical().auto_shrink([false, true])
                } else {
                    ScrollArea::both().auto_shrink([false, compact_form])
                };
                let scroll_height = if compact_form { dialog_body.y } else { dialog_body.y - 40. };
                scroll.max_height(scroll_height).show(ui, |ui| {
                    ui.set_min_height(min_body_height);
                    ui.add_enabled_ui(idle, |ui| match self.kind {
                        SetupKind::Channels => render_channels(ui, &mut self.draft, backend, hardware, p),
                        SetupKind::Excitation => render_excitation(ui, &mut self.draft, backend),
                        SetupKind::Modal => render_modal(ui, &mut self.draft, p),
                        SetupKind::DcRemoval => render_dc_removal(ui, &mut self.draft, p),
                    });
                });
                if let Some(error) = &self.error {
                    ui.colored_label(p.danger, error);
                }
                ui.separator();
                ui.allocate_ui_with_layout(Vec2::new(dialog_body.x, 24.), Layout::right_to_left(Align::Center), |ui| {
                    let close_label = if matches!(self.kind, SetupKind::Modal | SetupKind::DcRemoval) { "取消" } else { "关闭" };
                    if ui.add_sized([72., 24.], Button::new(close_label)).clicked() {
                        action = Some(SetupAction::Close);
                    }
                    if self.kind == SetupKind::Channels {
                        if ui.add_enabled(idle, Button::new("另存为").min_size([72., 24.].into())).clicked() {
                            action = Some(SetupAction::Save);
                        }
                        if ui.add_sized([72., 24.], Button::new("撤销")).clicked() {
                            self.draft = current.clone();
                            self.error = None;
                        }
                    }
                    if self.kind != SetupKind::Excitation
                        && ui.add_enabled(idle, Button::new("应用").min_size([72., 24.].into())).clicked()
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
                    if self.kind == SetupKind::DcRemoval && backend == "usb" {
                        let label = if self.clear_baselines { "待清除（应用后生效）" } else { "清除记忆基线" };
                        if ui.add_enabled(idle && !self.clear_baselines, Button::new(label)).clicked() {
                            self.clear_baselines = true;
                        }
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

pub(crate) fn file_menu_window<'a>(
    ctx: &Context, id: Id, title: &'a str, requested: Vec2, p: Palette, open: &'a mut bool,
) -> (egui::Window<'a>, Vec2) {
    let screen = ctx.screen_rect();
    let size = requested.min(screen.size() - Vec2::splat(24.));
    let body = size - Vec2::new(22., 71.);
    let max_body = (screen.size() - Vec2::new(44., 95.)).max(body);
    modal_backdrop(ctx, id);
    let window = egui::Window::new(title).id(id).open(open)
        .default_pos(screen.center() - size * 0.5)
        .constrain_to(screen)
        .default_size(body).max_size(max_body).collapsible(false).movable(true).resizable(false)
        .frame(egui::Frame::window(&ctx.style())
            .fill(p.panel_bg).stroke(egui::Stroke::new(1., p.border))
            .rounding(egui::Rounding::same(6.)).inner_margin(egui::Margin::same(10.)));
    (window, body)
}

pub(crate) fn supports_dc_removal(backend: &str) -> bool {
    matches!(backend, "usb" | "netdaq" | "replay")
}

fn dc_cutoff_limit(session: &SessionConfig) -> f64 {
    (session.acquisition.sample_rate * 0.49).max(0.001)
}

fn render_dc_removal(ui: &mut Ui, session: &mut SessionConfig, p: Palette) {
    let limit = dc_cutoff_limit(session);
    let cutoff_width = (ui.available_width() - 282.).max(115.);
    egui::Grid::new("dc_removal_channels").spacing([8., 5.]).striped(true).show(ui, |ui| {
        for title in ["通道", "标签", "启用", "截止频率 (Hz)"] {
            ui.label(egui::RichText::new(title).color(p.text).strong());
        }
        ui.end_row();
        for channel in &mut session.ai_channels {
            ui.add_sized([64., 24.], egui::Label::new(&channel.name).truncate(true));
            ui.add_sized([130., 24.], egui::Label::new(&channel.label).truncate(true));
            ui.add_sized([58., 24.], egui::Checkbox::without_text(&mut channel.dc_removal_enabled));
            ui.add_enabled_ui(channel.dc_removal_enabled, |ui| {
                ui.add_sized([cutoff_width, 24.], DragValue::new(&mut channel.dc_removal_cutoff_hz)
                    .speed(0.01).clamp_range(0.001..=limit).fixed_decimals(3));
            });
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

fn render_channels(ui: &mut Ui, session: &mut SessionConfig, backend: &str, hardware: &HardwareControls, p: Palette) {
    let usb = backend == "usb";
    let uses_profile = usb || backend == "netdaq";
    let lock_first = first_channel_locked(backend);
    let mut enabled_count = session.ai_channels.iter().filter(|ch| ch.enabled).count();
    let widths = [92., 102., 102., 70., 128., 80., 94., 78., 96.];
    let previous_spacing = ui.spacing().item_spacing.y;
    ui.spacing_mut().item_spacing.y = 3.;
    ui.horizontal(|ui| {
        for (label, width) in [
            "On/Off",
            "Full Scale",
            if usb { "输入模式" } else { "Coupling" },
            "Offset",
            "Label",
            "EU/Volt",
            "EU",
            "Per EU",
            "0 dB Vref",
        ].into_iter().zip(widths) {
            let (cell, _) = ui.allocate_exact_size(Vec2::new(width, 23.), egui::Sense::hover());
            ui.painter().rect_filled(cell, 3., p.cell_bg);
            ui.painter().text(cell.center(), egui::Align2::CENTER_CENTER, label,
                egui::FontId::proportional(12.), p.text);
        }
    });
    for (index, ch) in session.ai_channels.iter_mut().enumerate() {
        ui.push_id(index, |ui| ui.horizontal(|ui| {
            channel_cell(ui, widths[0], |ui| {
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
            });
            let input = hardware.input(ch);
            channel_cell(ui, widths[1], |ui| {
                if uses_profile {
                    channel_hardware::render_device_range(ui, ch, input, true, widths[1]);
                } else {
                    acquisition_view::render_full_scale_combo(ui, &mut ch.full_scale, widths[1]);
                }
            });
            channel_cell(ui, widths[2], |ui| {
                if uses_profile {
                    channel_hardware::render_device_coupling(ui, ch, input, true, widths[2]);
                } else {
                    render_coupling(ui, ch, widths[2]);
                }
            });
            channel_cell(ui, widths[3], |ui| {
                ui.add_enabled_ui(!uses_profile, |ui| ui.add_sized([widths[3], 24.],
                    DragValue::new(&mut ch.offset).speed(0.01)));
            });
            ui.add_sized([widths[4], 24.], egui::TextEdit::singleline(&mut ch.label).clip_text(true).min_size(egui::vec2(widths[4], 24.)).vertical_align(egui::Align::Center));
            ui.add_sized([widths[5], 24.], DragValue::new(&mut ch.sensitivity).speed(0.01));
            ui.add_sized([widths[6], 24.], egui::TextEdit::singleline(&mut ch.engineering_unit).clip_text(true).min_size(egui::vec2(widths[6], 24.)).vertical_align(egui::Align::Center));
            channel_cell(ui, widths[7], |ui| {
                egui::ComboBox::from_id_source("per_eu").selected_text(&ch.per_eu_mode).width(widths[7]).show_ui(
                    ui,
                    |ui| {
                        for mode in ["Off", "/Volt", "/mV", "/uV", "/kV"] {
                            ui.selectable_value(&mut ch.per_eu_mode, mode.into(), mode);
                        }
                    },
                );
            });
            ui.add_sized([widths[8], 24.], DragValue::new(&mut ch.db_reference).speed(0.01));
        }));
    }
    ui.spacing_mut().item_spacing.y = previous_spacing;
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

fn channel_cell(ui: &mut Ui, width: f32, contents: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 24.), egui::Sense::hover());
    let mut cell = ui.child_ui(rect, Layout::left_to_right(Align::Center));
    cell.set_clip_rect(rect.intersect(ui.clip_rect()));
    contents(&mut cell);
}

fn render_coupling(ui: &mut Ui, channel: &mut ChannelConfig, width: f32) {
    let current = match channel.coupling.as_str() {
        "bias" => "Bias",
        "ac" => "AC",
        _ => "DC",
    };
    egui::ComboBox::from_id_source("coupling").selected_text(current).width(width).show_ui(ui, |ui| {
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
        .on_disabled_hover_text("当前版本尚未验证此后端的实体 AO 输出");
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
        ui.add_sized([80., 24.], DragValue::new(&mut config.amplitude).speed(0.1).clamp_range(0. ..=10.));
        ui.label("Offset");
        ui.add_sized([80., 24.], DragValue::new(&mut config.offset).speed(0.1).clamp_range(-10. ..=10.));
    });
    ui.horizontal_wrapped(|ui| {
        for (label, value, min) in [
            ("Tone", &mut config.tone_hz, 1.),
            ("Chirp Start", &mut config.chirp_start_hz, 0.1),
            ("Chirp Stop", &mut config.chirp_stop_hz, 1.),
        ] {
            ui.label(label);
            ui.add_sized([80., 24.], DragValue::new(value).speed(1.).clamp_range(min..=50000.));
        }
    });
}

fn validate_modal_settings(session: &SessionConfig) -> Result<()> {
    let modal = &session.acquisition.modal;
    if modal.smart_hit_force_limits && modal.smart_hit_force_min >= modal.smart_hit_force_max {
        return Err(Error::Invalid("力峰值下限必须小于上限".into()));
    }
    if modal.smart_hit_enabled {
        if vna_core::impact::judgment_channels(session).next().is_none() {
            return Err(Error::Invalid("智能选锤需要在第 2–4 路中启用至少一个响应通道".into()));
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

fn render_modal(ui: &mut Ui, session: &mut SessionConfig, p: Palette) {
    let unit = session
        .ai_channels
        .iter()
        .find(|ch| ch.name == session.acquisition.reference_channel)
        .map_or("V", |ch| ch.engineering_unit.as_str());
    let modal = &mut session.acquisition.modal;
    ui.spacing_mut().item_spacing.y = 4.0;
    let half_w = ((ui.available_width() - 10.0) * 0.5).max(160.0);
    let compact_label_w = (half_w - 86.0).max(80.0);
    let label_width = (ui.available_width() * 0.50).min(220.);
    egui::Grid::new("modal_percentages").spacing([8., 4.]).show(ui, |ui| {
        let pairs = [
            (("双击幅值 %", &mut modal.double_hit_threshold, 10., 100.),
             ("双击延迟 %", &mut modal.double_hit_delay_fraction, 20., 50.)),
            (("力窗宽度 %", &mut modal.force_window_fraction, 5., 100.),
             ("指数窗衰减 %", &mut modal.exponential_decay_fraction, 1., 100.)),
        ];
        for ((l1, f1, min1, max1), (l2, f2, min2, max2)) in pairs {
            let (rect1, _) = ui.allocate_exact_size(Vec2::new(compact_label_w, 22.), egui::Sense::hover());
            ui.painter().rect_filled(rect1, 4., p.cell_bg);
            ui.painter().text(rect1.left_center() + Vec2::new(6., 0.), egui::Align2::LEFT_CENTER,
                l1, theme::plot_font(ui.ctx(), 9), p.text);
            percent(ui, f1, min1, max1, 74.);
            let (rect2, _) = ui.allocate_exact_size(Vec2::new(compact_label_w, 22.), egui::Sense::hover());
            ui.painter().rect_filled(rect2, 4., p.cell_bg);
            ui.painter().text(rect2.left_center() + Vec2::new(6., 0.), egui::Align2::LEFT_CENTER,
                l2, theme::plot_font(ui.ctx(), 9), p.text);
            percent(ui, f2, min2, max2, 74.);
            ui.end_row();
        }
    });
    theme::group_box_frame(p)
        .inner_margin(egui::Margin::symmetric(8.0, 5.0))
        .show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.checkbox(&mut modal.smart_hit_enabled, "启用智能选锤");
        ui.label(egui::RichText::new("每帧触发＋线性平均≥3次时生效；自动检查过载和双击。").size(11.5).color(p.muted_text));
        ui.label(egui::RichText::new("第 2–4 路中任一启用的响应通道通过即可。").size(11.5).color(p.muted_text));
        ui.checkbox(&mut modal.smart_hit_auto_range_enabled, "首锤自动量程/触发（仅参考通道，本次锁定）");
        egui::Grid::new("modal_smart_hit").spacing([10., 4.]).show(ui, |ui| {
            modal_field_label(ui, label_width, "首锤捕获阈值 V");
            ui.add_enabled_ui(
                modal.smart_hit_enabled && modal.smart_hit_auto_range_enabled,
                |ui| ui.add_sized([100., 22.], DragValue::new(&mut modal.smart_hit_initial_trigger_v)
                    .speed(0.001)
                    .clamp_range(0.000001..=9.999999)
                    .max_decimals(6)),
            );
            ui.end_row();
            modal_field_label(ui, label_width, "FRF 一致性容差 %");
            percent(ui, &mut modal.smart_hit_tolerance, 0.1, 200., 100.);
            ui.end_row();
            for (label, value) in [
                ("判定频率下限 Hz", &mut modal.smart_hit_min_hz),
                ("判定频率上限 Hz（0=跟随带宽）", &mut modal.smart_hit_max_hz),
            ] {
                modal_field_label(ui, label_width, label);
                ui.add_sized([100., 22.], DragValue::new(value).clamp_range(0. ..=1e6));
                ui.end_row();
            }
        });
        ui.checkbox(&mut modal.smart_hit_force_limits, "限制敲击力范围（使用参考通道工程单位）");
        egui::Grid::new("modal_force_limits").spacing([10., 4.]).show(ui, |ui| {
            for (label, value) in
                [("力峰值下限", &mut modal.smart_hit_force_min), ("力峰值上限", &mut modal.smart_hit_force_max)]
            {
                modal_field_label(ui, label_width, format!("{label} {unit}"));
                ui.add_enabled_ui(modal.smart_hit_force_limits,
                    |ui| ui.add_sized([100., 22.], DragValue::new(value).clamp_range(0. ..=1e12)));
                ui.end_row();
            }
        });
    });
}

fn modal_field_label(ui: &mut Ui, width: f32, label: impl Into<egui::WidgetText>) {
    let label = label.into();
    ui.allocate_ui_with_layout(Vec2::new(width, 24.), Layout::left_to_right(Align::Center),
        |ui| ui.add(egui::Label::new(label).truncate(true)));
}

fn percent(ui: &mut Ui, fraction: &mut f64, minimum: f64, maximum: f64, width: f32) {
    let mut value = (*fraction * 100.).clamp(minimum, maximum);
    if ui.add_sized([width, 24.], DragValue::new(&mut value).speed(1.)
        .clamp_range(minimum..=maximum).max_decimals(1).suffix(" %")).changed() {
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
        for channel in &mut current.ai_channels[1..] {
            channel.enabled = false;
        }
        current.acquisition.modal.smart_hit_enabled = false;
        let mut dialog = SetupDialog::new(&ctx, SetupKind::Modal, &current);
        dialog.draft.acquisition.modal.smart_hit_enabled = true;
        assert!(dialog.updated_session(&current, "usb").unwrap_err().to_string().contains("第 2–4 路"));
        current.ai_channels[3].enabled = true;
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
        assert!(committed.acquisition.modal.smart_hit_enabled);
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
            (SetupKind::Channels, &["传函参考通道", "Full Scale", "0 dB Vref", "撤销", "另存为"][..], "应用"),
            (SetupKind::Modal, &["双击延迟 %", "启用智能选锤", "第 2–4 路中任一启用的响应通道通过即可。", "取消"][..], "应用"),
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
            paint(vec![]);
            let shapes = paint(vec![]);
            if kind == SetupKind::Modal {
                let left = |label| shapes.iter().find_map(|clipped| match &clipped.shape {
                    Shape::Text(text) if text.galley.job.text == label => Some(text.pos.x),
                    _ => None,
                }).unwrap();
                let enable = left("启用智能选锤");
                assert!((enable - left("首锤自动量程/触发（仅参考通道，本次锁定）")).abs() < 0.5);
                assert!((enable - left("限制敲击力范围（使用参考通道工程单位）")).abs() < 0.5);
                assert!(text_position(&shapes, "参与判定通道（勾选项均须通过）").is_none());
            }
            for label in controls {
                assert!(
                    text_position(&shapes, label).is_some_and(|pos| screen.contains(pos)),
                    "{kind:?}: {label} at {:?}, dialog areas {:?}",
                    text_position(&shapes, label),
                    ctx.memory(|memory| ["通道设置", "设置", "模态参数", "自动去直流（软件 AC 耦合）"]
                        .map(|title| memory.area_rect(Id::new(("acquisition_setup", title)))))
                );
            }
            if let Some((title, width)) = match kind {
                SetupKind::Channels => Some(("通道设置", 930.)),
                SetupKind::Excitation => Some(("设置", 883.)),
                SetupKind::Modal => Some(("模态参数", 490.)),
                _ => None,
            } {
                let id = Id::new(("acquisition_setup", title));
                let rect = || ctx.memory(|memory| memory.area_rect(id)).unwrap();
                let before = rect();
                assert!((before.width() - width).abs() < 3., "{kind:?}: {before:?}");
                assert!(screen.contains_rect(before), "{kind:?}: {before:?} outside {screen:?}");
                let start = before.min + Vec2::new(150., 17.);
                let delta = if kind == SetupKind::Modal { Vec2::new(42., 0.) } else { Vec2::new(0., 42.) };
                let end = start + delta;
                paint(vec![Event::PointerMoved(start)]);
                paint(vec![Event::PointerMoved(start), pointer(start, true)]);
                paint(vec![Event::PointerMoved(end)]);
                paint(vec![pointer(end, false)]);
                assert!((rect().min - before.min).dot(delta.normalized()) > 30.,
                    "{kind:?} did not move from {before:?} to {:?}", rect());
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
