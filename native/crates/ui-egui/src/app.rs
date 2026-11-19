use crate::{
    acquisition_view::{self, AcquisitionViewState},
    dialogs,
    modal_view::{self, ModalViewState},
    plot::{self, PlotPanelState},
    theme::{self, Palette},
    tools_view::{self, ToolsViewState},
    workspace_view::{self, MimoViewState, WorkspaceViewState},
};
use egui::{Color32, Margin, Rounding, Stroke, Vec2};
use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};
use vna_core::{
    analysis::{AnalysisOptions, SpectralMethod, SpectralWindow},
    ground::Quantity,
    traces::TraceKind,
    SessionConfig,
};
use vna_ui::{
    acquisition_defaults,
    runtime::{Mode, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest},
    Options, Product,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavPage {
    MainPlots,
    OfflineProcessing,
    Workspace,
    Modal,
    Mimo,
    DataTools,
    AcqSettings,
    AcqQuality,
}

pub struct VnaEguiApp {
    product: Product,
    runtime: Runtime,
    snapshot: Snapshot,
    dark: bool,
    page: NavPage,
    single_plot: bool,
    link_x_axes: bool,
    show_inspector: bool,
    upper: PlotPanelState,
    lower: PlotPanelState,
    visible_channels: Vec<bool>,
    // Offline processing draft
    analysis_opts: AnalysisOptions,
    last_analysis_ptr: usize,
    // Acquisition controls draft (PythonVNATest mode)
    backend_index: usize,
    device_text: String,
    replay_path: Option<PathBuf>,
    session_draft: SessionConfig,
    last_session_rev: u64,
    last_default_ptr: usize,
    project_display: Option<Arc<vna_formats::project::Display>>,
    workspace_plots: [Vec<u64>; 2],
    notes_draft: String,
    last_notes_sync: String,
    // Subpage states
    modal_state: ModalViewState,
    workspace_state: WorkspaceViewState,
    mimo_state: MimoViewState,
    tools_state: ToolsViewState,
    acq_state: AcquisitionViewState,
    // Toast / UX feedback
    status_toast: Option<String>,
    dismissed_error: Option<String>,
    startup_default_pending: bool,
    report: Option<PathBuf>,
    smoke_timeout: Option<Duration>,
    entered: Instant,
    first_frame_ms: Option<f64>,
    frames_painted: u64,
    closing: bool,
    content_rect: egui::Rect,
}

const BACKENDS: &[(&str, &str)] = &[
    ("simulated", "模拟信号源"),
    ("ni", "NI USB-4431"),
    ("usb", "世敖 USB2404"),
    ("replay", "离线回放"),
    ("netdaq", "NetDAQ TCP"),
];

impl VnaEguiApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: Options, entered: Instant) -> Self {
        let product = startup.product;
        theme::install_cjk_fonts(&cc.egui_ctx);
        let dark = false;
        theme::apply_theme(&cc.egui_ctx, dark);

        let runtime = Runtime::start(product);
        let mut startup_default_pending = false;
        let mut page = NavPage::MainPlots;
        if let Some(acquisition) = startup.startup_acquisition {
            runtime.request(Request::Start {
                session: acquisition.session,
                backend: if acquisition.replay.is_some() { "replay" } else { "simulated" }.into(),
                device: None,
                profile: acquisition.replay.map(|path| path.to_string_lossy().into_owned()),
                mode: Mode::Average,
                record_directory: None,
            });
        } else if let Some(path) = startup.workspace_path {
            runtime.request(Request::Workspace(WorkspaceRequest::Open { path }));
        } else if let Some(path) = startup.startup_path {
            if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vnamodal")) {
                runtime.request(Request::LoadModalSession { path });
                page = NavPage::Modal;
            } else {
                runtime.request(Request::Load { path });
            }
        } else if product == Product::Test {
            if startup.smoke_ms.is_some() {
                let mut session = SessionConfig::default();
                session.acquisition.sample_rate = 4096.0;
                session.acquisition.frame_size = 1024;
                session.acquisition.averaging.count = 3;
                runtime.request(Request::Start {
                    session, backend: "simulated".into(), device: None, profile: None,
                    mode: Mode::Average, record_directory: None,
                });
            } else {
                startup_default_pending = true;
            }
        }

        Self {
            product,
            runtime,
            snapshot: Snapshot::default(),
            dark,
            page,
            single_plot: false,
            link_x_axes: false,
            show_inspector: true,
            upper: PlotPanelState::new("upper_plot", "上图", TraceKind::Time),
            lower: PlotPanelState::new("lower_plot", "下图", TraceKind::Psd),
            visible_channels: vec![true; 64],
            analysis_opts: AnalysisOptions::default(),
            last_analysis_ptr: 0,
            backend_index: 0,
            device_text: String::new(),
            replay_path: None,
            session_draft: SessionConfig::default(),
            last_session_rev: u64::MAX,
            last_default_ptr: 0,
            project_display: None,
            workspace_plots: Default::default(),
            notes_draft: String::new(),
            last_notes_sync: String::new(),
            modal_state: ModalViewState::default(),
            workspace_state: WorkspaceViewState::default(),
            mimo_state: MimoViewState::default(),
            tools_state: ToolsViewState::default(),
            acq_state: AcquisitionViewState::default(),
            status_toast: None,
            dismissed_error: None,
            startup_default_pending,
            report: startup.report,
            smoke_timeout: startup.smoke_ms.map(Duration::from_millis),
            entered,
            first_frame_ms: None,
            frames_painted: 0,
            closing: false,
            content_rect: egui::Rect::NOTHING,
        }
    }

    fn sync_snapshot(&mut self) {
        let previous_session = self.snapshot.session.clone();
        self.snapshot = self.runtime.snapshot();
        if self.snapshot.session != previous_session || self.frames_painted == 0 {
            self.session_draft = self.snapshot.session.clone();
        }
        let ch_count = self
            .snapshot
            .analysis
            .as_ref()
            .map(|a| a.channels.len())
            .or_else(|| self.snapshot.measurement.as_ref().map(|m| m.channel_names.len()))
            .unwrap_or(self.snapshot.channels.len());
        if ch_count > self.visible_channels.len() {
            self.visible_channels.resize(ch_count, true);
        }
        let analysis_ptr = self
            .snapshot
            .analysis
            .as_ref()
            .map_or(0, |a| std::sync::Arc::as_ptr(a) as usize);
        if analysis_ptr != 0 && analysis_ptr != self.last_analysis_ptr {
            self.last_analysis_ptr = analysis_ptr;
            if let Some(a) = &self.snapshot.analysis {
                self.analysis_opts = a.options.clone();
            }
        }
        let def_ptr = self
            .snapshot
            .restored_acquisition_default
            .as_ref()
            .map_or(0, |d| std::sync::Arc::as_ptr(d) as usize);
        if def_ptr != 0 && def_ptr != self.last_default_ptr {
            self.last_default_ptr = def_ptr;
            if let Some(def) = self.snapshot.restored_acquisition_default.clone() {
                self.session_draft = def.session.clone();
                self.device_text = def.device.clone();
                if let Some(idx) = BACKENDS.iter().position(|(id, _)| *id == def.backend) {
                    self.backend_index = idx;
                }
                self.apply_display(&def.display);
            }
        }
        sync_workspace_plot(&mut self.upper, &self.snapshot.workspace_upper, &mut self.workspace_plots[0], &self.snapshot);
        sync_workspace_plot(&mut self.lower, &self.snapshot.workspace_lower, &mut self.workspace_plots[1], &self.snapshot);
        if let Some(display) = self.snapshot.project_display.clone() {
            if !self.project_display.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, &display)) {
                self.apply_display(&display);
                self.project_display = Some(display);
            }
        } else {
            self.project_display = None;
        }
        if self.snapshot.notes != self.last_notes_sync {
            self.notes_draft = self.snapshot.notes.clone();
            self.last_notes_sync = self.snapshot.notes.clone();
        }
    }

    fn apply_display(&mut self, display: &vna_formats::project::Display) {
        self.single_plot = display.single_plot;
        self.dark = display.dark;
        let channels = if self.snapshot.channels.is_empty() {
            self.session_draft.ai_channels.iter().map(|channel| channel.name.clone()).collect()
        } else {
            self.snapshot.channels.clone()
        };
        self.visible_channels.fill(true);
        for (visible, name) in self.visible_channels.iter_mut().zip(&channels) {
            *visible = display.visible_channels.is_empty() || display.visible_channels.contains(name);
        }
        for (panel, trace, view) in [
            (&mut self.upper, display.top, &display.views[0]),
            (&mut self.lower, display.bottom, &display.views[1]),
        ] {
            *panel = PlotPanelState::new(panel.id, panel.title, trace);
            panel.value_mode = view.value_mode.or(display.value_mode).unwrap_or(panel.value_mode);
            [panel.log_x, panel.log_y] = view.log_axes;
            panel.x_unit = view.x_unit;
            panel.integration_index = view.integration_index.unwrap_or(display.integration_index);
            panel.xy_channel = channels.iter().position(|name| Some(name) == view.xy_channel.as_ref()).unwrap_or(0);
            panel.marker_a = view.markers[0].as_ref().map(|marker| [marker.x, marker.y]);
            panel.marker_b = view.markers[1].as_ref().map(|marker| [marker.x, marker.y]);
            if let Some([min, max]) = view.x {
                (panel.manual_x, panel.manual_x_min, panel.manual_x_max) = (true, min, max);
            }
            if let Some([min, max]) = view.y {
                (panel.manual_y, panel.manual_y_min, panel.manual_y_max) = (true, min, max);
            }
            panel.apply_bounds_once = panel.manual_x || panel.manual_y;
            for (enabled, level) in panel.show_vc.iter_mut().zip(vna_core::vc::LEVELS) {
                *enabled = display.vc_levels.contains(&level);
            }
        }
    }

    fn current_display(&self) -> vna_formats::project::Display {
        let mut display = self.project_display.as_deref().cloned().unwrap_or_default();
        display.top = self.upper.trace;
        display.bottom = self.lower.trace;
        display.dark = self.dark;
        display.single_plot = self.single_plot;
        let channels: Vec<_> = if self.snapshot.channels.is_empty() {
            self.session_draft.ai_channels.iter().map(|channel| &channel.name).collect()
        } else {
            self.snapshot.channels.iter().collect()
        };
        display.visible_channels = channels.iter().zip(&self.visible_channels)
            .filter_map(|(&channel, &visible)| visible.then(|| channel.clone())).collect();
        for (view, panel) in display.views.iter_mut().zip([&self.upper, &self.lower]) {
            view.value_mode = Some(panel.value_mode);
            view.log_axes = [panel.log_x, panel.log_y];
            view.x_unit = panel.x_unit;
            view.integration_index = Some(panel.integration_index);
            view.xy_channel = channels.get(panel.xy_channel).map(|&channel| channel.clone());
            view.x = panel.manual_x.then_some([panel.manual_x_min, panel.manual_x_max]);
            view.y = panel.manual_y.then_some([panel.manual_y_min, panel.manual_y_max]);
            view.markers = [panel.marker_a, panel.marker_b].map(|marker| marker.map(|[x, y]| {
                vna_formats::project::Annotation { name: String::new(), x, y }
            }));
        }
        display.vc_levels = vna_core::vc::LEVELS.into_iter().zip(self.upper.show_vc.iter().zip(&self.lower.show_vc))
            .filter_map(|(level, (&upper, &lower))| (upper || lower).then_some(level)).collect();
        display
    }

    fn write_report(&self, ctx: &egui::Context) {
        let Some(path) = &self.report else { return };
        let view = &self.snapshot;
        let size = ctx.screen_rect().size();
        let document = serde_json::json!({
            "frontend": "egui",
            "first_paint_after_entry_ms": self.first_frame_ms,
            "frames_painted": self.frames_painted,
            "main_layout_fits": ctx.screen_rect().expand(1.0).contains_rect(self.content_rect),
            "content_rect": [self.content_rect.left(), self.content_rect.top(), self.content_rect.right(), self.content_rect.bottom()],
            "client_size_dip": [size.x, size.y],
            "dpi": ctx.pixels_per_point() * 96.0,
            "error": view.error,
            "status": view.status,
            "samples_received": view.samples,
            "average_count": view.average_count,
            "acquisition_quality": view.acquisition_quality,
            "acquisition_backend": view.backend,
            "acquisition_sample_rate": self.session_draft.acquisition.sample_rate,
            "acquisition_frame_size": self.session_draft.acquisition.frame_size,
            "acquisition_default_restored": view.restored_acquisition_default.is_some(),
            "trigger": view.trigger,
            "impact": view.impact,
            "first_hit": view.first_hit,
            "dataset_count": view.datasets.len(),
            "workspace_curve_count": view.workspace.curves.len(),
            "active_dataset": view.active_dataset,
            "readme_number": view.readme.as_ref().and_then(|readme| readme.number.as_deref()),
            "readme_matched": view.readme.as_ref().is_some_and(|readme| readme.condition.is_some()),
            "top_trace": self.upper.trace,
            "bottom_trace": self.lower.trace,
            "single_plot": self.single_plot,
        });
        let _ = vna_formats::session::atomic_write(path, |file| {
            serde_json::to_writer_pretty(file, &document)?;
            Ok(())
        });
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            if dropped.len() == 1 {
                let p = dropped[0].clone();
                if p.extension().and_then(|e| e.to_str()).map(|s| s.eq_ignore_ascii_case("vnamodal")).unwrap_or(false) {
                    self.runtime.request(Request::LoadModalSession { path: p });
                    self.page = NavPage::Modal;
                } else {
                    self.runtime.request(Request::Load { path: p });
                }
            } else {
                self.runtime.request(Request::LoadMany { paths: dropped });
            }
        }

        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            let screen = ctx.screen_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::new("drop_overlay")));
            painter.rect_filled(screen, 0.0, Color32::from_rgba_unmultiplied(15, 107, 120, 140));
            painter.rect_stroke(screen.shrink(20.0), 12.0, Stroke::new(3.0, Color32::WHITE));
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                "释放文件以导入分析\n支持 VNA / MAT / HDF5 / NPZ / CSV / Excel / SDM / DASP / .vnaproject",
                egui::FontId::proportional(20.0),
                Color32::WHITE,
            );
        }
    }

    fn render_nav_rail(&mut self, ctx: &egui::Context, p: Palette) {
        egui::SidePanel::left("nav_rail")
            .resizable(false)
            .exact_width(192.0)
            .frame(
                egui::Frame::none()
                    .fill(p.nav_bg)
                    .inner_margin(Margin::symmetric(12.0, 14.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    egui::Frame::none()
                        .fill(p.accent)
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(9.0, 6.0))
                        .show(ui, |ui| {
                            let mark = if self.product == Product::Analysis { "VI" } else { "VNA" };
                            ui.label(egui::RichText::new(mark).color(Color32::WHITE).strong().size(15.0));
                        });
                    ui.vertical(|ui| {
                        let eng = if self.product == Product::Analysis { "VI ANALYSIS" } else { "PYTHONVNA TEST" };
                        let cn = if self.product == Product::Analysis { "振动诊断工作台" } else { "信号采集测试台" };
                        ui.label(egui::RichText::new(eng).color(p.nav_muted).size(9.5).strong());
                        ui.label(egui::RichText::new(cn).color(p.nav_text).size(13.5).strong());
                    });
                });
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(format!("Rust egui · v{}", env!("CARGO_PKG_VERSION")))
                        .color(p.nav_muted)
                        .size(10.5),
                );
                ui.add_space(12.0);
                ui.painter().hline(
                    ui.max_rect().x_range(),
                    ui.cursor().top(),
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)),
                );
                ui.add_space(10.0);

                let items: &[(NavPage, &str, &str)] = if self.product == Product::Analysis {
                    &[
                        (NavPage::MainPlots, "振动与频谱", "主图 / 标定 / A-B 标记"),
                        (NavPage::OfflineProcessing, "离线处理", "滤波 / 谱估计 / 物理量"),
                        (NavPage::Workspace, "曲线工作区", "派生 / dB 编辑 / 校核"),
                        (NavPage::Modal, "模态与 3D 振型", "LSCF / 稳定图 / AutoMAC"),
                        (NavPage::Mimo, "三轴耦合 MIMO", "传递矩阵 / 正逆反推"),
                        (NavPage::DataTools, "数据与日志工具", "表格导入 / 连续记录 / 日志"),
                    ]
                } else {
                    &[
                        (NavPage::MainPlots, "实时采集监控", "双图 / 游标 / 叠加"),
                        (NavPage::AcqSettings, "采集参数与触发", "通道 / 选锤 / 激励 / DASP"),
                        (NavPage::AcqQuality, "质量报告与选锤", "原始电压统计 / 敲击记录"),
                        (NavPage::Workspace, "曲线工作区", "派生 / dB 编辑 / 对比"),
                        (NavPage::Modal, "3D 振型预览", "模态识别与骨架"),
                    ]
                };

                for &(target, title, desc) in items {
                    let selected = self.page == target;
                    let desired = Vec2::new(ui.available_width(), 48.0);
                    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
                    let bg = if selected {
                        p.nav_selected_bg
                    } else if resp.hovered() {
                        p.nav_hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    let fg = if selected { p.nav_selected_text } else { p.nav_text };
                    let sub_fg = if selected { p.accent } else { p.nav_muted };

                    if bg != Color32::TRANSPARENT {
                        ui.painter().rect_filled(rect, Rounding::same(7.0), bg);
                    }
                    if selected {
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(rect.left() + 3.0, rect.top() + 9.0),
                            Vec2::new(3.5, rect.height() - 18.0),
                        );
                        ui.painter().rect_filled(bar, Rounding::same(2.0), p.accent);
                    }
                    ui.painter().text(
                        egui::pos2(rect.left() + 14.0, rect.top() + 16.0),
                        egui::Align2::LEFT_CENTER,
                        title,
                        egui::FontId::proportional(13.5),
                        fg,
                    );
                    ui.painter().text(
                        egui::pos2(rect.left() + 14.0, rect.top() + 34.0),
                        egui::Align2::LEFT_CENTER,
                        desc,
                        egui::FontId::proportional(10.5),
                        sub_fg,
                    );
                    if resp.clicked() {
                        self.page = target;
                    }
                    ui.add_space(4.0);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.add_space(4.0);
                    let theme_btn = egui::Button::new(
                        egui::RichText::new(if self.dark { "切换浅色主题" } else { "切换深色主题" })
                            .color(p.nav_text)
                            .size(12.0),
                    )
                    .fill(p.nav_hover)
                    .stroke(Stroke::NONE)
                    .rounding(Rounding::same(6.0))
                    .min_size(Vec2::new(ui.available_width(), 30.0));
                    if ui.add(theme_btn).clicked() {
                        self.dark = !self.dark;
                        theme::apply_theme(ctx, self.dark);
                    }
                    ui.add_space(6.0);
                    let insp_btn = egui::Button::new(
                        egui::RichText::new(if self.show_inspector { "收起侧边检查栏" } else { "展开侧边检查栏" })
                            .color(p.nav_muted)
                            .size(11.5),
                    )
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 30)))
                    .rounding(Rounding::same(6.0))
                    .min_size(Vec2::new(ui.available_width(), 28.0));
                    if ui.add(insp_btn).clicked() {
                        self.show_inspector = !self.show_inspector;
                    }
                });
            });
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, p: Palette) {
        egui::TopBottomPanel::top("top_toolbar")
            .frame(
                egui::Frame::none()
                    .fill(p.card_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(Margin::symmetric(14.0, 8.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if self.product == Product::Analysis {
                        if theme::primary_button(ui, "打开数据", p).clicked() {
                            let paths = dialogs::open_files("打开振动/频谱数据文件", dialogs::DATA_FILTERS, true);
                            if paths.len() == 1 {
                                self.runtime.request(Request::Load { path: paths[0].clone() });
                            } else if paths.len() > 1 {
                                self.runtime.request(Request::LoadMany { paths });
                            }
                        }
                        if ui.button("打开记录目录").clicked() {
                            if let Some(dir) = dialogs::pick_folder("选择连续记录或 DASP 目录") {
                                self.runtime.request(Request::Load { path: dir });
                            }
                        }
                        ui.separator();
                        if ui.button("打开工程").clicked() {
                            if let Some(path) = dialogs::open_file("打开分析工程", dialogs::PROJECT_FILTERS) {
                                self.runtime.request(Request::Load { path });
                            }
                        }
                        if ui.button("保存工程").clicked() {
                            if let Some(path) = dialogs::save_file("保存分析工程", "analysis.vnaproject", "vnaproject", dialogs::PROJECT_FILTERS) {
                                self.runtime.request(Request::SaveProject {
                                    path,
                                    display: self.current_display(),
                                    modal_draft: self.snapshot.project_modal_draft.clone(),
                                });
                            }
                        }
                        if ui.button("导出测量").clicked() {
                            if let Some(path) = dialogs::save_file("导出测量数据", "measurement.vna", "vna", dialogs::SAVE_MEASUREMENT_FILTERS) {
                                self.runtime.request(Request::Save { path, vna_display: None });
                            }
                        }
                    } else {
                        let busy = self.snapshot.running || self.snapshot.busy;
                        ui.add_enabled_ui(!busy, |ui| {
                            if theme::primary_button(ui, "瞬时", p).clicked() {
                                self.start_acquisition(Mode::Instant, None);
                            }
                            if ui.button("平均").clicked() {
                                self.start_acquisition(Mode::Average, None);
                            }
                            if ui.button("连续记录").clicked() {
                                if let Some(dir) = dialogs::pick_folder("选择连续记录保存目录") {
                                    self.start_acquisition(Mode::Record, Some(dir));
                                }
                            }
                        });
                        ui.add_enabled_ui(busy, |ui| {
                            if theme::danger_button(ui, "停止", p).clicked() {
                                self.runtime.request(Request::Stop);
                            }
                        });
                        if ui.button("Arm").clicked() {
                            self.runtime.request(Request::Arm);
                        }
                        ui.separator();
                        if ui.button("打开").clicked() {
                            if let Some(path) = dialogs::open_file("打开测量文件", dialogs::DATA_FILTERS) {
                                self.runtime.request(Request::Load { path });
                            }
                        }
                        if ui.button("保存").clicked() {
                            if let Some(path) = dialogs::save_file("保存测量", "capture.vna", "vna", dialogs::SAVE_MEASUREMENT_FILTERS) {
                                self.runtime.request(Request::Save { path, vna_display: None });
                            }
                        }
                    }

                    ui.separator();
                    ui.selectable_value(&mut self.single_plot, false, "双图");
                    ui.selectable_value(&mut self.single_plot, true, "单图");
                    if !self.single_plot {
                        ui.checkbox(&mut self.link_x_axes, "联锁横轴")
                            .on_hover_text("开启后上下图横轴同步缩放与游标对齐（同为频域或时域时推荐）");
                    }

                    {
                        if self.snapshot.running || self.snapshot.busy {
                            if theme::danger_button(ui, "取消任务", p).clicked() {
                                self.runtime.request(Request::Stop);
                            }
                            ui.spinner();
                        }
                        if self.product == Product::Test && self.snapshot.session.acquisition.averaging.count > 0 && self.snapshot.average_count > 0 {
                            let target = self.snapshot.session.acquisition.averaging.count.max(1);
                            let frac = (self.snapshot.average_count as f32 / target as f32).clamp(0.0, 1.0);
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(110.0)
                                    .text(format!("{}/{}", self.snapshot.average_count, target)),
                            );
                        }
                    }
                });
            });
    }

    fn start_acquisition(&mut self, mode: Mode, record_directory: Option<PathBuf>) {
        let backend = BACKENDS[self.backend_index].0.to_string();
        let device = if self.device_text.trim().is_empty() {
            None
        } else {
            Some(self.device_text.trim().to_string())
        };
        let profile = if backend == "replay" {
            self.replay_path.as_ref().map(|p| p.to_string_lossy().into_owned())
        } else {
            None
        };
        self.runtime.request(Request::Start {
            session: self.session_draft.clone(),
            backend,
            device,
            profile,
            mode,
            record_directory,
        });
    }

    fn render_inspector(&mut self, ctx: &egui::Context, p: Palette) {
        if !self.show_inspector || self.page != NavPage::MainPlots {
            return;
        }
        egui::SidePanel::left("inspector_panel")
            .resizable(true)
            .default_width(276.0)
            .width_range(220.0..=390.0)
            .frame(
                egui::Frame::none()
                    .fill(p.panel_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(Margin::symmetric(10.0, 10.0)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    if self.product == Product::Test {
                        self.render_acquisition_inspector(ui, p);
                    } else {
                        self.render_analysis_inspector(ui, p);
                    }
                });
            });
    }

    fn render_analysis_inspector(&mut self, ui: &mut egui::Ui, p: Palette) {
        if let Some(readme) = &self.snapshot.readme {
            if let Some(condition) = &readme.condition {
                ui.label(egui::RichText::new(format!("工况：{condition}")).color(p.text));
            }
        }
        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "已加载数据集", Some(&format!("{} 组", self.snapshot.datasets.len())), p);
            ui.add_space(4.0);
            if self.snapshot.datasets.is_empty() {
                ui.label(egui::RichText::new("可点击左上角「打开数据」或直接把数据文件拖入窗口。").size(11.5).color(p.muted_text));
            } else {
                for ds in &self.snapshot.datasets {
                    let active = self.snapshot.active_dataset == Some(ds.id);
                    ui.horizontal(|ui| {
                        let name = ds.dataset.title.clone();
                        if ui.selectable_label(active, &name).clicked() {
                            self.runtime.request(Request::SelectDataset { id: ds.id });
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("×").on_hover_text("关闭该数据集").clicked() {
                                self.runtime.request(Request::RemoveDataset { id: ds.id });
                            }
                        });
                    });
                }
            }
        });

        ui.add_space(8.0);

        theme::card_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::section_title(ui, "通道控制与统计", None, p);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("全不选").clicked() {
                        self.visible_channels.fill(false);
                    }
                    if ui.small_button("全选").clicked() {
                        self.visible_channels.fill(true);
                    }
                });
            });
            ui.add_space(4.0);
            if let Some(analysis) = &self.snapshot.analysis {
                ui.label(
                    egui::RichText::new(format!(
                        "Fs: {:.1} Hz · {} 点 · RBW: {:.3} Hz",
                        analysis.sample_rate,
                        analysis.end_sample.saturating_sub(analysis.start_sample),
                        analysis.rbw_hz
                    ))
                    .size(11.0)
                    .color(p.muted_text),
                );
                ui.add_space(4.0);
                for (i, ch) in analysis.channels.iter().enumerate() {
                    let color = theme::trace_color(i, self.dark);
                    ui.horizontal(|ui| {
                        let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_rect.center(), 4.5, color);
                        ui.checkbox(&mut self.visible_channels[i], format!("{} [{}]", ch.name, ch.unit));
                    });
                    ui.label(
                        egui::RichText::new(format!(
                            "    RMS {:.4} · Peak {:.4} · P2P {:.4}",
                            ch.statistics.rms, ch.statistics.peak, ch.statistics.peak_to_peak
                        ))
                        .size(10.5)
                        .color(p.muted_text),
                    );
                }
            } else {
                ui.label(egui::RichText::new("尚未加载通道数据").size(11.5).color(p.muted_text));
            }
        });

        ui.add_space(8.0);

        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "工况说明", None, p);
            ui.add_space(4.0);
            ui.add(
                egui::TextEdit::multiline(&mut self.notes_draft)
                    .desired_rows(4)
                    .desired_width(f32::INFINITY)
                    .hint_text("输入或编辑工况备注…"),
            );
            if self.notes_draft != self.last_notes_sync {
                if ui.small_button("保存工况说明").clicked() {
                    self.last_notes_sync = self.notes_draft.clone();
                    self.runtime.request(Request::SetNotes { notes: self.notes_draft.clone() });
                }
            }
        });
    }

    fn render_acquisition_inspector(&mut self, ui: &mut egui::Ui, p: Palette) {
        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "采集设备与后端", None, p);
            ui.add_space(4.0);
            egui::ComboBox::from_id_source("acq_backend")
                .selected_text(BACKENDS[self.backend_index].1)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for (idx, &(_, label)) in BACKENDS.iter().enumerate() {
                        ui.selectable_value(&mut self.backend_index, idx, label);
                    }
                });

            ui.add_space(4.0);
            if BACKENDS[self.backend_index].0 == "replay" {
                ui.horizontal(|ui| {
                    if ui.button("选文件…").clicked() {
                        if let Some(path) = dialogs::open_file("选择回放数据", dialogs::DATA_FILTERS) {
                            self.replay_path = Some(path);
                        }
                    }
                    if ui.button("选目录…").clicked() {
                        if let Some(dir) = dialogs::pick_folder("选择连续记录或 DASP 目录") {
                            self.replay_path = Some(dir);
                        }
                    }
                });
                if let Some(rp) = &self.replay_path {
                    ui.label(egui::RichText::new(rp.display().to_string()).size(10.5).color(p.muted_text));
                }
            } else {
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.device_text).desired_width(140.0).hint_text("设备名/IP"));
                    if ui.button("查询").clicked() {
                        if BACKENDS[self.backend_index].0 == "netdaq" {
                            self.runtime.request(Request::ProbeNetDaq { device: self.device_text.clone() });
                        } else {
                            self.runtime.request(Request::Probe);
                        }
                    }
                });
                if !self.snapshot.devices.is_empty() {
                    for d in &self.snapshot.devices {
                        if ui.selectable_label(self.device_text == d.name, format!("{} ({})", d.name, d.product_type)).clicked() {
                            self.device_text = d.name.clone();
                        }
                    }
                }
            }
        });

        ui.add_space(8.0);

        theme::card_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::section_title(ui, "快速采样参数", None, p);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("完整设置 →").clicked() {
                        self.page = NavPage::AcqSettings;
                    }
                });
            });
            ui.add_space(4.0);
            egui::Grid::new("acq_params_grid").spacing([8.0, 5.0]).show(ui, |ui| {
                ui.label("采样率 Hz:");
                ui.add(egui::DragValue::new(&mut self.session_draft.acquisition.sample_rate).speed(64.0).clamp_range(128.0..=102400.0));
                ui.end_row();
                ui.label("帧长点数:");
                ui.add(egui::DragValue::new(&mut self.session_draft.acquisition.frame_size).speed(128.0).clamp_range(128..=65536));
                ui.end_row();
                ui.label("平均次数:");
                ui.add(egui::DragValue::new(&mut self.session_draft.acquisition.averaging.count).clamp_range(1..=10000));
                ui.end_row();
                ui.label("触发模式:");
                ui.label(egui::RichText::new(&self.session_draft.acquisition.trigger.mode).size(11.0).color(p.accent));
                ui.end_row();
                ui.label("模拟激励:");
                ui.checkbox(&mut self.session_draft.acquisition.excitation.enabled, "启用波形源");
                ui.end_row();
            });
            if self.session_draft.acquisition.excitation.enabled {
                ui.horizontal(|ui| {
                    ui.label("频率 Hz:");
                    ui.add(egui::DragValue::new(&mut self.session_draft.acquisition.excitation.tone_hz).speed(1.0).clamp_range(1.0..=20000.0));
                    ui.label("幅值 V:");
                    ui.add(egui::DragValue::new(&mut self.session_draft.acquisition.excitation.amplitude).speed(0.1).clamp_range(0.01..=10.0));
                });
            }
        });

        ui.add_space(8.0);

        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "四通道显示与去直流", None, p);
            ui.add_space(4.0);
            for (i, ch) in self.session_draft.ai_channels.iter_mut().enumerate() {
                let color = theme::trace_color(i, self.dark);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.5, color);
                    ui.checkbox(&mut self.visible_channels[i], ch.display_name());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.checkbox(&mut ch.dc_removal_enabled, "去直流");
                    });
                });
            }
        });

        ui.add_space(8.0);
        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "工况备注", None, p);
            ui.add_space(4.0);
            ui.add(egui::TextEdit::multiline(&mut self.notes_draft).desired_rows(3).desired_width(f32::INFINITY));
            if self.notes_draft != self.last_notes_sync && ui.small_button("保存备注").clicked() {
                self.last_notes_sync = self.notes_draft.clone();
                self.runtime.request(Request::SetNotes { notes: self.notes_draft.clone() });
            }
        });
    }

    fn render_offline_processing_page(&mut self, ui: &mut egui::Ui, p: Palette) {
        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "离线信号处理参数", Some("修改后点击「立即重新计算」后台执行"), p);
            ui.add_space(8.0);

            egui::Grid::new("offline_proc_grid").spacing([16.0, 8.0]).show(ui, |ui| {
                ui.label("谱估计方法:");
                egui::ComboBox::from_id_source("proc_method")
                    .selected_text(match self.analysis_opts.method {
                        SpectralMethod::Welch => "Welch 平均谱",
                        SpectralMethod::Periodogram => "周期图 (Periodogram)",
                        SpectralMethod::MatlabTfestimate => "MATLAB tfestimate 风格",
                    })
                    .width(200.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.analysis_opts.method, SpectralMethod::Welch, "Welch 平均谱");
                        ui.selectable_value(&mut self.analysis_opts.method, SpectralMethod::Periodogram, "周期图 (Periodogram)");
                        ui.selectable_value(&mut self.analysis_opts.method, SpectralMethod::MatlabTfestimate, "MATLAB tfestimate 风格");
                    });
                ui.end_row();

                ui.label("窗函数:");
                egui::ComboBox::from_id_source("proc_window")
                    .selected_text(match self.analysis_opts.window {
                        SpectralWindow::Boxcar => "矩形窗 (Boxcar)",
                        SpectralWindow::HannPeriodic => "汉宁窗 (周期)",
                        SpectralWindow::HannSymmetric => "汉宁窗 (对称)",
                    })
                    .width(200.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.analysis_opts.window, SpectralWindow::Boxcar, "矩形窗 (Boxcar)");
                        ui.selectable_value(&mut self.analysis_opts.window, SpectralWindow::HannPeriodic, "汉宁窗 (周期)");
                        ui.selectable_value(&mut self.analysis_opts.window, SpectralWindow::HannSymmetric, "汉宁窗 (对称)");
                    });
                ui.end_row();

                ui.label("块长 / 重叠率:");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.analysis_opts.block_size).speed(64.0).clamp_range(64..=131072));
                    ui.label("重叠 %:");
                    ui.add(egui::DragValue::new(&mut self.analysis_opts.overlap_percent).speed(1.0).clamp_range(0.0..=95.0));
                });
                ui.end_row();

                ui.label("输出物理量:");
                egui::ComboBox::from_id_source("proc_qty")
                    .selected_text(match self.analysis_opts.quantity {
                        Quantity::Original => "原始物理量",
                        Quantity::Acceleration => "加速度 (m/s²)",
                        Quantity::Velocity => "速度 (m/s)",
                        Quantity::Displacement => "位移 (m)",
                        Quantity::Force => "力 (N)",
                    })
                    .width(200.0)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Original, "原始物理量");
                        ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Acceleration, "加速度 (m/s²)");
                        ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Velocity, "速度 (m/s)");
                        ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Displacement, "位移 (m)");
                        ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Force, "力 (N)");
                    });
                ui.end_row();

                ui.label("Butterworth 高通:");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.analysis_opts.filter.highpass_enabled, "启用");
                    ui.add_enabled(
                        self.analysis_opts.filter.highpass_enabled,
                        egui::DragValue::new(&mut self.analysis_opts.filter.highpass_hz).suffix(" Hz").clamp_range(0.01..=50000.0),
                    );
                });
                ui.end_row();

                ui.label("Butterworth 低通:");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.analysis_opts.filter.lowpass_enabled, "启用");
                    ui.add_enabled(
                        self.analysis_opts.filter.lowpass_enabled,
                        egui::DragValue::new(&mut self.analysis_opts.filter.lowpass_hz).suffix(" Hz").clamp_range(0.1..=50000.0),
                    );
                    ui.label("阶数:");
                    ui.add(egui::DragValue::new(&mut self.analysis_opts.filter.order).clamp_range(1..=12));
                });
                ui.end_row();

                ui.label("预处理选项:");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.analysis_opts.detrend, "去趋势 (Detrend)");
                    ui.checkbox(&mut self.analysis_opts.trim_filter_edges, "裁切滤波边缘");
                    ui.checkbox(&mut self.analysis_opts.correlations, "计算相关与冲激响应");
                });
                ui.end_row();

                if let Some(analysis) = &self.snapshot.analysis {
                    ui.label("参考通道 (FRF):");
                    let ref_name = analysis
                        .channels
                        .get(self.analysis_opts.reference_channel)
                        .map_or("ch0", |c| c.name.as_str());
                    egui::ComboBox::from_id_source("proc_ref_ch")
                        .selected_text(ref_name)
                        .width(200.0)
                        .show_ui(ui, |ui| {
                            for (i, ch) in analysis.channels.iter().enumerate() {
                                ui.selectable_value(&mut self.analysis_opts.reference_channel, i, &ch.name);
                            }
                        });
                    ui.end_row();
                }
            });

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let has_data = self.snapshot.dataset.is_some();
                ui.add_enabled_ui(has_data && !self.snapshot.busy, |ui| {
                    if theme::primary_button(ui, "立即重新计算", p).clicked() {
                        self.runtime.request(Request::Analyze { options: self.analysis_opts.clone() });
                        self.status_toast = Some("已提交后台重新计算…".into());
                    }
                });
                if ui.button("恢复默认参数").clicked() {
                    self.analysis_opts = AnalysisOptions::default();
                }
            });
        });
    }

    fn render_bottom_bar(&mut self, ctx: &egui::Context, p: Palette) {
        egui::TopBottomPanel::bottom("status_bar")
            .frame(
                egui::Frame::none()
                    .fill(p.card_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(Margin::symmetric(12.0, 5.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(egui::RichText::new(&self.snapshot.status).size(11.5).color(p.text));
                    if self.snapshot.samples > 0 {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "累计样本 {} · {:.1}s · DSP {:.2} ms",
                                self.snapshot.samples, self.snapshot.elapsed_seconds, self.snapshot.dsp_ms
                            ))
                            .size(11.5)
                            .color(p.muted_text),
                        );
                    }
                    if let Some(toast) = &self.status_toast.clone() {
                        ui.separator();
                        ui.label(egui::RichText::new(toast).size(11.5).color(p.accent));
                        if ui.small_button("×").clicked() {
                            self.status_toast = None;
                        }
                    }
                    if let Some(err) = &self.snapshot.error {
                        if self.dismissed_error.as_deref() != Some(err.as_str()) {
                            ui.separator();
                            ui.label(egui::RichText::new(format!("错误: {err}")).size(11.5).color(p.danger));
                            if ui.small_button("忽略").clicked() {
                                self.dismissed_error = Some(err.clone());
                            }
                        }
                    }
                });
            });
    }
}

fn sync_workspace_plot(panel: &mut PlotPanelState, ids: &[u64], previous: &mut Vec<u64>, state: &Snapshot) {
    if ids == previous { return; }
    previous.clear();
    previous.extend_from_slice(ids);
    if let Some(curve) = ids.first().and_then(|id| state.workspace.curves.iter().find(|curve| curve.id == *id)) {
        *panel = PlotPanelState::new(panel.id, panel.title, curve.trace);
        panel.reset_view_once = true;
    }
}

impl eframe::App for VnaEguiApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.sync_snapshot();
        if self.dark != ctx.style().visuals.dark_mode {
            theme::apply_theme(ctx, self.dark);
        }
        let p = Palette::of(self.dark);

        let working = self.snapshot.running || self.snapshot.busy;
        ctx.request_repaint_after(Duration::from_millis(if working { 33 } else { 100 }));
        let smoke_done = self.smoke_timeout.is_some_and(|timeout| self.entered.elapsed() >= timeout);
        if (smoke_done || ctx.input(|input| input.viewport().close_requested())) && !self.closing {
            self.closing = true;
            if working {
                self.runtime.request(Request::Stop);
            }
        }
        if self.closing && working {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }

        self.render_nav_rail(ctx, p);
        self.render_top_bar(ctx, p);
        self.render_bottom_bar(ctx, p);
        self.render_inspector(ctx, p);

        let panel = egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(p.window_bg).inner_margin(Margin::same(10.0)))
            .show(ctx, |ui| {
                match self.page {
                NavPage::MainPlots => {
                    let avail = ui.available_height();
                    let link_id = self.link_x_axes.then(|| egui::Id::new("dual_plot_x_link"));
                    if self.single_plot {
                        plot::render_plot_panel(
                            ui,
                            &mut self.upper,
                            &self.snapshot,
                            PlotSlot::Upper,
                            &self.visible_channels,
                            p,
                            avail,
                            None,
                            &mut self.status_toast,
                        );
                    } else {
                        let each = (avail - 10.0) * 0.5;
                        plot::render_plot_panel(
                            ui,
                            &mut self.upper,
                            &self.snapshot,
                            PlotSlot::Upper,
                            &self.visible_channels,
                            p,
                            each,
                            link_id,
                            &mut self.status_toast,
                        );
                        ui.add_space(10.0);
                        plot::render_plot_panel(
                            ui,
                            &mut self.lower,
                            &self.snapshot,
                            PlotSlot::Lower,
                            &self.visible_channels,
                            p,
                            each,
                            link_id,
                            &mut self.status_toast,
                        );
                    }
                }
                NavPage::OfflineProcessing => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        self.render_offline_processing_page(ui, p);
                    });
                }
                NavPage::Workspace => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        workspace_view::render_workspace_page(
                            ui,
                            &mut self.workspace_state,
                            &self.snapshot,
                            &self.runtime,
                            p,
                            &mut self.status_toast,
                        );
                    });
                }
                NavPage::Modal => {
                    modal_view::render_modal_page(
                        ui,
                        &mut self.modal_state,
                        &self.snapshot,
                        &self.runtime,
                        p,
                        &mut self.status_toast,
                    );
                }
                NavPage::Mimo => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        workspace_view::render_mimo_page(
                            ui,
                            &mut self.mimo_state,
                            &self.snapshot,
                            &self.runtime,
                            p,
                        );
                    });
                }
                NavPage::DataTools => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        tools_view::render_tools_page(
                            ui,
                            &mut self.tools_state,
                            &self.snapshot,
                            &self.runtime,
                            p,
                            &mut self.status_toast,
                        );
                    });
                }
                NavPage::AcqSettings => {
                    let backend_id = BACKENDS[self.backend_index].0;
                    let display = self.current_display();
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        acquisition_view::render_acquisition_settings_page(
                            ui,
                            &mut self.acq_state,
                            &mut self.session_draft,
                            backend_id,
                            &self.device_text,
                            &self.snapshot,
                            &self.runtime,
                            &display,
                            p,
                            &mut self.status_toast,
                        );
                    });
                }
                NavPage::AcqQuality => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        acquisition_view::render_quality_impact_page(
                            ui,
                            &self.snapshot,
                            &self.runtime,
                            p,
                            &mut self.status_toast,
                        );
                    });
                }
                }
                ui.min_rect()
            });

        self.handle_dropped_files(ctx);
        let first_frame = self.frames_painted == 0;
        self.frames_painted += 1;
        self.first_frame_ms.get_or_insert_with(|| self.entered.elapsed().as_secs_f64() * 1000.0);
        self.content_rect = panel.inner;
        if self.startup_default_pending {
            self.startup_default_pending = false;
            if let Ok(directory) = acquisition_defaults::directory() {
                self.runtime.request(Request::LoadAcquisitionDefault { directory, backend: None, quiet: true });
            }
        }
        if first_frame || self.snapshot.revision != self.last_session_rev || self.closing {
            self.write_report(ctx);
        }
        self.last_session_rev = self.snapshot.revision;
        if self.closing && !working {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

}
