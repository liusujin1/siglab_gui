use crate::{dialogs, theme::{self, Palette}};
use egui::Color32;
use vna_core::{
    excitation,
    model::RecordingFormat,
    SessionConfig,
};
use vna_ui::{
    acquisition_defaults,
    runtime::{Request, Runtime, Snapshot},
};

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
    pub dasp_preview: Option<vna_formats::dasp::Import>,
    pub dasp_selected: Vec<bool>,
}

impl Default for AcquisitionViewState {
    fn default() -> Self {
        Self {
            tab: AcqTab::Channels,
            dasp_preview: None,
            dasp_selected: Vec::new(),
        }
    }
}

pub fn render_acquisition_settings_page(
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
    theme::card_frame(p).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            theme::section_title(ui, "采集参数与仪器配置", Some("所有参数在下次点击瞬时/平均/连续记录时生效"), p);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::primary_button(ui, "应用到当前会话", p).clicked() {
                    runtime.request(Request::ConfigureSession { session: session.clone() });
                    *status_toast = Some("已应用采集会话配置".into());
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

    match state.tab {
        AcqTab::Channels => render_channels_tab(ui, session, p),
        AcqTab::TriggerAvg => render_trigger_avg_tab(ui, session, p),
        AcqTab::SmartHit => render_smart_hit_tab(ui, session, p),
        AcqTab::ExcitationRecord => render_excitation_record_tab(ui, session, p, status_toast),
        AcqTab::DefaultsDasp => render_defaults_dasp_tab(ui, state, session, backend_id, device_text, snapshot, runtime, display, p, status_toast),
    }
}

fn render_channels_tab(ui: &mut egui::Ui, session: &mut SessionConfig, p: Palette) {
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

                    ui.label("阈值 (V):");
                    ui.add(egui::DragValue::new(&mut trig.level).speed(0.05).clamp_range(0.0001..=100.0));
                    ui.end_row();

                    ui.label("按量程百分比:");
                    let mut use_pct = trig.level_percent.is_some();
                    ui.horizontal(|ui| {
                        if ui.checkbox(&mut use_pct, "启用").changed() {
                            trig.level_percent = if use_pct { Some(10.0) } else { None };
                        }
                        if let Some(pct) = &mut trig.level_percent {
                            ui.add(egui::DragValue::new(pct).speed(1.0).clamp_range(0.1..=100.0).suffix(" %"));
                        }
                    });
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
                    egui::ComboBox::from_id_source("acq_win")
                        .width(140.0)
                        .selected_text(&acq.processing_window)
                        .show_ui(ui, |ui| {
                            for w in ["boxcar", "hann", "hanning", "flattop"] {
                                ui.selectable_value(&mut acq.processing_window, w.into(), w);
                            }
                        });
                    ui.end_row();
                    ui.label("自由运行重叠 %:");
                    ui.add(egui::DragValue::new(&mut acq.overlap_percent).clamp_range(0..=95).suffix(" %"));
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
                            ui.selectable_value(&mut exc.mode, "sine".into(), "正弦波 (sine)");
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
                        if let Ok(directory) = acquisition_defaults::directory() {
                            let settings = acquisition_defaults::Settings {
                                backend: backend_id.to_string(),
                                device: device_text.to_string(),
                                session: session.clone(),
                                display: vna_formats::project::Display {
                                    overlays: Default::default(),
                                    ..display.clone()
                                },
                            };
                            runtime.request(Request::SaveAcquisitionDefault { directory, settings });
                            *status_toast = Some(format!("已保存 {backend_id} 后端默认配置"));
                        }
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
                    if let Some(path) = dialogs::open_file("选择 DASP 参数文件", &[("DASP 参数 (*.ini;*.par)", "*.ini;*.par")]) {
                        match vna_formats::dasp::load_channels(&path) {
                            Ok(imp) => {
                                state.dasp_selected = vec![true; imp.channels.len()];
                                state.dasp_preview = Some(imp);
                            }
                            Err(e) => *status_toast = Some(format!("读取 DASP 失败：{e}")),
                        }
                    }
                }
                if let Some(imp) = &state.dasp_preview {
                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                        egui::Grid::new("dasp_preview_grid").striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
                            ui.strong("选");
                            ui.strong("源通道");
                            ui.strong("单位");
                            ui.strong("有效 EU/V");
                            ui.end_row();
                            for (i, ch) in imp.channels.iter().enumerate() {
                                if let Some(sel) = state.dasp_selected.get_mut(i) {
                                    ui.checkbox(sel, "");
                                }
                                ui.label(&ch.label);
                                ui.label(&ch.unit);
                                ui.label(format!("{:.4}", ch.eu_per_volt));
                                ui.end_row();
                            }
                        });
                    });
                    ui.add_space(6.0);
                    if theme::primary_button(ui, "映射选中通道到当前会话", p).clicked() {
                        let mut applied = 0usize;
                        for (i, ch) in imp.channels.iter().enumerate() {
                            if !state.dasp_selected.get(i).copied().unwrap_or(false) {
                                continue;
                            }
                            if let Some(dst) = session.ai_channels.get_mut(applied) {
                                dst.label = ch.label.clone();
                                dst.engineering_unit = ch.unit.clone();
                                dst.sensitivity = ch.eu_per_volt;
                                dst.per_eu_mode = "/Volt".into();
                                applied += 1;
                            }
                        }
                        *status_toast = Some(format!("已将 {applied} 个 DASP 通道校准映射到当前会话"));
                    }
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
