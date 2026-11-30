use crate::theme::Palette;
use egui::Margin;
use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, mpsc},
    thread,
    time::Duration,
};
use vna_core::Result;
use vna_formats::updater::{
    self, LaunchOptions, UpdateDecision, UpdateSettings, DEFAULT_TIMEOUT_MS,
};
use vna_ui::Product;

pub(crate) enum CheckOutcome {
    NotConfigured,
    Checked {
        settings: UpdateSettings,
        decision: UpdateDecision,
        target_dir: PathBuf,
    },
    Failed(String),
}

pub(crate) enum UpdatePhase {
    Idle,
    Checking(mpsc::Receiver<CheckOutcome>),
    NotConfigured,
    UpToDate {
        decision: UpdateDecision,
        channel: String,
    },
    Available {
        settings: UpdateSettings,
        decision: UpdateDecision,
        target_dir: PathBuf,
    },
    StoppingForUpdate(LaunchOptions),
    LaunchingUpdater(mpsc::Receiver<Result<()>>),
    ReadyToExit,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateTick {
    None,
    CloseAppNow,
    LaunchFailed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UpdateUiAction {
    None,
    BeginUpdateShutdown,
}

pub(crate) struct UpdateUi {
    pub(crate) phase: UpdatePhase,
    pub(crate) override_root: Option<PathBuf>,
    pub(crate) override_version: Option<String>,
    pub(crate) no_dialog_launcher: bool,
}

impl Default for UpdateUi {
    fn default() -> Self {
        Self {
            phase: UpdatePhase::Idle,
            override_root: None,
            override_version: None,
            no_dialog_launcher: false,
        }
    }
}

impl UpdateUi {
    pub(crate) fn is_active(&self) -> bool {
        !matches!(self.phase, UpdatePhase::Idle)
    }

    pub(crate) fn blocks_close(&self) -> bool {
        matches!(
            self.phase,
            UpdatePhase::StoppingForUpdate(_) | UpdatePhase::LaunchingUpdater(_)
        )
    }

    pub(crate) fn start_check(&mut self) {
        if matches!(
            self.phase,
            UpdatePhase::Checking(_)
                | UpdatePhase::StoppingForUpdate(_)
                | UpdatePhase::LaunchingUpdater(_)
                | UpdatePhase::ReadyToExit
        ) {
            return;
        }
        let root_override = self.override_root.clone();
        let current_version = self
            .override_version
            .clone()
            .unwrap_or_else(|| vna_core::NATIVE_VERSION.to_owned());
        let (tx, rx) = mpsc::channel();
        self.phase = UpdatePhase::Checking(rx);
        thread::spawn(move || {
            let outcome = (|| -> std::result::Result<CheckOutcome, String> {
                let root = match root_override {
                    Some(dir) => dir,
                    None => updater::suite_root().map_err(|e| e.to_string())?,
                };
                let Some(settings) = updater::load_update_settings(&root).map_err(|e| e.to_string())? else {
                    return Ok(CheckOutcome::NotConfigured);
                };
                let cancel = AtomicBool::new(false);
                let manifest = updater::fetch_manifest(&settings.manifest_url, DEFAULT_TIMEOUT_MS, &cancel)
                    .map_err(|e| e.to_string())?;
                let decision = updater::select_update(
                    &manifest,
                    &current_version,
                    &settings.manifest_url,
                    true,
                )
                .map_err(|e| e.to_string())?;
                Ok(CheckOutcome::Checked {
                    settings,
                    decision,
                    target_dir: root,
                })
            })();
            let message = match outcome {
                Ok(value) => value,
                Err(error) => CheckOutcome::Failed(error),
            };
            let _ = tx.send(message);
        });
    }

    pub(crate) fn poll(&mut self, runtime_shutdown_finished: bool) -> UpdateTick {
        let next = match &mut self.phase {
            UpdatePhase::Checking(rx) => match rx.try_recv() {
                Ok(CheckOutcome::NotConfigured) => Some(UpdatePhase::NotConfigured),
                Ok(CheckOutcome::Checked {
                    settings,
                    decision,
                    target_dir,
                }) => {
                    if decision.available && decision.package.is_some() {
                        Some(UpdatePhase::Available {
                            settings,
                            decision,
                            target_dir,
                        })
                    } else {
                        Some(UpdatePhase::UpToDate {
                            decision,
                            channel: settings.channel,
                        })
                    }
                }
                Ok(CheckOutcome::Failed(err)) => Some(UpdatePhase::Error(err)),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(UpdatePhase::Error("检查更新线程意外中止。".into()))
                }
            },
            UpdatePhase::StoppingForUpdate(_) if runtime_shutdown_finished => {
                let old = std::mem::replace(&mut self.phase, UpdatePhase::Idle);
                if let UpdatePhase::StoppingForUpdate(launch_opts) = old {
                    let (tx, rx) = mpsc::channel();
                    self.phase = UpdatePhase::LaunchingUpdater(rx);
                    thread::spawn(move || {
                        let res = updater::launch_updater(&launch_opts);
                        let _ = tx.send(res);
                    });
                }
                return UpdateTick::None;
            }
            UpdatePhase::LaunchingUpdater(rx) => match rx.try_recv() {
                Ok(Ok(())) => {
                    self.phase = UpdatePhase::ReadyToExit;
                    return UpdateTick::CloseAppNow;
                }
                Ok(Err(error)) => {
                    self.phase = UpdatePhase::Error(error.to_string());
                    return UpdateTick::LaunchFailed;
                }
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.phase = UpdatePhase::Error("启动更新器线程意外中止。".into());
                    return UpdateTick::LaunchFailed;
                }
            },
            _ => None,
        };
        if let Some(phase) = next {
            self.phase = phase;
        }
        UpdateTick::None
    }

    pub(crate) fn render(
        &mut self,
        ctx: &egui::Context,
        p: Palette,
        product: Product,
        acquiring: bool,
    ) -> UpdateUiAction {
        if matches!(self.phase, UpdatePhase::Idle | UpdatePhase::ReadyToExit) {
            return UpdateUiAction::None;
        }
        let mut action = UpdateUiAction::None;
        let mut dismiss = false;
        let mut retry_check = false;
        let mut confirm_update = false;
        let can_dismiss = !matches!(
            self.phase,
            UpdatePhase::StoppingForUpdate(_) | UpdatePhase::LaunchingUpdater(_)
        );
        if can_dismiss && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            dismiss = true;
        }

        let title = match &self.phase {
            UpdatePhase::Available { .. } => "发现新版本",
            UpdatePhase::StoppingForUpdate(_) | UpdatePhase::LaunchingUpdater(_) => "准备更新",
            UpdatePhase::Error(_) => "检查更新失败",
            _ => "检查更新",
        };
        let screen = ctx.screen_rect();
        let dialog_w = 276.0_f32.min((screen.width() - 32.0).max(220.0));
        let default_pos = egui::pos2(
            screen.center().x - dialog_w * 0.5,
            (screen.center().y - 72.0).max(screen.top() + 28.0),
        );
        let mut open = true;
        let mut window = egui::Window::new(title)
            .id(egui::Id::new("update_modal_window"))
            .collapsible(false)
            .auto_sized()
            .movable(true)
            .default_pos(default_pos)
            .frame(
                egui::Frame::window(ctx.style().as_ref())
                    .fill(p.card_bg)
                    .stroke(egui::Stroke::new(1.0, p.border))
                    .rounding(egui::Rounding::same(8.0))
                    .inner_margin(Margin::symmetric(12.0, 8.0)),
            );
        if can_dismiss {
            window = window.open(&mut open);
        }
        window.show(ctx, |ui| {
            let inner_w = (dialog_w - 24.0).max(200.0);
            ui.set_min_width(inner_w);
            ui.set_max_width(inner_w);
            ui.spacing_mut().item_spacing.y = 5.0;
            let info_card = |ui: &mut egui::Ui, add: &mut dyn FnMut(&mut egui::Ui)| {
                egui::Frame::none()
                    .fill(p.panel_bg)
                    .stroke(egui::Stroke::new(1.0, p.subtle_border))
                    .rounding(egui::Rounding::same(6.0))
                    .inner_margin(Margin::symmetric(8.0, 6.0))
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        add(ui);
                    });
            };
            match &self.phase {
                UpdatePhase::Checking(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new("正在连接更新源并获取版本信息…").size(12.0).color(p.text));
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("取消").clicked() {
                                dismiss = true;
                            }
                        });
                    });
                }
                UpdatePhase::NotConfigured => {
                    info_card(ui, &mut |ui| {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("当前已手动清空更新地址。如需恢复默认更新源，请删除或更新程序目录下的 update_config.json。")
                                    .size(11.5)
                                    .color(p.text),
                            )
                            .wrap(true),
                        );
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if crate::theme::primary_button(ui, "确定", p).clicked() {
                                dismiss = true;
                            }
                        });
                    });
                }
                UpdatePhase::UpToDate { decision, channel } => {
                    info_card(ui, &mut |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new("当前已是最新版本").size(12.0).strong().color(p.success));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(egui::RichText::new(channel).size(10.5).color(p.muted_text));
                            });
                        });
                        ui.label(
                            egui::RichText::new(format!("当前 v{} · 最新 v{}", decision.current_version, decision.latest_version))
                                .size(11.5)
                                .color(p.muted_text),
                        );
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if crate::theme::primary_button(ui, "确定", p).clicked() {
                                dismiss = true;
                            }
                        });
                    });
                }
                UpdatePhase::Available { settings, decision, .. } => {
                    info_card(ui, &mut |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                egui::RichText::new(format!("v{} → v{}", decision.current_version, decision.latest_version))
                                    .size(12.5)
                                    .strong()
                                    .color(p.accent),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.label(egui::RichText::new(&settings.channel).size(10.5).color(p.muted_text));
                            });
                        });
                        if let Some(pkg) = &decision.package {
                            let size_text = if pkg.size > 0 {
                                format!("{:.2} MB", pkg.size as f64 / (1024.0 * 1024.0))
                            } else {
                                "未知大小".into()
                            };
                            ui.label(
                                egui::RichText::new(format!(
                                    "{} · {} · {}",
                                    pkg.kind.display_zh(),
                                    pkg.archive_type.to_ascii_uppercase(),
                                    size_text
                                ))
                                .size(11.0)
                                .color(p.muted_text),
                            );
                        }
                    });
                    if acquiring {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("当前正在采集或记录，开始更新将先停止采集并保存数据。")
                                    .size(11.5)
                                    .color(p.warning),
                            )
                            .wrap(true),
                        );
                    }
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("取消").clicked() {
                                dismiss = true;
                            }
                            if crate::theme::primary_button(ui, "立即更新", p).clicked() {
                                confirm_update = true;
                            }
                        });
                    });
                }
                UpdatePhase::StoppingForUpdate(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new("正在停止采集并保存记录，请稍候…").size(12.0));
                    });
                }
                UpdatePhase::LaunchingUpdater(_) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new("正在启动更新器，请稍候…").size(12.0),
                            )
                            .wrap(true),
                        );
                    });
                }
                UpdatePhase::Error(message) => {
                    info_card(ui, &mut |ui| {
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, true])
                            .max_height(68.0)
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(egui::RichText::new(message).size(11.5).color(p.danger)).wrap(true));
                            });
                    });
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("关闭").clicked() {
                                dismiss = true;
                            }
                            if crate::theme::primary_button(ui, "重试", p).clicked() {
                                retry_check = true;
                            }
                        });
                    });
                }
                UpdatePhase::Idle | UpdatePhase::ReadyToExit => {}
            }
        });
        if can_dismiss && !open {
            dismiss = true;
        }

        if retry_check {
            self.phase = UpdatePhase::Idle;
            self.start_check();
        } else if dismiss {
            self.phase = UpdatePhase::Idle;
        } else if confirm_update {
            let old = std::mem::replace(&mut self.phase, UpdatePhase::Idle);
            if let UpdatePhase::Available {
                settings,
                decision,
                target_dir,
            } = old
            {
                let restart_executable = match product {
                    Product::Test => "VNATest.exe".to_owned(),
                    Product::Analysis => "VIanalysis.exe".to_owned(),
                };
                self.phase = UpdatePhase::StoppingForUpdate(LaunchOptions {
                    manifest_url: settings.manifest_url,
                    current_version: decision.current_version,
                    target_dir,
                    restart_executable,
                    ready_timeout: Duration::from_secs(60),
                    isolate_runner: true,
                    no_dialog: self.no_dialog_launcher,
                    wait_seconds: 1.5,
                });
                action = UpdateUiAction::BeginUpdateShutdown;
            }
        }
        action
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vna_formats::updater::{PackageKind, UpdatePackage};

    fn sample_available(target_dir: PathBuf) -> UpdateUi {
        UpdateUi {
            phase: UpdatePhase::Available {
                settings: UpdateSettings {
                    manifest_url: "file:///unused/manifest.json".into(),
                    channel: "native-extended-preview".into(),
                },
                decision: UpdateDecision {
                    available: true,
                    current_version: "0.95.0".into(),
                    latest_version: "0.96.0".into(),
                    package: Some(UpdatePackage {
                        version: "0.96.0".into(),
                        url: "file:///unused/pkg.zip".into(),
                        sha256: "a".repeat(64),
                        size: 2_097_152,
                        archive_type: "zip".into(),
                        kind: PackageKind::Incremental,
                        safe_overlay: true,
                    }),
                    message: "Incremental update available.".into(),
                },
                target_dir,
            },
            override_root: None,
            override_version: None,
            no_dialog_launcher: true,
        }
    }

    #[test]
    fn update_ui_blocks_close_until_launch_and_bypasses_exit_confirmation() {
        assert!(!crate::close_flow::requires_confirmation(true, false, true));
        assert!(crate::close_flow::requires_confirmation(true, false, false));

        let tmp = std::env::temp_dir().join(format!("vna_update_ui_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        let mut ui = sample_available(tmp.clone());
        assert!(ui.is_active());
        assert!(!ui.blocks_close());

        // Simulate user confirming update while acquisition is stopping.
        ui.phase = UpdatePhase::StoppingForUpdate(LaunchOptions {
            manifest_url: "file:///unused/manifest.json".into(),
            current_version: "0.95.0".into(),
            target_dir: tmp.clone(),
            restart_executable: "VNATest.exe".into(),
            ready_timeout: Duration::from_secs(1),
            isolate_runner: false,
            no_dialog: true,
            wait_seconds: 0.0,
        });
        assert!(ui.blocks_close());
        // While runtime has not finished shutdown, updater must NOT launch yet.
        assert_eq!(ui.poll(false), UpdateTick::None);
        assert!(matches!(ui.phase, UpdatePhase::StoppingForUpdate(_)));

        // Once runtime finishes shutdown, poll transitions to LaunchingUpdater and surfaces missing updater error safely.
        assert_eq!(ui.poll(true), UpdateTick::None);
        assert!(matches!(ui.phase, UpdatePhase::LaunchingUpdater(_)));
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut tick = UpdateTick::None;
        while std::time::Instant::now() < deadline {
            tick = ui.poll(true);
            if tick != UpdateTick::None {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(tick, UpdateTick::LaunchFailed);
        assert!(matches!(ui.phase, UpdatePhase::Error(_)));
        assert!(!ui.blocks_close());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn update_settings_fall_back_to_builtin_manifest_url() {
        let empty = std::env::temp_dir().join(format!("vna_builtin_upd_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&empty);
        let settings = updater::load_update_settings(&empty)
            .expect("load_update_settings should succeed")
            .expect("builtin rust update url should be used when file is absent");
        assert_eq!(settings.manifest_url, updater::DEFAULT_MANIFEST_URL);
        assert!(
            settings.manifest_url.contains("vna-rust/manifest.json"),
            "rust build should use a dedicated rust manifest url, got: {}",
            settings.manifest_url
        );
        let _ = std::fs::remove_dir_all(&empty);

        // Verify the draggable update dialog stays compact (never tall/stretched).
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut ui = UpdateUi {
            phase: UpdatePhase::Error("连接超时".into()),
            ..Default::default()
        };
        let p = Palette::of(false);
        for _ in 0..2 {
            let _ = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
                ui.render(ctx, p, Product::Test, false);
            });
        }
        let rect = ctx
            .memory(|m| m.area_rect(egui::Id::new("update_modal_window")))
            .expect("update window rect should be recorded");
        assert!(
            rect.width() <= 310.0 && rect.height() <= 170.0,
            "update dialog should remain compact, got {rect:?}"
        );
    }
}
