use crate::{
    acquisition_setup::{self, SetupAction, SetupDialog, SetupKind},
    acquisition_view::{self, AcquisitionViewState, QualityDialog},
    analysis_main_controls,
    analysis_series::{self, Selection},
    analysis_view::{self, ChannelEdit, IdeCalibrationDraft, TimeWindowEdit},
    dialogs,
    device_dialog,
    foundation_view,
    mimo_view::{self, MimoViewState},
    modal_view::{self, ModalViewState},
    plot::{self, AnalysisPlotMode, PlotPanelState},
    theme::{self, Palette},
    tools_view::{self, ToolsViewState},
    tray::Tray,
    workspace_view::{self, BatchProgress, WorkspaceViewState},
};
use egui::{Color32, Margin, Rounding, Stroke, Vec2};
use std::{collections::HashSet, path::{Path, PathBuf}, sync::Arc, time::{Duration, Instant}};
use vna_core::{
    analysis::{AnalysisOptions, SpectralMethod, SpectralWindow},
    ground::Quantity,
    traces::{self, TraceKind, ValueMode},
    SessionConfig,
};
use vna_formats::{external_import::AnalysisKind, project::AnalysisChannelKey};
use vna_ui::{
    acquisition_defaults,
    runtime::{AveragePhase, DatasetEntry, LogPlot, MimoRequest, Mode, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest},
    Options, Product,
};

struct AnalysisReadme<'a> {
    name: &'a str,
    details: Option<&'a vna_formats::text::ConditionReadme>,
    notes: std::borrow::Cow<'a, str>,
}

impl AnalysisReadme<'_> {
    fn has_preview(&self) -> bool {
        !self.notes.is_empty() || self.details.is_some_and(|details| {
            !details.text.is_empty() || details.condition.as_ref().is_some_and(|value| !value.is_empty())
        })
    }

    fn summary(&self) -> String {
        let number = self.details.and_then(|details| details.number.as_deref()).unwrap_or("--");
        let path = self.details.and_then(|details| details.path.as_deref());
        let condition = self.details.and_then(|details| details.condition.as_deref())
            .filter(|value| !value.is_empty())
            .or_else(|| (!self.notes.trim().is_empty()).then_some(self.notes.as_ref()))
            .unwrap_or(if path.is_some() { "readme.txt 中未匹配到当前编号" } else { "未找到 readme.txt" });
        let path = path.map_or_else(|| "未找到".into(), |path| path.to_string_lossy());
        format!("文件: {}\n编号: {number}\n工况: {condition}\nreadme: {path}", self.name)
    }

    fn text(&self) -> &str {
        self.details.map(|details| details.text.as_str()).filter(|text| !text.is_empty())
            .unwrap_or(&self.notes)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NavPage {
    MainPlots,
    Workspace,
    Modal,
    DataTools,
    TraceTools,
    AcqSettings,
    AcqQuality,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TestLeftMode {
    Controls,
    Condition,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AnalysisTab {
    MainPlots,
    Foundation,
}

#[derive(Clone, Copy)]
enum AnalysisRedraw {
    AfterEdit(Instant),
    Immediate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseAction {
    Cancel,
    Minimize,
    Exit,
}

fn paint_nav_icon(painter: &egui::Painter, center: egui::Pos2, page: NavPage, color: Color32) {
    let stroke = Stroke::new(1.4, color);
    let p = |dx: f32, dy: f32| center + egui::vec2(dx, dy);
    match page {
        NavPage::MainPlots => {
            painter.add(egui::Shape::line(
                vec![p(-6.0, 2.0), p(-3.5, 2.0), p(-1.5, -5.0), p(1.0, 5.0), p(3.5, -2.0), p(6.0, -2.0)],
                stroke,
            ));
        }
        NavPage::Workspace => {
            painter.line_segment([p(-5.5, 4.5), p(5.5, 4.5)], stroke);
            painter.line_segment([p(-5.5, 4.5), p(-5.5, -5.0)], stroke);
            painter.add(egui::Shape::line(vec![p(-4.0, 2.0), p(-1.0, -2.5), p(2.0, 0.5), p(5.0, -4.0)], stroke));
        }
        NavPage::Modal => {
            let pts = [p(0.0, -6.0), p(5.5, -3.0), p(5.5, 3.0), p(0.0, 6.0), p(-5.5, 3.0), p(-5.5, -3.0)];
            for i in 0..6 {
                painter.line_segment([pts[i], pts[(i + 1) % 6]], stroke);
            }
            painter.line_segment([pts[0], center], stroke);
            painter.line_segment([pts[2], center], stroke);
            painter.line_segment([pts[4], center], stroke);
        }
        NavPage::DataTools => {
            painter.rect_stroke(egui::Rect::from_center_size(center, Vec2::new(11.0, 11.0)), Rounding::same(2.0), stroke);
            painter.line_segment([p(-3.2, -2.2), p(3.2, -2.2)], stroke);
            painter.line_segment([p(-3.2, 0.4), p(3.2, 0.4)], stroke);
            painter.line_segment([p(-3.2, 3.0), p(1.2, 3.0)], stroke);
        }
        NavPage::TraceTools => {
            painter.line_segment([p(-5.0, -5.5), p(5.0, -5.5)], stroke);
            painter.line_segment([p(-5.0, 5.5), p(5.0, 5.5)], stroke);
            painter.add(egui::Shape::line(
                vec![p(0.0, -5.5), p(-3.5, -2.5), p(3.5, 0.0), p(-3.5, 2.5), p(0.0, 5.5)],
                stroke,
            ));
        }
        NavPage::AcqSettings | NavPage::AcqQuality => {
            painter.circle_stroke(center, 4.5, stroke);
        }
    }
}

fn third_analysis_plot() -> PlotPanelState {
    let mut plot = PlotPanelState::new("third_plot", "传递率", TraceKind::Frf);
    plot.log_x = true;
    plot.value_mode = ValueMode::Db;
    plot
}

fn lower_analysis_plot() -> PlotPanelState {
    let mut plot = PlotPanelState::new("lower_plot", "下图", TraceKind::Psd);
    plot.log_x = true;
    plot
}

fn open_path(product: Product, path: PathBuf) -> (Request, NavPage) {
    let extension = path.extension().and_then(|value| value.to_str());
    if extension.is_some_and(|extension| extension.eq_ignore_ascii_case("vnamodal")) {
        (Request::LoadModalSession { path, previous_dataset_ids: Vec::new() }, NavPage::Modal)
    } else if product == Product::Analysis && extension.is_some_and(|extension| extension.eq_ignore_ascii_case("vnamimo")) {
        (Request::Mimo(MimoRequest::Open { path }), NavPage::Workspace)
    } else {
        (Request::Load { path }, NavPage::MainPlots)
    }
}

pub struct VnaEguiApp {
    product: Product,
    runtime: Runtime,
    snapshot: Snapshot,
    dark: bool,
    page: NavPage,
    analysis_tab: AnalysisTab,
    active_plot: PlotSlot,
    test_left_mode: TestLeftMode,
    analysis_data_open: bool,
    analysis_import_prompt: Option<(Vec<PathBuf>, AnalysisKind)>,
    analysis_proc_open: bool,
    show_analysis_advanced: bool,
    show_readme_panel: bool,
    test_selected_channel: usize,
    device_dialog: Option<device_dialog::Draft>,
    acquisition_setup: Option<SetupDialog>,
    quality_dialog: Option<QualityDialog>,
    channel_edit: ChannelEdit,
    analysis_psd_from_time: bool,
    analysis_scale: f64,
    analysis_selection: Selection,
    dragging_analysis_channels: Option<(Vec<AnalysisChannelKey>, String)>,
    analysis_hold_plots: bool,
    analysis_plot_mode: AnalysisPlotMode,
    processing_plot_mode: AnalysisPlotMode,
    single_plot: bool,
    analysis_plot_open: [bool; 3],
    rolling_preview: bool,
    acquisition_plot_split: f32,
    link_x_axes: bool,
    show_inspector: bool,
    upper: PlotPanelState,
    lower: PlotPanelState,
    third: PlotPanelState,
    visible_channels: Vec<bool>,
    hidden_acquisition_channels: HashSet<String>,
    // Offline processing draft
    analysis_opts: AnalysisOptions,
    time_window_edit: TimeWindowEdit,
    recording_plot: Option<crate::recording_plot::RecordingPlot>,
    workspace_analysis_opts: AnalysisOptions,
    workspace_time_window_edit: TimeWindowEdit,
    analysis_redraw: Option<AnalysisRedraw>,
    ide_calibration: IdeCalibrationDraft,
    last_analysis_ptr: usize,
    // Acquisition controls draft (PythonVNATest mode)
    backend_index: usize,
    device_text: String,
    device_detection: Option<crate::device_choice::Detection>,
    channel_hardware: crate::channel_hardware::HardwareControls,
    replay_path: Option<PathBuf>,
    session_draft: SessionConfig,
    last_session_rev: u64,
    last_default_ptr: usize,
    project_display: Option<Arc<vna_formats::project::Display>>,
    workspace_plots: [Vec<u64>; 3],
    notes_draft: String,
    condition_readme: Option<(PathBuf, vna_formats::text::ReadmeEditor, String)>,
    condition_notes_edited: bool,
    last_test_directory: Option<PathBuf>,
    last_test_export_directory: Option<PathBuf>,
    // Subpage states
    modal_state: ModalViewState,
    workspace_state: WorkspaceViewState,
    mimo_state: MimoViewState,
    tools_state: ToolsViewState,
    trace_state: Option<crate::trace_view::View>,
    foundation_state: foundation_view::State,
    acq_state: AcquisitionViewState,
    // Toast / UX feedback
    status_toast: Option<String>,
    toast_tracker: Option<(String, Instant)>,
    main_analysis_status: Option<String>,
    startup_analysis_load: bool,
    batch_progress: BatchProgress,
    dismissed_error_revision: Option<u64>,
    startup_default_pending: bool,
    report: Option<PathBuf>,
    smoke_timeout: Option<Duration>,
    entered: Instant,
    first_frame_ms: Option<f64>,
    frames_painted: u64,
    closing: bool,
    close_prompt: bool,
    update_exit_bypass: bool,
    update_ui: crate::update_ui::UpdateUi,
    show_third_party_notices: bool,
    tray: Option<Tray>,
    window_title: String,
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
        Self::new_with_context(&cc.egui_ctx, startup, entered)
    }

    pub(crate) fn new_with_context(ctx: &egui::Context, startup: Options, entered: Instant) -> Self {
        let product = startup.product;
        theme::install_cjk_fonts(ctx);
        let dark = false;
        theme::apply_theme(ctx, dark);

        let runtime = match product {
            Product::Analysis => Runtime::start_three_plot_analysis(),
            Product::Test => Runtime::start(product),
        };
        let wake_ctx = ctx.clone();
        runtime.set_repaint_callback(move || wake_ctx.request_repaint());
        let mut startup_default_pending = false;
        let mut select_startup_channels_manually = false;
        let mut startup_analysis_load = false;
        let mut page = NavPage::MainPlots;
        let analysis_plot_mode = AnalysisPlotMode::default();
        let replay_path = startup.startup_acquisition.as_ref().and_then(|startup| startup.replay.clone());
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
            if product == Product::Analysis {
                analysis_plot_mode.remember_input(&path);
                select_startup_channels_manually = path.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("vna") || ext.eq_ignore_ascii_case("mat")
                });
            }
            let (request, destination) = open_path(product, path);
            startup_analysis_load = product == Product::Analysis && destination == NavPage::MainPlots;
            runtime.request(request);
            page = destination;
        } else if startup.startup_measurement_stdin {
            runtime.request(Request::ReceiveAnalysis);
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

        let mut app = Self {
            product,
            runtime,
            snapshot: Snapshot::default(),
            dark,
            page,
            analysis_tab: AnalysisTab::MainPlots,
            active_plot: PlotSlot::Upper,
            test_left_mode: TestLeftMode::Controls,
            analysis_data_open: true,
            analysis_import_prompt: None,
            analysis_proc_open: true,
            show_analysis_advanced: false,
            time_window_edit: TimeWindowEdit::default(),
            recording_plot: None,
            workspace_analysis_opts: AnalysisOptions::workbench_defaults(),
            workspace_time_window_edit: TimeWindowEdit::default(),
            show_readme_panel: false,
            test_selected_channel: 0,
            device_dialog: None,
            acquisition_setup: None,
            quality_dialog: None,
            channel_edit: ChannelEdit::default(),
            analysis_psd_from_time: false,
            analysis_scale: 1.,
            analysis_selection: Selection::default(),
            dragging_analysis_channels: None,
            analysis_hold_plots: false,
            analysis_plot_mode,
            processing_plot_mode: AnalysisPlotMode::default(),
            single_plot: false,
            analysis_plot_open: [true, true, true],
            rolling_preview: false,
            acquisition_plot_split: 0.5,
            link_x_axes: false,
            show_inspector: true,
            upper: PlotPanelState::new("upper_plot", "上图", TraceKind::Time),
            lower: if product == Product::Test {
                PlotPanelState::new_acquisition("lower_plot", "下图", TraceKind::Frf)
            } else {
                lower_analysis_plot()
            },
            third: third_analysis_plot(),
            visible_channels: vec![true; 64],
            hidden_acquisition_channels: HashSet::new(),
            analysis_opts: if product == Product::Analysis {
                AnalysisOptions::workbench_defaults()
            } else {
                AnalysisOptions::default()
            },
            analysis_redraw: None,
            ide_calibration: IdeCalibrationDraft::default(),
            last_analysis_ptr: 0,
            backend_index: if replay_path.is_some() {
                BACKENDS.iter().position(|&(backend, _)| backend == "replay").unwrap_or_default()
            } else {
                usize::from(startup_default_pending)
            },
            device_text: String::new(),
            device_detection: None,
            channel_hardware: Default::default(),
            replay_path,
            session_draft: SessionConfig::default(),
            last_session_rev: u64::MAX,
            last_default_ptr: 0,
            project_display: None,
            workspace_plots: Default::default(),
            notes_draft: String::new(),
            condition_readme: None,
            condition_notes_edited: false,
            last_test_directory: std::env::current_dir().ok(),
            last_test_export_directory: std::env::current_dir().ok(),
            modal_state: ModalViewState::default(),
            workspace_state: WorkspaceViewState::default(),
            mimo_state: {
                let mut state = MimoViewState::default();
                if page == NavPage::Workspace {
                    state.open_imported_model();
                }
                state
            },
            tools_state: ToolsViewState::default(),
            trace_state: None,
            foundation_state: foundation_view::State::default(),
            acq_state: AcquisitionViewState::default(),
            status_toast: None,
            toast_tracker: None,
            main_analysis_status: None,
            startup_analysis_load,
            batch_progress: BatchProgress::default(),
            dismissed_error_revision: None,
            startup_default_pending,
            report: startup.report,
            smoke_timeout: startup.smoke_ms.map(Duration::from_millis),
            entered,
            first_frame_ms: None,
            frames_painted: 0,
            closing: false,
            close_prompt: false,
            update_exit_bypass: false,
            update_ui: crate::update_ui::UpdateUi::default(),
            show_third_party_notices: false,
            tray: None,
            window_title: String::new(),
            content_rect: egui::Rect::NOTHING,
        };
        if product == Product::Analysis {
            app.bind_analysis_plot_interaction();
        }
        if select_startup_channels_manually {
            app.begin_manual_analysis_import();
        }
        app.sync_analysis_psd_source();
        app
    }

    fn sync_snapshot(&mut self) {
        if self.frames_painted > 0 && self.runtime.revision() == self.snapshot.revision {
            if !self.snapshot.running && !self.snapshot.busy {
                self.acq_state.usb_ranges.commit(&mut self.session_draft, self.snapshot.first_hit.as_ref());
            }
            return;
        }
        let previous_revision = self.snapshot.revision;
        let mut previous_session = self.snapshot.session.clone();
        let previous_active_source = (self.snapshot.active_dataset, self.snapshot.active_table);
        let previous_dataset = self.snapshot.dataset.clone();
        let previous_import = self.snapshot.imported.clone();
        let previous_analysis = self.snapshot.analysis.clone();
        let previous_modal = self.snapshot.modal_document.clone();
        let previous_logs = PlotSlot::ALL.map(|slot| self.snapshot.plot_log(slot).cloned());
        let previous_datasets = if self.product == Product::Analysis {
            std::mem::take(&mut self.snapshot.datasets)
        } else {
            Vec::new()
        };
        let previous_notes = std::mem::take(&mut self.snapshot.notes);
        let previous_source = self.snapshot.source_path.clone();
        let previous_readme = self.snapshot.readme.clone();
        let previous_configuration_display = self.snapshot.test_configuration_display.clone();
        let previous_workspace = Arc::clone(&self.snapshot.workspace);
        let snapshot = self.runtime.snapshot();
        if snapshot.status != self.snapshot.status {
            self.main_analysis_status = None;
        }
        if self.startup_analysis_load {
            if let Some(report) = snapshot.load_report.as_ref().filter(|report| report.finished) {
                self.startup_analysis_load = false;
                if !report.outcomes.is_empty() && report.skipped.is_empty()
                    && report.outcomes.iter().all(|outcome| outcome.result.is_ok())
                {
                    self.main_analysis_status = Some(format!("已加载启动文件：{} 个", report.outcomes.len()));
                }
            }
        }
        self.snapshot = snapshot;
        if self.product == Product::Test && previous_source != self.snapshot.source_path {
            if let Some(directory) = self.snapshot.source_path.as_deref().and_then(Path::parent)
                .filter(|path| !path.as_os_str().is_empty())
            {
                self.last_test_directory = Some(directory.to_owned());
            }
        }
        let imported_modal = self.snapshot.modal_document.as_ref().is_some_and(|current| {
            !previous_modal.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, current))
        });
        let new_source = match (&previous_dataset, &self.snapshot.dataset) {
            (Some(previous), Some(current)) => !Arc::ptr_eq(previous, current),
            (None, None) => match (&previous_import, &self.snapshot.imported) {
                (Some(previous), Some(current)) => !Arc::ptr_eq(previous, current),
                (None, None) => false,
                _ => true,
            },
            _ => true,
        };
        let switched_source = previous_active_source != (self.snapshot.active_dataset, self.snapshot.active_table)
            || previous_source != self.snapshot.source_path;
        previous_session.notes.clone_from(&self.snapshot.session.notes);
        if let Some(saved) = self.snapshot.test_measurement_configuration.as_ref().filter(|_| switched_source || new_source) {
            self.session_draft = saved.as_ref().clone();
            self.test_selected_channel = saved.ai_channels.iter().position(|channel| channel.enabled).unwrap_or(0);
        } else if self.snapshot.session != previous_session || self.frames_painted == 0 || switched_source {
            self.session_draft = self.snapshot.session.clone();
        } else {
            self.session_draft.notes.clone_from(&self.snapshot.session.notes);
        }
        if let Some(profile) = self.snapshot.test_configuration_display.as_ref().filter(|current| {
            !previous_configuration_display.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, current))
        }) {
            let mut display = display_from_legacy(profile.as_ref().clone(), self.dark);
            for view in &mut display.views {
                view.show_vna_spectra = false;
            }
            display.visible_channels = self.session_draft.ai_channels.iter()
                .filter(|channel| channel.enabled).map(|channel| channel.name.clone()).collect();
            self.apply_display(&display, false);
        }
        if !self.snapshot.running && !self.snapshot.busy {
            self.acq_state.usb_ranges.commit(&mut self.session_draft, self.snapshot.first_hit.as_ref());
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
        if new_source {
            self.analysis_redraw = None;
        }
        if analysis_ptr != 0 && analysis_ptr != self.last_analysis_ptr {
            self.last_analysis_ptr = analysis_ptr;
            if let Some(a) = self.snapshot.analysis.as_ref().filter(|_| self.analysis_redraw.is_none()) {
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
                self.acq_state.usb_ranges = Default::default();
                self.session_draft = def.session.clone();
                self.device_text = def.device.clone();
                if let Some(idx) = BACKENDS.iter().position(|(id, _)| *id == def.backend) {
                    self.backend_index = idx;
                }
                self.apply_display(&def.display, true);
            }
        }
        let restored_project = self.snapshot.project_display.as_ref().is_some_and(|display| {
            !self.project_display.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, display))
        });
        if new_source || switched_source || restored_project {
            self.recording_plot = None;
        }
        if restored_project {
            self.analysis_redraw = None;
        } else if self.product == Product::Analysis && !Arc::ptr_eq(&previous_workspace, &self.snapshot.workspace)
            && self.snapshot.load_report.as_ref().is_some_and(|report| report.refreshing)
        {
            self.tools_state.refresh_log_sources(&previous_workspace, &self.snapshot);
        }
        let deleted_sources = self.snapshot.analysis_delete_revision > previous_revision;
        let active_source_removed = deleted_sources && new_source
            && self.snapshot.active_dataset.is_none() && self.snapshot.active_table.is_none();
        if self.product == Product::Analysis && !restored_project {
            let keep_channel = |key: &AnalysisChannelKey| self.snapshot.datasets.iter().any(|entry| {
                !analysis_series::is_host_dataset(entry)
                    && entry.id == key.dataset
                    && entry.archived_channels().contains(&key.channel)
            });
            self.analysis_selection.retain(keep_channel);
            let old_panel_keys = [
                self.upper.analysis_channels.clone(),
                self.lower.analysis_channels.clone(),
                self.third.analysis_channels.clone(),
            ];
            let surviving_panel_keys = old_panel_keys.each_ref().map(|old_keys| {
                old_keys.as_deref().map(|keys| {
                    keys.iter().filter(|key| keep_channel(key)).cloned().collect::<Vec<_>>()
                })
            });
            let panel_explicit_changed = old_panel_keys.each_ref().map(|old_keys| {
                old_keys.as_deref().is_some_and(|keys| keys.iter().any(|key| {
                    let old = previous_datasets.iter().find(|entry| entry.id == key.dataset);
                    let new = self.snapshot.datasets.iter().find(|entry| entry.id == key.dataset);
                    match (old, new) {
                        (Some(old), Some(new)) => !Arc::ptr_eq(&old.dataset, &new.dataset)
                            || old.analysis.as_ref().map(Arc::as_ptr) != new.analysis.as_ref().map(Arc::as_ptr)
                            || old.options.calibrations != new.options.calibrations
                            || old.session.ai_channels != new.session.ai_channels,
                        (Some(_), None) if deleted_sources => false,
                        _ => true,
                    }
                }))
            });
            let explicit_sources_changed = panel_explicit_changed.into_iter().any(|changed| changed);
            let new_analysis = self.snapshot.analysis.as_ref().is_some_and(|analysis| {
                !previous_analysis.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, analysis))
            });
            let current_logs = PlotSlot::ALL.map(|slot| self.snapshot.plot_log(slot));
            let workspace_plots = PlotSlot::ALL.map(|slot| self.snapshot.plot_curves(slot));
            let active_source_changed = new_analysis || (!active_source_removed
                && (new_source || previous_session.ai_channels != self.snapshot.session.ai_channels));
            let changed = std::array::from_fn(|slot| {
                let new_log = current_logs[slot].is_some_and(|current| {
                    !previous_logs[slot].as_ref().is_some_and(|previous| Arc::ptr_eq(previous, current))
                });
                (if old_panel_keys[slot].is_some() { panel_explicit_changed[slot] } else { active_source_changed })
                    || new_log || workspace_plots[slot] != &self.workspace_plots[slot]
            });
            if deleted_sources {
                for (slot, panel) in [&mut self.upper, &mut self.lower, &mut self.third].into_iter().enumerate() {
                    let plotted_source_removed = old_panel_keys[slot].as_deref()
                        .zip(surviving_panel_keys[slot].as_deref())
                        .is_some_and(|(old, new)| old.len() != new.len());
                    if (active_source_removed || plotted_source_removed) && !changed[slot] {
                        panel.retain_displayed_after_source_delete();
                    }
                }
            }
            self.prepare_replot(changed, previous_logs.each_ref().map(Option::is_some));
            let new_recording_windows = self.snapshot.datasets.iter().filter(|entry| {
                entry.dataset.metadata.contains_key("recording_source") && previous_datasets.iter().any(|old| {
                    old.id == entry.id && old.options.time_window_seconds.unwrap_or([None; 2])
                        != entry.options.time_window_seconds.unwrap_or([None; 2])
                })
            }).map(|entry| entry.id).collect::<Vec<_>>();
            for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
                if panel.trace == TraceKind::Time && !panel.channel_plane() && new_recording_windows.iter().any(|id| {
                    panel.analysis_channels.as_ref().map_or(self.snapshot.active_dataset == Some(*id),
                        |keys| keys.iter().any(|key| key.dataset == *id))
                }) {
                    panel.restore_ranges([None, None]);
                    panel.history = Default::default();
                }
            }
            let has_vna_datasets = self.snapshot.datasets.iter().any(|entry| !analysis_series::is_host_dataset(entry));
            let had_vna_datasets = previous_datasets.iter().any(|entry| !analysis_series::is_host_dataset(entry));
            if !imported_modal && ((!active_source_removed && new_source) || new_analysis || explicit_sources_changed)
                && has_vna_datasets
            {
                if switched_source {
                    self.foundation_state.request_redraw();
                } else {
                    self.foundation_state.request_background_redraw();
                }
            }
            if had_vna_datasets && !has_vna_datasets {
                self.analysis_selection.restore(None);
                self.set_plotted_analysis_channels(None);
            } else {
                for (slot, panel) in [&mut self.upper, &mut self.lower, &mut self.third].into_iter().enumerate() {
                    if old_panel_keys[slot].as_deref() != surviving_panel_keys[slot].as_deref() {
                        panel.analysis_channels = surviving_panel_keys[slot].clone().map(Arc::<[AnalysisChannelKey]>::from);
                    }
                }
            }
            if !had_vna_datasets && switched_source && !self.analysis_hold_plots
                && self.snapshot.datasets.iter().any(|entry| {
                    Some(entry.id) == self.snapshot.active_dataset && entry.requires_recording_spectra(&self.analysis_opts)
                })
            {
                self.analysis_selection.restore(None);
                self.set_plotted_analysis_channels(None);
            }
        }
        for ((slot, panel), previous) in PlotSlot::ALL.into_iter()
            .zip([&mut self.upper, &mut self.lower, &mut self.third]).zip(&mut self.workspace_plots)
        {
            sync_workspace_plot(panel, slot, self.snapshot.plot_curves(slot), previous, &self.snapshot,
                self.product == Product::Analysis);
        }
        if let Some(display) = self.snapshot.project_display.clone() {
            if restored_project {
                self.apply_display(&display, true);
                for (panel, current) in [&mut self.upper, &mut self.lower, &mut self.third].into_iter()
                    .zip(PlotSlot::ALL.map(|slot| self.snapshot.plot_log(slot)))
                {
                    if current.is_some() && panel.trace != TraceKind::Time {
                        panel.replace_trace(TraceKind::Time);
                    }
                }
                self.modal_state.restore_project(self.snapshot.project_modal_draft.as_deref(), &self.snapshot);
                self.foundation_state.restore(self.snapshot.foundation_report.as_deref());
                self.workspace_state = WorkspaceViewState::default();
                self.workspace_time_window_edit = TimeWindowEdit::default();
                self.workspace_analysis_opts = AnalysisOptions::workbench_defaults();
                if let Some(controls) = &display.workspace_controls {
                    self.workspace_analysis_opts.clone_from(&controls.analysis);
                    self.workspace_state.restore_project_controls(controls, &self.snapshot);
                    if controls.show_page {
                        self.page = NavPage::Workspace;
                    }
                }
                self.tools_state.restore_project_logs(display.host_log_controls.as_ref(), &self.snapshot);
                if display.host_log_controls.as_ref().is_some_and(|controls| controls.show_page) {
                    self.page = NavPage::DataTools;
                }
                self.bind_analysis_plot_interaction();
                self.ide_calibration = IdeCalibrationDraft::default();
                self.project_display = Some(display);
            }
        } else {
            self.project_display = None;
            if self.snapshot.dataset.as_ref().is_some_and(|dataset| {
                previous_dataset.as_ref().map_or(true, |previous| !Arc::ptr_eq(dataset, previous))
            }) {
                let restored_display = (self.product == Product::Test || self.snapshot.analysis.is_none())
                    && self.restore_legacy_display().is_ok();
                let saved_json_display = restored_display && self.snapshot.source_path.as_ref()
                    .and_then(|path| path.extension()).is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
                if !saved_json_display && self.snapshot.analysis.is_none() && plot::has_vna_spectra(&self.snapshot) {
                    self.upper.show_vna_spectra = true;
                    self.lower.show_vna_spectra = true;
                    self.third.show_vna_spectra = true;
                    let has_trace = |trace| self.snapshot.datasets.iter().find(|entry| {
                        Some(entry.id) == self.snapshot.active_dataset
                    }).is_some_and(|entry| self.snapshot.workspace.curves.iter().any(|curve| {
                        curve.trace == trace && entry.vna_curves.contains(&curve.id)
                    }));
                    if !has_trace(self.lower.trace) {
                        if let Some(trace) = self.snapshot.workspace_lower.first().and_then(|id| {
                            self.snapshot.workspace.curves.iter().find(|curve| curve.id == *id).map(|curve| curve.trace)
                        }) {
                            self.lower.replace_trace(trace);
                            self.lower.show_vna_spectra = true;
                        }
                    }
                    if self.single_plot && !has_trace(self.upper.trace) {
                        self.single_plot = false;
                    }
                }
            }
        }
        if !restored_project {
            for ((panel, previous), current) in [&mut self.upper, &mut self.lower, &mut self.third].into_iter()
                .zip(previous_logs).zip(PlotSlot::ALL.map(|slot| self.snapshot.plot_log(slot))) {
                if new_source && !active_source_removed && (self.product == Product::Test || switched_source) {
                    panel.cleared = false;
                }
                sync_log_plot(panel, previous.as_deref(), current.map(Arc::as_ref));
            }
        }
        if self.snapshot.notes != previous_notes || new_source {
            self.notes_draft = self.snapshot.notes.clone();
            self.condition_notes_edited = false;
        }
        let readme_changed = match (&previous_readme, &self.snapshot.readme) {
            (Some(previous), Some(current)) => !Arc::ptr_eq(previous, current),
            (None, None) => false,
            _ => true,
        };
        if self.product == Product::Test && (previous_source != self.snapshot.source_path || readme_changed || new_source) {
            self.condition_readme = None;
            self.condition_notes_edited = false;
            if self.test_left_mode == TestLeftMode::Condition {
                self.refresh_condition_readme();
            }
        }
        if self.product == Product::Analysis {
            self.modal_state.sync_from_snapshot(&self.snapshot);
            if (new_source || switched_source || restored_project)
                && [&self.upper, &self.lower, &self.third].iter().any(|panel| !panel.cleared)
            {
                self.configure_recording_plot(true);
            }
        }
    }

    fn prepare_replot(&mut self, changed: [bool; 3], was_log: [bool; 3]) {
        for (slot, panel) in [&mut self.upper, &mut self.lower, &mut self.third].into_iter().enumerate() {
            if changed[slot] {
                if let Err(error) = panel.before_replot(self.analysis_hold_plots, was_log[slot]) {
                    self.status_toast = Some(error.to_string());
                }
            }
        }
    }

    fn apply_display(&mut self, display: &vna_formats::project::Display, restore_hold: bool) {
        self.single_plot = display.single_plot;
        self.link_x_axes = display.link_x_axes;
        if restore_hold { self.analysis_hold_plots = display.hold_plots; }
        if self.product == Product::Analysis && restore_hold {
            self.analysis_scale = display.analysis_scale;
            self.analysis_psd_from_time = display.analysis_psd_from_time;
            self.analysis_selection.restore(display.analysis_selection.clone());
        }
        self.dark = display.dark;
        let channels = if self.snapshot.channels.is_empty() {
            self.session_draft.ai_channels.iter().map(|channel| channel.name.clone()).collect()
        } else {
            self.snapshot.channels.clone()
        };
        let is_visible = |name: &String| display.channel_visible(name);
        if self.product == Product::Test {
            self.hidden_acquisition_channels = self.session_draft.ai_channels.iter().map(|channel| &channel.name)
                .chain(&channels).filter(|name| !is_visible(name)).cloned().collect();
        } else {
            self.visible_channels.fill(true);
            for (visible, name) in self.visible_channels.iter_mut().zip(&channels) {
                *visible = is_visible(name);
            }
        }
        if self.product == Product::Analysis && restore_hold && display.analysis_third.is_none() {
            self.third = third_analysis_plot();
            self.third.share_analysis_interaction(&self.analysis_plot_mode);
        }
        if self.product == Product::Analysis && restore_hold {
            self.analysis_plot_mode.restore_tracking(display.views[0].tracking);
        }
        let third = display.analysis_third.as_ref().filter(|_| self.product == Product::Analysis)
            .map(|(trace, view)| (&mut self.third, *trace, view, display.analysis_third_overlays.as_slice()));
        let panels = [
            (&mut self.upper, display.top, &display.views[0], display.overlays.slots[0].as_slice()),
            (&mut self.lower, display.bottom, &display.views[1], display.overlays.slots[1].as_slice()),
        ];
        for ((panel, trace, view, overlays), slot) in panels.into_iter().chain(third).zip(PlotSlot::ALL) {
            panel.replace_trace(trace);
            panel.assigned_xy = has_assigned_xy(&self.snapshot, self.snapshot.plot_curves(slot));
            if restore_hold {
                panel.held_curves.clone_from(&view.held_curves);
                panel.styles.clear();
            }
            panel.value_mode = view.value_mode.or(display.value_mode).unwrap_or(panel.value_mode);
            panel.acquisition_value_log = view.acquisition_value_log;
            [panel.log_x, panel.log_y] = view.log_axes;
            panel.x_unit = view.x_unit;
            panel.integration_index = view.integration_index.unwrap_or(display.integration_index);
            panel.xy_x_mode = view.xy_x_mode;
            panel.fft_channel_plane = view.fft_channel_plane;
            panel.channel_selection.clone_from(&view.channel_selection);
            panel.show_vna_spectra = view.show_vna_spectra;
            let plot_channels = plot::channels_for_plot(&self.snapshot, panel);
            let plot_channels = if plot_channels.is_empty() { &channels } else { plot_channels };
            panel.xy_channel = plot_channels.iter().position(|name| Some(name) == view.xy_channel.as_ref()).unwrap_or(0);
            panel.vna_reference.clone_from(&view.vna_reference);
            panel.legacy_window_correction = view.legacy_window_correction;
            panel.legacy_display_units = view.legacy_display_units;
            panel.history.clone_from(&view.history);
            panel.overlays = overlays.to_vec();
            panel.show_overlays = view.overlays_visible.unwrap_or(display.overlays.enabled);
            panel.restore_styles(view, self.dark);
            if self.product == Product::Analysis {
                panel.sync_analysis_interaction();
            } else {
                panel.tracking = view.tracking;
            }
            panel.appearance = view.appearance;
            panel.labels.clone_from(&view.labels);
            panel.restore_cursor(view.cursor);
            let x_unit = panel.axis_unit();
            panel.marker_a = view.markers[0].as_ref().map(|marker| [x_unit.display(marker.x), marker.y]);
            panel.marker_b = view.markers[1].as_ref().map(|marker| [x_unit.display(marker.x), marker.y]);
            panel.annotations.clone_from(&view.annotations);
            panel.restore_ranges([view.x, view.y]);
            panel.cleared = view.cleared;
            panel.restore_interpolation(view);
            let levels = display.vc_levels_for_plot(view);
            for (enabled, level) in panel.show_vc.iter_mut().zip(vna_core::vc::LEVELS) {
                *enabled = levels.contains(&level);
            }
        }
        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
            panel.analysis_scale = self.analysis_scale;
        }
        if self.product == Product::Analysis && restore_hold {
            self.sync_analysis_psd_source();
            self.set_plotted_analysis_channels(display.analysis_plotted_channels.clone());
        }
    }

    fn channel_visible(&self, index: usize, name: &str) -> bool {
        match self.product {
            Product::Test => !self.hidden_acquisition_channels.contains(name),
            Product::Analysis => self.visible_channels.get(index).copied().unwrap_or(true),
        }
    }

    fn current_display(&self) -> vna_formats::project::Display {
        let mut display = self.project_display.as_deref().cloned().unwrap_or_default();
        display.top = self.upper.trace;
        display.bottom = self.lower.trace;
        display.dark = self.dark;
        display.single_plot = self.single_plot;
        display.link_x_axes = self.link_x_axes;
        display.hold_plots = self.analysis_hold_plots;
        display.analysis_scale = self.analysis_scale;
        if self.product == Product::Analysis {
            display.analysis_psd_from_time = self.analysis_psd_from_time;
            display.analysis_selection.clone_from(&self.analysis_selection.keys);
            display.analysis_plotted_channels = self.upper.analysis_channels.as_deref().map(<[_]>::to_vec);
            display.host_log_controls = self.tools_state.project_logs(&self.snapshot, self.page == NavPage::DataTools);
            display.workspace_controls = Some(Box::new(self.workspace_state.project_controls(
                &self.snapshot, &self.workspace_analysis_opts, self.page == NavPage::Workspace,
            )));
        }
        let channels: Vec<_> = if self.snapshot.channels.is_empty() {
            self.session_draft.ai_channels.iter().map(|channel| &channel.name).collect()
        } else {
            self.snapshot.channels.iter().collect()
        };
        display.visible_channels = channels.iter().enumerate()
            .filter_map(|(index, &channel)| self.channel_visible(index, channel).then(|| channel.clone())).collect();
        display.all_channels_hidden = !channels.is_empty() && display.visible_channels.is_empty();
        display.analysis_third = (self.product == Product::Analysis)
            .then(|| (self.third.trace, Default::default()));
        if self.product == Product::Analysis {
            display.analysis_third_overlays.clone_from(&self.third.overlays);
        } else {
            display.analysis_third_overlays.clear();
        }
        let third = display.analysis_third.as_mut().map(|(_, view)| (view, &self.third));
        for (view, panel) in display.views.iter_mut().zip([&self.upper, &self.lower]).chain(third) {
            view.value_mode = Some(panel.value_mode);
            view.acquisition_value_log = panel.acquisition_value_log;
            view.log_axes = panel.log_axes();
            view.x_unit = panel.x_unit;
            view.integration_index = Some(panel.integration_index);
            let plot_channels = plot::channels_for_plot(&self.snapshot, panel);
            view.xy_channel = if plot_channels.is_empty() {
                channels.get(panel.xy_channel).map(|&name| name.clone())
            } else {
                plot_channels.get(panel.xy_channel).cloned()
            };
            view.xy_x_mode = panel.xy_x_mode;
            view.fft_channel_plane = panel.fft_channel_plane;
            view.channel_selection.clone_from(&panel.channel_selection);
            view.show_vna_spectra = panel.show_vna_spectra;
            view.vna_reference.clone_from(&panel.vna_reference);
            view.legacy_window_correction = panel.legacy_window_correction;
            view.legacy_display_units = panel.legacy_display_units;
            view.history.clone_from(&panel.history);
            view.overlays_visible = Some(panel.show_overlays);
            view.vc_levels = Some(vna_core::vc::LEVELS.into_iter().zip(panel.show_vc)
                .filter_map(|(level, enabled)| enabled.then_some(level)).collect());
            panel.save_styles(view);
            [view.x, view.y] = panel.ranges();
            view.tracking = if self.product == Product::Analysis {
                self.analysis_plot_mode.tracking()
            } else {
                panel.tracking
            };
            view.appearance = panel.appearance;
            view.labels.clone_from(&panel.labels);
            view.cursor = panel.cursor_for_project();
            view.annotations.clone_from(&panel.annotations);
            view.cleared = panel.cleared;
            panel.save_interpolation(view);
            view.held_curves.clone_from(&panel.held_curves);
            view.markers = [panel.marker_a, panel.marker_b].map(|marker| {
                let [x, y] = marker?;
                (x.is_finite() && y.is_finite()).then(|| vna_formats::project::Annotation {
                    x: panel.axis_unit().canonical(x), y, ..Default::default()
                })
            });
        }
        display.vc_levels = vna_core::vc::LEVELS.into_iter().zip(self.upper.show_vc.iter().zip(&self.lower.show_vc))
            .filter_map(|(level, (&upper, &lower))| (upper || lower).then_some(level)).collect();
        display.overlays = vna_core::overlays::Store {
            enabled: self.upper.show_overlays || self.lower.show_overlays,
            slots: [self.upper.overlays.clone(), self.lower.overlays.clone()],
        };
        display
    }

    fn acquisition_display(&self) -> vna_formats::project::Display {
        let mut display = self.current_display();
        display.overlays = Default::default();
        for view in &mut display.views {
            view.annotations.clear();
            view.markers = [None, None];
            view.cursor = None;
            view.overlays_visible = None;
            view.show_vna_spectra = false;
        }
        display
    }

    fn legacy_display(&self) -> Option<&serde_json::Value> {
        self.snapshot.dataset.as_ref()?.metadata.get("legacy_display")
    }

    fn restore_legacy_display(&mut self) -> vna_core::Result<()> {
        let value = self.legacy_display().ok_or_else(|| {
            vna_core::Error::Invalid("当前数据未保存 VNA 图形设置".into())
        })?;
        let mut profile: vna_formats::legacy_vna::LegacyDisplay = serde_json::from_value(value.clone())?;
        let legacy_archive = self.snapshot.source_path.as_ref().and_then(|path| path.extension())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("vna") || ext.eq_ignore_ascii_case("mat"));
        if self.product == Product::Test && legacy_archive
            && self.snapshot.dataset.as_ref().is_some_and(|dataset| {
                dataset.metadata.get("legacy_xplot_axes").and_then(serde_json::Value::as_bool) == Some(true)
            })
        {
            for panel in profile.panels.iter_mut().flatten() {
                if plot::acquisition_follows_visible_x(panel.trace, panel.value_mode) && panel.x.is_some() {
                    panel.y = None;
                }
            }
        }
        self.apply_display(&display_from_legacy(profile, self.dark), false);
        Ok(())
    }

    fn save_measurement(&self, path: PathBuf) {
        use vna_formats::legacy_vna::{LegacyDisplay, LegacyPanel};
        let is_vna = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vna"));
        let is_json = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
        let vna_display = (is_vna || is_json).then(|| {
            let configured_channels: Vec<_> = if self.snapshot.channels.is_empty() {
                self.session_draft.ai_channels.iter().map(|channel| channel.name.clone()).collect()
            } else {
                Vec::new()
            };
            let channels = if self.snapshot.channels.is_empty() { &configured_channels } else { &self.snapshot.channels };
            let visible = || channels.iter().enumerate()
                .filter_map(|(index, channel)| self.channel_visible(index, channel).then(|| channel.clone())).collect();
            let panels = [&self.upper, &self.lower].map(|panel| {
                let logs = panel.log_axes();
                let [x, y] = plot::transform_ranges(panel.ranges(), logs, false).unwrap_or_default();
                let plane = panel.channel_plane();
                let mut plot_channels = plot::channels_for_plot(&self.snapshot, panel);
                if plot_channels.is_empty() {
                    plot_channels = &configured_channels;
                }
                Some(LegacyPanel {
                    trace: panel.trace, x, y, value_mode: Some(panel.value_mode), log_axes: logs, x_unit: panel.axis_unit(),
                    xy_channel: if plane { plot_channels.get(panel.xy_channel).cloned() } else { None },
                    xy_x_mode: plane.then_some(panel.xy_x_mode),
                    history: panel.history.map(|ranges| plot::transform_ranges(ranges, logs, false)),
                    original_display_units: panel.legacy_display_units,
                    channels: panel.channel_selection.clone().or_else(|| {
                        let visible: Vec<String> = visible();
                        Some(plot_channels.iter().filter(|name| !channels.contains(name) || visible.contains(name)).cloned().collect())
                    }),
                    reference: if panel.show_vna_spectra { panel.vna_reference.clone() }
                        else { Some(self.session_draft.acquisition.reference_channel.clone()) },
                    integration_index: panel.integration_index,
                    window_correction: panel.legacy_window_correction,
                })
            });
            LegacyDisplay { panels, single: self.single_plot }
        });
        let notes = (self.product == Product::Test && (self.condition_notes_edited
            || self.condition_readme.is_none() && self.notes_draft != self.snapshot.notes))
            .then(|| self.notes_draft.clone());
        if self.product == Product::Test && self.snapshot.dataset.is_none() && self.snapshot.frame.is_none() {
            let readme = self.condition_readme.as_ref().filter(|_| is_vna).map(|(_, editor, text)| {
                (editor.clone(), text.clone(), self.notes_draft.clone())
            });
            self.runtime.request(Request::SaveTestConfiguration {
                path, session: self.session_draft.clone(), vna_display, notes, readme,
            });
            return;
        }
        if let Some((_, editor, text)) = &self.condition_readme {
            if self.product == Product::Test && is_vna {
                self.runtime.request(Request::SaveTestWithReadme {
                    path, vna_display, notes, fallback_notes: self.notes_draft.clone(),
                    editor: editor.clone(), text: text.clone(),
                });
                return;
            }
        }
        self.runtime.request(Request::Save { path, vna_display, notes });
    }

    fn choose_acquisition_save(&mut self) {
        let source = self.snapshot.source_path.as_deref();
        let unsupported_archive = self.snapshot.dataset.as_ref().is_some_and(|dataset| dataset.values.is_empty())
            && !self.snapshot.datasets.iter().any(|entry| {
                Some(entry.id) == self.snapshot.active_dataset && entry.recorded_vna.is_some()
            });
        let filters = if unsupported_archive { &dialogs::SAVE_TEST_SESSION_FILTERS[..1] }
            else { dialogs::SAVE_TEST_SESSION_FILTERS };
        let directory = source.and_then(Path::parent)
            .filter(|path| !path.as_os_str().is_empty())
            .or(self.last_test_directory.as_deref());
        let name = crate::acquisition_save_name::suggested_vna_filename(source);
        if let Some(path) = dialogs::save_file_in("保存 VNA", &name, "vna", filters, directory) {
            let extension = path.extension().unwrap_or_default();
            if !extension.eq_ignore_ascii_case("vna") && (unsupported_archive || !extension.eq_ignore_ascii_case("json")) {
                self.status_toast = Some("请选择 VNA 或 JSON 会话格式。其他测量格式请通过文件菜单右键导出。".into());
                return;
            }
            self.save_measurement(path);
        }
    }

    fn choose_acquisition_file(&mut self) {
        if let Some(path) = dialogs::open_files_in(
            "打开旧版 VNA", dialogs::OPEN_TEST_SESSION_FILTERS, false, self.last_test_directory.as_deref(),
        ).into_iter().next() {
            self.runtime.request(Request::Load { path });
            self.page = NavPage::MainPlots;
        }
    }

    fn choose_acquisition_export(&mut self) {
        if let Some(path) = dialogs::save_file_in(
            "导出会话", "session.json", "json", dialogs::EXPORT_TEST_MEASUREMENT_FILTERS,
            self.last_test_export_directory.as_deref(),
        ) {
            self.last_test_export_directory = path.parent().map(Path::to_owned);
            self.runtime.request(Request::ExportTestMeasurement { path });
        }
    }

    fn write_report(&self, ctx: &egui::Context, renderer: &str) {
        let Some(path) = &self.report else { return };
        let view = &self.snapshot;
        let size = ctx.screen_rect().size();
        let mut document = serde_json::json!({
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
            "last_frame_end_sample": view.frame.as_ref().and_then(|frame|
                frame.metadata.get("sample_start_index")?.as_u64()?.checked_add(frame.volts.first()?.len() as u64)),
            "acquisition_quality": view.acquisition_quality,
            "acquisition_backend": view.backend,
            "acquisition_sample_rate": self.session_draft.acquisition.sample_rate,
            "acquisition_frame_size": self.session_draft.acquisition.frame_size,
            "acquisition_default_restored": view.restored_acquisition_default.is_some(),
            "trigger": view.trigger,
            "impact": view.impact,
            "first_hit": view.first_hit,
            "dataset_count": view.datasets.len(),
            "table_count": view.tables.len(),
            "workspace_curve_count": view.workspace.curves.len(),
            "active_dataset": view.active_dataset,
            "active_table": view.active_table,
            "active_sheet": view.imported.as_ref().map(|entry| &entry.table.name),
            "readme_number": view.readme.as_ref().and_then(|readme| readme.number.as_deref()),
            "readme_matched": view.readme.as_ref().is_some_and(|readme| readme.condition.is_some()),
            "modal_measurements": self.modal_state.rows.len(),
            "modal_shape_frequency_hz": self.modal_state.preview_shape.as_ref().map(|shape| shape.frequency_hz),
            "mimo_input_axes": view.mimo_model.as_ref().map(|model| &model.input_names),
            "mimo_output_axes": view.mimo_model.as_ref().map(|model| &model.output_names),
            "mimo_result_sources": view.mimo_result.as_ref().map(|result| &result.psd_sources),
            "foundation_curve_counts": view.foundation_report.as_ref().map(|report|
                [report.vibration.len(), report.stiffness.len(), report.coherence.len()]),
            "top_trace": self.upper.trace,
            "bottom_trace": self.lower.trace,
            "single_plot": self.single_plot,
            "link_x_axes": self.link_x_axes,
            "hold_plots": self.analysis_hold_plots,
            "visible_channels": view.channels.iter().enumerate()
                .filter_map(|(index, name)| self.channel_visible(index, name).then_some(name)).collect::<Vec<_>>(),
            "plots": ([&self.upper, &self.lower].map(|panel| panel.smoke_report(plot::channels_for_plot(view, panel)))),
        });
        document["native_version"] = vna_core::NATIVE_VERSION.into();
        document["built_in_update_manifest"] = vna_formats::updater::built_in_manifest_url().into();
        document["native_dpi"] = serde_json::json!(ctx.input(|input|
            input.viewport().native_pixels_per_point).map(|scale| scale * 96.0));
        document["egui_zoom_factor"] = serde_json::json!(ctx.zoom_factor());
        document["renderer"] = serde_json::json!(renderer);
        if self.product == Product::Test {
            document["acquisition_configuration"] = serde_json::json!({
                "acquisition": self.session_draft.acquisition,
                "channels": self.session_draft.ai_channels,
            });
        } else {
            document["selected_analysis_channels"] = serde_json::json!(self.analysis_selection.keys);
            document["plotted_analysis_channels"] = serde_json::json!(self.upper.analysis_channels);
            document["third_trace"] = serde_json::json!(self.third.trace);
            document["third_plot"] = self.third.smoke_report(plot::channels_for_plot(view, &self.third));
        }
        document["modal_shape_points"] = serde_json::json!(self.modal_state.preview_shape.as_ref().map(|shape| shape.points.len()));
        document["modal_views"] = self.modal_state.camera_report();
        document["modal_result_stale"] = serde_json::json!(self.modal_state.result_is_stale());
        document["modal_result_modes"] = serde_json::json!(view.modal_result.as_ref().map(|result| result.modes.len()));
        document["modal_mode_masses_kg"] = serde_json::json!(view.modal_result.as_ref().map(|result|
            result.modes.iter().map(|mode| mode.mass_kg).collect::<Vec<_>>()));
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
            self.load_user_paths(dropped);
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

    fn choose_analysis_import(&mut self, paths: Vec<PathBuf>) {
        if paths.iter().any(|path| path.extension().is_some_and(|extension|
            ["csv", "mat", "dat"].iter().any(|value| extension.eq_ignore_ascii_case(value))))
        {
            self.analysis_import_prompt = Some((paths, AnalysisKind::Auto));
        } else {
            self.load_user_paths(paths);
        }
    }

    fn render_analysis_import_prompt(&mut self, ctx: &egui::Context) {
        let Some((paths, kind)) = self.analysis_import_prompt.as_mut() else { return; };
        let mut open = true;
        let mut accepted = false;
        let mut cancelled = ctx.input(|input| input.key_pressed(egui::Key::Escape));
        theme::dialog_window(ctx, "导入数据类型").open(&mut open).show(ctx, |ui| {
            ui.label(if paths.len() == 1 {
                paths[0].file_name().unwrap_or(paths[0].as_os_str()).to_string_lossy().into_owned()
            } else {
                format!("已选 {} 个文件", paths.len())
            });
            ui.horizontal(|ui| {
                for (mode, label) in [(AnalysisKind::Auto, "自动识别"), (AnalysisKind::Time, "时域数据"),
                    (AnalysisKind::Psd, "PSD 数据"), (AnalysisKind::Transfer, "传递率数据")]
                {
                    ui.selectable_value(kind, mode, label);
                }
            });
            ui.horizontal(|ui| {
                accepted = ui.button("导入").clicked();
                cancelled |= ui.button("取消").clicked();
            });
        });
        if !open || cancelled {
            self.analysis_import_prompt = None;
        } else if accepted {
            let (paths, kind) = self.analysis_import_prompt.take().unwrap();
            if kind == AnalysisKind::Auto {
                self.load_user_paths(paths);
            } else {
                if let Some(path) = paths.last() {
                    self.analysis_plot_mode.remember_input(path);
                }
                self.begin_manual_analysis_import();
                self.runtime.request(Request::LoadAnalysisFiles { paths, kind });
            }
        }
    }

    fn load_user_paths(&mut self, mut paths: Vec<PathBuf>) {
        let Some(last_path) = paths.last() else { return; };
        if self.product == Product::Analysis {
            self.analysis_plot_mode.remember_input(last_path);
        }
        if paths.len() > 1 {
            self.begin_manual_analysis_import();
            self.runtime.request(Request::LoadMany { paths });
            return;
        }
        let Some(path) = paths.pop() else { return; };
        let project = path.extension().is_some_and(|value| value.eq_ignore_ascii_case("vnaproject"));
        let (request, destination) = open_path(self.product, path);
        if let Request::LoadModalSession { path, .. } = request {
            if self.modal_state.begin_session_import(path, &self.snapshot, &self.runtime) {
                self.page = destination;
            }
            return;
        }
        if destination == NavPage::Workspace {
            self.mimo_state.open_imported_model();
        }
        if destination == NavPage::MainPlots && !project {
            self.begin_manual_analysis_import();
        }
        self.runtime.request(request);
        if destination != NavPage::MainPlots { self.page = destination; }
    }

    fn begin_manual_analysis_import(&mut self) {
        if self.product != Product::Analysis || self.analysis_selection.keys.is_some() { return; }
        let rows = analysis_series::rows(&self.snapshot.datasets);
        let current = self.default_analysis_channels(&rows);
        self.analysis_selection.restore(Some(current.clone()));
        self.set_plotted_analysis_channels(Some(current));
    }

    fn render_nav_rail(&mut self, ctx: &egui::Context, p: Palette) {
        if self.product == Product::Test {
            return;
        }
        egui::SidePanel::left("nav_rail")
            .resizable(false)
            .exact_width(204.0)
            .frame(
                egui::Frame::none()
                    .fill(p.nav_bg),
            )
            .show(ctx, |ui| {
                egui::Frame::none().inner_margin(Margin::symmetric(8.0, 20.0)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(p.nav_hover)
                        .stroke(Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 40)))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(8.0, 6.0))
                        .show(ui, |ui| {
                            ui.label(egui::RichText::new("VI").color(p.nav_text).strong().size(14.0));
                        });
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.label(egui::RichText::new("VI ANALYSIS").color(p.nav_muted).size(9.0).strong());
                        ui.label(egui::RichText::new("振动诊断软件").color(p.nav_text).size(13.5).strong());
                        ui.label(
                            egui::RichText::new(format!("v{}", vna_core::NATIVE_VERSION))
                                .color(p.nav_muted)
                                .size(10.0),
                        );
                    });
                });
                ui.add_space(10.0);
                ui.painter().hline(
                    ui.max_rect().x_range(),
                    ui.cursor().top(),
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 24)),
                );
                ui.add_space(10.0);

                let items = [
                    (NavPage::MainPlots, "VNA数据分析", "VNA 数据分析"),
                    (NavPage::Workspace, "数据处理", "换算 / 曲线处理"),
                    (NavPage::Modal, "模态振型", "模态识别"),
                    (NavPage::DataTools, "上位机数据分析", "频响 / 日志"),
                    (NavPage::TraceTools, "减振器软件测试数据分析", "IDE / HAC 数据"),
                ];
                let nav_id = ui.make_persistent_id("analysis_nav_pages");
                let focus = |index: usize| nav_id.with(index);
                let current = items.iter().position(|(page, ..)| *page == self.page).unwrap_or(0);
                if ui.memory(|memory| memory.has_focus(focus(current))) {
                    let focused = focus(current);
                    ui.memory_mut(|memory| memory.set_focus_lock_filter(focused, egui::EventFilter {
                        vertical_arrows: true, ..Default::default()
                    }));
                    let next = ui.input_mut(|input| {
                        for (key, index) in [
                            (egui::Key::ArrowUp, current.saturating_sub(1)),
                            (egui::Key::ArrowDown, (current + 1).min(items.len() - 1)),
                            (egui::Key::Home, 0),
                            (egui::Key::End, items.len() - 1),
                        ] {
                            if input.consume_key(egui::Modifiers::NONE, key) { return index; }
                        }
                        current
                    });
                    self.page = items[next].0;
                    if next != current {
                        ui.memory_mut(|memory| memory.request_focus(focus(next)));
                    }
                }
                for (index, (target, title, tooltip)) in items.into_iter().enumerate() {
                    let selected = self.page == target;
                    let desired = Vec2::new(ui.available_width(), 44.0);
                    let id = focus(index);
                    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
                    let resp = ui.interact(rect, id, egui::Sense::click()).on_hover_text(tooltip);
                    let bg = if selected {
                        p.nav_selected_bg
                    } else if resp.hovered() {
                        p.nav_hover
                    } else {
                        Color32::TRANSPARENT
                    };
                    let fg = if selected { p.nav_selected_text } else { p.nav_text };

                    if bg != Color32::TRANSPARENT {
                        ui.painter().rect_filled(rect, Rounding::same(6.0), bg);
                    }
                    if selected {
                        let bar = egui::Rect::from_min_size(
                            egui::pos2(rect.left(), rect.top() + 4.0),
                            Vec2::new(3.5, rect.height() - 8.0),
                        );
                        ui.painter().rect_filled(bar, Rounding::same(2.0), p.warning);
                    }
                    ui.painter().text(
                        egui::pos2(rect.left() + 34.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        title,
                        if selected { theme::bold_font(ctx, 12.5) } else { egui::FontId::proportional(12.5) },
                        fg,
                    );
                    paint_nav_icon(ui.painter(), egui::pos2(rect.left() + 18.0, rect.center().y), target, fg);
                    if resp.clicked() {
                        self.page = target;
                        resp.request_focus();
                    }
                    ui.add_space(4.0);
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    ui.add_space(2.0);
                    let btn_w = (ui.available_width() - 6.0) * 0.5;
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let theme_label = if self.dark { "浅色主题" } else { "深色主题" };
                        let mut nav_btn = |label: &str| {
                            let (rect, resp) = ui.allocate_exact_size(Vec2::new(btn_w, 28.0), egui::Sense::click());
                            let fill = if resp.hovered() { p.nav_hover } else { Color32::from_rgba_unmultiplied(255, 255, 255, 10) };
                            ui.painter().rect_filled(rect, Rounding::same(5.0), fill);
                            ui.painter().rect_stroke(rect, Rounding::same(5.0), Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 22)));
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, label, egui::FontId::proportional(11.0), p.nav_text);
                            resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                        };
                        if nav_btn(theme_label).clicked() {
                            self.dark = !self.dark;
                            theme::apply_theme(ctx, self.dark);
                        }
                        if nav_btn("检查更新").clicked() {
                            self.update_ui.start_check();
                        }
                    });
                    ui.add_space(6.0);
                    ui.painter().hline(
                        ui.max_rect().x_range(),
                        ui.cursor().bottom(),
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 20)),
                    );
                });

                });
            });
    }

    fn render_top_bar(&mut self, ctx: &egui::Context, p: Palette) {
        if self.product == Product::Test {
            let busy = self.snapshot.running || self.snapshot.busy;
            egui::TopBottomPanel::top("test_menu_bar")
                .frame(
                    egui::Frame::none()
                        .fill(p.panel_bg)
                        .stroke(Stroke::new(1.0, p.border))
                        .inner_margin(Margin::symmetric(8.0, 3.0)),
                )
                .show(ctx, |ui| {
                    egui::menu::bar(ui, |ui| {
                        let file_menu = ui.menu_button("文件", |ui| {
                            if ui.add_enabled(!busy, egui::Button::new("打开 VNA")).clicked() {
                                ui.close_menu();
                                self.choose_acquisition_file();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("保存 VNA")).clicked() {
                                self.choose_acquisition_save();
                                ui.close_menu();
                            }
                            let defaults = ui.add_enabled(!busy, egui::Button::new("保存为默认"));
                            if defaults.clicked() {
                                acquisition_view::save_default(&self.runtime, acquisition_defaults::Settings {
                                    backend: BACKENDS[self.backend_index].0.into(),
                                    device: self.device_text.clone(),
                                    session: self.session_draft.clone(),
                                    display: self.acquisition_display(),
                                }, &mut self.status_toast);
                                ui.close_menu();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("设备连接...")).clicked() {
                                self.open_device_dialog(ctx);
                                ui.close_menu();
                            }
                            let detection = self.device_detection.get_or_insert_with(crate::device_choice::Detection::load);
                            if ui.checkbox(&mut detection.enabled, "自动识别采集设备").changed() {
                                detection.last_applied = self.snapshot.detected_hardware.clone();
                                detection.hardware_present = None;
                                detection.next_probe = Instant::now();
                                if let Err(error) = detection.save() {
                                    self.status_toast = Some(format!("自动识别设置无法保存：{error}"));
                                }
                                ui.close_menu();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("导入 DASP 通道参数...")).clicked() {
                                ui.close_menu();
                                self.acq_state.choose_dasp(&self.session_draft,
                                    self.last_test_directory.as_deref(), &mut self.status_toast);
                            }
                            let backend = BACKENDS[self.backend_index].0;
                            if ui.add_enabled(!busy && acquisition_setup::supports_dc_removal(backend), egui::Button::new("自动去直流...")).clicked() {
                                self.acquisition_setup = Some(SetupDialog::new(ctx, SetupKind::DcRemoval, &self.session_draft));
                                ui.close_menu();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("离线回放数据文件...")).clicked() {
                                ui.close_menu();
                                if let Some(path) = dialogs::open_files_in("离线回放", dialogs::REPLAY_FILTERS,
                                    false, self.last_test_directory.as_deref()).into_iter().next() {
                                    if let Some(idx) = BACKENDS.iter().position(|(id, _)| *id == "replay") {
                                        self.backend_index = idx;
                                    }
                                    self.replay_path = Some(path);
                                }
                            }
                            if ui.add_enabled(!busy, egui::Button::new("离线回放记录目录...")).clicked() {
                                ui.close_menu();
                                if let Some(dir) = dialogs::pick_folder_in("离线回放记录目录", self.last_test_directory.as_deref()) {
                                    if let Some(idx) = BACKENDS.iter().position(|(id, _)| *id == "replay") {
                                        self.backend_index = idx;
                                    }
                                    self.replay_path = Some(dir);
                                }
                            }
                            if ui.add_enabled(!busy, egui::Button::new("采集质量报告...")).clicked() {
                                match QualityDialog::open(self.snapshot.acquisition_quality.as_deref()) {
                                    Ok(dialog) => self.quality_dialog = Some(dialog),
                                    Err(message) => self.status_toast = Some(message),
                                }
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("检查更新").clicked() {
                                self.update_ui.start_check();
                                ui.close_menu();
                            }
                            self.third_party_notices_menu(ui);
                            if ui.button("退出").clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                ui.close_menu();
                            }
                        });
                        file_menu.response.context_menu(|ui| {
                            if ui.add_enabled(!busy && self.snapshot.measurement.is_some(), egui::Button::new("导出测量…")).clicked() {
                                self.choose_acquisition_export();
                                ui.close_menu();
                            }
                            ui.menu_button("扩展采集工具", |ui| {
                                if ui.add_enabled(!busy, egui::Button::new("恢复采集默认")).clicked() {
                                    match acquisition_defaults::directory() {
                                        Ok(directory) => self.runtime.request(Request::LoadAcquisitionDefault { directory, backend: None, quiet: false }),
                                        Err(error) => self.status_toast = Some(format!("无法打开默认配置目录：{error}")),
                                    }
                                    ui.close_menu();
                                }
                                if ui.add_enabled(!busy, egui::Button::new("扩展采集设置")).clicked() {
                                    self.page = NavPage::AcqSettings;
                                    ui.close_menu();
                                }
                                if ui.add_enabled(!busy, egui::Button::new("采集与选锤历史")).clicked() {
                                    self.page = NavPage::AcqQuality;
                                    ui.close_menu();
                                }
                            });
                        });
                        if ui.button("通道设置").clicked() {
                            self.acquisition_setup = Some(SetupDialog::new(ctx, SetupKind::Channels, &self.session_draft));
                        }
                        let excitation_available = matches!(BACKENDS[self.backend_index].0, "simulated" | "ni");
                        let setup = ui.add_enabled(excitation_available, egui::Button::new("设置"))
                            .on_disabled_hover_text("当前后端不支持 AO 输出");
                        if setup.clicked() {
                            self.acquisition_setup = Some(SetupDialog::new(ctx, SetupKind::Excitation, &self.session_draft));
                        }
                        let display_menu = ui.menu_button("显示", |ui| {
                            let visible = acquisition_view::plot_visibility(
                                &self.snapshot.channels, &self.hidden_acquisition_channels);
                            for (slot, label, panel) in [
                                (PlotSlot::Upper, "叠加上图", &mut self.upper),
                                (PlotSlot::Lower, "叠加下图", &mut self.lower),
                            ] {
                                if ui.button(label).clicked() {
                                    panel.capture_plot_overlay(&self.snapshot, slot, &visible, self.dark, &mut self.status_toast);
                                    ui.close_menu();
                                }
                            }
                            if ui.button("清除叠加").clicked() {
                                self.upper.overlays.clear();
                                self.lower.overlays.clear();
                                ui.close_menu();
                            }
                            ui.separator();
                            let mut marked = self.upper.cursor_mark_active();
                            if ui.checkbox(&mut marked, "标记").changed() {
                                self.upper.toggle_cursor_mark(&self.snapshot, &visible, self.dark, &mut self.status_toast);
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("打开当前图像").clicked() {
                                if let Some(viewport) = self.upper.open_acquisition_window(&self.lower, &self.snapshot, &visible, self.dark) {
                                    ui.ctx().request_repaint_of(viewport);
                                } else {
                                    self.status_toast = Some("当前没有可显示的曲线".into());
                                }
                                ui.close_menu();
                            }
                            let slot = self.active_plot_slot();
                            let panel = if slot == PlotSlot::Lower { &mut self.lower } else { &mut self.upper };
                            panel.render_acquisition_trace_menu(ui, &self.snapshot);
                            ui.separator();
                            if ui.checkbox(&mut self.rolling_preview, "滚动刷新")
                                .on_hover_text("滚动更新时域曲线；关闭后按完整帧刷新")
                                .changed()
                            {
                                self.runtime.request(Request::SetRollingPreview(self.rolling_preview));
                            }
                            let mut light = !self.dark;
                            if ui.checkbox(&mut light, "浅色主题").changed() {
                                self.dark = !light;
                                theme::apply_theme(ctx, self.dark);
                            }
                        });
                        display_menu.response.context_menu(|ui| {
                            ui.menu_button("图窗布局", |ui| {
                                if ui.selectable_label(self.single_plot, "单图").clicked() {
                                    self.single_plot = true;
                                    ui.close_menu();
                                }
                                if ui.selectable_label(!self.single_plot, "双图").clicked() {
                                    self.single_plot = false;
                                    ui.close_menu();
                                }
                                ui.checkbox(&mut self.show_inspector, "显示控制面板");
                                ui.checkbox(&mut self.link_x_axes, "联锁横轴");
                            });
                            ui.separator();
                            let tips = self.upper.data_tips_active() || self.lower.data_tips_active();
                            let mut tracking = self.upper.tracking;
                            if ui.add_enabled(!tips, egui::Checkbox::new(&mut tracking, "读数游标")).changed() {
                                self.upper.set_tracking(tracking);
                                self.lower.set_tracking(tracking);
                            }
                            let visible = acquisition_view::plot_visibility(
                                &self.snapshot.channels, &self.hidden_acquisition_channels);
                            let slot = self.active_plot_slot();
                            let panel = if slot == PlotSlot::Lower { &mut self.lower } else { &mut self.upper };
                            panel.render_display_settings(ui, &self.snapshot, slot, &visible, p, false, &mut self.status_toast);
                            if ui.checkbox(&mut self.upper.appearance.show_grid, "显示网格").changed() {
                                self.lower.appearance.show_grid = self.upper.appearance.show_grid;
                            }
                            if ui.checkbox(&mut self.upper.appearance.show_axis_labels, "显示坐标轴标题").changed() {
                                self.lower.appearance.show_axis_labels = self.upper.appearance.show_axis_labels;
                            }
                            if ui.button("重置双图视角").clicked() {
                                self.upper.change_view([None, None]);
                                self.lower.change_view([None, None]);
                                ui.close_menu();
                            }
                        });
                        if ui.button("模态").clicked() {
                            self.acquisition_setup = Some(SetupDialog::new(ctx, SetupKind::Modal, &self.session_draft));
                        }
                        if ui.add_enabled(!busy, egui::Button::new("分析"))
                            .on_disabled_hover_text("请先停止当前任务再打开分析")
                            .clicked()
                        {
                            self.runtime.request(Request::OpenInAnalysis {
                                display: self.current_display(),
                                notes: self.notes_draft.clone(),
                            });
                        }

                        if let Some(progress) = self.snapshot.average_progress {
                            let state = match progress.phase {
                                AveragePhase::Starting => "等待采集",
                                AveragePhase::WaitingForTrigger => "等待触发",
                                AveragePhase::Capturing => "采集中",
                                AveragePhase::Pending => "暂存",
                                AveragePhase::Rejected => "本帧剔除",
                                AveragePhase::Stopping => "停止中",
                                AveragePhase::Incomplete => "未完成",
                                AveragePhase::Complete => "完成",
                                AveragePhase::Stopped => "已停止",
                                AveragePhase::Failed => "采集失败",
                            };
                            let count = progress.count;
                            let target = progress.target;
                            let count_text = if target == 0 {
                                format!("{count} 次")
                            } else {
                                format!("{count} / {target}")
                            };
                            let text = format!("平均  {count_text}  （{state}）");
                            let fraction = count as f32 / count.max(target).max(1) as f32;
                            let width = ui.available_width().min(236.);
                            if width >= 90. {
                                ui.add_space(8.);
                                ui.add(egui::ProgressBar::new(fraction)
                                    .desired_width(width - 8.)
                                    .text(text.clone()))
                                    .on_hover_text(text);
                            }
                        }
                    });
                });
        } else {
            egui::TopBottomPanel::top("vi_menu_bar")
                .exact_height(23.)
                .frame(
                    egui::Frame::none()
                        .fill(p.panel_bg)
                        .stroke(Stroke::new(1.0, p.border))
                        .inner_margin(Margin::symmetric(8.0, 3.0)),
                )
                .show(ctx, |ui| {
                    egui::menu::bar(ui, |ui| {
                        ui.menu_button("帮助", |ui| {
                            ui.menu_button("工程和文件", |ui| self.render_analysis_file_menu(ui));
                            ui.menu_button("显示设置", |ui| self.render_analysis_display_menu(ui, p));
                            ui.separator();
                            if ui.button("检查更新").clicked() {
                                self.update_ui.start_check();
                                ui.close_menu();
                            }
                            if ui.button("关于 VIanalysis").clicked() {
                                self.status_toast = Some(format!("VIanalysis · Rust egui v{}", vna_core::NATIVE_VERSION));
                                ui.close_menu();
                            }
                            self.third_party_notices_menu(ui);
                        });
                        if self.snapshot.busy {
                            ui.spinner();
                            let batch = self.snapshot.derivation_report.as_ref().filter(|report| !report.finished);
                            if let Some(batch) = batch {
                                if self.page != NavPage::Workspace && batch.can_cancel()
                                    && theme::danger_button(ui, "取消任务", p).clicked()
                                {
                                    self.status_toast = None;
                                    self.runtime.request(Request::CancelDerivationBatch);
                                }
                            } else if theme::danger_button(ui, "取消任务", p).clicked() {
                                self.runtime.request(Request::Stop);
                            }
                        }
                    });
                });
        }
    }

    fn third_party_notices_menu(&mut self, ui: &mut egui::Ui) {
        if !THIRD_PARTY_NOTICES.is_empty() && ui.button("第三方声明").clicked() {
            self.show_third_party_notices = true;
            ui.close_menu();
        }
    }

    fn render_third_party_notices(&mut self, ctx: &egui::Context) {
        if !self.show_third_party_notices { return; }
        static LINES: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        let lines = LINES.get_or_init(|| THIRD_PARTY_NOTICES.lines().collect());
        theme::dialog_window(ctx, "第三方声明")
            .open(&mut self.show_third_party_notices)
            .collapsible(true)
            .default_size([650., 400.])
            .show(ctx, |ui| {
                let line_height = ui.text_style_height(&egui::TextStyle::Monospace);
                egui::ScrollArea::both().auto_shrink([false; 2])
                    .show_rows(ui, line_height, lines.len(), |ui, rows| {
                        for line in &lines[rows] {
                            ui.add(egui::Label::new(egui::RichText::new(*line).monospace()).wrap(false));
                        }
                    });
            });
    }

    fn render_analysis_file_menu(&mut self, ui: &mut egui::Ui) {
        if ui.add_enabled(!self.snapshot.busy, egui::Button::new("打开工程…")).clicked() {
            if let Some(path) = dialogs::open_file("打开分析工程", dialogs::PROJECT_FILTERS) {
                self.runtime.request(Request::Load { path });
            }
            ui.close_menu();
        }
        if ui.add_enabled(!self.snapshot.busy, egui::Button::new("保存工程…")).clicked() {
            if let Some(path) = dialogs::save_file("保存分析工程", "analysis.vnaproject", "vnaproject", dialogs::PROJECT_FILTERS) {
                self.runtime.request(Request::SaveProject {
                    path,
                    display: self.current_display(),
                    modal_draft: self.modal_state.for_project().map(Arc::new),
                });
            }
            ui.close_menu();
        }
        if self.page == NavPage::Workspace {
            workspace_view::render_workspace_file_menu(ui, &self.snapshot, &self.runtime);
        }
        if ui.add_enabled(!self.snapshot.busy && self.snapshot.dataset.is_some(), egui::Button::new("导出测量…")).clicked() {
            let filters = if self.snapshot.analysis.is_none() {
                &dialogs::SAVE_MEASUREMENT_FILTERS[..1]
            } else { dialogs::SAVE_MEASUREMENT_FILTERS };
            if let Some(path) = dialogs::save_file("导出测量数据", "measurement.vna", "vna", filters) {
                self.save_measurement(path);
            }
            ui.close_menu();
        }
        if self.legacy_display().is_some()
            && ui.add_enabled(!self.snapshot.busy, egui::Button::new("应用 VNA 图形设置")).clicked()
        {
            match self.restore_legacy_display() {
                Ok(()) => {
                    for (slot, log) in [(PlotSlot::Upper, &self.snapshot.log_upper),
                        (PlotSlot::Lower, &self.snapshot.log_lower)] {
                        if log.is_some() {
                            self.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
                        }
                    }
                    self.page = NavPage::MainPlots;
                    self.analysis_tab = AnalysisTab::MainPlots;
                }
                Err(error) => self.status_toast = Some(error.to_string()),
            }
            ui.close_menu();
        }
    }

    fn render_analysis_display_menu(&mut self, ui: &mut egui::Ui, p: Palette) {
        if self.page == NavPage::MainPlots {
            ui.checkbox(&mut self.show_inspector, "数据/处理栏");
            if self.analysis_tab == AnalysisTab::MainPlots {
                ui.checkbox(&mut self.single_plot, "单图显示");
                ui.checkbox(&mut self.link_x_axes, "联锁横轴");
                ui.separator();
                let slot = self.active_plot_slot();
                let panel = match slot {
                    PlotSlot::Upper => &mut self.upper,
                    PlotSlot::Lower => &mut self.lower,
                    PlotSlot::Third => &mut self.third,
                };
                panel.render_display_settings(ui, &self.snapshot, slot, &self.visible_channels,
                    p, true, &mut self.status_toast);
            }
            ui.separator();
        }
        let mut light = !self.dark;
        if ui.checkbox(&mut light, "浅色主题").changed() {
            self.dark = !light;
            theme::apply_theme(ui.ctx(), self.dark);
        }
    }

    fn render_test_toolbar(&mut self, ui: &mut egui::Ui, p: Palette) {
        let busy = self.snapshot.running || self.snapshot.busy;
        let can_start = !busy && self.can_start_with_device();
        egui::Frame::none()
            .fill(p.card_bg)
            .stroke(Stroke::new(1.0, p.border))
            .rounding(Rounding::same(7.0))
            .inner_margin(Margin::symmetric(8.0, 4.0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = egui::vec2(4.0, 4.0);
                    ui.spacing_mut().button_padding = egui::vec2(5.5, 2.0);
                    ui.spacing_mut().interact_size.y = 23.0;

                    // Left group: segmented inspector mode pills
                    let ctrl_active = self.show_inspector && self.test_left_mode == TestLeftMode::Controls && self.page == NavPage::MainPlots;
                    let cond_active = self.show_inspector && self.test_left_mode == TestLeftMode::Condition && self.page == NavPage::MainPlots;
                    egui::Frame::none()
                        .fill(p.panel_bg)
                        .stroke(Stroke::new(1.0, p.subtle_border))
                        .rounding(Rounding::same(5.0))
                        .inner_margin(Margin::same(2.0))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 2.0;
                            let seg_btn = |ui: &mut egui::Ui, label: &str, active: bool| {
                                let text = egui::RichText::new(label)
                                    .size(12.0)
                                    .color(if active { p.accent } else { p.muted_text });
                                let text = if active { text.strong() } else { text };
                                ui.add(
                                    egui::Button::new(text)
                                        .fill(if active { p.accent_soft } else { Color32::TRANSPARENT })
                                        .stroke(if active {
                                            Stroke::new(1.0, p.accent.gamma_multiply(0.55))
                                        } else {
                                            Stroke::NONE
                                        })
                                        .rounding(Rounding::same(4.0))
                                        .min_size(egui::vec2(38.0, 20.0)),
                                )
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                            };
                            if seg_btn(ui, "控件", ctrl_active).clicked() {
                                self.show_inspector = !ctrl_active;
                                self.test_left_mode = TestLeftMode::Controls;
                                self.page = NavPage::MainPlots;
                            }
                            if seg_btn(ui, "工况", cond_active).clicked() {
                                self.show_inspector = !cond_active;
                                self.test_left_mode = TestLeftMode::Condition;
                                self.page = NavPage::MainPlots;
                                if self.show_inspector {
                                    self.refresh_condition_readme();
                                }
                            }
                        });
                    if self.page != NavPage::MainPlots {
                        if theme::primary_button(ui, "← 返回主界面", p).clicked() {
                            self.page = NavPage::MainPlots;
                        }
                    }

                    // Right group: file actions + acquisition controls
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let action_btn = |ui: &mut egui::Ui, label: &str, enabled: bool| {
                            ui.add_enabled(
                                enabled,
                                egui::Button::new(egui::RichText::new(label).size(12.0))
                                    .rounding(Rounding::same(5.0))
                                    .min_size(egui::vec2(0.0, 23.0)),
                            )
                        };
                        if ui.add_enabled_ui(self.snapshot.acquisition_can_stop, |ui| theme::danger_button(ui, "停止", p)).inner.clicked() {
                            self.runtime.request(Request::Stop);
                            self.snapshot.acquisition_can_stop = false;
                        }
                        if action_btn(ui, "连续记录", can_start).clicked() {
                            if let Some(dir) = dialogs::pick_folder("选择连续记录保存目录") {
                                self.page = NavPage::MainPlots;
                                self.start_acquisition(Mode::Record, Some(dir));
                            }
                        }
                        if ui.add_enabled_ui(can_start, |ui| theme::primary_button(ui, "平均", p)).inner.clicked() {
                            self.page = NavPage::MainPlots;
                            self.start_acquisition(Mode::Average, None);
                        }
                        if ui.add_enabled_ui(can_start, |ui| theme::primary_button(ui, "瞬时", p)).inner.clicked() {
                            self.page = NavPage::MainPlots;
                            self.start_acquisition(Mode::Instant, None);
                        }
                        theme::toolbar_divider(ui, p);
                        if action_btn(ui, "保存", !busy).clicked() {
                            self.choose_acquisition_save();
                        }
                        if action_btn(ui, "打开", !busy).clicked() {
                            self.choose_acquisition_file();
                        }
                    });
                });
            });
    }

    fn render_acquisition_setup(&mut self, ctx: &egui::Context, p: Palette) {
        let Some(dialog) = &mut self.acquisition_setup else { return };
        let backend = BACKENDS[self.backend_index].0;
        let idle = !self.snapshot.running && !self.snapshot.busy;
        match dialog.render(ctx, &self.session_draft, backend, &self.channel_hardware, idle, p) {
            Some(SetupAction::Apply { session, close, clear_baselines }) => {
                self.apply_acquisition_session(session);
                if clear_baselines {
                    self.runtime.request(Request::ClearUsbDcBaselines);
                }
                if close { self.acquisition_setup = None; }
            }
            Some(SetupAction::Save) => {
                let json = ("JSON 会话 (*.json)", "*.json");
                let filters = if self.snapshot.measurement.is_some() || self.snapshot.dataset.is_some() {
                    [("VNA (*.vna)", "*.vna"), json].to_vec()
                } else {
                    vec![json]
                };
                let (name, extension) = if filters.len() > 1 { ("capture.vna", "vna") } else { ("session.json", "json") };
                if let Some(path) = dialogs::save_file("另存为", name, extension, &filters) {
                    if self.product == Product::Test || self.snapshot.frame.is_some() || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vna")) {
                        self.save_measurement(path);
                    } else {
                        self.runtime.request(Request::SaveConfiguration { path, session: self.session_draft.clone() });
                    }
                }
            }
            Some(SetupAction::Close) => self.acquisition_setup = None,
            None => {}
        }
    }

    fn apply_acquisition_session(&mut self, mut session: SessionConfig) {
        session.notes.clone_from(&self.notes_draft);
        self.session_draft = session.clone();
        self.runtime.request(Request::ConfigureSession { session });
    }

    fn remember_hardware(&mut self) {
        if let Some(detection) = &mut self.device_detection {
            if let Err(error) = detection.remember(BACKENDS[self.backend_index].0, &self.device_text) {
                self.status_toast = Some(format!("设备连接设置无法保存：{error}"));
            }
        }
    }

    fn refresh_hardware_detection(&mut self, ctx: &egui::Context) {
        let backend = BACKENDS[self.backend_index].0;
        if !matches!(backend, "ni" | "usb") || self.snapshot.running || self.snapshot.busy
            || self.snapshot.hardware_stop_uncertain || self.closing || self.close_prompt
            || self.device_dialog.is_some() || self.quality_dialog.is_some() || self.acquisition_setup.is_some()
            || self.acq_state.has_dasp_preview()
            || ctx.memory(|memory| memory.any_popup_open())
            || ctx.input(|input| input.pointer.any_down() || input.pointer.any_released()) {
            return;
        }
        let Some(detection) = &mut self.device_detection else { return };
        if detection.enabled {
            if let Some(devices) = self.snapshot.detected_hardware.as_ref().filter(|devices| {
                detection.last_applied.as_ref().map_or(true, |last| !Arc::ptr_eq(last, devices))
            }) {
                detection.last_applied = Some(devices.clone());
                let selected = detection.select(devices, backend, &self.device_text);
                detection.hardware_present = Some(selected.is_some());
                if let Some(device) = selected {
                    if let Some(index) = BACKENDS.iter().position(|(id, _)| *id == device.backend) {
                        let next = BACKENDS[index].0;
                        if next != backend || (next == "usb" && !self.device_text.is_empty()
                            && device.name != self.device_text) {
                            let profile = detection.profiles.usb_profile.clone();
                            match detection.switch_session((backend, &self.device_text), (next, &device.name), &self.session_draft, profile.as_deref()) {
                                Ok(session) => self.session_draft = session,
                                Err(error) => {
                                    detection.hardware_present = Some(self.snapshot.hardware_connection(backend, &self.device_text) == Some(true));
                                    self.status_toast = Some(format!("检测到 {}，切换设备配置失败：{error}", device.product_type));
                                    return;
                                }
                            }
                        }
                        if self.backend_index != index || self.device_text != device.name {
                            self.backend_index = index;
                            self.device_text.clone_from(&device.name);
                            self.acq_state.usb_ranges = Default::default();
                        }
                        if let Err(error) = detection.remember(&device.backend, &device.name) {
                            self.status_toast = Some(format!("设备连接设置无法保存：{error}"));
                        }
                    }
                }
            }
        }
        let now = Instant::now();
        if now >= detection.next_probe {
            detection.next_probe = now + Duration::from_secs(5);
            self.runtime.request(Request::DiscoverHardware);
        }
    }

    fn can_start_with_device(&self) -> bool {
        let backend = BACKENDS[self.backend_index].0;
        if backend == "netdaq" {
            return self.device_detection.as_ref().is_some_and(|detection| detection.profiles.tcp_profile.is_some());
        }
        !matches!(backend, "ni" | "usb") || !self.device_detection.as_ref().is_some_and(|detection| {
            detection.enabled && detection.hardware_present == Some(false)
        })
    }

    fn refresh_channel_hardware(&mut self) {
        let backend = BACKENDS[self.backend_index].0;
        let profiles = self.device_detection.as_ref().map(|detection| &detection.profiles);
        let profile = match backend {
            "usb" => profiles.and_then(|profiles| profiles.usb_profile.as_deref()),
            "netdaq" => profiles.and_then(|profiles| profiles.tcp_profile.as_deref()),
            _ => return,
        };
        if let Err(error) = self.channel_hardware.refresh(backend, profile) {
            self.status_toast = Some(format!("无法读取设备通道配置：{error}"));
        }
        self.channel_hardware.sync_readback_modes(&mut self.session_draft);
    }

    fn update_acquisition_title(&mut self, ctx: &egui::Context) {
        if self.product != Product::Test {
            return;
        }
        let backend = BACKENDS[self.backend_index].0;
        let selected = self.snapshot.devices.iter()
            .chain(self.snapshot.detected_hardware.as_deref().unwrap_or_default())
            .find(|device| device.backend == backend && device.name == self.device_text);
        let model = if backend == "ni" {
            selected.map(|device| device.product_type.as_str())
        } else {
            self.channel_hardware.model(backend)
        };
        let name = match backend {
            "simulated" => Some("SimulatedUSB4431".into()),
            "replay" if self.replay_path.is_some() => Some("Replay".into()),
            "usb" => selected.map(|device| format!("USBDAQ@0547:1003:{}", device.name).into()),
            "netdaq" if self.snapshot.hardware_connection(backend, &self.device_text) == Some(true) =>
                Some(format!("NetDAQ@{}", self.device_text).into()),
            _ => selected.map(|device| std::borrow::Cow::Borrowed(device.name.as_str())),
        };
        let source = self.snapshot.source_path.as_deref()
            .and_then(|path| path.file_name()).map(|filename| filename.to_string_lossy());
        let title = crate::window_title::acquisition(backend, model, name.as_deref(), source.as_deref());
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn open_device_dialog(&mut self, ctx: &egui::Context) {
        let detection = self.device_detection.get_or_insert_with(crate::device_choice::Detection::load);
        let index = if BACKENDS[self.backend_index].0 == "replay" { 0 } else { self.backend_index };
        self.device_dialog = Some(device_dialog::Draft::new(
            index, BACKENDS[index].0, &self.device_text, detection.usb_index(), detection.profiles.clone(),
        ));
        ctx.memory_mut(|memory| {
            if let Some(focused) = memory.focused() { memory.surrender_focus(focused); }
        });
    }

    fn apply_device_connection(&mut self, settings: device_dialog::Applied) -> vna_core::Result<()> {
        let previous = BACKENDS[self.backend_index].0;
        let next = BACKENDS[settings.index].0;
        let detection = self.device_detection.get_or_insert_with(crate::device_choice::Detection::load);
        let before_profile = detection.profiles.usb_profile.as_deref();
        let next_profile = settings.profiles.usb_profile.as_deref();
        let changed = next != previous || (next == "usb"
            && (settings.device != self.device_text || before_profile != next_profile));
        let session = if changed && matches!(next, "ni" | "usb") {
            Some(detection.switch_session((previous, &self.device_text), (next, &settings.device),
                &self.session_draft, next_profile)?)
        } else { None };
        detection.save_dialog(next, &settings.device, settings.profiles)?;
        detection.last_applied = self.snapshot.detected_hardware.clone();
        detection.hardware_present = None;
        detection.next_probe = Instant::now();
        self.backend_index = settings.index;
        self.device_text = settings.device;
        if let Some(session) = session { self.session_draft = session; }
        if changed { self.acq_state.usb_ranges = Default::default(); }
        self.channel_hardware = Default::default();
        self.refresh_channel_hardware();
        Ok(())
    }

    fn render_device_dialog(&mut self, ctx: &egui::Context) {
        let Some(draft) = &mut self.device_dialog else { return };
        match draft.show(ctx, BACKENDS, &self.snapshot, &self.runtime) {
            Some(device_dialog::Action::Discard) => self.device_dialog = None,
            Some(device_dialog::Action::Apply(settings)) => match self.apply_device_connection(settings) {
                Ok(()) => self.device_dialog = None,
                Err(error) => {
                    if let Some(draft) = &mut self.device_dialog { draft.show_error(error); }
                }
            },
            None => {}
        }
    }

    fn start_acquisition(&mut self, mode: Mode, record_parent: Option<PathBuf>) {
        if self.device_dialog.is_some() { return; }
        self.remember_hardware();
        let backend = BACKENDS[self.backend_index].0;
        let profiles = self.device_detection.as_ref().map(|detection| &detection.profiles);
        let source = match backend {
            "replay" => self.replay_path.as_deref(),
            "netdaq" => profiles.and_then(|profiles| profiles.tcp_profile.as_deref()),
            "usb" => profiles.and_then(|profiles| profiles.usb_profile.as_deref()),
            _ => None,
        };
        let mut session = self.session_draft.clone();
        session.notes.clone_from(&self.notes_draft);
        match acquisition_view::start_request(
            backend,
            &self.device_text,
            source,
            session,
            mode,
            record_parent,
        ) {
            Ok(request) => {
                for panel in [&mut self.upper, &mut self.lower] {
                    panel.show_vna_spectra = false;
                    panel.vna_reference = None;
                    panel.annotations.clear();
                    panel.clear_markers();
                    panel.restore_cursor(None);
                    panel.history = Default::default();
                    panel.legacy_window_correction = None;
                    panel.legacy_display_units = false;
                }
                self.status_toast = None;
                self.runtime.request(request);
            }
            Err(error) => self.status_toast = Some(error.to_string()),
        }
    }

    fn render_inspector(&mut self, ctx: &egui::Context, p: Palette) {
        let inspector_rect = ctx.available_rect();
        let inspector_width = inspector_rect.width();
        let mut readme_width = None;
        if self.product == Product::Analysis && self.show_readme_panel && self.page == NavPage::MainPlots {
            if let Some(readme) = self.analysis_readme().filter(AnalysisReadme::has_preview) {
                let summary = readme.summary();
                let mut text = readme.text();
                let max_width = (inspector_width / 3.).min(320.);
                let min_width = max_width.min(245.);
                let panel = egui::SidePanel::left("readme_side_panel")
                    .resizable(true)
                    .default_width(min_width)
                    .width_range(min_width..=max_width)
                    .frame(egui::Frame::none().fill(p.panel_bg))
                    .show(ctx, |ui| {
                        ui.set_clip_rect(ui.clip_rect().intersect(inspector_rect));
                        egui::Frame::none().stroke(Stroke::new(1., p.border))
                            .inner_margin(Margin::same(6.)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.spacing_mut().item_spacing.y = 5.;
                            ui.label(egui::RichText::new("readme / 工况").strong().color(p.accent));
                            egui::ScrollArea::vertical().id_source("readme_summary_scroll")
                                .max_height((ui.available_height() - 155.).max(32.)).show(ui, |ui| {
                                    ui.add(egui::Label::new(egui::RichText::new(summary).size(11.5).color(p.text))
                                        .wrap(true));
                                });
                            let row_height = ui.text_style_height(&egui::TextStyle::Body);
                            let body_height = (inspector_rect.bottom() - ui.cursor().top() - 7.).max(row_height);
                            let visible_rows = ((body_height - 8.) / row_height).floor().max(1.) as usize;
                            egui::ScrollArea::vertical().id_source("readme_drawer_scroll")
                                .max_height(body_height).auto_shrink([false, false]).show(ui, |ui| {
                                // An immutable buffer permits selection and copying without editing.
                                ui.add(egui::TextEdit::multiline(&mut text)
                                    .desired_width((ui.available_width() - 8.).max(24.))
                                    .hint_text("没有可显示的 readme 内容").desired_rows(visible_rows));
                            });
                        });
                    });
                readme_width = Some(panel.response.rect.width());
            } else {
                self.show_readme_panel = false;
            }
        }
        if !self.show_inspector || self.page != NavPage::MainPlots {
            return;
        }
        let screen_w = ctx.screen_rect().width();
        let (id, default_w, min_w, max_w) = match (self.product, readme_width) {
            (Product::Test, _) => ("test_controls_panel", 516., 504.,
                (screen_w - 300.).clamp(516., 620.)),
            (Product::Analysis, Some(readme_width)) => {
                let width = ((inspector_width - readme_width) / 2.).clamp(205., 309.);
                ("analysis_data_panel_with_readme", width, width.min(229.), width)
            }
            (Product::Analysis, None) => {
                let width = (ctx.available_rect().width() - 215.).clamp(229., 309.);
                ("analysis_data_panel", width, 229., width)
            }
        };
        egui::SidePanel::left(id)
            .resizable(true)
            .default_width(default_w)
            .width_range(min_w..=max_w)
            .frame(egui::Frame::none().fill(p.window_bg))
            .show(ctx, |ui| {
                let margin = if self.product == Product::Test {
                    Margin { left: 6.0, right: 4.0, top: 4.0, bottom: 4.0 }
                } else {
                    Margin { left: 6., right: 3., top: 6., bottom: 4. }
                };
                egui::Frame::none().inner_margin(margin).show(ui, |ui| {
                    if self.product == Product::Test {
                        self.render_test_toolbar(ui, p);
                        ui.add_space(4.0);
                        let avail_w = ui.available_width();
                        let avail_h = ui.available_height().max(1.0);
                        let strip_w = plot::ACQUISITION_AXIS_STRIP_WIDTH;
                        let gap = 6.0;
                        let inspector_w = (avail_w - strip_w - gap).max(340.0);
                        let strip_top = ui.cursor().top();
                        let configured = (self.snapshot.channels.is_empty()
                            && self.snapshot.dataset.is_none() && !self.snapshot.running).then(|| {
                                let mut snapshot = self.snapshot.clone();
                                snapshot.session.clone_from(&self.session_draft);
                                snapshot
                            });
                        let visible = acquisition_view::plot_visibility(
                            &self.snapshot.channels, &self.hidden_acquisition_channels);
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            ui.allocate_ui_with_layout(
                                egui::vec2(inspector_w, avail_h),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    const MIN_CONTROL_HEIGHT: f32 = 430.0;
                                    if avail_h < MIN_CONTROL_HEIGHT {
                                        egui::ScrollArea::vertical().show(ui, |ui| {
                                            ui.set_width(inspector_w);
                                            ui.set_height(MIN_CONTROL_HEIGHT);
                                            self.render_acquisition_inspector(ui, p);
                                        });
                                    } else {
                                        let (rect, _) = ui.allocate_exact_size(egui::vec2(inspector_w, avail_h), egui::Sense::hover());
                                        let mut content = ui.child_ui(rect, egui::Layout::top_down(egui::Align::Min));
                                        content.set_clip_rect(rect.intersect(ui.clip_rect()));
                                        self.render_acquisition_inspector(&mut content, p);
                                    }
                                },
                            );
                            ui.allocate_ui_with_layout(
                                egui::vec2(strip_w, avail_h),
                                egui::Layout::top_down(egui::Align::Min),
                                |ui| {
                                    let main_spacing = ui.spacing().item_spacing.y;
                                    ui.spacing_mut().item_spacing.y = 0.0;
                                    let snapshot = configured.as_ref().unwrap_or(&self.snapshot);
                                    if self.single_plot {
                                        if plot::render_acquisition_axis_strip(
                                            ui, &mut self.upper, snapshot, PlotSlot::Upper, &visible, p, strip_w, avail_h,
                                        ) {
                                            self.active_plot = PlotSlot::Upper;
                                        }
                                    } else {
                                        const HANDLE: f32 = 5.0;
                                        const MIN_PANE_HEIGHT: f32 = 150.0;
                                        let main_avail_h = (inspector_rect.height() - 6.0).max(1.0);
                                        let split_room = (main_avail_h - HANDLE - 2.0 * main_spacing).max(1.0);
                                        let split_upper = crate::acquisition_plot_split::upper_height(
                                            split_room, self.acquisition_plot_split * split_room, MIN_PANE_HEIGHT,
                                        );
                                        let desired_upper = inspector_rect.top() + 4.0 + split_upper - strip_top;
                                        let upper_h = desired_upper.clamp(100.0, (avail_h - HANDLE - 100.0).max(100.0));
                                        let lower_h = (avail_h - upper_h - HANDLE).max(64.0);
                                        if plot::render_acquisition_axis_strip(
                                            ui, &mut self.upper, snapshot, PlotSlot::Upper, &visible, p, strip_w, upper_h,
                                        ) {
                                            self.active_plot = PlotSlot::Upper;
                                        }
                                        let (_, sep_rect) = ui.allocate_space(egui::vec2(strip_w, HANDLE));
                                        ui.painter().hline(sep_rect.x_range(), sep_rect.center().y, Stroke::new(1.0, p.subtle_border));
                                        if plot::render_acquisition_axis_strip(
                                            ui, &mut self.lower, snapshot, PlotSlot::Lower, &visible, p, strip_w, lower_h,
                                        ) {
                                            self.active_plot = PlotSlot::Lower;
                                        }
                                    }
                                },
                            );
                        });
                    } else {
                        let height = ui.available_height();
                        if height >= 530. && ui.available_width() >= 280. {
                            self.render_analysis_inspector(ui, p, height);
                        } else {
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                self.render_analysis_inspector(ui, p, height);
                            });
                        }
                    }
                });
            });
    }

    fn render_analysis_inspector(&mut self, ui: &mut egui::Ui, p: Palette, height: f32) {
        let vna_dataset_count = self.snapshot.datasets.iter()
            .filter(|entry| !analysis_series::is_host_dataset(entry))
            .count();
        let vna_table_indices: Vec<usize> = self.snapshot.tables.iter().enumerate()
            .filter_map(|(index, entry)| (!analysis_series::is_host_table(entry)).then_some(index))
            .collect();
        let count = vna_dataset_count + vna_table_indices.len();
        let rows = analysis_series::rows(&self.snapshot.datasets);
        let fallback = self.default_analysis_channels(&rows);

        ui.spacing_mut().item_spacing = egui::vec2(6., 5.);
        let compact = height < 550.;
        let control_height = if compact { 26. } else { 30. };
        let group_frame = if compact {
            theme::group_box_frame(p).inner_margin(Margin::symmetric(8., 5.))
        } else {
            theme::group_box_frame(p)
        };
        let data_height = if self.analysis_data_open { 107. } else { 34. };
        let processing_height = if self.analysis_proc_open {
            (height - data_height - 10. - 192.).clamp(221., 288.)
        } else { 69. };
        let list_chrome = if compact { 123. } else { 102. };
        let list_height = (height - data_height - processing_height - 10. - list_chrome).max(84.);
        group_frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            if theme::section_disclosure(ui, self.analysis_data_open, "数据", p).clicked() {
                self.analysis_data_open = !self.analysis_data_open;
            }
            if self.analysis_data_open {
                ui.add_enabled_ui(!self.snapshot.busy, |ui| {
                    ui.spacing_mut().button_padding.x = 4.;
                    ui.spacing_mut().button_padding.y = 2.;
                    ui.columns(3, |cols| {
                        if cols[0].add_sized([cols[0].available_width(), control_height],
                            egui::Button::new(egui::RichText::new("加载文件").color(Color32::WHITE).strong()).fill(p.accent)).clicked()
                        {
                            let paths = dialogs::open_files("打开振动/频谱数据文件", dialogs::DATA_FILTERS, true);
                            self.choose_analysis_import(paths);
                        }
                        if cols[1].add_sized([cols[1].available_width(), control_height],
                            egui::Button::new("加载文件夹").wrap(true)).clicked() {
                            if let Some(dir) = dialogs::pick_folder("选择数据、连续记录或 DASP 目录") {
                                self.load_user_paths(vec![dir]);
                                self.page = NavPage::MainPlots;
                            }
                        }
                        let size = egui::vec2(cols[2].available_width(), control_height);
                        if theme::centered_button(&mut cols[2], size, count > 0,
                            egui::Button::new(egui::RichText::new("删除所选").color(Color32::WHITE).strong()).fill(p.danger)).clicked() {
                            let mut unique = HashSet::new();
                            let selected = self.analysis_selection.keys.as_deref().unwrap_or(&fallback);
                            let datasets: Vec<_> = selected.iter().map(|key| key.dataset).filter(|id| unique.insert(*id)).collect();
                            let tables = if datasets.is_empty() {
                                self.snapshot.active_table
                                    .filter(|id| vna_table_indices.iter().any(|&idx| self.snapshot.tables[idx].id == *id))
                                    .into_iter().collect()
                            } else {
                                Vec::new()
                            };
                            self.runtime.request(Request::DeleteAnalysisSources { datasets, tables });
                        }
                    });
                    ui.columns(3, |cols| {
                        cols[0].add_sized([cols[0].available_width(), control_height], egui::Label::new("FFT块长"));
                        cols[1].add_sized([cols[1].available_width(), control_height], egui::DragValue::new(&mut self.analysis_opts.block_size)
                            .speed(analysis_main_controls::FFT_STEP)
                            .clamp_range(analysis_main_controls::FFT_RANGE)
                            .update_while_editing(false));
                        let size = egui::vec2(cols[2].available_width(), control_height);
                        if theme::centered_button(&mut cols[2], size, count > 0 && !self.snapshot.busy,
                            egui::Button::new(egui::RichText::new("清空全部").color(Color32::WHITE).strong()).fill(p.danger))
                            .on_hover_text("关闭数据集和原始表格，释放随数据源导入的曲线").clicked()
                        {
                            self.runtime.request(Request::CloseDataSources);
                            self.analysis_selection.restore(None);
                            self.analysis_plot_mode.clear_target();
                            self.upper = PlotPanelState::new("upper_plot", "上图", TraceKind::Time);
                            self.lower = lower_analysis_plot();
                            self.third = third_analysis_plot();
                            self.foundation_state.close_plot_windows();
                            self.bind_analysis_plot_interaction();
                            self.sync_analysis_psd_source();
                            for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
                                panel.analysis_scale = self.analysis_scale;
                            }
                        }
                    });
                });
            }
        });
        group_frame.show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add_sized([62., 20.], egui::Label::new(egui::RichText::new("数据列表").size(12.).strong().color(p.text)));
            theme::white_list_frame(p).show(ui, |ui| {
                ui.spacing_mut().interact_size.y = 21.;
                ui.spacing_mut().item_spacing.y = 3.;
                egui::ScrollArea::vertical().id_source("analysis_series_scroll")
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                    .min_scrolled_height(74.0).max_height((list_height - 10.).max(74.)).auto_shrink([false, false]).show(ui, |ui| {
                    ui.add_enabled_ui(!self.snapshot.busy, |ui| {
                        self.render_analysis_channel_rows(ui, &rows, &fallback);
                        for (t_idx, &table_idx) in vna_table_indices.iter().enumerate() {
                            let entry = &self.snapshot.tables[table_idx];
                            let active = self.snapshot.active_table == Some(entry.id);
                            let cond_raw = entry.readme.as_ref()
                                .and_then(|readme| readme.condition.as_deref())
                                .filter(|value| !value.trim().is_empty())
                                .unwrap_or(entry.notes.trim());
                            let cond = cond_raw.split_whitespace().collect::<Vec<_>>().join(" ");
                            let cond = if cond.chars().count() > 40 {
                                format!("{}...", cond.chars().take(39).collect::<String>())
                            } else {
                                cond
                            };
                            let label = if cond.is_empty() {
                                entry.title()
                            } else {
                                format!("{}（{}）", entry.title(), cond)
                            };
                            let tooltip = if cond_raw.is_empty() {
                                entry.source.display().to_string()
                            } else {
                                format!("{}\n工况: {cond_raw}", entry.source.display())
                            };
                            let row_idx = rows.len() + t_idx;
                            let padding = ui.spacing().button_padding;
                            let width = ui.available_width().max(0.);
                            let mut text = egui::text::LayoutJob::simple(
                                label,
                                egui::TextStyle::Button.resolve(ui.style()),
                                ui.visuals().text_color(),
                                (width - 2. * padding.x).max(0.),
                            );
                            text.wrap.max_rows = 1;
                            text.wrap.break_anywhere = true;
                            let text = ui.fonts(|fonts| fonts.layout_job(text));
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(width, ui.spacing().interact_size.y),
                                egui::Sense::click(),
                            );
                            let visuals = ui.style().interact_selectable(&response, active);
                            if active || response.hovered() {
                                ui.painter().rect(rect, visuals.rounding, visuals.weak_bg_fill, visuals.bg_stroke);
                            } else if row_idx % 2 != 0 {
                                ui.painter().rect_filled(rect, 0.0, p.panel_bg.gamma_multiply(0.65));
                            }
                            if t_idx + 1 < vna_table_indices.len() {
                                ui.painter().hline(
                                    rect.x_range(),
                                    rect.bottom() + ui.spacing().item_spacing.y * 0.5,
                                    Stroke::new(0.75, p.subtle_border),
                                );
                            }
                            let position = rect.left_center() + egui::vec2(padding.x, -text.size().y / 2.);
                            ui.painter().galley(position, text, visuals.text_color());
                            if response.on_hover_text(tooltip).clicked() && !active {
                                self.runtime.request(Request::SelectTable { id: entry.id });
                            }
                        }
                    });
                });
            });

            let keys = self.analysis_selection.keys.as_deref().unwrap_or(&fallback);
            let channel = match keys { [key] => rows.iter().find(|row| &row.key == key), _ => None };
            self.channel_edit.render(ui, &self.snapshot, channel, &self.analysis_opts,
                &self.runtime, &mut self.status_toast);

            if self.snapshot.analysis.is_some()
                && self.snapshot.imported.as_ref().is_some_and(|imported| imported.dataset.is_some()
                    && imported.table.metadata.get("import_kind").is_some_and(|kind| kind == "hac_trace"))
            {
                let mut preset = None;
                ui.add_enabled_ui(!self.snapshot.busy, |ui| {
                    ui.menu_button("HAC 通道预设", |ui| {
                        for name in vna_formats::HAC_GROUPS {
                            let indices = vna_formats::hac_group_indices(&self.snapshot.channels, name);
                            if ui.add_enabled(!indices.is_empty(), egui::Button::new(name)).clicked() {
                                preset = Some(indices);
                                ui.close_menu();
                            }
                        }
                    });
                });
                if let Some(indices) = preset {
                    let keys = indices.into_iter().filter_map(|index| {
                        Some(AnalysisChannelKey { dataset: self.snapshot.active_dataset?, channel: self.snapshot.channels.get(index)?.clone() })
                    }).collect();
                    self.analysis_selection.restore(Some(keys));
                    for (slot, panel) in PlotSlot::ALL.into_iter().zip([&mut self.upper, &mut self.lower, &mut self.third]) {
                        panel.channel_selection = None;
                        self.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
                    }
                    self.plot_selected_analysis_channels();
                }
            }

            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                let narrow = ui.available_width() < 240.;
                ui.spacing_mut().button_padding.x = if narrow { 3. } else { 5. };
                ui.spacing_mut().interact_size.y = control_height;
                ui.spacing_mut().button_padding.y = 2.;
                let label = if self.show_readme_panel { "收起 readme" } else { "查看 readme" };
                let available = ui.available_width() - 3. * ui.spacing().item_spacing.x;
                let mut font = egui::TextStyle::Button.resolve(ui.style());
                if narrow { font.size = 11.5; }
                let readme_min = ui.fonts(|fonts| fonts.layout_no_wrap(label.to_owned(),
                    font.clone(), p.text).size().x)
                    + 2. * ui.spacing().button_padding.x + 1.;
                let button_width = (available * 0.22).min((available - readme_min) / 3.).floor().max(0.);
                let readme_button_width = available - 3. * button_width - 1.;
                let size = egui::vec2(button_width, control_height);
                let button = |text| egui::Button::new(egui::RichText::new(text).font(font.clone())).wrap(false);
                if theme::centered_button(ui, size, !self.snapshot.busy, button("全选")).clicked() {
                    self.analysis_selection.replace(rows.iter().map(|row| row.key.clone()).collect());
                    self.plot_selected_analysis_channels();
                    self.status_toast = Some(format!("已选择 {} 个通道", rows.len()));
                }
                if theme::centered_button(ui, size, !self.snapshot.busy, button("全不选")).clicked() {
                    self.analysis_selection.replace(Vec::new());
                    self.status_toast = Some("已取消选择所有通道".into());
                }
                if theme::centered_button(ui, size, count > 0 && !self.snapshot.busy, button("刷新")).clicked() {
                    self.runtime.request(Request::RefreshDataSources);
                }
                let preview = self.analysis_readme();
                let available = preview.as_ref().is_some_and(AnalysisReadme::has_preview);
                let summary = preview.map_or_else(|| "未加载数据".to_owned(), |readme| readme.summary());
                let size = egui::vec2(readme_button_width, control_height);
                if theme::centered_button(ui, size, available,
                    egui::Button::new(egui::RichText::new(label).font(font)).selected(self.show_readme_panel).wrap(false))
                    .on_hover_text(summary).clicked() {
                    self.show_readme_panel = !self.show_readme_panel;
                }
            });
        });
        group_frame.show(ui, |ui| self.render_analysis_processing(ui, p, processing_height));
    }

    fn render_analysis_processing(&mut self, ui: &mut egui::Ui, p: Palette, height: f32) {
        ui.set_width(ui.available_width());
        let proc_header = theme::section_disclosure(ui, self.analysis_proc_open, "主处理", p)
            .on_hover_text("单击展开或收起，右键打开更多参数与 IDE 标定");
        if proc_header.clicked() {
            self.analysis_proc_open = !self.analysis_proc_open;
        }
        proc_header.context_menu(|ui| {
            if ui.button("更多参数与 IDE 标定").clicked() {
                self.show_analysis_advanced = true;
                ui.close_menu();
            }
        });
        if self.analysis_proc_open {
            ui.scope(|ui| {
                let compact = height < 255.;
                let row_height = if compact { 20. } else { 26. };
                ui.spacing_mut().interact_size.y = row_height;
                ui.spacing_mut().button_padding.y = 2.;
                ui.spacing_mut().item_spacing.y = if compact { 1. } else { 5. };
                ui.spacing_mut().item_spacing.x = 5.;
                let (label_width, time_field_width) = TimeWindowEdit::columns(ui);
                let field_width = ui.available_width() - label_width - ui.spacing().item_spacing.x;
                let time_source = self.analysis_selection.keys.as_deref().and_then(|keys| {
                    self.snapshot.datasets.iter().find(|entry| Some(entry.id) == self.snapshot.active_dataset
                        && keys.iter().any(|key| key.dataset == entry.id))
                        .or_else(|| keys.first().and_then(|key| self.snapshot.datasets.iter()
                            .find(|entry| entry.id == key.dataset)))
                }).map(|entry| entry.dataset.as_ref()).or(self.snapshot.dataset.as_deref());
                let other_segments = time_source.and_then(|dataset| self.snapshot.datasets.iter()
                    .find(|entry| std::ptr::eq(entry.dataset.as_ref(), dataset)))
                    .map_or_else(Vec::new, |reference| {
                        Self::selected_binary_segments(&self.snapshot.datasets,
                            self.analysis_selection.keys.as_deref().unwrap_or_default(), reference)
                            .map(|entry| entry.dataset.as_ref()).collect()
                    });
                self.time_window_edit.render(ui, time_source, &mut self.analysis_opts,
                    &other_segments, self.snapshot.busy, &mut self.status_toast);
                ui.add_enabled_ui(!self.snapshot.busy, |ui| {
                    egui::Grid::new("analysis_main_proc_grid")
                        .min_col_width(label_width).spacing([5.0, if compact { 1. } else { 5. }]).show(ui, |ui| {
                        ui.label("PSD 来源");
                        let mut from_time = self.analysis_psd_from_time;
                        let psd_label = if from_time { "Periodogram from time" } else { "VNA raw aspec" };
                        egui::ComboBox::from_id_source("vi_psd_src")
                            .selected_text(psd_label)
                            .width(field_width - 2. * ui.spacing().button_padding.x)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut from_time, false, "VNA raw aspec");
                                ui.selectable_value(&mut from_time, true, "Periodogram from time");
                            });
                        if from_time != self.analysis_psd_from_time {
                            self.change_analysis_psd_source(from_time);
                        }
                        ui.end_row();

                        ui.label("物理量");
                        egui::ComboBox::from_id_source("vi_proc_qty")
                            .selected_text(match self.analysis_opts.quantity {
                                Quantity::Original => "Original",
                                Quantity::Acceleration => "Acceleration",
                                Quantity::Velocity => "Velocity",
                                Quantity::Displacement => "Displacement",
                                Quantity::Force => "Force",
                            })
                            .width(field_width - 2. * ui.spacing().button_padding.x)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Acceleration, "Acceleration");
                                ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Velocity, "Velocity");
                                ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Displacement, "Displacement");
                                ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Force, "Force");
                            });
                        ui.end_row();

                        ui.label("主图倍率");
                        let mut scale = self.analysis_scale;
                        if ui.add_sized([field_width, row_height], egui::DragValue::new(&mut scale).speed(0.1).fixed_decimals(6)
                            .clamp_range(vna_formats::project::ANALYSIS_SCALE_RANGE).update_while_editing(false))
                            .on_hover_text("作用于主界面的时域、谱和传递率").changed()
                        {
                            self.change_analysis_scale(scale);
                        }
                        ui.end_row();

                        ui.checkbox(&mut self.analysis_opts.filter.lowpass_enabled, "Low");
                        ui.add_sized([field_width, row_height], egui::DragValue::new(&mut self.analysis_opts.filter.lowpass_hz)
                            .update_while_editing(false).fixed_decimals(2).suffix(" Hz")
                            .clamp_range(analysis_main_controls::FILTER_FREQUENCY_RANGE));
                        ui.end_row();

                        ui.checkbox(&mut self.analysis_opts.filter.highpass_enabled, "High");
                        ui.add_sized([field_width, row_height], egui::DragValue::new(&mut self.analysis_opts.filter.highpass_hz)
                            .update_while_editing(false).fixed_decimals(2).suffix(" Hz")
                            .clamp_range(analysis_main_controls::FILTER_FREQUENCY_RANGE));
                        ui.end_row();

                        ui.checkbox(&mut self.analysis_opts.filter.detrend_enabled, "Detrend");
                        ui.horizontal(|ui| {
                            ui.add_sized([time_field_width, row_height], egui::Label::new("Order"));
                            ui.add_sized([field_width - time_field_width - ui.spacing().item_spacing.x, row_height],
                                egui::DragValue::new(&mut self.analysis_opts.filter.order)
                                .update_while_editing(false).clamp_range(1..=12));
                        });
                        ui.end_row();
                    });
                });
            });
        }
        self.render_analysis_commands(ui, p);
    }

    fn render_analysis_commands(&mut self, ui: &mut egui::Ui, p: Palette) {
        ui.scope(|ui| {
            let narrow = ui.available_width() < 240.;
            ui.spacing_mut().item_spacing.x = 5.;
            ui.spacing_mut().button_padding.x = if narrow { 2. } else { 4. };
            ui.spacing_mut().button_padding.y = 2.;
            ui.spacing_mut().interact_size.y = 30.;
            let label = |text| {
                let text = egui::RichText::new(text);
                if narrow { text.size(11.5) } else { text }
            };
            ui.columns(4, |cols| {
                let size = egui::vec2(cols[0].available_width(), 30.);
                let can_edit = !self.snapshot.busy;
                if theme::centered_button(&mut cols[0], size, can_edit, egui::Button::new(
                    label("绘图").color(Color32::WHITE).strong())
                    .fill(p.accent)).clicked()
                {
                    self.plot_current_analysis();
                }
                let hold_label = if self.analysis_hold_plots { "保持:开" } else { "保持:关" };
                if theme::centered_button(&mut cols[1], size, can_edit, egui::Button::new(label(hold_label))
                    .selected(self.analysis_hold_plots)).clicked()
                {
                    self.analysis_hold_plots = !self.analysis_hold_plots;
                    self.status_toast = Some(if self.analysis_hold_plots {
                        "保持已开启：下一次绘图会叠加到当前图像".into()
                    } else {
                        "保持已关闭：下一次绘图会先清空旧曲线".into()
                    });
                }
                if theme::centered_button(&mut cols[2], size, can_edit, egui::Button::new(label("清空图像"))).clicked() {
                    self.clear_analysis_plots();
                }
                if cols[3].add_sized(size, egui::Button::new(label("导出数据"))).clicked() {
                    self.export_active_analysis_plot();
                }
            });
        });
    }

    fn render_analysis_channel_rows(
        &mut self, ui: &mut egui::Ui, rows: &[analysis_series::Row], fallback: &[AnalysisChannelKey],
    ) {
        use crate::workspace_target_selection::TargetKey;
        if rows.is_empty() {
            return;
        }
        let ordered: Vec<_> = rows.iter().map(|row| row.key.clone()).collect();
        let focus = ui.make_persistent_id("analysis_channel_list");
        let focused = ui.is_enabled() && !self.show_analysis_advanced
            && ui.memory(|memory| memory.has_focus(focus));
        let mut scroll_to = None;
        if focused {
            ui.memory_mut(|memory| memory.set_focus_lock_filter(focus, egui::EventFilter {
                vertical_arrows: true, ..Default::default()
            }));
            let before = self.analysis_selection.current_index(&ordered);
            let stride = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
            let page = ((ui.clip_rect().height() / stride) as usize).saturating_sub(1).max(1);
            let mut replot = false;
            ui.input_mut(|input| input.events.retain(|event| {
                let egui::Event::Key { key, pressed: true, modifiers, .. } = event else { return true };
                if modifiers.alt { return true; }
                let action = match key {
                    egui::Key::ArrowUp => TargetKey::Up,
                    egui::Key::ArrowDown => TargetKey::Down,
                    egui::Key::Home => TargetKey::Home,
                    egui::Key::End => TargetKey::End,
                    egui::Key::PageUp => TargetKey::PageUp,
                    egui::Key::PageDown => TargetKey::PageDown,
                    egui::Key::Space => TargetKey::Space,
                    egui::Key::A if modifiers.command && !modifiers.shift => TargetKey::All,
                    _ => return true,
                };
                replot |= self.analysis_selection.navigate(&ordered, action, page, *modifiers, fallback);
                false
            }));
            if replot {
                self.plot_selected_analysis_channels();
            }
            scroll_to = self.analysis_selection.current_index(&ordered).filter(|index| Some(*index) != before);
        }
        let current = self.analysis_selection.current_index(&ordered);
        ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
        for (index, row) in rows.iter().enumerate() {
            let selected = self.analysis_selection.keys.as_deref().unwrap_or(fallback).contains(&row.key);
            let label = if row.condition.is_empty() { row.label.clone() }
                else { format!("{}（{}）", row.label, row.condition) };
            let padding = ui.spacing().button_padding;
            let width = ui.available_width().max(0.);
            let mut text = egui::text::LayoutJob::simple(label.clone(), egui::TextStyle::Button.resolve(ui.style()),
                ui.visuals().text_color(), (width - 2. * padding.x).max(0.));
            text.wrap.max_rows = 1;
            text.wrap.break_anywhere = true;
            let text = ui.fonts(|fonts| fonts.layout_job(text));
            let sense = egui::Sense { focusable: false, ..egui::Sense::click_and_drag() };
            let (rect, response) = ui.allocate_exact_size(egui::vec2(width, ui.spacing().interact_size.y), sense);
            let visuals = ui.style().interact_selectable(&response, selected);
            let p = Palette::of(self.dark);
            if selected || response.hovered() {
                ui.painter().rect(rect, visuals.rounding, visuals.weak_bg_fill, visuals.bg_stroke);
            } else if index % 2 != 0 {
                ui.painter().rect_filled(rect, 0.0, p.panel_bg.gamma_multiply(0.65));
            }
            if index + 1 < rows.len() {
                ui.painter().hline(
                    rect.x_range(),
                    rect.bottom() + ui.spacing().item_spacing.y * 0.5,
                    Stroke::new(0.75, p.subtle_border),
                );
            }
            let position = rect.left_center() + egui::vec2(padding.x, -text.size().y / 2.);
            ui.painter().galley(position, text, visuals.text_color());
            if focused && current == Some(index) {
                ui.painter().rect_stroke(rect.shrink(1.), 0., ui.visuals().selection.stroke);
            }
            if scroll_to == Some(index) && !ui.clip_rect().contains_rect(rect) {
                ui.scroll_to_rect(rect, Some(egui::Align::Center));
            }
            let response = response.on_hover_text(format!("{label}\n提示：拖动到右侧任意图窗可仅在该图窗绘制"));
            if response.is_pointer_button_down_on() || response.clicked() {
                ui.memory_mut(|memory| {
                    if !memory.has_focus(focus) { memory.request_focus(focus); }
                });
            }
            if response.drag_started_by(egui::PointerButton::Primary) {
                let current_selected = self.analysis_selection.keys.as_deref().unwrap_or(fallback);
                let drag_keys = if selected && !current_selected.is_empty() {
                    current_selected.to_vec()
                } else {
                    vec![row.key.clone()]
                };
                let drag_label = if drag_keys.len() == 1 {
                    row.label.clone()
                } else {
                    format!("{} 等 {} 个通道", row.label, drag_keys.len())
                };
                self.dragging_analysis_channels = Some((drag_keys, drag_label));
            }
            if response.clicked() && self.analysis_selection.click(&ordered, index, ui.input(|input| input.modifiers), fallback) {
                self.plot_selected_analysis_channels();
            }
        }
    }

    fn render_analysis_advanced(&mut self, ctx: &egui::Context, p: Palette) {
        if !self.show_analysis_advanced { return; }
        let mut open = self.show_analysis_advanced;
        theme::dialog_window(ctx, "更多参数与 IDE 标定").open(&mut open)
            .collapsible(true)
            .default_width(410.).vscroll(true).show(ctx, |ui| self.render_processing_controls(ui, p));
        self.show_analysis_advanced = open;
    }

    fn active_plot_slot(&self) -> PlotSlot {
        if self.single_plot { PlotSlot::Upper } else { self.active_plot }
    }

    fn export_active_analysis_plot(&mut self) {
        use plot::AnalysisPlotTarget::{Detached, Panel};
        if let Some(Detached(viewport)) = self.analysis_plot_mode.target() {
            if let Some((source, range)) = [&self.upper, &self.lower, &self.third].into_iter()
                .find_map(|panel| panel.detached_recording_source(viewport))
            {
                self.export_recording(&source, range);
                return;
            }
        }
        if let Some(slot) = self.full_recording_slot() {
            let panel = match slot { PlotSlot::Upper => &self.upper, PlotSlot::Lower => &self.lower, PlotSlot::Third => &self.third };
            if matches!(self.analysis_plot_mode.target(), Some(Panel(id)) if id == panel.id)
                || (self.analysis_plot_mode.target().is_none() && self.active_plot_slot() == slot)
            {
                if let Some(plot) = &self.recording_plot {
                    let (source, range) = plot.export_source(panel.selected_curve_key());
                    self.export_recording(source, range);
                    return;
                }
            }
        }
        if let Some(target) = self.analysis_plot_mode.target() {
            for (slot, panel) in PlotSlot::ALL.into_iter().zip([&mut self.upper, &mut self.lower, &mut self.third]) {
                match target {
                    Panel(id) if id == panel.id => {
                        panel.export_analysis_csv(&self.snapshot, slot, &self.visible_channels,
                            self.dark, &mut self.status_toast);
                        return;
                    }
                    Detached(viewport) if panel.export_detached_analysis(viewport, slot, self.dark, &mut self.status_toast) => return,
                    _ => {}
                }
            }
            if self.foundation_state.export_active_plot(target, self.dark, &mut self.status_toast) {
                return;
            }
            self.analysis_plot_mode.clear_target();
        }
        self.upper.export_analysis_csv(&self.snapshot, PlotSlot::Upper, &self.visible_channels,
            self.dark, &mut self.status_toast);
    }

    fn export_recording(&self, source: &std::path::Path, range: Option<std::ops::Range<u64>>) {
        let title = if range.is_some() { "导出所选原始记录区间（所有通道）" } else { "导出完整原始记录（所有通道）" };
        if let Some(target) = dialogs::save_file(title,
            "recording.csv", "csv", dialogs::CSV_FILTERS)
        {
            self.runtime.request(Request::ExportRecording { source: source.to_path_buf(), target, range });
        }
    }

    fn default_analysis_channels(&self, rows: &[analysis_series::Row]) -> Vec<AnalysisChannelKey> {
        rows.iter().filter(|row| {
            Some(row.key.dataset) == self.snapshot.active_dataset
                && self.snapshot.channels.iter().position(|name| name == &row.key.channel)
                    .map_or(self.visible_channels.iter().any(|visible| *visible),
                        |index| self.channel_visible(index, &row.key.channel))
        }).map(|row| row.key.clone()).collect()
    }

    fn analysis_readme(&self) -> Option<AnalysisReadme<'_>> {
        if let Some(table) = self.snapshot.tables.iter().find(|table| {
            !analysis_series::is_host_table(table) && Some(table.id) == self.snapshot.active_table
        }) {
            return Some(AnalysisReadme {
                name: table.source.file_name().and_then(|name| name.to_str()).unwrap_or(&self.snapshot.session.title),
                details: table.readme.as_deref(),
                notes: table.notes.as_str().into(),
            });
        }
        let vna_datasets = || self.snapshot.datasets.iter().filter(|entry| !analysis_series::is_host_dataset(entry));
        let entry = match self.analysis_selection.keys.as_deref() {
            Some(keys) => vna_datasets().find(|entry| {
                keys.iter().any(|key| key.dataset == entry.id)
            }).or_else(|| vna_datasets().last()),
            None => vna_datasets().find(|entry| Some(entry.id) == self.snapshot.active_dataset)
                .or_else(|| vna_datasets().last()),
        };
        let entry = entry?;
        Some(AnalysisReadme {
            name: entry.source.file_name().and_then(|name| name.to_str()).unwrap_or(&entry.dataset.title),
            details: entry.readme.as_deref(),
            notes: analysis_series::condition_note(entry),
        })
    }

    fn set_plotted_analysis_channels(&mut self, keys: Option<Vec<AnalysisChannelKey>>) {
        let keys = keys.map(Arc::<[AnalysisChannelKey]>::from);
        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
            panel.analysis_channels.clone_from(&keys);
        }
    }

    fn selected_binary_segments<'a>(entries: &'a [DatasetEntry], keys: &'a [AnalysisChannelKey],
        reference: &'a DatasetEntry) -> impl Iterator<Item = &'a DatasetEntry> + 'a
    {
        entries.iter().filter(move |entry| {
            reference.source.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("bin"))
                && entry.id != reference.id && entry.source.parent() == reference.source.parent()
                && entry.source.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("bin"))
                && entry.dataset.metadata.contains_key("recording_source")
                && keys.iter().any(|key| key.dataset == entry.id)
        })
    }

    fn analysis_keys_in_time_window(&self, keys: &[AnalysisChannelKey]) -> Vec<AnalysisChannelKey> {
        let Some(seconds) = self.analysis_opts.time_window_seconds.filter(|_| !self.analysis_opts.uses_full_recording())
        else { return keys.to_vec(); };
        keys.iter().filter(|key| self.snapshot.datasets.iter().find(|entry| entry.id == key.dataset)
            .map_or(true, |entry| {
                Self::selected_binary_segments(&self.snapshot.datasets, keys, entry).next().is_none()
                    || vna_formats::recording::sample_range_from_seconds(&entry.dataset, seconds)
                        .map_or(true, |range| range.end - range.start >= 2)
            })).cloned().collect()
    }

    fn configure_recording_plot(&mut self, schedule_spectra: bool) {
        let entries = self.snapshot.datasets.iter().filter(|entry| {
            self.analysis_selection.keys.as_ref().map_or(
                Some(entry.id) == self.snapshot.active_dataset, |keys| keys.iter().any(|key| key.dataset == entry.id),
            )
        }).collect::<Vec<_>>();
        if schedule_spectra && self.analysis_redraw.is_none()
            && entries.iter().any(|entry| entry.needs_recording_spectra(&self.analysis_opts))
        {
            self.analysis_redraw = Some(AnalysisRedraw::AfterEdit(Instant::now()));
        }
        let compatible = match entries.as_slice() {
            [] | [_] => true,
            [first, ..] => entries.iter().all(|entry| {
                entry.source.parent() == first.source.parent()
                    && entry.source.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("bin"))
                    && entry.dataset.metadata.contains_key("recording_source")
            }),
        };
        if self.analysis_hold_plots || !compatible ||
            !entries.iter().any(|entry| entry.requires_recording_spectra(&self.analysis_opts))
        {
            self.recording_plot = None;
            return;
        }
        let sources = entries.into_iter().filter_map(|entry| {
            let channels: Vec<_> = entry.dataset.channel_names.iter().enumerate().filter(|(index, name)| {
                self.analysis_selection.keys.as_ref().map_or_else(
                    || self.channel_visible(*index, name),
                    |keys| keys.iter().any(|key| key.dataset == entry.id && key.channel == **name),
                )
            }).map(|(_, name)| name.clone()).collect();
            if channels.is_empty() { return None; }
            let range = match self.analysis_opts.time_window_seconds.filter(|_| !self.analysis_opts.uses_full_recording()) {
                Some(seconds) => {
                    let range = vna_formats::recording::sample_range_from_seconds(&entry.dataset, seconds).ok()?;
                    if range.end - range.start < 2 { return None; }
                    Some(range)
                }
                None => None,
            };
            Some(crate::recording_plot::Source { path: entry.source.clone(), dataset: entry.id, channels, range,
                samples: entry.dataset.metadata.get("total_samples").and_then(serde_json::Value::as_u64) })
        }).collect::<Vec<_>>();
        if sources.is_empty() {
            self.recording_plot = None;
        } else if !self.recording_plot.as_ref().is_some_and(|plot| plot.matches(&sources)) {
            self.recording_plot = Some(crate::recording_plot::RecordingPlot::new(sources));
        }
    }

    fn full_recording_slot(&self) -> Option<PlotSlot> {
        self.recording_plot.as_ref()?;
        PlotSlot::ALL.into_iter().zip([&self.upper, &self.lower, &self.third])
            .take(if self.single_plot { 1 } else { 3 })
            .find_map(|(slot, panel)| {
                (panel.trace == TraceKind::Time && !panel.channel_plane()
                    && self.snapshot.plot_log(slot).is_none()).then_some(slot)
            })
    }

    fn plot_current_analysis(&mut self) {
        if !self.time_window_edit.is_valid() {
            self.status_toast = Some("请先修正起止时间，再绘图".into());
            return;
        }
        self.configure_recording_plot(false);
        match self.analysis_selection.keys.as_deref() {
            Some([]) => self.status_toast = Some("No channels selected".into()),
            Some(_) => self.analysis_redraw = Some(AnalysisRedraw::Immediate),
            None if self.snapshot.analysis.is_some() => {
                self.analysis_redraw = Some(AnalysisRedraw::Immediate);
            }
            None if self.snapshot.dataset.is_some() || self.snapshot.active_table.is_some()
                || PlotSlot::ALL.iter().any(|&slot| {
                    self.snapshot.plot_log(slot).is_some() || !self.snapshot.plot_curves(slot).is_empty()
                }) =>
            {
                self.prepare_replot([true; 3], PlotSlot::ALL.map(|slot| self.snapshot.plot_log(slot).is_some()));
                for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
                    panel.cleared = false;
                }
                self.foundation_state.request_redraw();
            }
            None => self.status_toast = Some("No channels selected".into()),
        }
    }

    fn clear_analysis_plots(&mut self) {
        self.analysis_redraw = None;
        self.recording_plot = None;
        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
            panel.clear_curves();
        }
        self.foundation_state.clear_plots();
        self.status_toast = Some("已清空分析图像".into());
    }

    fn plot_selected_analysis_channels(&mut self) {
        let Some(keys) = self.analysis_selection.keys.as_deref().filter(|keys| !keys.is_empty()) else { return; };
        let keys = self.analysis_keys_in_time_window(keys);
        if keys.is_empty() {
            self.status_toast = Some("所选时间内没有可绘制的分段".into());
            return;
        }
        self.configure_recording_plot(true);
        self.main_analysis_status = Some(format!("Plotted {} selected channel(s)", keys.len()));
        self.status_toast = None;
        let pairing = keys.len() == 2;
        if self.snapshot.active_table.is_some() {
            self.runtime.request(Request::SelectDataset { id: keys[0].dataset });
        }
        self.prepare_replot([true; 3], PlotSlot::ALL.map(|slot| self.snapshot.plot_log(slot).is_some()));
        self.foundation_state.request_redraw();
        self.set_plotted_analysis_channels(Some(keys));
        for (slot, panel) in PlotSlot::ALL.into_iter().zip([&mut self.upper, &mut self.lower, &mut self.third]) {
            let active = self.snapshot.datasets.iter().find(|entry| Some(entry.id) == self.snapshot.active_dataset);
            if self.snapshot.plot_log(slot).is_some() || self.snapshot.plot_curves(slot).iter().any(|id| {
                !active.is_some_and(|entry| entry.vna_curves.contains(id))
            }) {
                self.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
            }
            panel.cleared = false;
            panel.reset_curve_view();
        }
        if pairing && self.analysis_redraw.is_none() {
            self.analysis_redraw = Some(AnalysisRedraw::AfterEdit(Instant::now()));
        }
    }

    fn mimo_dataset_psd_settings(&self) -> vna_ui::runtime::MimoDatasetPsd {
        vna_ui::runtime::MimoDatasetPsd {
            scale: self.analysis_scale,
            from_time: self.analysis_psd_from_time,
            block_size: self.workspace_analysis_opts.block_size,
            filter: self.workspace_analysis_opts.filter.clone(),
            time_window_seconds: self.workspace_analysis_opts.time_window_seconds,
        }
    }

    fn sync_analysis_psd_source(&mut self) {
        if self.product == Product::Analysis {
            for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
                panel.analysis_psd_from_time = Some(self.analysis_psd_from_time);
            }
        }
    }

    fn bind_analysis_plot_interaction(&mut self) {
        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
            panel.share_analysis_interaction(&self.analysis_plot_mode);
        }
        self.foundation_state.share_analysis_interaction(&self.analysis_plot_mode);
        self.workspace_state.share_analysis_interaction(&self.processing_plot_mode);
    }

    fn change_analysis_psd_source(&mut self, from_time: bool) {
        for (slot, panel) in PlotSlot::ALL.into_iter().zip([&mut self.upper, &mut self.lower, &mut self.third]) {
            if matches!(panel.trace, TraceKind::Psd | TraceKind::Cumulative) && !panel.legacy_display_units
                && self.snapshot.plot_log(slot).is_none()
            {
                if let Err(error) = panel.before_replot(self.analysis_hold_plots, false) {
                    self.status_toast = Some(error.to_string());
                }
                panel.reset_curve_view();
                panel.cleared = false;
            }
        }
        self.analysis_psd_from_time = from_time;
        self.sync_analysis_psd_source();
    }

    fn change_analysis_scale(&mut self, scale: f64) {
        if scale == self.analysis_scale || !vna_formats::project::ANALYSIS_SCALE_RANGE.contains(&scale) {
            return;
        }
        let source = self.snapshot.datasets.iter().find(|entry| Some(entry.id) == self.snapshot.active_dataset);
        for (slot, panel) in PlotSlot::ALL.into_iter().zip([&mut self.upper, &mut self.lower, &mut self.third]) {
            let assigned = self.snapshot.plot_curves(slot);
            let archive = source.is_some_and(|entry| {
                (panel.show_vna_spectra && !entry.vna_curves.is_empty())
                    || assigned.iter().any(|id| entry.vna_curves.contains(id))
            });
            if panel.trace.analysis_gain(scale) != panel.trace.analysis_gain(self.analysis_scale)
                && self.snapshot.plot_log(slot).is_none() && (assigned.is_empty() || archive)
            {
                if let Err(error) = panel.before_replot(self.analysis_hold_plots, false) {
                    self.status_toast = Some(error.to_string());
                }
                panel.reset_curve_view();
                panel.cleared = false;
            }
            panel.analysis_scale = scale;
        }
        self.analysis_scale = scale;
    }

    fn submit_analysis_redraw(&mut self, now: Instant, dragging: bool) {
        let Some(redraw) = self.analysis_redraw else { return; };
        if self.closing || self.snapshot.busy || self.snapshot.running { return; }
        if matches!(redraw, AnalysisRedraw::AfterEdit(due) if now < due || dragging) { return; }
        self.analysis_redraw = None;
        self.configure_recording_plot(false);
        let draft = self.analysis_opts.clone();
        if let Some(selected) = &self.analysis_selection.keys {
            let keys = self.analysis_keys_in_time_window(selected);
            let Some(reference) = self.snapshot.dataset.as_deref().filter(|dataset| !dataset.values.is_empty())
                .or_else(|| self.snapshot.datasets.iter().find(|entry| {
                    !entry.dataset.values.is_empty() && keys.iter().any(|key| key.dataset == entry.id)
                }).map(|entry| entry.dataset.as_ref()))
            else {
                if matches!(redraw, AnalysisRedraw::Immediate) {
                    self.plot_selected_analysis_channels();
                }
                return;
            };
            let jobs = self.snapshot.datasets.iter().filter(|entry| {
                !entry.dataset.values.is_empty() && keys.iter().any(|key| key.dataset == entry.id)
            }).filter_map(|entry| {
                let options = analysis_view::options_for_selected_source(
                    &draft, reference, entry, Some(entry.id) == self.snapshot.active_dataset,
                );
                (options != entry.options || entry.needs_recording_spectra(&options)).then_some((entry.id, options))
            }).collect::<Vec<_>>();
            let binary_selection = self.snapshot.datasets.iter().any(|entry| {
                selected.iter().any(|key| key.dataset == entry.id)
                    && Self::selected_binary_segments(&self.snapshot.datasets, selected, entry).next().is_some()
            });
            if !self.analysis_hold_plots && binary_selection
                && self.upper.analysis_channels.as_deref() != Some(keys.as_slice())
            {
                self.set_plotted_analysis_channels(Some(keys));
            }
            if jobs.is_empty() {
                if matches!(redraw, AnalysisRedraw::Immediate) {
                    self.plot_selected_analysis_channels();
                }
            } else {
                self.foundation_state.request_redraw();
                self.runtime.request(Request::AnalyzeSelection { jobs });
                self.status_toast = Some("已提交所选数据后台重算…".into());
            }
            return;
        }
        let Some(current) = &self.snapshot.analysis else { return; };
        let needs_recording_spectra = self.snapshot.datasets.iter().any(|entry| {
            Some(entry.id) == self.snapshot.active_dataset && entry.needs_recording_spectra(&draft)
        });
        if matches!(redraw, AnalysisRedraw::AfterEdit(_)) && current.options == draft && !needs_recording_spectra {
            return;
        }
        self.foundation_state.request_redraw();
        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
            panel.cleared = false;
        }
        let options = draft;
        if let Some(id) = self.snapshot.active_dataset.filter(|_| {
            self.snapshot.dataset.as_ref().is_some_and(|data| data.metadata.contains_key("recording_source"))
        }) {
            self.runtime.request(Request::AnalyzeSelection { jobs: vec![(id, options)] });
        } else {
            self.runtime.request(Request::Analyze { options });
        }
        self.status_toast = Some("已提交后台重新计算并绘图…".into());
    }

    fn request_selected_transfer(&self) -> bool {
        if self.product != Product::Analysis || self.page != NavPage::MainPlots
            || self.analysis_tab != AnalysisTab::MainPlots || self.closing || self.snapshot.busy || self.analysis_redraw.is_some()
        {
            return false;
        }
        let panels = [&self.upper, &self.lower, &self.third];
        let visible = if self.single_plot { &panels[..1] } else { &panels[..] };
        for panel in visible {
            if panel.cleared || panel.trace != TraceKind::Frf || panel.source_delete_pending_replot() {
                continue;
            }
            let Some(keys) = panel.analysis_channels.as_deref() else { continue; };
            let Some(input) = self.snapshot.selected_transfer_input(keys) else { continue; };
            if self.snapshot.selected_transfer(&input).is_none() {
                self.runtime.request(Request::CalculateSelectedTransfer { input });
                return true;
            }
        }
        false
    }

    fn plot_channels_in_single_slot(&mut self, slot: PlotSlot, keys: Vec<AnalysisChannelKey>, label: &str) {
        if keys.is_empty() {
            return;
        }
        let slot_index = match slot {
            PlotSlot::Upper => 0,
            PlotSlot::Lower => 1,
            PlotSlot::Third => 2,
        };
        let slot_name = match slot {
            PlotSlot::Upper => "图窗 1",
            PlotSlot::Lower => "图窗 2",
            PlotSlot::Third => "图窗 3",
        };
        self.analysis_plot_open[slot_index] = true;
        self.active_plot = slot;
        let active = self.snapshot.datasets.iter().find(|entry| Some(entry.id) == self.snapshot.active_dataset);
        if self.snapshot.plot_log(slot).is_some() || self.snapshot.plot_curves(slot).iter().any(|id| {
            !active.is_some_and(|entry| entry.vna_curves.contains(id))
        }) {
            self.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
        }
        let panel = match slot {
            PlotSlot::Upper => &mut self.upper,
            PlotSlot::Lower => &mut self.lower,
            PlotSlot::Third => &mut self.third,
        };
        if let Err(error) = panel.before_replot(self.analysis_hold_plots, self.snapshot.plot_log(slot).is_some()) {
            self.status_toast = Some(error.to_string());
        }
        panel.analysis_channels = Some(Arc::from(keys));
        panel.cleared = false;
        panel.reset_curve_view();
        panel.reset_view_once = true;
        self.status_toast = Some(format!("已将「{label}」仅绘制到{slot_name}"));
    }

    fn render_main_plots(&mut self, ui: &mut egui::Ui, p: Palette) {
        let configured = (self.product == Product::Test && self.snapshot.channels.is_empty()
            && self.snapshot.dataset.is_none() && !self.snapshot.running).then(|| {
                let mut snapshot = self.snapshot.clone();
                snapshot.session.clone_from(&self.session_draft);
                snapshot
            });
        let snapshot = configured.as_ref().unwrap_or(&self.snapshot);
        let acquisition_visibility: Vec<_>;
        let visible = if self.product == Product::Test {
            acquisition_visibility = acquisition_view::plot_visibility(
                &self.snapshot.channels, &self.hidden_acquisition_channels);
            &acquisition_visibility
        } else {
            &self.visible_channels
        };
        let restore_cleared_analysis = self.product == Product::Analysis
            && [&self.upper, &self.lower, &self.third].iter().all(|panel| panel.cleared);
        let previous_traces = [&self.upper, &self.lower, &self.third].map(|panel| panel.trace);
        let usb_range = if self.product == Product::Test && self.snapshot.backend == "usb"
            && self.snapshot.dataset.is_none() {
            self.acq_state.usb_ranges.axis_range(&self.session_draft, &self.snapshot.session)
        } else {
            None
        };
        for panel in [&mut self.upper, &mut self.lower] {
            panel.sync_usb_display_range(usb_range, &self.snapshot.channels, visible);
        }
        let count = if self.single_plot { 1 } else if self.product == Product::Analysis { 3 } else { 2 };
        let recording_slot = self.full_recording_slot();
        let mut panels = [&mut self.upper, &mut self.lower, &mut self.third];
        let empty_stack = self.product == Product::Analysis && recording_slot.is_none() && panels.iter_mut().take(count)
            .zip(PlotSlot::ALL).all(|(panel, slot)| panel.can_use_empty_axes(snapshot, slot, visible, p.dark));
        let mut links = [None; 3];
        if self.link_x_axes {
            for first in 0..count {
                for second in (first + 1)..count {
                    if panels[first].can_link_x_with(panels[second])
                        && [first, second].into_iter().all(|index| self.snapshot.plot_log(PlotSlot::ALL[index]).is_none())
                    {
                        let group = links[first].or(links[second])
                            .unwrap_or_else(|| egui::Id::new(("plot_x_link", first, second)));
                        links[first] = Some(group);
                        links[second] = Some(group);
                    }
                }
            }
        }
        let available = ui.available_height();
        let spacing = ui.spacing().item_spacing.y;
        const HANDLE: f32 = 5.;
        const MIN_PANE_HEIGHT: f32 = 150.;
        const COLLAPSED_PLOT_HEIGHT: f32 = 28.;
        let drag_active = self.product == Product::Analysis && self.dragging_analysis_channels.is_some();
        let drag_pointer = drag_active.then(|| {
            ui.input(|i| i.pointer.hover_pos().or_else(|| i.pointer.interact_pos()))
        }).flatten();
        let drag_released = drag_active && ui.input(|i| !i.pointer.primary_down());
        let mut drop_slot: Option<PlotSlot> = None;
        let split = self.product == Product::Test && count == 2;
        let collapsible_analysis = self.product == Product::Analysis && count == 3;
        if collapsible_analysis && !self.analysis_plot_open.iter().any(|&open| open) {
            self.analysis_plot_open[0] = true;
        }
        let open_count = if collapsible_analysis {
            self.analysis_plot_open.iter().filter(|&&open| open).count().max(1)
        } else {
            count
        };
        let collapsed_count = if collapsible_analysis { count - open_count } else { 0 };
        let split_room = (available - HANDLE - 2. * spacing).max(1.);
        let upper_height = crate::acquisition_plot_split::upper_height;
        let split_upper = upper_height(split_room, self.acquisition_plot_split * split_room, MIN_PANE_HEIGHT);
        let height = ((available - spacing * (count - 1) as f32 - COLLAPSED_PLOT_HEIGHT * collapsed_count as f32)
            / open_count as f32)
            .max(1.);
        let can_collapse = open_count > 1;
        let mut render = |ui: &mut egui::Ui, expanded_height: f32| {
            let mut updated_mode = None;
            for (index, panel) in panels.iter_mut().take(count).enumerate() {
                if index != 0 {
                    if split {
                        let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), HANDLE));
                        let handle = ui.interact(rect, ui.make_persistent_id("acquisition-plot-divider"), egui::Sense::drag())
                            .on_hover_cursor(egui::CursorIcon::ResizeVertical);
                        if handle.dragged_by(egui::PointerButton::Primary)
                            || handle.drag_stopped_by(egui::PointerButton::Primary)
                        {
                            let delta = ui.input(|input| input.pointer.delta().y);
                            if delta != 0. {
                                self.acquisition_plot_split =
                                    upper_height(split_room, split_upper + delta, MIN_PANE_HEIGHT) / split_room;
                                ui.ctx().request_repaint();
                            }
                        }
                        let color = if handle.hovered() || handle.dragged() { p.accent } else { p.border };
                        ui.painter().hline(rect.x_range(), rect.center().y, egui::Stroke::new(1., color));
                    }
                }
                let slot_height = if split {
                    if index == 0 { split_upper } else { split_room - split_upper }
                } else if collapsible_analysis && !self.analysis_plot_open[index] {
                    COLLAPSED_PLOT_HEIGHT
                } else {
                    expanded_height
                };
                if let Some(mode) = updated_mode { panel.set_interaction_mode(mode); }
                let before = panel.interaction_mode();
                let slot = PlotSlot::ALL[index];
                let slot_origin = ui.cursor().min;
                let slot_width = ui.available_width();
                let active = if self.product == Product::Test {
                    if self.show_inspector && self.page == NavPage::MainPlots {
                        plot::render_plot_panel_acquisition_canvas(ui, panel, snapshot, slot,
                            visible, p, slot_height, links[index], &mut self.status_toast)
                    } else {
                        plot::render_plot_panel_with_axis_strip(ui, panel, snapshot, slot,
                            visible, p, slot_height, links[index], &mut self.status_toast)
                    }
                } else if Some(slot) == recording_slot {
                    let collapse = collapsible_analysis.then_some((&mut self.analysis_plot_open[index], can_collapse));
                    plot::render_recording_analysis_panel(ui, panel, snapshot, slot, visible, p, slot_height,
                        &mut self.status_toast, collapse, links[index], self.recording_plot.as_mut().unwrap())
                } else if collapsible_analysis {
                    plot::render_plot_panel_analysis_collapsible(
                        ui, panel, &self.snapshot, slot, visible, p, slot_height, links[index],
                        empty_stack, &mut self.analysis_plot_open[index], can_collapse, &mut self.status_toast,
                    )
                } else {
                    plot::render_plot_panel_analysis_style(ui, panel, &self.snapshot, slot,
                        visible, p, slot_height, links[index], empty_stack, &mut self.status_toast)
                };
                if drag_active {
                    let slot_rect = egui::Rect::from_min_size(slot_origin, egui::vec2(slot_width, slot_height));
                    if drag_pointer.is_some_and(|pos| slot_rect.contains(pos)) {
                        ui.painter().rect_filled(slot_rect, Rounding::same(6.0), p.accent.gamma_multiply(0.11));
                        ui.painter().rect_stroke(slot_rect.shrink(1.0), Rounding::same(6.0), Stroke::new(2.0, p.accent));
                        let hint_text = format!("释放以仅绘制到图窗 {}", index + 1);
                        let galley = ui.painter().layout_no_wrap(
                            hint_text,
                            egui::FontId::proportional(12.5),
                            Color32::WHITE,
                        );
                        let pill = egui::Rect::from_center_size(
                            slot_rect.center(),
                            galley.size() + egui::vec2(18.0, 10.0),
                        );
                        ui.painter().rect_filled(pill, Rounding::same(12.0), p.accent.gamma_multiply(0.92));
                        ui.painter().galley(pill.center() - galley.size() * 0.5, galley, Color32::WHITE);
                        if drag_released {
                            drop_slot = Some(slot);
                        }
                    }
                }
                if active { self.active_plot = slot; }
                if self.product == Product::Test && before != panel.interaction_mode() {
                    updated_mode = Some(panel.interaction_mode());
                }
            }
            if let Some(mode) = updated_mode {
                for panel in &mut panels { panel.set_interaction_mode(mode); }
            }
        };
        let minimum_plot_height = if ui.available_width() < plot::ANALYSIS_PLOT_TOOLBAR_WIDTH {
            172. // The toolbar wraps when the window or inspector leaves a narrow plot column.
        } else {
            110.
        };
        if count == 3 && height < minimum_plot_height {
            egui::ScrollArea::vertical().id_source("analysis_plot_stack")
                .show(ui, |ui| render(ui, minimum_plot_height));
        } else {
            render(ui, height);
        }
        if let Some(error) = self.recording_plot.as_ref().and_then(|plot| plot.opening_error()) {
            self.status_toast = Some(format!("读取完整记录失败，显示已载入区间：{error}"));
            self.recording_plot = None;
            ui.ctx().request_repaint();
        } else if let Some((source, range)) = self.recording_plot.as_mut().and_then(|plot| plot.take_export()) {
            self.export_recording(&source, range);
        }
        if let Some(slot) = drop_slot {
            if let Some((keys, label)) = self.dragging_analysis_channels.take() {
                self.plot_channels_in_single_slot(slot, keys, &label);
            }
        }
        if restore_cleared_analysis
            && [&self.upper, &self.lower, &self.third].map(|panel| panel.trace) != previous_traces
        {
            let selected = match self.analysis_selection.keys.as_deref() {
                Some(keys) => !keys.is_empty(),
                None => !self.default_analysis_channels(&analysis_series::rows(&self.snapshot.datasets)).is_empty(),
            };
            if selected {
                self.plot_current_analysis();
            }
        }
    }

    fn refresh_condition_readme(&mut self) {
        let Some(path) = self.snapshot.source_path.clone() else {
            self.condition_readme = None;
            self.condition_notes_edited = false;
            return;
        };
        if path.parent().is_none() {
            return;
        }
        match vna_formats::text::ReadmeEditor::read(&path) {
            Ok(editor) => {
                let text = editor.text().replace("\r\n", "\n").replace('\r', "\n");
                let condition = vna_formats::text::condition_number(&path)
                    .and_then(|number| vna_formats::text::condition_for_number(&text, number));
                self.notes_draft = condition.unwrap_or(&self.snapshot.notes).to_owned();
                self.condition_notes_edited = false;
                self.condition_readme = Some((path, editor, text));
            }
            Err(error) => self.status_toast = Some(error.to_string()),
        }
    }

    fn apply_condition_notes(&mut self) {
        let notes = self.notes_draft.clone();
        if let Some(current) = self.snapshot.source_path.as_ref()
            .filter(|path| vna_formats::text::ReadmeEditor::supports(path))
        {
            if let Some((vna, editor, text)) = self.condition_readme.as_ref().filter(|(vna, _, _)| vna == current) {
                self.runtime.request(Request::WriteTestCondition {
                    vna: vna.clone(), editor: editor.clone(), text: text.clone(),
                    notes, edited: self.condition_notes_edited,
                });
            } else {
                self.status_toast = Some("请先刷新 readme，再保存工况".into());
            }
        } else {
            self.runtime.request(Request::SetNotes { notes });
        }
    }

    fn render_acquisition_inspector(&mut self, ui: &mut egui::Ui, p: Palette) {
        let idle = !self.snapshot.running && !self.snapshot.busy;
        if self.test_left_mode == TestLeftMode::Condition {
            theme::group_box_frame(p).show(ui, |ui| {
                theme::legacy_panel_header(ui, "工况记录", p);
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("当前文件");
                    let fname = self.snapshot.source_path.as_ref()
                        .and_then(|fp| fp.file_name()).and_then(|s| s.to_str()).unwrap_or("未保存");
                    theme::gray_cell_label(ui, fname, p);
                });
                ui.horizontal(|ui| {
                    ui.label("当前编号");
                    let number = self.snapshot.source_path.as_deref()
                        .and_then(vna_formats::text::condition_number).unwrap_or("--");
                    theme::gray_cell_label(ui, number, p);
                });
                ui.add_space(4.0);
                theme::gray_cell_bar(ui, "当前工况", p);
                let notes = egui::ScrollArea::vertical().id_source("condition_notes").max_height(72.).show(ui, |ui| {
                    ui.add_enabled(!self.snapshot.busy, egui::TextEdit::multiline(&mut self.notes_draft)
                        .desired_rows(3).desired_width(f32::INFINITY)
                        .hint_text("例如：2号减振器主基板，开#3环境门"))
                }).inner;
                self.condition_notes_edited |= notes.changed();
                theme::gray_cell_bar(ui, "readme.txt 编辑", p);
                let mut no_readme = String::new();
                let preview = self.condition_readme.as_mut().map(|(_, _, text)| text);
                let editable = preview.is_some() && !self.snapshot.busy;
                let preview = preview.unwrap_or(&mut no_readme);
                let readme = egui::ScrollArea::vertical().id_source("condition_readme").max_height(180.).show(ui, |ui| {
                    ui.add_enabled(editable, egui::TextEdit::multiline(preview)
                        .desired_rows(8).desired_width(f32::INFINITY)
                        .hint_text("可直接编辑所有编号工况，按 Ctrl+S 或点「应用」保存"))
                }).inner;
                ui.add_space(6.0);
                let (apply, refresh) = ui.horizontal_wrapped(|ui| {
                    let apply = ui.add_enabled(idle, egui::Button::new("应用").fill(p.accent_soft));
                    let refresh = ui.add_enabled(idle, egui::Button::new("刷新 readme"));
                    (apply, refresh)
                }).inner;
                let focused = [&notes, &readme, &apply, &refresh].iter().any(|response| response.has_focus());
                if apply.clicked() || idle && focused && ui.input_mut(|input|
                    input.consume_key(egui::Modifiers::COMMAND, egui::Key::S))
                {
                    self.status_toast = None;
                    self.apply_condition_notes();
                }
                if refresh.clicked() {
                    self.status_toast = None;
                    self.refresh_condition_readme();
                }
            });
            return;
        }

        let row_h = ((ui.available_height() - 8.0) * 0.5).max(1.0);
        let compact = row_h < 282.0;
        let control_h = if compact { 20.0 } else { 26.0 };
        let gap = if compact { 3.0 } else { 8.0 };
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
        ui.spacing_mut().button_padding = Vec2::new(5.0, if compact { 2.0 } else { 5.0 });
        ui.spacing_mut().interact_size = Vec2::new(28.0, control_h);
        let dense_frame = |p: Palette| theme::group_box_frame(p).fill(p.panel_bg).inner_margin(Margin::symmetric(7.0, 6.0));
        let fit_group = |ui: &mut egui::Ui| {
            ui.set_height((row_h - 14.0).max(1.0));
            ui.spacing_mut().item_spacing = Vec2::new(4.0, gap);
            ui.set_width(ui.available_width());
        };
        // Row 1: (0,0) 通道设置 | (0,1) 频率范围
        ui.columns(2, |cols| {
            // (0,0) 通道设置 (_build_legacy_channel_panel)
            cols[0].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    fit_group(ui);
                    theme::legacy_panel_header(ui, "通道设置", p);
                    ui.add_space(2.0);
                    let ch_len = self.session_draft.ai_channels.len();
                    if ch_len > 0 {
                        let idx = self.test_selected_channel.min(ch_len - 1);
                        self.test_selected_channel = idx;
                        let ch_names: Vec<_> = self.session_draft.ai_channels.iter().map(|c| {
                            if c.label.is_empty() { c.name.clone() } else { format!("{}  {}", c.name, c.label) }
                        }).collect();
                        let (ch_disp, mut ch_enabled) = {
                            let ch = &self.session_draft.ai_channels[idx];
                            let d = if ch.coupling == "bias" { format!("{}  C", ch.name) } else { ch.name.clone() };
                            (d, ch.enabled)
                        };
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_source("legacy_ch_sel")
                                .width((ui.available_width() - 72.0).max(48.0))
                                .selected_text(&ch_disp)
                                .show_ui(ui, |ui| {
                                    for (i, n) in ch_names.iter().enumerate() {
                                        ui.selectable_value(&mut self.test_selected_channel, i, n);
                                    }
                                });
                            if ui.add_enabled(idle, egui::Checkbox::new(&mut ch_enabled, "启用")).changed() {
                                self.session_draft.ai_channels[idx].enabled = ch_enabled;
                            }
                        });
                        let backend = BACKENDS[self.backend_index].0;
                        let uses_profile = matches!(backend, "usb" | "netdaq");
                        let input = self.channel_hardware.input(&self.session_draft.ai_channels[idx]);
                        ui.horizontal(|ui| {
                            let width = (ui.available_width() * 0.50).max(48.0);
                            if uses_profile && input.is_some_and(crate::channel_hardware::Input::software_range) {
                                let can_edit = idle || (self.snapshot.running && self.snapshot.backend == "usb");
                                let ch_name = self.session_draft.ai_channels[idx].name.clone();
                                ui.add_enabled_ui(can_edit, |ui| {
                                    self.acq_state.usb_ranges.render_channel(ui, &mut self.session_draft, &ch_name, !idle, width);
                                });
                            } else if uses_profile {
                                crate::channel_hardware::render_device_range(
                                    ui, &mut self.session_draft.ai_channels[idx], input, idle, width,
                                );
                            } else {
                                ui.add_enabled_ui(idle, |ui| {
                                    acquisition_view::render_full_scale_combo(ui, &mut self.session_draft.ai_channels[idx].full_scale, width);
                                });
                            }
                            let ch = &mut self.session_draft.ai_channels[idx];
                            let width = (ui.available_width() - 2.0).max(46.0);
                            if uses_profile {
                                crate::channel_hardware::render_device_coupling(ui, ch, input, idle, width);
                                return;
                            }
                            ui.add_enabled_ui(idle, |ui| egui::ComboBox::from_id_source("legacy_ch_coup")
                                .width(width)
                                .selected_text(match ch.coupling.as_str() {
                                    "ac" => "ac",
                                    "bias" => "bias",
                                    _ => "dc",
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut ch.coupling, "ac".into(), "ac");
                                    ui.selectable_value(&mut ch.coupling, "dc".into(), "dc");
                                    ui.selectable_value(&mut ch.coupling, "bias".into(), "bias");
                                }));
                        });
                        let rem = ui.available_height() - (4.0 * control_h + 3.0 * gap);
                        if rem > gap { ui.add_space(rem - gap); }
                        let ch = &mut self.session_draft.ai_channels[idx];
                        theme::legacy_control_bar(ui, "通道标签", p);
                        ui.add_enabled_ui(idle, |ui| {
                            let label_w = ui.available_width();
                            ui.add_sized(
                                [label_w, control_h],
                                egui::TextEdit::singleline(&mut ch.label)
                                    .hint_text(&ch.name)
                                    .min_size(Vec2::new(label_w, control_h))
                                    .vertical_align(egui::Align::Center),
                            );
                            ui.horizontal(|ui| {
                                ui.add_sized([46.0, control_h],
                                    egui::DragValue::new(&mut ch.sensitivity).speed(0.1).clamp_range(-1e6..=1e6));
                                let unit_w = (ui.available_width() - 34.0).max(20.0);
                                ui.add_sized(
                                    [unit_w, control_h],
                                    egui::TextEdit::singleline(&mut ch.engineering_unit)
                                        .min_size(Vec2::new(unit_w, control_h))
                                        .vertical_align(egui::Align::Center),
                                );
                                theme::gray_cell_label(ui, "/V", p);
                            });
                            ui.horizontal(|ui| {
                                ui.add_sized([(ui.available_width() - 40.0).max(32.0), control_h],
                                    egui::DragValue::new(&mut ch.db_reference).speed(0.01).clamp_range(1e-12..=1e12));
                                theme::gray_cell_label(ui, "0dB", p);
                            });
                        });
                    }
                });
            });

            // (0,1) 频率范围 (_build_legacy_frequency_panel)
            cols[1].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    fit_group(ui);
                    theme::legacy_panel_header(ui, "频率范围", p);
                    ui.add_space(2.0);
                    ui.set_enabled(idle);
                    let acq = &mut self.session_draft.acquisition;
                    let bw_text = if acq.bandwidth_hz >= 1000.0 {
                        let value = acq.bandwidth_hz / 1000.0;
                        if value.fract() == 0.0 { format!("BW={value:.1}KHz") } else { format!("BW={value:.2}KHz") }
                    } else {
                        format!("BW={:.0}Hz", acq.bandwidth_hz)
                    };
                    egui::ComboBox::from_id_source("legacy_bw_combo")
                        .width(ui.available_width().max(80.0))
                        .selected_text(bw_text)
                        .show_ui(ui, |ui| {
                            for (label, bw_hz) in [
                                ("BW=0.39KHz", 390.625),
                                ("BW=0.50KHz", 500.0),
                                ("BW=0.64KHz", 640.0),
                                ("BW=1.0KHz", 1000.0),
                                ("BW=2.0KHz", 2000.0),
                                ("BW=5.0KHz", 5000.0),
                                ("BW=10.24KHz", 10240.0),
                                ("BW=20.48KHz", 20480.0),
                            ] {
                                if ui.selectable_label((acq.bandwidth_hz - bw_hz).abs() < 1.0, label).clicked() {
                                    acq.bandwidth_hz = bw_hz;
                                    acq.sample_rate = bw_hz * 2.56;
                                }
                            }
                        });
                    ui.add_enabled(false, egui::Button::new("抗混叠滤波")
                        .min_size(Vec2::new(ui.available_width(), control_h)));
                    theme::legacy_control_bar(ui, "记录长度", p);
                    theme::legacy_number_row(ui, "2048", "8192", control_h,
                        egui::DragValue::new(&mut acq.frame_size).speed(128.0).clamp_range(128..=1_048_576), p);
                    let mut slider_val = acq.frame_size.clamp(2048, 8192);
                    if theme::legacy_slider(ui, egui::Slider::new(&mut slider_val, 2048..=8192), p).changed() {
                        acq.frame_size = [2048usize, 4096, 8192].into_iter()
                            .min_by_key(|size| size.abs_diff(slider_val)).unwrap_or(4096);
                    }
                    let rem = ui.available_height() - control_h - gap;
                    if rem > gap { ui.add_space(rem - gap); }
                    let df = acq.sample_rate / acq.frame_size.max(1) as f64;
                    theme::legacy_control_bar(ui, &format!("dF={df:.3} Hz"), p);
                });
            });
        });

        // Row 2: (1,0) 处理 | (1,1) 触发
        ui.columns(2, |cols| {
            // (1,0) 处理 (_build_legacy_processing_panel)
            cols[0].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    fit_group(ui);
                    theme::legacy_panel_header(ui, "处理", p);
                    ui.add_space(2.0);
                    ui.set_enabled(idle);
                    let acq = &mut self.session_draft.acquisition;
                    egui::ComboBox::from_id_source("grid_avg_mode")
                        .width(ui.available_width().max(80.0))
                        .selected_text(match acq.averaging.mode.as_str() {
                            "exponential" => "指数平均",
                            "peak" => "峰值保持",
                            "none" => "不平均",
                            _ => "线性平均",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut acq.averaging.mode, "linear".into(), "线性平均");
                            ui.selectable_value(&mut acq.averaging.mode, "exponential".into(), "指数平均");
                            ui.selectable_value(&mut acq.averaging.mode, "peak".into(), "峰值保持");
                            ui.selectable_value(&mut acq.averaging.mode, "none".into(), "不平均");
                        });
                    theme::legacy_control_bar(ui, "平均次数", p);
                    let rem = ui.available_height() - 4.0 * (control_h + gap) - 16.0;
                    if rem > gap { ui.add_space(rem - gap); }
                    theme::legacy_number_row(ui, "1", "1000", control_h,
                        egui::DragValue::new(&mut acq.averaging.count).clamp_range(1..=10000), p);
                    let mut cnt = (acq.averaging.count as i32).clamp(1, 1000);
                    if theme::legacy_slider(ui, egui::Slider::new(&mut cnt, 1..=1000), p).changed() {
                        acq.averaging.count = cnt as usize;
                    }

                    let reject_label = match (acq.modal.reject_overload, acq.modal.reject_double_hit) {
                        (false, false) => "不剔除",
                        (true, false) => "过载剔除",
                        (false, true) => "双击剔除",
                        (true, true) => "全部剔除",
                    };
                    egui::ComboBox::from_id_source("grid_reject_mode")
                        .width(ui.available_width().max(80.0))
                        .selected_text(reject_label)
                        .show_ui(ui, |ui| {
                            if ui.selectable_label(!acq.modal.reject_overload && !acq.modal.reject_double_hit, "不剔除").clicked() {
                                acq.modal.reject_overload = false;
                                acq.modal.reject_double_hit = false;
                            }
                            if ui.selectable_label(acq.modal.reject_overload && !acq.modal.reject_double_hit, "过载剔除").clicked() {
                                acq.modal.reject_overload = true;
                                acq.modal.reject_double_hit = false;
                            }
                            if ui.selectable_label(!acq.modal.reject_overload && acq.modal.reject_double_hit, "双击剔除").clicked() {
                                acq.modal.reject_overload = false;
                                acq.modal.reject_double_hit = true;
                            }
                            if ui.selectable_label(acq.modal.reject_overload && acq.modal.reject_double_hit, "全部剔除").clicked() {
                                acq.modal.reject_overload = true;
                                acq.modal.reject_double_hit = true;
                            }
                        });

                    let overlap_label = match acq.overlap_percent {
                        0 => "无重叠",
                        50 => "50%重叠",
                        100 => "最大重叠",
                        _ => "自定义重叠",
                    };
                    egui::ComboBox::from_id_source("grid_overlap_combo")
                        .width(ui.available_width().max(80.0))
                        .selected_text(overlap_label)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut acq.overlap_percent, 0, "无重叠");
                            ui.selectable_value(&mut acq.overlap_percent, 50, "50%重叠");
                            ui.selectable_value(&mut acq.overlap_percent, 100, "最大重叠");
                        });

                    let win_name = vna_core::dsp::acquisition_window_index(&acq.processing_window)
                        .map_or(acq.processing_window.as_str(), |idx| vna_core::dsp::ACQUISITION_WINDOWS[idx].name);
                    egui::ComboBox::from_id_source("grid_acq_win")
                        .width(ui.available_width().max(80.0))
                        .selected_text(if win_name == "hann" { "Hanning" } else { win_name })
                        .show_ui(ui, |ui| {
                            for w in vna_core::dsp::ACQUISITION_WINDOWS {
                                let label = if w.name == "hann" { "Hanning" } else { w.name };
                                ui.selectable_value(&mut acq.processing_window, w.name.into(), label);
                            }
                        });
                });
            });

            // (1,1) 触发 (_build_legacy_trigger_panel)
            cols[1].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    fit_group(ui);
                    theme::legacy_panel_header(ui, "触发", p);
                    ui.add_space(2.0);
                    let can_arm = self.snapshot.running && self.snapshot.trigger.as_ref().is_some_and(|t| t.can_arm);
                    ui.add_enabled_ui(idle, |ui| {
                        let trig = &mut self.session_draft.acquisition.trigger;
                        let ai_channels: Vec<String> = self.session_draft.ai_channels.iter().map(|c| c.name.clone()).collect();
                        let trig_label = match trig.mode.as_str() {
                            "Every Frame" => "每帧触发",
                            "First Frame" => "首帧触发",
                            "Manual Arm" => "手动预备",
                            "1st-Manual Arm" => "首帧手动",
                            _ => "自由运行",
                        };
                        egui::ComboBox::from_id_source("grid_trig_mode")
                            .width(ui.available_width().max(80.0))
                            .selected_text(trig_label)
                            .show_ui(ui, |ui| {
                                for (mode, label) in [
                                    ("Off (Free Run)", "自由运行"),
                                    ("Every Frame", "每帧触发"),
                                    ("First Frame", "首帧触发"),
                                    ("Manual Arm", "手动预备"),
                                    ("1st-Manual Arm", "首帧手动"),
                                ] {
                                    if ui.selectable_value(&mut trig.mode, mode.into(), label).changed() {
                                        trig.enabled = mode != "Off (Free Run)";
                                    }
                                }
                            });
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_source("grid_trig_src")
                                .width(((ui.available_width() - 4.0) * 0.5).max(46.0))
                                .selected_text(format!("Ch{}", ai_channels.iter().position(|name| name == &trig.source)
                                    .map_or(1, |index| index + 1)))
                                .show_ui(ui, |ui| {
                                    for (index, name) in ai_channels.iter().enumerate() {
                                        ui.selectable_value(&mut trig.source, name.clone(), format!("Ch{}", index + 1));
                                    }
                                });
                            let saved_percent = trig.level_percent;
                            let preset = saved_percent.and_then(acquisition_view::trigger_percent_preset);
                            let absolute_label = if trig.level == 0.0 { "0%" } else { "绝对" };
                            let pct_label = preset.or(saved_percent).map_or(absolute_label.into(), |v| format!("{v}%"));
                            egui::ComboBox::from_id_source("grid_trig_pct")
                                .width((ui.available_width() - 2.0).max(44.0))
                                .selected_text(pct_label)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut trig.level_percent, None, "绝对");
                                    for percent in acquisition_view::TRIGGER_PERCENT_PRESETS {
                                        if ui.selectable_label(preset == Some(percent), format!("{percent}%")).clicked() {
                                            trig.level_percent = Some(percent);
                                        }
                                    }
                                    if let Some(percent) = saved_percent.filter(|_| preset.is_none()) {
                                        ui.selectable_value(&mut trig.level_percent, Some(percent), format!("{percent}%"));
                                    }
                                });
                        });
                        ui.horizontal(|ui| {
                            theme::gray_cell_label(ui, "Abs Level (V)", p);
                            acquisition_view::render_trigger_volts(ui, trig, &self.session_draft.ai_channels);
                        });
                        theme::legacy_control_bar(ui, "绝对阈值", p);
                        theme::legacy_control_bar(ui, "延迟", p);
                        theme::legacy_number_row(ui, "-99", "100", control_h,
                            egui::DragValue::new(&mut trig.pretrigger_samples).speed(1.0).clamp_range(-99..=100), p);
                        let mut delay = trig.pretrigger_samples.clamp(-99, 100);
                        if theme::legacy_slider(ui, egui::Slider::new(&mut delay, -99..=100), p).changed() {
                            trig.pretrigger_samples = delay;
                        }
                    });
                    if ui.add_enabled(can_arm, egui::Button::new("预备").min_size(Vec2::new(ui.available_width(), 22.0))).clicked() {
                        self.runtime.request(Request::Arm);
                    }
                });
            });
        });
    }

    fn render_usb_display_ranges(&mut self, ui: &mut egui::Ui) {
        let active = self.snapshot.running || self.snapshot.busy;
        let can_edit = !active || (self.snapshot.running && self.snapshot.backend == "usb");
        ui.add_enabled_ui(can_edit, |ui| {
            self.acq_state.usb_ranges.render(ui, &mut self.session_draft, &self.channel_hardware, active);
        });
    }

    fn render_processing_controls(&mut self, ui: &mut egui::Ui, p: Palette) {
        let combo_w = 200.0;
        if self.snapshot.busy {
            ui.horizontal_wrapped(|ui| {
                ui.spinner();
                ui.label(&self.snapshot.status);
                if ui.button("取消").clicked() {
                    self.analysis_redraw = None;
                    self.runtime.request(Request::Stop);
                }
            });
        }

        egui::Grid::new("offline_proc_grid").spacing([16.0, 8.0]).show(ui, |ui| {
            ui.label("谱估计:");
            egui::ComboBox::from_id_source("proc_method")
                .selected_text(match self.analysis_opts.method {
                    SpectralMethod::Welch => "Welch 平均谱",
                    SpectralMethod::Periodogram => "周期图",
                    SpectralMethod::MatlabTfestimate => "MATLAB tfestimate",
                    SpectralMethod::Workbench => "主处理默认",
                })
                .width(combo_w)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.analysis_opts.method, SpectralMethod::Welch, "Welch 平均谱");
                    ui.selectable_value(&mut self.analysis_opts.method, SpectralMethod::Periodogram, "周期图 (Periodogram)");
                    ui.selectable_value(&mut self.analysis_opts.method, SpectralMethod::MatlabTfestimate, "MATLAB tfestimate 风格");
                    ui.selectable_value(&mut self.analysis_opts.method, SpectralMethod::Workbench, "主处理默认");
                });
            ui.end_row();

            ui.label("窗函数:");
            egui::ComboBox::from_id_source("proc_window")
                .selected_text(match self.analysis_opts.window {
                    SpectralWindow::Boxcar => "矩形窗 (Boxcar)",
                    SpectralWindow::HannPeriodic => "汉宁窗 (周期)",
                    SpectralWindow::HannSymmetric => "汉宁窗 (对称)",
                })
                .width(combo_w)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.analysis_opts.window, SpectralWindow::Boxcar, "矩形窗 (Boxcar)");
                    ui.selectable_value(&mut self.analysis_opts.window, SpectralWindow::HannPeriodic, "汉宁窗 (周期)");
                    ui.selectable_value(&mut self.analysis_opts.window, SpectralWindow::HannSymmetric, "汉宁窗 (对称)");
                });
            ui.end_row();

            ui.label("FFT块/重叠:");
            ui.horizontal(|ui| {
                ui.add(egui::DragValue::new(&mut self.analysis_opts.block_size).update_while_editing(false)
                    .speed(analysis_main_controls::FFT_STEP).clamp_range(analysis_main_controls::FFT_RANGE));
                ui.add(egui::DragValue::new(&mut self.analysis_opts.overlap_percent).update_while_editing(false)
                    .speed(1.0).clamp_range(0.0..=95.0).suffix("%"));
            });
            ui.end_row();

            ui.label("物理量:");
            egui::ComboBox::from_id_source("proc_qty")
                .selected_text(match self.analysis_opts.quantity {
                    Quantity::Original => "原始物理量",
                    Quantity::Acceleration => "加速度 (m/s²)",
                    Quantity::Velocity => "速度 (m/s)",
                    Quantity::Displacement => "位移 (m)",
                    Quantity::Force => "力 (N)",
                })
                .width(combo_w)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Original, "原始物理量");
                    ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Acceleration, "加速度 (m/s²)");
                    ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Velocity, "速度 (m/s)");
                    ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Displacement, "位移 (m)");
                    ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Force, "力 (N)");
                });
            ui.end_row();

            ui.label("高通 Hz:");
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.analysis_opts.filter.highpass_enabled, "");
                ui.add_enabled(
                    self.analysis_opts.filter.highpass_enabled,
                    egui::DragValue::new(&mut self.analysis_opts.filter.highpass_hz)
                        .update_while_editing(false).clamp_range(analysis_main_controls::FILTER_FREQUENCY_RANGE),
                );
            });
            ui.end_row();

            ui.label("低通 Hz:");
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.analysis_opts.filter.lowpass_enabled, "");
                ui.add_enabled(
                    self.analysis_opts.filter.lowpass_enabled,
                    egui::DragValue::new(&mut self.analysis_opts.filter.lowpass_hz)
                        .update_while_editing(false).clamp_range(analysis_main_controls::FILTER_FREQUENCY_RANGE),
                );
                ui.label("阶:");
                ui.add(egui::DragValue::new(&mut self.analysis_opts.filter.order)
                    .update_while_editing(false).clamp_range(1..=12));
            });
            ui.end_row();

            if let Some(analysis) = &self.snapshot.analysis {
                ui.label("参考通道:");
                let ref_name = analysis
                    .channels
                    .get(self.analysis_opts.reference_channel)
                    .map_or("ch0", |c| c.name.as_str());
                egui::ComboBox::from_id_source("proc_ref_ch")
                    .selected_text(ref_name)
                    .width(combo_w)
                    .show_ui(ui, |ui| {
                        for (i, ch) in analysis.channels.iter().enumerate() {
                            ui.selectable_value(&mut self.analysis_opts.reference_channel, i, &ch.name);
                        }
                    });
                ui.end_row();
            }
        });

        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut self.analysis_opts.filter.detrend_enabled, "线性去趋势");
            ui.checkbox(&mut self.analysis_opts.detrend, "分段去均值");
            ui.checkbox(&mut self.analysis_opts.trim_filter_edges, "裁滤波边");
            ui.checkbox(&mut self.analysis_opts.correlations, "相关/冲激");
        });

        if let Some(dataset) = self.snapshot.dataset.as_ref().filter(|dataset| !dataset.values.is_empty()) {
            analysis_view::render_data_options(ui, &mut self.analysis_opts, dataset, &mut self.status_toast);
        } else if self.snapshot.dataset.is_some() {
            ui.label(egui::RichText::new("当前 VNA 无原始时程，可在主图查看存档谱。").size(11.0).color(p.muted_text));
        }
        analysis_view::render_ide_calibration(ui, &mut self.ide_calibration, &mut self.analysis_opts,
            &self.snapshot, &self.runtime, &mut self.status_toast);
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            let has_data = self.snapshot.analysis.is_some();
            ui.add_enabled_ui(has_data && !self.snapshot.busy, |ui| {
                if theme::primary_button(ui, "立即重新计算", p).clicked() {
                    self.analysis_redraw = Some(AnalysisRedraw::Immediate);
                }
            });
            if let Some(dataset) = self.snapshot.dataset.as_ref().filter(|_| has_data) {
                if ui.add_enabled(!self.snapshot.busy, egui::Button::new("恢复默认")).clicked() {
                    match AnalysisOptions::for_workbench_dataset(dataset) {
                        Ok(options) => self.analysis_opts = options,
                        Err(error) => self.status_toast = Some(error.to_string()),
                    }
                }
            }
        });
    }

    fn render_bottom_bar(&mut self, ctx: &egui::Context, p: Palette) {
        egui::TopBottomPanel::bottom("status_bar")
            .min_height(if self.product == Product::Analysis { 16. } else { 0. })
            .frame(
                egui::Frame::none()
                    .fill(p.card_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(Margin::symmetric(10.0, 2.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let failed_load = if self.product == Product::Analysis {
                        self.snapshot.load_report.as_ref().filter(|report| report.finished
                            && report.outcomes.iter().any(|item| item.result.is_err())
                            && self.snapshot.status == report.summary())
                    } else {
                        None
                    };
                    let status_color = if failed_load.is_some() { p.danger } else { p.text };
                    let main_status = self.main_analysis_status.as_deref().filter(|_| {
                        failed_load.is_none() && self.page == NavPage::MainPlots
                            && self.analysis_tab == AnalysisTab::MainPlots
                    });
                    let label = egui::RichText::new(main_status.unwrap_or(&self.snapshot.status))
                        .size(11.5).color(status_color);
                    if let Some(report) = failed_load {
                        status_details(ui, "analysis-load-details", label, || report.detail_text());
                    } else {
                        ui.label(label);
                    }
                    if self.page == NavPage::MainPlots && self.analysis_tab == AnalysisTab::Foundation {
                        if let Some(report) = self.snapshot.foundation_report.as_ref()
                            .filter(|report| !report.warnings.is_empty())
                        {
                            ui.separator();
                            let label = egui::RichText::new(format!("地面振动提示 ({})", report.warnings.len()))
                                .size(11.5).color(p.warning);
                            status_details(ui, "foundation-warnings", label, || report.warnings.join("\n"));
                        }
                    }
                    if self.product == Product::Test && self.snapshot.samples > 0 {
                        ui.separator();
                        ui.label(
                            egui::RichText::new(format!(
                                "累计样本 {} · {:.1}s · DSP {:.2} ms",
                                self.snapshot.samples, self.snapshot.elapsed_seconds, self.snapshot.dsp_ms
                            ))
                            .font(egui::FontId::monospace(11.0))
                            .color(p.muted_text),
                        );
                    }
                    if let Some(err) = &self.snapshot.error {
                        if failed_load.is_none()
                            && self.dismissed_error_revision != Some(self.snapshot.error_revision)
                        {
                            ui.separator();
                            let label = egui::RichText::new("错误详情").size(11.5).color(p.danger);
                            status_details(ui, "runtime-error-details", label, || format!("错误: {err}"));
                            if ui.small_button("忽略").clicked() {
                                self.dismissed_error_revision = Some(self.snapshot.error_revision);
                            }
                        }
                    }
                    if let Some(toast) = &self.status_toast.clone() {
                        ui.separator();
                        let trace_failure = self.trace_state.as_ref()
                            .and_then(|view| view.load_failure_details(toast));
                        let toast_color = if trace_failure.is_some() { p.danger } else { p.accent };
                        let label = egui::RichText::new(toast).size(11.5).color(toast_color);
                        if let Some(details) = trace_failure {
                            status_details(ui, "trace-load-details", label, || details);
                        } else {
                            ui.label(label);
                        }
                        if ui.small_button("×").clicked() {
                            self.status_toast = None;
                        }
                    }
                    if self.product == Product::Test {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let (backend, backend_label) = BACKENDS[self.backend_index];
                            let connection = self.snapshot.hardware_connection(backend, &self.device_text);
                            let (status, dot_color) = match (backend, connection) {
                                ("simulated" | "replay", _) => (None, p.muted_text),
                                (_, Some(true)) => (Some("已连接"), p.success),
                                (_, Some(false)) => (Some("连接未确认"), p.danger),
                                _ => (Some("未查询"), p.muted_text),
                            };
                            let label = status.map_or_else(|| backend_label.into(), |status| format!("{backend_label} · {status}"));
                            ui.label(egui::RichText::new(label).size(11.5).color(p.text))
                                .on_hover_text("NI 和 USB 在空闲时每 5 秒查询。USB 查询仅枚举设备，采集前另行校验配置。");
                            let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot_rect.center(), 4.5, dot_color);
                        });
                    }
                });
            });
    }

    fn begin_close(&mut self) {
        if self.closing { return; }
        self.closing = true;
        self.close_prompt = false;
        self.tray = None;
        self.runtime.request(Request::Shutdown);
        self.status_toast = Some("正在等待当前任务停止…".into());
    }

    fn handle_close_request(&mut self, ctx: &egui::Context) -> bool {
        let already_prompting = self.close_prompt;
        let exit_from_tray = self.tray.as_ref().is_some_and(Tray::take_exit_request);
        let smoke_done = self.smoke_timeout.is_some_and(|timeout| self.entered.elapsed() >= timeout);
        let requested = ctx.input(|input| input.viewport().close_requested());
        if requested || exit_from_tray || smoke_done {
            let visible = self.tray.as_ref().map_or(true, Tray::is_visible);
            let bypass = self.product != Product::Test || exit_from_tray || smoke_done || self.update_exit_bypass;
            if crate::close_flow::requires_confirmation(visible, self.closing, bypass) {
                self.close_prompt = true;
            } else {
                self.begin_close();
            }
        }
        if self.close_prompt
            || self.update_ui.blocks_close()
            || (self.closing && !self.runtime.shutdown_finished())
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }
        let opened = self.close_prompt && !already_prompting;
        if opened {
            ctx.memory_mut(|memory| {
                if let Some(focused) = memory.focused() {
                    memory.surrender_focus(focused);
                }
            });
        }
        opened
    }

    fn render_close_prompt(
        &mut self,
        ctx: &egui::Context,
        hwnd: Option<windows_sys::Win32::Foundation::HWND>,
        p: Palette,
        opened: bool,
    ) {
        if !self.close_prompt { return; }
        match close_dialog(ctx, p, opened) {
            Some(CloseAction::Cancel) => self.close_prompt = false,
            Some(CloseAction::Exit) => self.begin_close(),
            Some(CloseAction::Minimize) => {
                self.close_prompt = false;
                if self.tray.is_none() {
                    self.tray = hwnd.and_then(Tray::install_hwnd);
                }
                if !self.tray.as_ref().is_some_and(Tray::minimize) {
                    self.tray = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    self.status_toast = Some("系统托盘不可用，已最小化窗口".into());
                }
            }
            None => {}
        }
    }
}

fn status_details<T: Into<egui::WidgetText>>(
    ui: &mut egui::Ui,
    id: &'static str,
    label: egui::RichText,
    text: impl FnOnce() -> T,
) {
    let popup = ui.make_persistent_id(id);
    let button = ui.button(label);
    if button.clicked() {
        ui.memory_mut(|memory| memory.toggle_popup(popup));
    }
    egui::popup::popup_above_or_below_widget(ui, popup, &button, egui::AboveOrBelow::Above, |ui| {
        ui.set_width(480.);
        egui::ScrollArea::vertical().max_height(240.).show(ui, |ui| {
            ui.add(egui::Label::new(text()).wrap(true));
        });
    });
}

fn close_dialog(ctx: &egui::Context, p: Palette, opened: bool) -> Option<CloseAction> {
    if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        return Some(CloseAction::Cancel);
    }
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("close_confirmation")).order(egui::Order::Foreground)
        .fixed_pos(screen.min).show(ctx, |ui| {
            let (backdrop, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
            ui.painter().rect_filled(backdrop, 0., theme::DIALOG_BACKDROP);
            let rect = egui::Rect::from_center_size(screen.center(), egui::vec2(370., 130.));
            ui.allocate_ui_at_rect(rect, |ui| {
                theme::dialog_frame(ui.style()).inner_margin(Margin::same(14.)).show(ui, |ui| {
                    ui.set_min_width(rect.width() - 28.);
                    ui.label(egui::RichText::new("关闭 Python VNA").color(p.text).strong());
                    ui.label("要关闭主界面吗？");
                    ui.label("可以退出程序，或最小化到系统托盘保留当前状态。");
                    ui.add_space(6.);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let cancel = ui.button("取消");
                        if opened { cancel.request_focus(); }
                        if cancel.clicked() { return Some(CloseAction::Cancel); }
                        if ui.button("最小化到托盘").clicked() { return Some(CloseAction::Minimize); }
                        if ui.button("退出程序").clicked() { return Some(CloseAction::Exit); }
                        None
                    }).inner
                }).inner
            }).inner
        }).inner
}

fn display_from_legacy(
    profile: vna_formats::legacy_vna::LegacyDisplay,
    dark: bool,
) -> vna_formats::project::Display {
    let mut display = vna_formats::project::Display { dark, single_plot: profile.single, ..Default::default() };
    for (slot, panel) in profile.panels.into_iter().enumerate() {
        let Some(panel) = panel else { continue };
        if slot == 0 { display.top = panel.trace; } else { display.bottom = panel.trace; }
        let view = &mut display.views[slot];
        view.value_mode = panel.value_mode;
        view.x_unit = panel.x_unit;
        view.xy_channel = panel.xy_channel;
        view.xy_x_mode = panel.xy_x_mode.unwrap_or(ValueMode::Real);
        view.fft_channel_plane = panel.trace == TraceKind::Fft && panel.xy_x_mode.is_some();
        view.log_axes = if view.fft_channel_plane || traces::is_xy_plane(panel.trace, panel.value_mode.unwrap_or_default()) {
            [false; 2]
        } else { panel.log_axes };
        let convert = |ranges| plot::transform_ranges(ranges, view.log_axes, true);
        [view.x, view.y] = convert([panel.x, panel.y]).unwrap_or_default();
        view.history = panel.history.map(convert);
        view.channel_selection = panel.channels;
        view.show_vna_spectra = true;
        view.vna_reference = panel.reference;
        view.integration_index = Some(panel.integration_index);
        view.legacy_window_correction = panel.window_correction;
        view.legacy_display_units = panel.original_display_units;
    }
    display
}

fn has_assigned_xy(snapshot: &Snapshot, ids: &[u64]) -> bool {
    snapshot.workspace.curves.iter().any(|curve| curve.trace == TraceKind::Xy && ids.contains(&curve.id))
}

fn sync_workspace_plot(panel: &mut PlotPanelState, slot: PlotSlot, ids: &[u64], previous: &mut Vec<u64>,
    state: &Snapshot, analysis: bool) {
    if ids == previous { return; }
    previous.clear();
    previous.extend_from_slice(ids);
    if let Some(curve) = ids.first().and_then(|id| state.workspace.curves.iter().find(|curve| curve.id == *id)) {
        panel.replace_trace(curve.trace);
        panel.assigned_xy = has_assigned_xy(state, ids);
        if analysis {
            panel.log_x = matches!(curve.trace, TraceKind::Psd | TraceKind::Cumulative | TraceKind::Frf | TraceKind::Coherence);
        }
        if curve.trace == TraceKind::Frf && (analysis || slot == PlotSlot::Third) {
            panel.log_x = true;
            panel.value_mode = ValueMode::Db;
        }
        panel.reset_view_once = true;
    } else if panel.assigned_xy {
        if panel.trace == TraceKind::Xy {
            panel.replace_trace(match slot {
                PlotSlot::Upper => TraceKind::Time,
                PlotSlot::Lower => TraceKind::Psd,
                PlotSlot::Third => TraceKind::Frf,
            });
        } else {
            panel.assigned_xy = false;
        }
    }
}

fn sync_log_plot(panel: &mut PlotPanelState, previous: Option<&LogPlot>, current: Option<&LogPlot>) {
    let Some(current) = current else { return };
    if panel.trace != TraceKind::Time {
        panel.replace_trace(TraceKind::Time);
    } else if previous.map_or(true, |previous| previous.source != current.source
        || (panel.cleared && !std::ptr::eq(previous, current))) {
        panel.cleared = false;
        panel.reset_curve_view();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn test_configuration_restores_each_plots_selected_channel() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory = std::env::temp_dir().join(format!("vna-plot-settings-{}-{stamp}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("capture005.vna");
        let startup = |startup_path| Options {
            product: Product::Test, startup_path, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let wait = |app: &mut VnaEguiApp| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && app.snapshot.source_path.as_ref() == Some(&path) { break; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, startup(None), Instant::now());
        app.session_draft.ai_channels[1].label = "Shared label".into();
        app.session_draft.ai_channels[2].label = app.session_draft.ai_channels[1].label.clone();
        app.upper.channel_selection = Some(vec!["ai1".into()]);
        app.upper.value_mode = ValueMode::Raw;
        app.lower.replace_trace(TraceKind::Autospectrum);
        app.lower.value_mode = ValueMode::PowerPerHz;
        app.lower.log_x = true;
        app.lower.log_y = true;
        app.lower.channel_selection = Some(vec!["ai2".into()]);
        app.save_measurement(path.clone());
        wait(&mut app);

        let mut reopened = VnaEguiApp::new_with_context(&ctx, startup(Some(path.clone())), Instant::now());
        wait(&mut reopened);
        assert!(reopened.snapshot.frame.is_none());
        assert_eq!(reopened.upper.channel_selection, Some(vec!["ai1".into()]));
        assert_eq!(reopened.lower.channel_selection, Some(vec!["ai2".into()]));
        assert_eq!(reopened.lower.trace, TraceKind::Autospectrum);
        assert_eq!(reopened.lower.value_mode, ValueMode::PowerPerHz);
        assert_eq!(reopened.lower.log_axes(), [true, true]);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.));
        let mut shapes = Vec::new();
        for _ in 0..3 {
            shapes = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
                let p = Palette::of(false);
                reopened.render_top_bar(ctx, p);
                reopened.render_bottom_bar(ctx, p);
                reopened.render_inspector(ctx, p);
                reopened.render_main_area(ctx, p, false);
            }).shapes;
        }
        for expected in ["Upper", "Lower", "real", "aspec", "Log rms^2/Hz"] {
            assert!(shapes.iter().any(|clipped| match &clipped.shape {
                egui::Shape::Text(text) => text.galley.job.text == expected
                    && clipped.clip_rect.contains(text.pos + text.galley.size() * 0.5),
                _ => false,
            }), "missing visible control: {expected}");
        }
        std::fs::remove_file(path).unwrap();
        let readme = directory.join("readme.txt");
        if readme.is_file() { std::fs::remove_file(readme).unwrap(); }
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn startup_project_returns_to_the_saved_host_log_page() {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let source_path = std::env::temp_dir().join(format!("vna-log-startup-{stamp}.dat"));
        let project_path = source_path.with_extension("vnaproject");
        std::fs::write(&source_path, concat!(
            "Time SN_PS_H1(um)\n",
            "2026-11-23 08:00:00 10\n",
            "2026-11-23 08:00:01 14\n",
        )).unwrap();
        let ctx = egui::Context::default();
        let startup = |startup_path| Options {
            product: Product::Analysis, startup_path, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let wait = |app: &mut VnaEguiApp, ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && ready(&app.snapshot) { break; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup(Some(source_path.clone())), Instant::now());
        wait(&mut app, &|snapshot| snapshot.workspace.log_sources.len() == 1);
        let (key, source) = app.snapshot.workspace.log_sources.iter().next().unwrap();
        let selection = vna_formats::project::LogSelection {
            source: key.clone(),
            options: vna_core::logs::Options {
                channels: source.groups[0].indices.clone(), end: Some(2), ..Default::default()
            },
        };
        app.runtime.request(Request::PlotLogPage {
            selections: vec![(key.clone(), selection.options.clone())],
            files: vec![source_path.file_name().unwrap().to_string_lossy().into_owned()],
            hold: false,
        });
        let controls = vna_formats::project::HostLogControls {
            current: Some(selection), selected: vec![key.clone()], ranges: Default::default(),
            closed_sources: Vec::new(), subplots: true, hold: false, show_page: true,
        };
        wait(&mut app, &|snapshot| snapshot.log_page.is_some());
        app.tools_state.restore_project_logs(Some(&controls), &app.snapshot);
        app.page = NavPage::DataTools;
        app.runtime.request(Request::SaveProject {
            path: project_path.clone(), display: app.current_display(), modal_draft: None,
        });
        wait(&mut app, &|snapshot| snapshot.status == "分析工程已保存");
        std::fs::remove_file(source_path).unwrap();

        let mut reopened = VnaEguiApp::new_with_context(&ctx, startup(Some(project_path.clone())), Instant::now());
        wait(&mut reopened, &|snapshot| snapshot.project_display.is_some());
        assert!(reopened.page == NavPage::DataTools);
        assert!(reopened.tools_state.tab == tools_view::ToolsTab::LogGroups && reopened.tools_state.plot_mode_subplot);
        assert_eq!(reopened.snapshot.log_page.as_ref().unwrap().curves.len(), 1);
        assert_eq!(reopened.tools_state.log_opts.end, Some(2));
        std::fs::remove_file(project_path).unwrap();
    }

    #[test]
    fn workspace_project_restores_mixed_batch_window_and_filter_without_the_source_file() {
        use vna_core::workspace::{CurveData, DerivationTarget, Provenance, WorkspaceCurve};

        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory = std::env::temp_dir().join(format!("vna-workspace-project-{stamp}"));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("mixed.csv");
        let project = directory.join("mixed.vnaproject");
        let mut csv = String::from("time_s,Base[V],Top[V]\n");
        for index in 0..2048 {
            let value = ((index * 7919 + 23) % 65537) as f64 / 65537. - 0.5;
            csv.push_str(&format!("{},{value},{}\n", index as f64 / 1024., 2. * value));
        }
        std::fs::write(&path, csv).unwrap();
        let ctx = egui::Context::default();
        let open = |startup_path| VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: Some(startup_path), workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        }, Instant::now());
        let wait = |app: &mut VnaEguiApp, ready: &dyn Fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && ready(&app.snapshot) { return; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        let mut app = open(path.clone());
        wait(&mut app, &|snapshot| !snapshot.datasets.is_empty());
        let dataset = app.snapshot.datasets[0].id;
        let source = app.snapshot.workspace_transfer_choices()[0].0;
        let (ready, selected) = std::sync::mpsc::channel();
        app.runtime.request(Request::Workspace(WorkspaceRequest::SelectDerivationSource { source, ready }));
        let (revision, transfer) = selected.recv_timeout(Duration::from_secs(5)).unwrap();
        wait(&mut app, &|snapshot| snapshot.revision >= revision);
        let spectrum = |name: &str, middle| WorkspaceCurve {
            id: 0, name: name.into(), trace: TraceKind::Psd, unit: "V^2/Hz".into(),
            data: CurveData::Real { x: vec![100., 200., 300.], y: vec![Some(1.), middle, Some(3.)] },
            provenance: Provenance::default(), nonpositive_clipped: false,
        };
        app.runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![
            spectrum("Archived PSD", Some(2.)), spectrum("Incomplete PSD", None),
        ])));
        wait(&mut app, &|snapshot| snapshot.workspace.curves.len() == 3);
        let targets = vec![
            DerivationTarget::Dataset { dataset, channel: 0 },
            DerivationTarget::Curve(app.snapshot.workspace.curves[1].id),
            DerivationTarget::Curve(app.snapshot.workspace.curves[2].id),
        ];
        let mut analysis = AnalysisOptions::workbench_defaults();
        analysis.time_window_seconds = Some([Some(0.25), Some(0.5)]);
        analysis.filter.highpass_enabled = true;
        analysis.filter.highpass_hz = 80.;
        let controls = vna_formats::project::WorkspaceControls {
            analysis: analysis.clone(), show_page: true, export_template: "{mode}_{name}".into(),
            draft: Some(vna_core::workspace::BatchDerivation {
                targets: targets.clone(), transfer, name_template: "{name}".into(),
                output_unit: "V^2/Hz".into(), trace: TraceKind::Psd, result: Default::default(),
                options: vna_core::curves::DerivationOptions {
                    input_factor: 1.5, automatic_coherence: true, ..Default::default()
                },
                coherence_id: None,
            }),
        };
        app.workspace_analysis_opts = analysis.clone();
        app.page = NavPage::Workspace;
        app.workspace_state.restore_project_controls(&controls, &app.snapshot);
        let calculation = |app: &mut VnaEguiApp| {
            app.workspace_state.set_analysis_options(&app.workspace_analysis_opts);
            let saved = app.current_display().workspace_controls.unwrap();
            let draft = saved.draft.unwrap();
            assert_eq!(draft.targets, targets);
            let transfer = app.snapshot.workspace.curves.iter().find(|curve| curve.id == draft.transfer).unwrap();
            let source = app.snapshot.source_for_transfer_curve(transfer).unwrap();
            let revision = app.snapshot.revision;
            app.runtime.request(Request::Workspace(WorkspaceRequest::RunBatchWithSettings {
                batch: draft, settings: vna_ui::workspace_input::BatchSettings {
                    analysis: saved.analysis, transfer: Some(source),
                },
            }));
            let previous = app.snapshot.derivation_report.clone();
            wait(app, &|snapshot| snapshot.revision > revision && snapshot.derivation_report.as_ref()
                .is_some_and(|report| report.finished && previous.as_ref().map_or(true, |old| !Arc::ptr_eq(old, report))));
            assert!(app.snapshot.error.is_none(), "{:?}", app.snapshot.error);
            let report = app.snapshot.derivation_report.as_ref().unwrap();
            let details = report.rows.iter().map(|row| (row.label.as_str(), row.status.detail())).collect::<Vec<_>>();
            assert_eq!(app.snapshot.last_derivation_ids.len(), 2, "{details:?}");
            assert_eq!(report.rows[2].label, "Incomplete PSD");
            assert!(matches!(report.rows[2].status, vna_core::workspace::batch::BatchStep::Failed(_)));
            app.snapshot.last_derivation_ids.iter().map(|id| {
                let curve = app.snapshot.workspace.curves.iter().find(|curve| curve.id == *id).unwrap();
                (curve.data.clone(), curve.unit.clone())
            }).collect::<Vec<_>>()
        };
        let original = calculation(&mut app);
        app.runtime.request(Request::SaveProject {
            path: project.clone(), display: app.current_display(), modal_draft: None,
        });
        wait(&mut app, &|snapshot| snapshot.status == "分析工程已保存");
        drop(app);
        std::fs::rename(&path, path.with_extension("offline")).unwrap();

        let mut reopened = open(project.clone());
        wait(&mut reopened, &|snapshot| snapshot.project_display.is_some());
        assert!(reopened.page == NavPage::Workspace);
        assert_eq!(reopened.workspace_analysis_opts, analysis);
        assert_eq!(reopened.current_display().workspace_controls.unwrap().export_template, "{mode}_{name}");
        let recalculated = calculation(&mut reopened);
        assert_eq!(original, recalculated);
        std::fs::remove_file(project).unwrap();
        std::fs::remove_file(path.with_extension("offline")).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn test_condition_shortcut_applies_focused_editor() {
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None,
            smoke_ms: None, report: None, window_size: None,
        }, Instant::now());
        app.test_left_mode = TestLeftMode::Condition;
        app.notes_draft = "条件草稿".into();
        let modifiers = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
        let save = egui::Event::Key {
            key: egui::Key::S, physical_key: Some(egui::Key::S),
            pressed: true, repeat: false, modifiers,
        };
        let input = |events| egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
            events, modifiers, ..Default::default()
        };
        let paint = |app: &mut VnaEguiApp, events| ctx.run(input(events), |ctx| {
            egui::SidePanel::left("test_condition_panel").exact_width(280.).show(ctx, |ui| {
                app.render_acquisition_inspector(ui, Palette::of(false));
            });
        });
        let first = paint(&mut app, vec![]);
        let position = |label| first.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() / 2.),
            _ => None,
        });
        assert!(position("readme.txt 编辑").is_some());
        assert!(position("刷新 readme").is_some());
        let editor = position("条件草稿").unwrap();
        let click = |pressed| egui::Event::PointerButton {
            pos: editor, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        paint(&mut app, vec![egui::Event::PointerMoved(editor), click(true)]);
        paint(&mut app, vec![click(false)]);
        paint(&mut app, vec![save]);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if app.runtime.snapshot().notes == "条件草稿" { break; }
            assert!(Instant::now() < deadline, "focused Ctrl+S did not apply condition notes");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn reopening_condition_panel_reloads_readme_from_disk() {
        let directory = std::env::temp_dir().join(format!("vna-condition-reopen-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let readme = directory.join("readme.txt");
        std::fs::write(&readme, "006: first\n").unwrap();
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None,
            smoke_ms: None, report: None, window_size: None,
        }, Instant::now());
        app.snapshot.source_path = Some(directory.join("006.vna"));
        let paint = |app: &mut VnaEguiApp, events| ctx.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
            events, ..Default::default()
        }, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| app.render_test_toolbar(ui, Palette::of(false)));
        });
        let first = paint(&mut app, vec![]);
        let button = first.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "工况" => Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).unwrap();
        let toggle = |app: &mut VnaEguiApp| {
            let click = |pressed| egui::Event::PointerButton {
                pos: button, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            paint(app, vec![egui::Event::PointerMoved(button), click(true)]);
            paint(app, vec![click(false)]);
        };
        toggle(&mut app);
        assert!(app.show_inspector);
        assert_eq!(app.notes_draft, "first");
        toggle(&mut app);
        assert!(!app.show_inspector);
        std::fs::write(&readme, "006: changed outside the app\n").unwrap();
        toggle(&mut app);
        assert!(app.show_inspector);
        assert_eq!(app.notes_draft, "changed outside the app");
        assert_eq!(app.condition_readme.as_ref().unwrap().2, "006: changed outside the app\n");
        app.snapshot.notes = "notes stored in the session".into();
        std::fs::write(&readme, "007: another condition\n").unwrap();
        app.refresh_condition_readme();
        assert_eq!(app.notes_draft, "notes stored in the session");
        assert_eq!(app.condition_readme.as_ref().unwrap().2, "007: another condition\n");
        std::fs::remove_file(readme).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn delete_in_workspace_preserves_displayed_data_until_a_real_replot() {
        let directory = std::env::temp_dir().join(format!("vna-delete-redraw-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let sample = directory.join("input.json");
        let data = vna_core::Dataset {
            title: "Source".into(), sample_rate: 1024., channel_names: vec!["ai0".into()],
            values: vec![(0..256).map(|n| (f64::from(n) * 0.2).sin()).collect()],
            units: vec!["V".into()], metadata: Default::default(),
        };
        std::fs::write(&sample, serde_json::to_vec(&data).unwrap()).unwrap();
        for (case, (deleted_indices, expected)) in [
            (vec![0], "2/2/1/1"),
            (vec![1], "2/2/1/1"),
            (vec![0, 1], "2/2/0/2"),
        ].into_iter().enumerate() {
            let ctx = egui::Context::default();
            let mut app = VnaEguiApp::new_with_context(&ctx, Options {
                product: Product::Analysis, startup_path: None, workspace_path: None,
                startup_measurement_stdin: false, startup_acquisition: None,
                smoke_ms: None, report: None, window_size: None,
            }, Instant::now());
            let wait_for_datasets = |app: &mut VnaEguiApp, count| {
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    app.sync_snapshot();
                    if !app.snapshot.busy && app.snapshot.datasets.len() == count { return; }
                    assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            app.load_user_paths(vec![sample.clone(), sample.clone()]);
            wait_for_datasets(&mut app, 2);
            let keys = app.snapshot.datasets.iter().map(|entry| AnalysisChannelKey {
                dataset: entry.id, channel: entry.archived_channels()[0].clone(),
            }).collect::<Vec<_>>();
            app.analysis_selection.restore(Some(keys));
            app.plot_selected_analysis_channels();
            let count = |app: &mut VnaEguiApp| {
                let mut bytes = Vec::new();
                app.upper.write_csv(&app.snapshot, PlotSlot::Upper, &app.visible_channels, app.dark, &mut bytes).unwrap();
                csv::Reader::from_reader(bytes.as_slice()).headers().unwrap().len() / 2
            };
            let before = count(&mut app);
            app.page = NavPage::Workspace;
            let datasets = deleted_indices.iter().map(|&index| app.snapshot.datasets[index].id).collect();
            app.runtime.request(Request::DeleteAnalysisSources { datasets, tables: Vec::new() });
            wait_for_datasets(&mut app, 2 - deleted_indices.len());
            app.page = NavPage::MainPlots;
            let retained = count(&mut app);
            let remaining = app.analysis_selection.keys.as_ref().map_or(0, Vec::len);
            app.plot_selected_analysis_channels();
            let after = count(&mut app);
            let observed = format!("{before}/{retained}/{remaining}/{after}");
            assert_eq!(observed, expected);
            println!("delete_redraw({case})={observed}");
        }
        std::fs::remove_file(sample).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn analysis_file_prompt_imports_the_selected_data_type() {
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        }, Instant::now());
        let path = std::env::temp_dir().join(format!("vna-import-type-{}.csv", std::process::id()));
        std::fs::write(&path, "1,-20\n2,0\n3,20\n").unwrap();
        app.choose_analysis_import(vec![path.clone()]);
        assert_eq!(app.analysis_import_prompt.as_ref().unwrap().1, AnalysisKind::Auto);
        let paint = |app: &mut VnaEguiApp, events| ctx.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
            events, ..Default::default()
        }, |ctx| app.render_analysis_import_prompt(ctx));
        let click = |app: &mut VnaEguiApp, label| {
            paint(app, vec![]);
            let rendered = paint(app, vec![]);
            let pos = crate::plot::tests::shape_label(&rendered.shapes, label).unwrap();
            let mouse = |pressed| egui::Event::PointerButton { pos, pressed,
                button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
            paint(app, vec![egui::Event::PointerMoved(pos), mouse(true)]);
            paint(app, vec![mouse(false)]);
        };
        click(&mut app, "取消");
        assert!(app.analysis_import_prompt.is_none() && app.runtime.snapshot().tables.is_empty());
        app.choose_analysis_import(vec![path.clone()]);
        click(&mut app, "传递率数据");
        assert_eq!(app.analysis_import_prompt.as_ref().unwrap().1, AnalysisKind::Transfer);
        click(&mut app, "导入");
        let deadline = Instant::now() + Duration::from_secs(8);
        let snapshot = loop {
            let snapshot = app.runtime.snapshot();
            if !snapshot.busy && snapshot.load_report.as_ref().is_some_and(|report| report.finished) {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "{}", snapshot.status);
            std::thread::sleep(Duration::from_millis(10));
        };
        std::fs::remove_file(path).unwrap();
        assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
        let table = &snapshot.tables[0].imported.0;
        assert_eq!(table.kind, vna_formats::external_import::Kind::Frf);
        assert_eq!(table.options.as_ref().unwrap().analysis_kind, Some(AnalysisKind::Transfer));
        assert!(!table.curves[0].has_transfer_phase());
    }

    #[test]
    fn analysis_file_import_applies_transfer_axes_in_the_lower_plot() {
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        }, Instant::now());
        let directory = std::env::temp_dir().join(format!("vna-transfer-axes-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        for (index, metadata) in [
            "# plot_kind=transfer\n",
            "# plot_kind=unknown\n# title=Trans\n",
            "# plot_kind=transfer\n# log_x=false\n# log_y=false\n",
        ].into_iter().enumerate() {
            let path = directory.join(format!("plot-{index}.csv"));
            std::fs::write(&path, format!("# python_vna_plot_export=1\n{metadata}Response_x,Response_y\n1,-20\n10,0\n100,20\n")).unwrap();
            app.runtime.request(Request::LoadAnalysisFiles { paths: vec![path.clone()], kind: AnalysisKind::Auto });
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && app.snapshot.tables.len() == index + 1 { break; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(app.lower.trace, TraceKind::Frf);
            assert_eq!(app.lower.value_mode, ValueMode::Db);
            assert_eq!(app.lower.log_axes(), [true, false]);
            assert_eq!(app.snapshot.plot_curves(PlotSlot::Lower).len(), 1);
            let mut csv = Vec::new();
            app.lower.write_csv(&app.snapshot, PlotSlot::Lower, &app.visible_channels, app.dark, &mut csv).unwrap();
            let points = csv::Reader::from_reader(csv.as_slice()).records()
                .map(|row| row.unwrap().iter().map(|value| value.parse::<f64>().unwrap()).collect::<Vec<_>>())
                .collect::<Vec<_>>();
            assert_eq!(points, [vec![1., -20.], vec![10., 0.], vec![100., 20.]]);
            std::fs::remove_file(path).unwrap();
        }
        let old_export = directory.join("Trans.csv");
        std::fs::write(&old_export, "Response_x (kHz),Response_y\n0.001,-20\n0.01,0\n0.1,20\n").unwrap();
        let imported = vna_formats::external_import::load(&old_export,
            &vna_formats::external_import::Options { analysis_kind: Some(AnalysisKind::Auto), ..Default::default() },
            &std::sync::atomic::AtomicBool::new(false)).unwrap();
        assert_eq!(imported.curves[0].trace, TraceKind::Frf);
        assert_eq!(imported.curves[0].data.axis(), [1., 10., 100.]);
        std::fs::remove_file(old_export).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn analysis_plot_switches_from_imported_xy_to_time_without_using_lissajous() {
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        }, Instant::now());
        let wait = |app: &mut VnaEguiApp, ready: fn(&Snapshot) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && ready(&app.snapshot) { break; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let base = std::env::temp_dir().join(format!("vna-plot-source-type-{}", std::process::id()));
        let xy = base.with_extension("csv");
        let time = base.with_extension("txt");
        std::fs::write(&xy, "Frequency,Signal\n1,4\n2,15\n5,7\n").unwrap();
        std::fs::write(&time, "0 2\n0.01 4\n0.02 1\n").unwrap();
        app.runtime.request(Request::LoadAnalysisFiles { paths: vec![xy.clone()], kind: AnalysisKind::Auto });
        wait(&mut app, |snapshot| snapshot.active_table.is_some());
        assert_eq!(app.upper.trace, TraceKind::Xy);
        assert!(!app.upper.channel_plane());
        let display = app.current_display();
        app.apply_display(&display, true);
        assert!(!app.upper.channel_plane());
        let mut csv = Vec::new();
        app.upper.write_csv(&app.snapshot, PlotSlot::Upper, &app.visible_channels, app.dark, &mut csv).unwrap();
        let points = csv::Reader::from_reader(csv.as_slice()).records()
            .map(|row| row.unwrap().iter().map(|value| value.parse::<f64>().unwrap()).collect::<Vec<_>>())
            .collect::<Vec<_>>();
        assert_eq!(points, [vec![1., 4.], vec![2., 15.], vec![5., 7.]]);
        let paint = |app: &mut VnaEguiApp, events| {
            ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events, ..Default::default()
            }, |ctx| { app.render_main_area(ctx, Palette::of(false), false); }).shapes
        };
        paint(&mut app, vec![]);
        let painted = paint(&mut app, vec![]);
        assert!(plot::tests::shape_label(&painted, "XY 曲线").is_some());
        assert!(plot::tests::shape_label(&painted, "XY 李萨如").is_none());
        app.runtime.request(Request::LoadAnalysisFiles { paths: vec![time.clone()], kind: AnalysisKind::Auto });
        wait(&mut app, |snapshot| snapshot.active_dataset.is_some());
        assert_eq!(app.upper.trace, TraceKind::Time);
        assert!(!app.upper.channel_plane());
        assert_eq!(app.current_display().bottom, TraceKind::Psd);
        let click = |app: &mut VnaEguiApp, label| {
            let pos = plot::tests::shape_label(&paint(app, vec![]), label).unwrap();
            let button = |pressed| egui::Event::PointerButton { pos, pressed,
                button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
            paint(app, vec![egui::Event::PointerMoved(pos), button(true)]);
            paint(app, vec![button(false)]);
        };
        click(&mut app, "Time");
        click(&mut app, "CumPSD");
        assert_eq!(app.upper.trace, TraceKind::Cumulative);
        app.sync_snapshot();
        assert_eq!(app.upper.trace, TraceKind::Cumulative);
        std::fs::remove_file(xy).unwrap();
        std::fs::remove_file(time).unwrap();
    }

    #[test]
    fn analysis_channel_selection_combines_two_sources_and_reopens_without_the_original_files() {
        fn wait_for(app: &mut VnaEguiApp, ready: impl Fn(&Snapshot) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && ready(&app.snapshot) { return; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let ctx = egui::Context::default();
        let startup = || Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup(), Instant::now());
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("vna-series-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let paths = [dir.join("before.json"), dir.join("after.json")];
        for (index, path) in paths.iter().enumerate() {
            let data = vna_core::Dataset {
                title: format!("测点 {index}"),
                sample_rate: 64. * (index + 1) as f64,
                channel_names: vec!["ai0".into(), "ai1".into()],
                values: (1..=2).map(|channel| {
                    (0..256).map(|n| (0.2 * n as f64).sin() * (index + channel) as f64).collect()
                }).collect(),
                units: vec!["V".into(), "V".into()],
                metadata: (index == 1).then(|| ("notes".into(), serde_json::json!("第二工况")))
                    .into_iter().collect(),
            };
            std::fs::write(path, serde_json::to_vec(&data).unwrap()).unwrap();
        }
        app.load_user_paths(paths.to_vec());
        wait_for(&mut app, |snapshot| snapshot.datasets.len() == 2);
        assert_eq!(app.analysis_selection.keys, Some(Vec::new()));
        assert!(plot::collect_series(&app.snapshot, &app.upper, PlotSlot::Upper, &[], false).0.is_empty());
        let rows = analysis_series::rows(&app.snapshot.datasets);
        let ordered: Vec<_> = rows.iter().map(|row| row.key.clone()).collect();
        assert_eq!(rows.iter().map(|row| row.label.as_str()).collect::<Vec<_>>(),
            ["before.json+ch1", "before.json+ch2", "after.json+ch1", "after.json+ch2"]);

        let preview = app.analysis_readme().unwrap();
        assert!(preview.has_preview());
        assert_eq!(preview.text(), "第二工况");
        app.analysis_selection.click(&ordered, 0, egui::Modifiers::NONE, &[]);
        assert!(!app.analysis_readme().unwrap().has_preview());
        app.show_readme_panel = true;
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.render_inspector(ctx, Palette::of(false)));
        assert!(!app.show_readme_panel);
        app.analysis_selection.click(&ordered, 2, egui::Modifiers::SHIFT, &[]);
        assert_eq!(app.analysis_selection.keys.as_ref().unwrap().len(), 3);
        app.analysis_selection.click(&ordered, 1, egui::Modifiers::COMMAND, &[]);
        assert_eq!(app.analysis_selection.keys.as_ref().unwrap().len(), 2);
        app.analysis_selection.restore(Some(Vec::new()));
        let paint = |app: &mut VnaEguiApp, events, modifiers| ctx.run(egui::RawInput {
            events, modifiers,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
            ..Default::default()
        }, |ctx| app.render_inspector(ctx, Palette::of(false))).shapes;
        let normal = egui::Modifiers::NONE;
        let control = egui::Modifiers { ctrl: true, command: true, ..normal };
        let shapes = paint(&mut app, vec![], normal);
        let first_row = shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "before.json+ch1" =>
                Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).unwrap();
        let click = |pressed| egui::Event::PointerButton {
            pos: first_row, button: egui::PointerButton::Primary, pressed, modifiers: normal,
        };
        paint(&mut app, vec![egui::Event::PointerMoved(first_row), click(true)], normal);
        paint(&mut app, vec![click(false)], normal);
        let press = |app: &mut VnaEguiApp, key, modifiers| {
            paint(app, vec![egui::Event::Key {
                key, physical_key: Some(key), pressed: true, repeat: false, modifiers,
            }], modifiers);
        };
        let selected = |app: &VnaEguiApp| {
            ordered.iter().enumerate().filter_map(|(index, key)| {
                app.analysis_selection.keys.as_ref().unwrap().contains(key).then_some(index)
            }).collect::<Vec<_>>()
        };
        assert_eq!(selected(&app), [0]);
        press(&mut app, egui::Key::ArrowDown, egui::Modifiers::SHIFT);
        assert_eq!(selected(&app), [0, 1]);
        press(&mut app, egui::Key::ArrowDown, control);
        assert_eq!(selected(&app), [0, 1]);
        press(&mut app, egui::Key::Space, control);
        assert_eq!(selected(&app), [0, 1, 2]);
        press(&mut app, egui::Key::A, control);
        assert_eq!(selected(&app), [0, 1, 2, 3]);
        press(&mut app, egui::Key::Home, normal);
        assert_eq!(selected(&app), [0]);
        press(&mut app, egui::Key::ArrowDown, control);
        press(&mut app, egui::Key::ArrowDown, control);
        press(&mut app, egui::Key::Space, control);
        assert_eq!(selected(&app), [0, 2]);
        let plot = |app: &VnaEguiApp| plot::collect_series(&app.snapshot, &app.upper, PlotSlot::Upper, &[], false).0;
        let curves = plot(&app);
        assert_eq!(curves.iter().map(|curve| curve.label.as_str()).collect::<Vec<_>>(), ["before.json+ch1", "after.json+ch1"]);
        assert_ne!(curves[0].key, curves[1].key);
        assert!((curves[1].y[20] - 2. * curves[0].y[20]).abs() < 1e-12);

        app.analysis_opts.sample_start = 64;
        app.analysis_opts.sample_end = Some(129);
        app.analysis_redraw = Some(AnalysisRedraw::Immediate);
        app.submit_analysis_redraw(Instant::now(), false);
        wait_for(&mut app, |snapshot| snapshot.datasets.iter().all(|entry| entry.options.sample_start > 0));
        let curves = plot(&app);
        assert_eq!([curves[0].x[0], curves[1].x[0]], [0.5, 0.5]);
        assert_eq!([curves[0].x.len(), curves[1].x.len()], [33, 65]);

        let transfer = |app: &VnaEguiApp| {
            plot::collect_series(&app.snapshot, &app.third, PlotSlot::Third, &[], false).0
        };
        let paired = |snapshot: &Snapshot, keys: &[AnalysisChannelKey]| {
            snapshot.selected_transfer_input(keys)
                .is_some_and(|input| snapshot.selected_transfer(&input).flatten().is_some())
        };
        let mut keys = app.upper.analysis_channels.as_deref().unwrap().to_vec();
        keys.reverse();
        app.set_plotted_analysis_channels(Some(keys.clone()));
        assert!(transfer(&app).is_empty());
        app.request_selected_transfer();
        wait_for(&mut app, |snapshot| paired(snapshot, &keys));
        let frf = transfer(&app);
        assert_eq!(frf.len(), 1);
        assert_eq!(frf[0].label, "after.json+ch1 / before.json+ch1");
        assert_eq!(frf[0].x.len(), 16);
        // Python's AnalysisWorkbench alignment followed by scipy.signal Welch on the same slices.
        let expected = [-1.6778589291593324, 11.382703804114932, 41.318811225846105, 23.967023792504285, 18.937718270273404];
        for (index, expected) in expected.into_iter().enumerate() {
            assert!((frf[0].x[index] - (index + 1) as f64 * 64. / 33.).abs() < 1e-12);
            assert!((frf[0].y[index] - expected).abs() < 1e-10, "{index}: {}", frf[0].y[index]);
        }
        let mut transfer_csv = Vec::new();
        app.third.write_csv(&app.snapshot, PlotSlot::Third, &[], false, &mut transfer_csv).unwrap();
        let mut exported = csv::Reader::from_reader(transfer_csv.as_slice());
        assert!(exported.headers().unwrap().iter().all(|field| field.contains(&frf[0].label)));
        let first = exported.records().next().unwrap().unwrap();
        assert!((first[1].parse::<f64>().unwrap() - frf[0].y[0]).abs() < 1e-10);

        app.analysis_selection.restore(Some(Vec::new()));
        app.plot_selected_analysis_channels();
        let mut csv = Vec::new();
        app.upper.write_csv(&app.snapshot, PlotSlot::Upper, &[], false, &mut csv).unwrap();
        let headers = String::from_utf8(csv).unwrap().lines().next().unwrap().to_owned();
        assert!(headers.contains("before.json+ch1") && headers.contains("after.json+ch1"), "{headers}");
        let project = dir.join("comparison.vnaproject");
        app.runtime.request(Request::SaveProject { path: project.clone(), display: app.current_display(), modal_draft: None });
        wait_for(&mut app, |_| project.is_file());
        for path in paths { std::fs::remove_file(path).unwrap(); }

        let mut reopened = VnaEguiApp::new_with_context(&ctx, startup(), Instant::now());
        reopened.runtime.request(Request::Load { path: project.clone() });
        wait_for(&mut reopened, |snapshot| snapshot.project_display.is_some());
        assert_eq!(reopened.analysis_selection.keys, Some(Vec::new()));
        assert_eq!(reopened.upper.analysis_channels, app.upper.analysis_channels);
        let mut before_third_view = reopened.current_display();
        before_third_view.analysis_third = None;
        reopened.apply_display(&before_third_view, true);
        assert_eq!(reopened.third.analysis_channels, reopened.upper.analysis_channels);
        assert_eq!(plot(&reopened)[0].y, curves[0].y);
        assert_eq!(plot(&reopened)[1].y, curves[1].y);
        reopened.request_selected_transfer();
        wait_for(&mut reopened, |snapshot| paired(snapshot, &keys));
        assert_eq!(transfer(&reopened)[0].y, frf[0].y);
        reopened.change_analysis_scale(2.5);
        assert!((transfer(&reopened)[0].y[3] - frf[0].y[3] - 20. * 2.5_f64.log10()).abs() < 1e-10);

        // Mixed VNA sources retain their individual stored transfer functions.
        use vna_core::workspace::{CurveData, WorkspaceCurve};
        for (index, entry) in reopened.snapshot.datasets.iter_mut().enumerate() {
            let id = index as u64 + 100;
            entry.vna_curves.push(id);
            let values = vec![Some(num_complex::Complex64::new(index as f64 + 2., 0.)); 3];
            let mut curve = WorkspaceCurve { id, name: "存档 FRF".into(), trace: TraceKind::Frf, unit: "V/V".into(),
                data: CurveData::Complex { x: vec![1., 2., 3.], y: values },
                provenance: Default::default(), nonpositive_clipped: false };
            curve.provenance.metadata.insert("vna_channel".into(), "ai0".into());
            Arc::make_mut(&mut reopened.snapshot.workspace).curves.push(curve);
        }
        assert!(reopened.snapshot.selected_transfer_input(&keys).is_none());
        let archived = transfer(&reopened);
        assert_eq!(archived.len(), 2);
        assert_eq!(archived[0].x, [1., 2., 3.]);
        assert!((archived[0].y[0] - 20. * 5_f64.log10()).abs() < 1e-10);
        assert!((archived[1].y[0] - 20. * 7.5_f64.log10()).abs() < 1e-10);
        std::fs::remove_file(project).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn main_time_pair_transfer_matches_reference_at_both_sizes() {
        use std::fmt::Write;

        let directory = std::env::temp_dir().join(format!("vna-time-pair-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("time-pair.csv");
        let mut csv = String::from("Time,Ref,Resp\n");
        for index in 0..256 {
            let reference = index * index % 173 - 86;
            let response = 2 * reference + index * 17 % 31 - 15;
            writeln!(csv, "{},{reference},{response}", index as f64 / 256.).unwrap();
        }
        std::fs::write(&path, csv).unwrap();
        for (width, height) in [(960, 600), (1366, 768)] {
            let ctx = egui::Context::default();
            let mut app = VnaEguiApp::new_with_context(&ctx, Options {
                product: Product::Analysis, startup_path: None, workspace_path: None,
                startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
                report: None, window_size: Some((width, height)),
            }, Instant::now());
            app.startup_default_pending = false;
            app.load_user_paths(vec![path.clone()]);
            let paint = |app: &mut VnaEguiApp| {
                app.sync_snapshot();
                app.submit_analysis_redraw(Instant::now(), false);
                app.request_selected_transfer();
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32))),
                    ..Default::default()
                };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(2.);
                let _ = ctx.run(input, |ctx| {
                    let p = Palette::of(app.dark);
                    app.render_top_bar(ctx, p);
                    app.render_bottom_bar(ctx, p);
                    app.render_nav_rail(ctx, p);
                    app.render_inspector(ctx, p);
                    app.render_main_area(ctx, p, false);
                });
            };
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                paint(&mut app);
                if !app.snapshot.busy && app.snapshot.datasets.len() == 1 {
                    let rows = analysis_series::rows(&app.snapshot.datasets);
                    let keys: Vec<_> = rows.into_iter().map(|row| row.key).collect();
                    assert_eq!(keys.len(), 2);
                    app.analysis_selection.click(&keys, 1, egui::Modifiers::NONE, &[]);
                    app.analysis_selection.click(&keys, 0, egui::Modifiers::COMMAND, &[]);
                    app.plot_selected_analysis_channels();
                    break;
                }
                assert!(Instant::now() < deadline, "{:?}", app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
            loop {
                paint(&mut app);
                let curves = plot::collect_series(&app.snapshot, &app.third, PlotSlot::Third, &[], app.dark).0;
                if let [curve] = curves.as_slice() {
                    assert_eq!(curve.label, "time-pair.csv+ch2 / time-pair.csv+ch1");
                    assert_eq!(curve.x.len(), 128);
                    let fingerprint: String = curve.x.iter().zip(&curve.y)
                        .map(|(x, y)| format!("{x:.6},{y:.6}")).collect::<Vec<_>>().join("|");
                    let mut csv = Vec::new();
                    app.third.write_csv(&app.snapshot, PlotSlot::Third, &[], app.dark, &mut csv).unwrap();
                    let records = csv::Reader::from_reader(csv.as_slice()).records().collect::<Result<Vec<_>, _>>().unwrap();
                    assert_eq!(records.len(), curve.x.len());
                    for (record, (x, y)) in records.iter().zip(curve.x.iter().zip(&curve.y)) {
                        assert_eq!(record[0].parse::<f64>().unwrap(), *x);
                        assert!((record[1].parse::<f64>().unwrap() - y).abs() < 1e-8);
                    }
                    let bounds = app.third.drawn_bounds().map(Option::unwrap)
                        .into_iter().flatten().map(|value| format!("{value:.6}"))
                        .collect::<Vec<_>>().join(",");
                    let rects = [&app.upper, &app.lower, &app.third].map(|panel| panel.smoke_report(&[])["data_rect"].clone());
                    let widths = rects.each_ref().map(|rect| rect[2].as_f64().unwrap() - rect[0].as_f64().unwrap());
                    assert!(widths.iter().all(|plot_width| *plot_width >= f64::from(width) - 606.5));
                    assert!(widths.iter().all(|plot_width| (plot_width - widths[0]).abs() < 1.), "{rects:?}");
                    let reference_height = if width == 960 { 90.2 } else { 146.2 };
                    let heights = rects.each_ref().map(|rect| rect[3].as_f64().unwrap() - rect[1].as_f64().unwrap());
                    assert!(heights.iter().all(|height| *height >= reference_height), "{rects:?}");
                    assert!(heights.iter().all(|height| (height - heights[0]).abs() < 1.0), "{rects:?}");
                    println!("time_pair_geometry_{width}x{height}={rects:?}");
                    println!("time_pair_{width}x{height}={};{bounds};{fingerprint}", curve.label);
                    break;
                }
                assert!(Instant::now() < deadline, "{:?}", app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn analysis_main_plots_collapse_and_expand_remaining_heights() {
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((1366, 768)),
        }, Instant::now());
        app.startup_default_pending = false;
        let paint_heights = |app: &mut VnaEguiApp| -> [f32; 3] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1366., 768.))),
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                let p = Palette::of(app.dark);
                app.render_top_bar(ctx, p);
                app.render_bottom_bar(ctx, p);
                app.render_nav_rail(ctx, p);
                app.render_inspector(ctx, p);
                app.render_main_area(ctx, p, false);
            });
            [&app.upper, &app.lower, &app.third].map(|panel| {
                let r = panel.smoke_report(&[])["data_rect"].clone();
                (r[3].as_f64().unwrap() - r[1].as_f64().unwrap()) as f32
            })
        };
        let three = paint_heights(&mut app);
        assert!((three[0] - three[1]).abs() <= 1.0 && (three[0] - three[2]).abs() <= 1.0, "{three:?}");
        app.analysis_plot_open = [true, true, false];
        let two = paint_heights(&mut app);
        assert!(two[0] > three[0] + 60. && (two[0] - two[1]).abs() <= 1.0, "two={two:?}, three={three:?}");
        app.analysis_plot_open = [true, false, false];
        let one = paint_heights(&mut app);
        assert!(one[0] > two[0] + 150., "one={one:?}, two={two:?}");
    }

    #[test]
    fn legacy_display_keeps_fft_plane_and_log_psd_independent() {
        use vna_core::traces::XAxisUnit;
        use vna_formats::legacy_vna::{LegacyDisplay, LegacyPanel};

        let fft = LegacyPanel {
            trace: TraceKind::Fft,
            value_mode: Some(ValueMode::Imag),
            log_axes: [true, true],
            x_unit: XAxisUnit::Native,
            xy_channel: Some("ai2".into()),
            xy_x_mode: Some(ValueMode::Real),
            x: Some([-2., 3.]),
            y: Some([-4., 5.]),
            history: Default::default(),
            original_display_units: true,
            channels: Some(vec!["ai0".into()]),
            reference: None,
            integration_index: 1,
            window_correction: Some(true),
        };
        let psd = LegacyPanel {
            trace: TraceKind::Psd,
            value_mode: Some(ValueMode::Power),
            x_unit: XAxisUnit::Kilohertz,
            xy_channel: None,
            xy_x_mode: None,
            x: Some([0.01, 1.]),
            y: Some([0.0001, 0.01]),
            channels: Some(vec!["ai3".into()]),
            reference: Some("ai1".into()),
            window_correction: Some(false),
            ..fft.clone()
        };
        let display = display_from_legacy(LegacyDisplay { panels: [Some(fft), Some(psd)], single: false }, true);
        assert!(display.dark && !display.single_plot);
        assert_eq!((display.top, display.bottom), (TraceKind::Fft, TraceKind::Psd));
        let [top, bottom] = &display.views;
        assert!(top.fft_channel_plane && !bottom.fft_channel_plane);
        assert_eq!(top.xy_channel.as_deref(), Some("ai2"));
        assert_eq!(top.log_axes, [false, false]);
        assert_eq!(top.x, Some([-2., 3.]));
        assert_eq!(top.y, Some([-4., 5.]));
        assert_eq!(top.channel_selection, Some(vec!["ai0".into()]));
        assert_eq!(top.legacy_window_correction, Some(true));
        assert_eq!(bottom.log_axes, [true, true]);
        assert_eq!(bottom.x_unit, XAxisUnit::Kilohertz);
        assert_eq!(bottom.x, Some([-2., 0.]));
        assert_eq!(bottom.y, Some([-4., -2.]));
        assert_eq!(bottom.channel_selection, Some(vec!["ai3".into()]));
        assert_eq!(bottom.vna_reference.as_deref(), Some("ai1"));
        assert_eq!(bottom.legacy_window_correction, Some(false));
        assert!(display.views.iter().all(|view| view.show_vna_spectra && view.legacy_display_units));
    }

    #[test]
    fn log_plot_uses_time_axis_and_preserves_view_for_the_same_source() {
        let log = LogPlot { source: "axis-log".into(), options: Default::default(), curves: Vec::new() };
        let mut panel = PlotPanelState::new("lower", "下图", TraceKind::Psd);
        panel.log_x = true;
        sync_log_plot(&mut panel, None, Some(&log));
        assert_eq!(panel.trace, TraceKind::Time);
        assert_eq!(panel.log_axes(), [false, false]);
        let view = [Some([1., 2.]), Some([3., 4.])];
        panel.restore_ranges(view);
        sync_log_plot(&mut panel, Some(&log), Some(&log));
        assert_eq!(panel.ranges(), view);
        let new_log = LogPlot { source: "second-log".into(), ..log.clone() };
        sync_log_plot(&mut panel, Some(&log), Some(&new_log));
        assert_eq!(panel.ranges(), [None, None]);
    }

    #[test]
    fn hold_accumulates_only_successful_replots_and_off_replaces_history() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        let id = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("vna-hold-{}-{id}.json", std::process::id()));
        let values: Vec<_> = (0..256).map(|i| ((i as f64) / 10.).sin()).collect();
        let dataset = serde_json::json!({
            "title": "Hold test", "sample_rate": 1024., "channel_names": ["ai0"], "values": [values], "units": ["V"],
        });
        std::fs::write(&path, serde_json::to_vec(&dataset).unwrap()).unwrap();
        app.runtime.request(Request::Load { path: path.clone() });

        fn wait_for(app: &mut VnaEguiApp, done: impl Fn(&Snapshot) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(4);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && done(&app.snapshot) { return; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        let paint = |app: &mut VnaEguiApp| {
            let _ = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    plot::render_plot_panel_analysis_style(ui, &mut app.upper, &app.snapshot, PlotSlot::Upper,
                        &app.visible_channels, Palette::of(false), 300., None, false, &mut None);
                });
            });
        };
        wait_for(&mut app, |snapshot| snapshot.analysis.is_some());
        std::fs::remove_file(path).unwrap();
        paint(&mut app);
        app.analysis_hold_plots = true;
        let mut options = app.analysis_opts.clone();
        options.sample_start = usize::MAX;
        app.runtime.request(Request::Analyze { options: options.clone() });
        wait_for(&mut app, |snapshot| snapshot.error.is_some());
        assert!(app.upper.held_curves.is_empty());
        assert_eq!(app.upper.smoke_report(&[])["series_points"], serde_json::json!([256]));

        let submit_at = Instant::now() + Duration::from_millis(180);
        app.analysis_opts.sample_start = 16;
        app.analysis_redraw = Some(AnalysisRedraw::AfterEdit(submit_at));
        app.submit_analysis_redraw(submit_at - Duration::from_millis(1), false);
        app.analysis_opts.sample_start = 32;
        app.submit_analysis_redraw(submit_at, true);
        assert!(app.analysis_redraw.is_some());
        assert_eq!(app.snapshot.analysis.as_ref().unwrap().start_sample, 0);
        app.submit_analysis_redraw(submit_at, false);
        assert!(app.analysis_redraw.is_none());
        wait_for(&mut app, |snapshot| snapshot.analysis.as_ref().is_some_and(|result| result.start_sample == 32));
        paint(&mut app);
        assert_eq!(app.upper.held_curves.len(), 1);
        assert_eq!(app.upper.smoke_report(&[])["series_points"], serde_json::json!([256, 224]));
        assert_eq!(app.current_display().views[0].held_curves[0].y[1], Some(values[1]));

        app.analysis_hold_plots = false;
        assert_eq!(app.upper.held_curves.len(), 1);
        options.sample_start = 64;
        app.runtime.request(Request::Analyze { options });
        wait_for(&mut app, |snapshot| snapshot.analysis.as_ref().is_some_and(|result| result.start_sample == 64));
        paint(&mut app);
        assert!(app.upper.held_curves.is_empty());
        assert_eq!(app.upper.smoke_report(&[])["series_points"], serde_json::json!([192]));

        app.analysis_hold_plots = true;
        app.change_analysis_scale(2.5);
        let mut csv = Vec::new();
        app.upper.write_csv(&app.snapshot, PlotSlot::Upper, &app.visible_channels, false, &mut csv).unwrap();
        let mut csv = csv::Reader::from_reader(csv.as_slice());
        let row = csv.records().next().unwrap().unwrap();
        assert!((row[1].parse::<f64>().unwrap() - values[64]).abs() < 1e-12);
        assert!((row[3].parse::<f64>().unwrap() - 2.5 * values[64]).abs() < 1e-12);
        assert_eq!(app.snapshot.dataset.as_ref().unwrap().values[0], values);

        use vna_core::workspace::{CurveData, WorkspaceCurve};
        let mut archived = app.snapshot.clone();
        archived.datasets[0].vna_curves.push(99);
        let mut curve = WorkspaceCurve {
            id: 99, name: "存档 PSD".into(), trace: TraceKind::Psd, unit: "V".into(),
            data: CurveData::Real { x: vec![1., 2.], y: vec![Some(4.), Some(8.)] },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        curve.provenance.metadata.insert("vna_channel".into(), "ai0".into());
        Arc::make_mut(&mut archived.workspace).curves.push(curve);
        app.lower.show_vna_spectra = true;
        let (scaled, ..) = plot::collect_series(&archived, &app.lower, PlotSlot::Lower, &[true], false);
        assert_eq!(scaled[0].x, [1., 2.]);
        assert_eq!(scaled[0].y, [25., 50.]);
        let CurveData::Real { y, .. } = &archived.workspace.curves.last().unwrap().data else { panic!() };
        assert_eq!(y.as_slice(), [Some(4.), Some(8.)]);

        app.analysis_selection.restore(Some(Vec::new()));
        app.plot_current_analysis();
        assert_eq!(app.status_toast.as_deref(), Some("No channels selected"));
        assert!(app.analysis_redraw.is_none());
        assert!(!app.upper.cleared);
        app.analysis_selection.restore(None);
        app.analysis_opts.sample_start = 80;
        app.plot_current_analysis();
        app.submit_analysis_redraw(Instant::now(), false);
        app.clear_analysis_plots();
        wait_for(&mut app, |snapshot| snapshot.analysis.as_ref().is_some_and(|result| result.start_sample == 80));
        paint(&mut app);
        assert!([&app.upper, &app.lower, &app.third].iter().all(|panel| panel.cleared));
        assert!(app.upper.held_curves.is_empty());
        app.plot_current_analysis();
        app.submit_analysis_redraw(Instant::now(), false);
        wait_for(&mut app, |snapshot| snapshot.analysis.as_ref().is_some_and(|result| result.start_sample == 80));
        paint(&mut app);
        assert!(!app.upper.cleared);
        assert_eq!(app.upper.smoke_report(&[])["series_points"], serde_json::json!([176]));
    }

    #[test]
    fn changing_main_trace_after_clear_replots_only_with_a_selected_channel() {
        let sample = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dsa/vna/sample.vna");
        for [width, height] in [[960, 600], [1366, 768]] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(2.);
            let mut app = VnaEguiApp::new_with_context(&ctx, Options {
                product: Product::Analysis, startup_path: Some(sample.clone()), workspace_path: None,
                startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
                report: None, window_size: None,
            }, Instant::now());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && app.snapshot.analysis.is_some() { break; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
            let rows = analysis_series::rows(&app.snapshot.datasets);
            let first = rows[0].key.clone();
            let second = rows[1].key.clone();
            let paint = |app: &mut VnaEguiApp, events| {
                ctx.run(egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO,
                        egui::vec2(width as f32, height as f32))),
                    ..Default::default()
                }, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.render_main_plots(ui, Palette::of(false));
                    });
                }).shapes
            };
            let click = |app: &mut VnaEguiApp, label| {
                let pos = paint(app, vec![]).iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label =>
                        Some(text.pos + text.galley.size() / 2.),
                    _ => None,
                }).unwrap_or_else(|| panic!("missing trace label {label}"));
                let event = |pressed| egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                };
                paint(app, vec![egui::Event::PointerMoved(pos), event(true)]);
                paint(app, vec![event(false)]);
            };
            let counts = |app: &VnaEguiApp| [&app.upper, &app.lower, &app.third].map(|panel| {
                panel.smoke_report(&[])["series_points"].as_array().unwrap().len()
            });
            let status_labels = |app: &mut VnaEguiApp| {
                ctx.run(egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO, egui::vec2(width as f32, height as f32),
                    )),
                    ..Default::default()
                }, |ctx| app.render_bottom_bar(ctx, Palette::of(false))).shapes.into_iter()
                    .filter_map(|shape| match shape.shape {
                        egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            let report_bounds = |axis, bounds: [f64; 2]| {
                println!("main_{axis}_{width}x{height}={:.9},{:.9}", bounds[0], bounds[1]);
            };
            assert_eq!(app.analysis_selection.keys.as_deref(), Some(&[][..]));
            let startup_labels = status_labels(&mut app);
            assert!(startup_labels.iter().any(|label| label == "已加载启动文件：1 个"), "{startup_labels:?}");
            assert!(startup_labels.iter().all(|label| !label.contains("累计样本")), "{startup_labels:?}");
            paint(&mut app, vec![]);
            assert_eq!(counts(&app), [0, 0, 0]);
            report_bounds("empty_time", app.upper.drawn_bounds()[0].unwrap());
            app.lower.labels.x = Some("Test axis".into());
            paint(&mut app, vec![]);
            let areas = [&app.upper, &app.lower, &app.third].map(|panel| {
                panel.smoke_report(&[])["data_rect"].as_array().unwrap().iter()
                    .map(|coordinate| coordinate.as_f64().unwrap()).collect::<Vec<_>>()
            });
            assert!(areas[1..].iter().all(|area| {
                (area[0] - areas[0][0]).abs() <= 0.5
                    && (area[2] - areas[0][2]).abs() <= 0.5
                    && ((area[3] - area[1]) - (areas[0][3] - areas[0][1])).abs() <= 0.5
            }), "one custom axis title affected plot alignment: {areas:?}");
            app.lower.labels.x = None;
            app.plot_current_analysis();
            assert!(app.analysis_redraw.is_none());
            app.analysis_selection.restore(Some(vec![first.clone()]));
            app.clear_analysis_plots();
            click(&mut app, "Time");
            click(&mut app, "CumPSD");
            assert_eq!(app.upper.trace, TraceKind::Cumulative);
            assert!(matches!(app.analysis_redraw, Some(AnalysisRedraw::Immediate)));
            app.submit_analysis_redraw(Instant::now(), false);
            let plotted = paint(&mut app, vec![]);
            assert!(plotted.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Trans (no valid data)"
            )));
            let with_selection = counts(&app);
            assert_eq!(with_selection, [1, 1, 0]);
            let data_before_refresh = app.snapshot.status.clone();
            app.foundation_state.sync_background(
                &app.snapshot, &app.runtime, Palette::of(false), false, &mut app.status_toast,
            );
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && app.snapshot.foundation_report.is_some() { break; }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(app.snapshot.status, data_before_refresh);
            let selected_labels = status_labels(&mut app);
            assert!(selected_labels.iter().any(|label| label == "Plotted 1 selected channel(s)"), "{selected_labels:?}");
            app.analysis_selection.restore(Some(Vec::new()));
            app.clear_analysis_plots();
            click(&mut app, "CumPSD");
            click(&mut app, "Time");
            assert_eq!(app.upper.trace, TraceKind::Time);
            assert!(app.analysis_redraw.is_none());
            paint(&mut app, vec![]);
            let without_selection = counts(&app);
            assert_eq!(without_selection, [0, 0, 0]);
            println!("main_trace_after_clear_{width}x{height}={with_selection:?}/{without_selection:?}");
            app.analysis_selection.restore(Some(vec![first.clone()]));
            app.plot_selected_analysis_channels();
            theme::apply_theme(&ctx, app.dark);
            let paint_main = |app: &mut VnaEguiApp, mut events| {
                let mut shapes = Vec::new();
                for _ in 0..3 {
                    shapes = ctx.run(egui::RawInput {
                        events: std::mem::take(&mut events),
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO, egui::vec2(width as f32, height as f32),
                        )),
                        ..Default::default()
                    }, |ctx| {
                        let palette = Palette::of(app.dark);
                        app.render_top_bar(ctx, palette);
                        app.render_bottom_bar(ctx, palette);
                        app.render_nav_rail(ctx, palette);
                        app.render_inspector(ctx, palette);
                        app.render_main_area(ctx, palette, false);
                    }).shapes;
                }
                shapes
            };
            let plotted = paint_main(&mut app, vec![]);
            assert!(plot::tests::shape_label(&plotted, "Acceleration (m/s^2)").is_some(),
                "time series axis: {:?}", plot::collect_series(
                    &app.snapshot, &app.upper, PlotSlot::Upper, &app.visible_channels, false,
                ).2);
            let plot_rects = [&app.upper, &app.lower, &app.third].map(|panel| {
                panel.smoke_report(&[])["data_rect"].clone()
            });
            let size = |rect: &serde_json::Value| {
                let edge = |index: usize| rect[index].as_f64().unwrap();
                [edge(2) - edge(0), edge(3) - edge(1)]
            };
            let [time, psd, transfer] = plot_rects.each_ref().map(size);
            assert_eq!(time[0], psd[0]);
            assert_eq!(time[0], transfer[0]);
            assert!((time[1] - psd[1]).abs() <= 0.5 && (time[1] - transfer[1]).abs() <= 0.5,
                "{width}x{height}: {plot_rects:?}");
            println!("main_trace_selected_rects_{width}x{height}={plot_rects:?}");
            report_bounds("time_x", app.upper.drawn_bounds()[0].unwrap());
            report_bounds("psd_x", app.lower.drawn_bounds()[0].unwrap());

            let third = rows[2].key.clone();
            for (case, keys) in [
                ("response", vec![second.clone()]),
                ("pair", vec![first.clone(), second.clone()]),
                ("responses", vec![second.clone(), third]),
            ] {
                app.analysis_selection.restore(Some(keys));
                app.plot_selected_analysis_channels();
                let shapes = paint_main(&mut app, vec![]);
                let curves = plot::collect_series(
                    &app.snapshot, &app.third, PlotSlot::Third, &app.visible_channels, app.dark,
                ).0;
                assert_eq!(curves.len(), if case == "responses" { 2 } else { 1 });
                let signature = curves.iter().map(|curve| {
                    assert_eq!(curve.x.len(), 200);
                    assert!(curve.x.iter().all(|&x| x > 0.));
                    format!("{}:{}:{:.9}:{:.9}", curve.label, curve.x.len(), curve.x[0], curve.y[0])
                }).collect::<Vec<_>>().join("|");
                let [x, y] = app.third.drawn_bounds().map(Option::unwrap);
                let bounds = format!("{:.9},{:.9},{:.9},{:.9}", x[0], x[1], y[0], y[1]);
                let rect = &app.third.smoke_report(&[])["data_rect"];
                let edge = |index: usize| rect[index].as_f64().unwrap() as f32;
                let mut x_ticks = Vec::new();
                let mut y_ticks = Vec::new();
                for shape in shapes {
                    let egui::Shape::Text(text) = shape.shape else { continue; };
                    let label = text.galley.text();
                    let value = label.strip_suffix('k').or_else(|| label.strip_suffix('M')).unwrap_or(label);
                    if value.parse::<f64>().is_err() { continue; }
                    let center = text.pos + text.galley.size() / 2.;
                    let right = text.pos.x + text.galley.size().x;
                    if (right - edge(0)).abs() <= 1. && (edge(1)..=edge(3)).contains(&center.y) {
                        y_ticks.push(label.to_owned());
                    } else if (edge(0)..=edge(2)).contains(&center.x) && (edge(3)..=edge(3) + 16.).contains(&center.y) {
                        x_ticks.push(label.to_owned());
                    }
                }
                x_ticks.sort_unstable();
                y_ticks.sort_unstable();
                println!("transfer_{case}_{width}x{height}={signature};{bounds};{}|{}",
                    x_ticks.join(","), y_ticks.join(","));
                let mut csv = Vec::new();
                app.third.write_csv(&app.snapshot, PlotSlot::Third, &[], app.dark, &mut csv).unwrap();
                let records = csv::Reader::from_reader(csv.as_slice()).records()
                    .collect::<Result<Vec<_>, _>>().unwrap();
                assert_eq!(records.len(), 200);
                assert_eq!(records[0][0].parse::<f64>().unwrap(), 25.);
            }

            app.analysis_selection.restore(Some(vec![first, second]));
            app.plot_selected_analysis_channels();
            app.third.replace_trace(TraceKind::Coherence);
            paint_main(&mut app, vec![]);
            assert!(counts(&app)[2] > 0);
            let coherence_y = app.third.drawn_bounds()[1];
            assert_eq!(coherence_y, Some([0., 1.]));
            report_bounds("coherence_y", coherence_y.unwrap());
            app.third.restore_ranges([None, Some([0.2, 0.8])]);
            paint_main(&mut app, vec![]);
            assert_eq!(app.third.drawn_bounds()[1], Some([0.2, 0.8]));
            app.third.restore_ranges([None; 2]);
            paint_main(&mut app, vec![]);
            assert_eq!(app.third.drawn_bounds()[1], Some([0., 1.]));

            let rect = &app.third.smoke_report(&[])["data_rect"];
            let coordinate = |index: usize| rect[index].as_f64().unwrap() as f32;
            let point = egui::pos2(coordinate(0) + 60., coordinate(1) + 20.);
            let button = |pos, button, pressed| egui::Event::PointerButton {
                pos, button, pressed, modifiers: egui::Modifiers::NONE,
            };
            let menu = paint_main(&mut app, vec![
                egui::Event::PointerMoved(point),
                button(point, egui::PointerButton::Secondary, true),
                button(point, egui::PointerButton::Secondary, false),
            ]);
            let fit = plot::tests::shape_label(&menu, "自动缩放").expect("coherence plot context menu");
            paint_main(&mut app, vec![
                egui::Event::PointerMoved(fit), button(fit, egui::PointerButton::Primary, true),
            ]);
            paint_main(&mut app, vec![button(fit, egui::PointerButton::Primary, false)]);
            let fitted = app.third.drawn_bounds()[1].unwrap();
            assert!(fitted[0] > 0.9 && fitted[1] - fitted[0] < 0.1, "{fitted:?}");
            report_bounds("coherence_fit_y", fitted);

            for index in 0..plot::ALL_TRACES.len() {
                let traces = [0, 1, 2].map(|offset| {
                    plot::ALL_TRACES[(index + offset) % plot::ALL_TRACES.len()].0
                });
                for (panel, trace) in [&mut app.upper, &mut app.lower, &mut app.third]
                    .into_iter().zip(traces)
                {
                    panel.replace_trace(trace);
                }
                paint_main(&mut app, vec![]);
                let reports = [&app.upper, &app.lower, &app.third].map(|panel| panel.smoke_report(&[]));
                let first = size(&reports[0]["data_rect"]);
                for (report, trace) in reports.iter().zip(traces) {
                    let drawn = size(&report["data_rect"]);
                    assert!(drawn[0] > 300. && drawn[1] > 50., "{trace:?}: {drawn:?}");
                    assert!((drawn[0] - first[0]).abs() <= 0.5 && (drawn[1] - first[1]).abs() <= 0.5,
                        "{width}x{height} {traces:?}: {drawn:?} vs {first:?}");
                    if matches!(trace, TraceKind::Time | TraceKind::Psd | TraceKind::Frf | TraceKind::Coherence) {
                        assert!(!report["series_points"].as_array().unwrap().is_empty(), "{trace:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn workbench_main_plots_hide_short_spectra_and_the_frf_reference() {
        let directory = std::env::temp_dir().join(format!("vna-short-workbench-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("short.json");
        for (count, constant_response) in [(2, false), (3, false), (4, false), (5, false), (4, true)] {
            let response = if constant_response { vec![7.; count] }
                else { [0., 2., 1., 4., 8.][..count].to_vec() };
            let dataset = vna_core::Dataset {
                title: "Short workbench input".into(),
                sample_rate: 1024.,
                channel_names: vec!["ai0".into(), "ai1".into()],
                units: vec!["m/s^2".into(); 2],
                values: vec![[1., 3., -2., 7., -3.][..count].to_vec(), response],
                metadata: Default::default(),
            };
            std::fs::write(&path, serde_json::to_vec(&dataset).unwrap()).unwrap();
            let ctx = egui::Context::default();
            let mut app = VnaEguiApp::new_with_context(&ctx, Options {
                product: Product::Analysis, startup_path: Some(path.clone()), workspace_path: None,
                startup_measurement_stdin: false, startup_acquisition: None,
                smoke_ms: None, report: None, window_size: None,
            }, Instant::now());
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && app.snapshot.analysis.is_some() {
                    break;
                }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(app.analysis_opts.method, SpectralMethod::Workbench);
            for (trace, slot) in [
                (TraceKind::Time, PlotSlot::Upper),
                (TraceKind::Psd, PlotSlot::Lower),
                (TraceKind::Cumulative, PlotSlot::Lower),
                (TraceKind::Frf, PlotSlot::Third),
                (TraceKind::Coherence, PlotSlot::Third),
            ] {
                let panel = match slot {
                    PlotSlot::Upper => &mut app.upper,
                    PlotSlot::Lower => &mut app.lower,
                    PlotSlot::Third => &mut app.third,
                };
                panel.replace_trace(trace);
                if trace == TraceKind::Frf {
                    panel.value_mode = ValueMode::Db;
                }
                let curves = plot::collect_series(&app.snapshot, panel, slot, &app.visible_channels, app.dark).0;
                let expected = match trace {
                    TraceKind::Time => 2,
                    _ if count < 4 => 0,
                    TraceKind::Psd | TraceKind::Cumulative => if constant_response { 1 } else { 2 },
                    _ => usize::from(!constant_response),
                };
                assert_eq!(curves.len(), expected, "{trace:?}, {count}, {constant_response}");
                for curve in curves {
                    if trace == TraceKind::Time {
                        assert_eq!(curve.x.len(), count);
                    } else {
                        let expected = [1024. / count as f64, 2048. / count as f64];
                        assert_eq!(curve.x, expected, "{trace:?}");
                    }
                    if matches!(trace, TraceKind::Frf | TraceKind::Coherence) {
                        assert_eq!(curve.key, "ch_1");
                    }
                }
            }
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn workbench_psd_source_replots_only_power_curves_and_roundtrips() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let bridge = root.join("../../target/format-bridge/Release/vna_formats.dll");
        if std::env::var_os("VNA_FORMATS_DLL").is_none() && bridge.is_file() {
            std::env::set_var("VNA_FORMATS_DLL", bridge);
        }
        let ctx = egui::Context::default();
        let sample = root.join("../../../dsa/vna/sample.vna");
        let startup = Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        app.runtime.request(Request::Load { path: sample });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.sync_snapshot();
            if !app.snapshot.busy && app.snapshot.analysis.is_some() { break; }
            assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.analysis_opts.block_size, 4096);
        assert_eq!(app.analysis_opts.quantity, Quantity::Acceleration);
        assert_eq!(app.analysis_opts.method, SpectralMethod::Workbench);

        app.upper.replace_trace(TraceKind::Cumulative);
        let collect = |app: &VnaEguiApp, panel: &PlotPanelState, slot| {
            plot::collect_series(&app.snapshot, panel, slot, &app.visible_channels, app.dark)
                .0.into_iter().map(|curve| (curve.key, curve.x, curve.y)).collect::<Vec<_>>()
        };
        let psd = collect(&app, &app.lower, PlotSlot::Lower);
        let cumulative = collect(&app, &app.upper, PlotSlot::Upper);
        let transfer = collect(&app, &app.third, PlotSlot::Third);
        assert!(psd.iter().any(|curve| curve.0.starts_with("ws#")));
        assert!(cumulative.iter().any(|curve| curve.0.starts_with("ws#")));
        assert!(!transfer.is_empty());

        app.change_analysis_psd_source(true);
        let computed = collect(&app, &app.lower, PlotSlot::Lower);
        assert!(!computed.is_empty() && computed.iter().all(|curve| curve.0.starts_with("ch_")));
        assert_ne!(computed, psd);
        assert_ne!(collect(&app, &app.upper, PlotSlot::Upper), cumulative);
        assert_eq!(collect(&app, &app.third, PlotSlot::Third), transfer);
        assert_eq!(app.analysis_opts.method, SpectralMethod::Workbench);

        app.third.replace_trace(TraceKind::Coherence);
        let coherence = collect(&app, &app.third, PlotSlot::Third);
        assert_eq!(coherence.len(), 7);
        assert!(coherence.iter().all(|(key, x, _)| key.starts_with("ws#")
            && x.len() == 200 && x[0] == 25.));
        // Python's _coherence_curve uses Channel 1 even when the same response
        // also has a stored pair with a different reference.
        assert!((coherence[0].2[0] - 0.9618796110153198).abs() < 1e-10);
        assert!((coherence[4].2[0] - 0.9999976754188538).abs() < 1e-10);
        let saved = serde_json::to_vec(&app.current_display()).unwrap();
        app.change_analysis_psd_source(false);
        assert_eq!(collect(&app, &app.third, PlotSlot::Third), coherence);
        app.apply_display(&serde_json::from_slice(&saved).unwrap(), true);
        assert!(app.analysis_psd_from_time);
        assert_eq!(collect(&app, &app.lower, PlotSlot::Lower), computed);

        app.analysis_opts.block_size = 64;
        app.analysis_opts.reference_channel = 1;
        app.analysis_redraw = Some(AnalysisRedraw::Immediate);
        app.submit_analysis_redraw(Instant::now(), false);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.sync_snapshot();
            if !app.snapshot.busy && app.snapshot.analysis.as_ref().is_some_and(|result| result.options.block_size == 64) {
                break;
            }
            assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
            std::thread::sleep(Duration::from_millis(10));
        }
        let reblocked = collect(&app, &app.lower, PlotSlot::Lower);
        assert!(reblocked.iter().any(|curve| curve.1.len() == 32));
        assert_eq!(reblocked[0].1[0], app.snapshot.analysis.as_ref().unwrap().sample_rate / 64.);
        assert_eq!(collect(&app, &app.third, PlotSlot::Third), coherence);

        let missing = coherence[0].0.strip_prefix("ws#").unwrap().parse::<u64>().unwrap();
        Arc::make_mut(&mut app.snapshot.workspace).curves.retain(|curve| curve.id != missing);
        let fallback = collect(&app, &app.third, PlotSlot::Third);
        assert_eq!(&fallback[1..], &coherence[1..]);
        assert_eq!(fallback[0].0, "ch_1");
        assert_eq!(fallback[0].1, reblocked[0].1);
        assert!(fallback[0].2.iter().any(|&value| value < 0.99),
            "fallback must pair Channel 2 with Channel 1 instead of plotting self-coherence");

        let cutoff = 175.;
        app.analysis_opts.quantity = Quantity::Velocity;
        app.analysis_opts.filter.highpass_enabled = true;
        app.analysis_opts.filter.highpass_hz = cutoff;
        app.analysis_redraw = Some(AnalysisRedraw::Immediate);
        app.submit_analysis_redraw(Instant::now(), false);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            app.sync_snapshot();
            if !app.snapshot.busy && app.snapshot.analysis.as_ref().is_some_and(|result| {
                result.options.quantity == Quantity::Velocity
                    && result.options.conversion_highpass_hz() == Some(cutoff)
            }) { break; }
            assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
            std::thread::sleep(Duration::from_millis(10));
        }
        for from_time in [false, true] {
            app.change_analysis_psd_source(from_time);
            let psd = collect(&app, &app.lower, PlotSlot::Lower);
            let cumulative = collect(&app, &app.upper, PlotSlot::Upper);
            assert!(!psd.is_empty() && !cumulative.is_empty());
            assert!(psd.iter().all(|(_, x, _)| x[0] >= cutoff));
            assert!(cumulative.iter().all(|(_, x, y)| x[0] >= cutoff && y[0] == 0.));
        }
    }

    #[test]
    fn selecting_analysis_data_draws_the_full_recording_without_the_plot_button() {
        use crate::recording_raster::tests::{RecordingFixture, START_NS};
        use vna_formats::recording::RecordingTime;
        let fixture = RecordingFixture::new(&std::env::temp_dir(), &[1_000_000, 4096], 2);
        fixture.write(1, 2048, 0, 9.);
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        }, Instant::now());
        app.load_user_paths(vec![fixture.dir.clone()]);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            app.sync_snapshot();
            if !app.snapshot.busy && app.snapshot.active_dataset.is_some() { break; }
            assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.recording_plot.is_some(), "import should start the full recording");
        assert_eq!(app.full_recording_slot(), Some(PlotSlot::Upper));
        let time = std::cell::Cell::new(0.);
        let run = |app: &mut VnaEguiApp, events| {
            time.set(time.get() + 0.08);
            ctx.run(egui::RawInput {
                events,
                time: Some(time.get()),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                app.render_inspector(ctx, Palette::of(false));
                app.submit_analysis_redraw(Instant::now(), false);
                egui::CentralPanel::default().show(ctx, |ui| app.render_main_plots(ui, Palette::of(false)));
                app.upper.render_detached(ctx, PlotSlot::Upper, Palette::of(false), &mut app.status_toast);
            })
        };
        run(&mut app, vec![]);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            app.sync_snapshot();
            if let Some(analysis) = app.snapshot.analysis.as_ref().filter(|result| !app.snapshot.busy
                && result.recording_spectrum.is_some())
            {
                assert_eq!(analysis.recording_spectrum.as_ref().unwrap().sample_count, 1_004_096);
                assert!(analysis.channels[0].psd.iter().any(|power| *power > 0.));
                assert!(analysis.channels[0].fft.iter().any(|bin| bin.norm_sqr() > 0.));
                assert!(analysis.channels[1].psd.iter().all(|power| *power == 0.));
                break;
            }
            assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(app.recording_plot.is_some());
        app.clear_analysis_plots();
        app.sync_snapshot();
        assert!(app.recording_plot.is_none(), "a snapshot must not undo clearing the plot");
        let row = analysis_series::rows(&app.snapshot.datasets).remove(0);
        let first = run(&mut app, vec![]);
        let position = first.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == row.label =>
                Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).expect("first recording channel in the data list");
        let pointer = |pressed| egui::Event::PointerButton {
            pos: position, pressed, button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        run(&mut app, vec![egui::Event::PointerMoved(position), pointer(true)]);
        run(&mut app, vec![pointer(false)]);
        assert_eq!(app.analysis_selection.keys.as_deref(), Some(std::slice::from_ref(&row.key)));
        assert!(app.recording_plot.as_ref().is_some_and(|plot| plot.matches(&[crate::recording_plot::Source {
            path: fixture.dir.clone(), dataset: row.key.dataset, channels: fixture.channels[..1].to_vec(),
            samples: Some(1_004_096), range: None,
        }])));
        assert_eq!(app.full_recording_slot(), Some(PlotSlot::Upper));
        let deadline = Instant::now() + Duration::from_secs(20);
        let (overview, center, window_button) = loop {
            let output = run(&mut app, vec![]);
            if let Some((texture, center)) = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default() => {
                    let rect = mesh.calc_bounds().intersect(shape.clip_rect);
                    Some((mesh.texture_id, egui::pos2(rect.center().x, rect.bottom() - rect.height() * 0.12)))
                }
                _ => None,
            }) {
                let button = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == "图窗" && text.pos.y < center.y =>
                        Some(text.pos + text.galley.size() / 2.),
                    _ => None,
                }).expect("normal detach button");
                break (texture, center, button);
            }
            assert!(Instant::now() < deadline, "full recording texture was never rendered");
            std::thread::sleep(Duration::from_millis(5));
        };
        run(&mut app, vec![egui::Event::PointerMoved(center)]);
        let zoom = run(&mut app, vec![egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0., 2.), modifiers: egui::Modifiers::NONE,
        }]);
        let mut reused_overview = false;
        for shape in &zoom.shapes {
            if let egui::Shape::Mesh(mesh) = &shape.shape {
                if mesh.texture_id == overview {
                    reused_overview = true;
                    assert!(shape.clip_rect.expand(0.01).contains_rect(mesh.calc_bounds()));
                    assert!(mesh.vertices.iter().any(|vertex| vertex.uv.x > 0. && vertex.uv.x < 1.));
                }
            }
        }
        assert!(reused_overview);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let output = run(&mut app, vec![]);
            if output.shapes.iter().any(|shape| match &shape.shape {
                egui::Shape::Mesh(mesh) =>
                    mesh.texture_id != overview && mesh.texture_id != egui::TextureId::default(),
                _ => false,
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "zoom did not render a raw-data detail texture");
            std::thread::sleep(Duration::from_millis(5));
        }
        for pressed in [true, false] {
            run(&mut app, vec![egui::Event::PointerButton {
                pos: center, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            }]);
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let output = run(&mut app, vec![]);
            if let Some(cursor) = app.upper.cursor {
                let expected = RecordingTime::Estimated(START_NS + (cursor * 1e9).round() as u64);
                assert!(output.shapes.iter().any(|shape|
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.ends_with(&expected.label(cursor)))));
                break;
            }
            assert!(Instant::now() < deadline, "click did not read the raw sample");
            std::thread::sleep(Duration::from_millis(5));
        }
        let [left, right] = app.upper.ranges()[0].unwrap();
        assert!(!app.upper.history.previous.is_empty());
        assert!(left > 0.);
        let click = |app: &mut VnaEguiApp, pos, button| {
            run(app, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                run(app, vec![egui::Event::PointerButton {
                    pos, pressed, button, modifiers: egui::Modifiers::NONE,
                }]);
            }
        };
        let annotation_point = center + egui::vec2(55., -4.);
        click(&mut app, annotation_point, egui::PointerButton::Secondary);
        let menu = run(&mut app, vec![]);
        let data_tip = menu.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "数据标注" =>
                Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).expect("shared data tip menu");
        click(&mut app, data_tip, egui::PointerButton::Primary);
        assert!(app.upper.data_tips_active());
        click(&mut app, annotation_point, egui::PointerButton::Primary);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let output = run(&mut app, vec![]);
            if let Some(annotation) = app.upper.annotations.first() {
                let expected = RecordingTime::Estimated(START_NS + (annotation.x * 1e9).round() as u64);
                assert_eq!(annotation.recording_time, Some(expected));
                let label = expected.label(annotation.x);
                assert!(output.shapes.iter().any(|shape|
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.ends_with(&label))));
                break;
            }
            assert!(Instant::now() < deadline, "raw sample annotation was not created");
            std::thread::sleep(Duration::from_millis(5));
        }
        for (name, x) in [("Inside zoom", (left + right) / 2.), ("Before zoom", 0.)] {
            app.upper.annotations.push(vna_formats::project::Annotation {
                name: name.into(), x, y: 0., ..Default::default()
            });
        }
        for pressed in [true, false] {
            run(&mut app, vec![egui::Event::PointerMoved(window_button), egui::Event::PointerButton {
                pos: window_button, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            }]);
        }
        for size in [egui::vec2(900., 560.), egui::vec2(700., 430.)] {
            let output = run(&mut app, vec![]);
            let (id, viewport) = output.viewport_output.iter().find(|(id, window)| {
                window.viewport_ui_cb.is_some() && app.upper.detached_recording_source(**id).is_some()
            }).expect("recording uses the ordinary deferred viewport");
            assert_eq!(viewport.builder.inner_size, Some(egui::vec2(900., 560.)));
            let mut raw = egui::RawInput {
                viewport_id: *id,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                ..Default::default()
            };
            raw.viewports.insert(*id, egui::ViewportInfo { parent: Some(egui::ViewportId::ROOT), ..Default::default() });
            let output = ctx.run(raw, |ctx| viewport.viewport_ui_cb.as_ref().unwrap()(ctx));
            let has_label = |label| output.shapes.iter().any(|shape|
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text == label));
            assert!(has_label("Inside zoom"));
            assert!(!has_label("Before zoom"));
            assert!(output.shapes.iter().any(|shape|
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.job.text.contains("记录时间（估算）"))));
        }
        for first in [1_000_000 - 128, 1_000_000 + 2048, 128] {
            let seconds = [first, first + 256].map(|sample| Some(sample as f64 / 2560.));
            app.upper.restore_ranges([Some([0.0001, 0.001]), Some([-0.1, 0.1])]);
            app.analysis_opts.time_window_seconds = Some(seconds);
            app.plot_current_analysis();
            app.submit_analysis_redraw(Instant::now(), false);
            let deadline = Instant::now() + Duration::from_secs(20);
            loop {
                app.sync_snapshot();
                if let Some(analysis) = app.snapshot.analysis.as_ref().filter(|result|
                    !app.snapshot.busy && result.options.time_window_seconds == Some(seconds))
                {
                    assert!(app.snapshot.error.is_none(), "{:?}", app.snapshot.error);
                    assert_eq!(analysis.time_axis.len(), 257);
                    assert!((analysis.time_axis[0] - seconds[0].unwrap()).abs() < 1e-10);
                    assert!((*analysis.time_axis.last().unwrap() - seconds[1].unwrap()).abs() < 1e-10);
                    assert!(app.recording_plot.is_none());
                    assert_eq!(app.upper.ranges(), [None, None], "旧缩放范围遮住了新选段");
                    break;
                }
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    #[test]
    fn analysis_plots_only_the_selected_binary_segments_with_original_times() {
        use crate::recording_raster::tests::{RecordingFixture, START_NS};
        use vna_formats::recording::{sample_recording_time, RecordingClock, RecordingTime};
        let count = 1_000_128;
        let fixture = RecordingFixture::new(&std::env::temp_dir(), &[64, count, 256, count], 1);
        fixture.write(1, 0, 0, 3.);
        fixture.write(3, 0, 0, 7.);
        fixture.write(1, count - 1, 0, 15.);
        fixture.write(3, count - 1, 0, 25.);
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        }, Instant::now());
        let paths = [1, 3].map(|segment| fixture.dir.join(format!("segment_{segment}.bin")));
        app.choose_analysis_import(paths.to_vec());
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            app.sync_snapshot();
            if !app.snapshot.busy && app.snapshot.load_report.as_ref().is_some_and(|report| report.finished) {
                break;
            }
            assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.snapshot.datasets.len(), paths.len(), "{}", app.snapshot.status);
        let rows = analysis_series::rows(&app.snapshot.datasets);
        app.analysis_selection.replace(rows.into_iter().map(|row| row.key).collect());
        app.plot_selected_analysis_channels();
        let curves = plot::collect_series(&app.snapshot, &app.upper, PlotSlot::Upper, &[], false).0;
        assert_eq!(curves.len(), 2);
        for (index, (start, value)) in [(64, 3.), (64 + count + 256, 7.)].into_iter().enumerate() {
            let entry = &app.snapshot.datasets[index];
            let curve = &curves[index];
            assert_eq!(entry.source, paths[index]);
            assert_eq!(curve.x.len(), 1_000_000);
            assert_eq!(curve.x[0], start as f64 / 2560.);
            assert_eq!(curve.y[0], value);
            assert_eq!(sample_recording_time(&entry.dataset.metadata, 2560., 0),
                Some(RecordingTime::Estimated(START_NS + (start as f64 * 1e9 / 2560.).round() as u64)));
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let output = ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| app.render_main_plots(ui, Palette::of(false)));
            });
            let has_both_waveforms = output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Vec(shapes) if shapes.len() == 2 &&
                    shapes.iter().all(|shape| matches!(shape, egui::Shape::Mesh(mesh) if mesh.texture_id != egui::TextureId::default())))
            });
            if has_both_waveforms {
                let info = app.recording_plot.as_ref().unwrap().info().unwrap();
                assert_eq!(info.time_extent(false), [64. / 2560., (64 + 2 * count + 256 - 1) as f64 / 2560.]);
                assert_eq!(info.extents.iter().map(|extent| extent.high).collect::<Vec<_>>(), [15., 25.]);
                break;
            }
            assert!(Instant::now() < deadline, "未绘出两段原始时程：{:?}", app.status_toast);
            std::thread::sleep(Duration::from_millis(5));
        }
        let sources = app.snapshot.datasets.iter().map(|entry| entry.dataset.clone()).collect::<Vec<_>>();
        let later_start = (64 + count + 256) as f64 / 2560.;
        let end = later_start + 0.125;
        let clock = RecordingClock::for_dataset(&sources[1]).unwrap();
        for (field, value) in [("analysis_time_start", later_start), ("analysis_time_end", end)] {
            let paint = |app: &mut VnaEguiApp, events, focus| {
                let _ = ctx.run(egui::RawInput { events, ..Default::default() }, |ctx| {
                    if focus {
                        ctx.memory_mut(|memory| memory.request_focus(egui::Id::new(field)));
                    }
                    egui::CentralPanel::default().show(ctx, |ui| {
                        app.time_window_edit.render(ui, Some(&sources[0]), &mut app.analysis_opts,
                            &[&sources[1]], app.snapshot.busy, &mut app.status_toast);
                    });
                });
            };
            paint(&mut app, vec![egui::Event::Text(clock.format(value).unwrap())], true);
            paint(&mut app, vec![egui::Event::Key {
                key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
                modifiers: egui::Modifiers::NONE,
            }], false);
        }
        assert!(app.time_window_edit.is_valid(), "{:?}", app.status_toast);
        let window = app.analysis_opts.time_window_seconds.unwrap();
        assert!((window[0].unwrap() - later_start).abs() < 1e-8);
        assert!((window[1].unwrap() - end).abs() < 1e-8);
        app.plot_current_analysis();
        app.submit_analysis_redraw(Instant::now(), false);
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            app.sync_snapshot();
            if !app.snapshot.busy && app.snapshot.datasets[1].options.time_window_seconds == Some(window) {
                let curves = plot::collect_series(&app.snapshot, &app.upper, PlotSlot::Upper, &[], false).0;
                assert_eq!(curves.len(), 1);
                assert_eq!(curves[0].x[0], later_start);
                assert_eq!(curves[0].y[0], 7.);
                assert!(app.snapshot.error.is_none(), "{:?}", app.snapshot.error);
                break;
            }
            assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn analysis_processing_extensions_stay_off_the_main_panel() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        let paint = |app: &mut VnaEguiApp, events| {
            ctx.run(egui::RawInput {
                events,
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                app.render_inspector(ctx, Palette::of(false));
                app.render_analysis_advanced(ctx, Palette::of(false));
            }).shapes
        };
        let locate = |shapes: &[egui::epaint::ClippedShape], label: &str| {
            shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label =>
                    Some(text.pos + text.galley.size() / 2.),
                _ => None,
            })
        };
        let click = |app: &mut VnaEguiApp, pos, button| {
            let event = |pressed| egui::Event::PointerButton {
                pos, pressed, button, modifiers: egui::Modifiers::NONE,
            };
            paint(app, vec![egui::Event::PointerMoved(pos), event(true)]);
            paint(app, vec![event(false)]);
            paint(app, vec![])
        };
        let initial = paint(&mut app, vec![]);
        let folder_button = locate(&initial, "加载文件夹").unwrap();
        assert!((folder_button.y - locate(&initial, "加载文件").unwrap().y).abs() < 1.);
        let readme_button = locate(&initial, "查看 readme").unwrap();
        assert!((readme_button.y - locate(&initial, "刷新").unwrap().y).abs() < 1.);
        let header = locate(&initial, "主处理").unwrap();
        let range = locate(&initial, "起始时间").unwrap();
        assert!(range.y > header.y && range.y < 520.);
        let commands = ["绘图", "保持:关", "清空图像", "导出数据"];
        let row = locate(&initial, commands[0]).unwrap().y;
        for label in commands {
            let center = locate(&initial, label).unwrap();
            assert!(center.y > range.y && center.y < 600. && (center.y - row).abs() < 2.,
                "{label} at {center:?}");
        }
        assert!(locate(&initial, "更多参数与 IDE 标定").is_none());
        let menu = click(&mut app, header, egui::PointerButton::Secondary);
        let advanced = locate(&menu, "更多参数与 IDE 标定").unwrap();
        let dialog = click(&mut app, advanced, egui::PointerButton::Primary);
        assert!(app.show_analysis_advanced);
        assert!(locate(&dialog, "谱估计:").is_some());
    }

    #[test]
    fn analysis_page_navigation_matches_qt() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        let width = if std::env::var_os("VNA_NAV_WIDE").is_some() { 1366. } else { 960. };
        let height = if width > 960. { 768. } else { 600. };
        ctx.set_pixels_per_point(if width > 960. { 2. } else { 1. });
        let paint = |app: &mut VnaEguiApp, events| ctx.run(egui::RawInput {
            events, screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))),
            ..Default::default()
        }, |ctx| app.render_nav_rail(ctx, Palette::of(false))).shapes;
        let first = paint(&mut app, vec![]).iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "VNA数据分析" =>
                Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).unwrap();
        let click = |pressed| egui::Event::PointerButton {
            pos: first, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        paint(&mut app, vec![egui::Event::PointerMoved(first), click(true)]);
        paint(&mut app, vec![click(false)]);
        let index = |page| match page {
            NavPage::MainPlots => 0,
            NavPage::Workspace => 1,
            NavPage::Modal => 2,
            NavPage::DataTools => 3,
            NavPage::TraceTools => 4,
            _ => unreachable!(),
        };
        let mut indices = vec![index(app.page)];
        for key in [egui::Key::ArrowUp, egui::Key::ArrowDown, egui::Key::ArrowDown,
            egui::Key::End, egui::Key::ArrowDown, egui::Key::ArrowUp, egui::Key::Home]
        {
            for pressed in [true, false] {
                paint(&mut app, vec![egui::Event::Key {
                    key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE,
                }]);
            }
            indices.push(index(app.page));
        }
        let trace = indices.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
        println!("analysis_navigation={trace}");
        assert_eq!(indices, [0, 0, 1, 2, 4, 4, 3, 0]);
    }

    #[test]
    fn failed_analysis_load_exposes_the_filename_and_cause_in_the_status_bar() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let file_name = format!("vna-missing-log-{}-{stamp}.dat", std::process::id());
        let path = std::env::temp_dir().join(&file_name);
        app.runtime.request(Request::Load { path: path.clone() });
        let deadline = Instant::now() + Duration::from_secs(5);
        let report = loop {
            app.sync_snapshot();
            if let Some(report) = app.snapshot.load_report.as_ref().filter(|report| report.finished && !app.snapshot.busy) {
                break Arc::clone(report);
            }
            assert!(Instant::now() < deadline, "{:?}", app.snapshot.error);
            std::thread::sleep(Duration::from_millis(5));
        };
        let summary = report.summary();
        assert_eq!(app.snapshot.status, summary);
        assert_eq!(report.outcomes[0].path, path);
        let error = report.outcomes[0].result.as_ref().unwrap_err();
        assert_eq!(app.snapshot.error.as_ref(), Some(error));
        let frame = |events| ctx.run(egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
            events, ..Default::default()
        }, |ctx| app.render_bottom_bar(ctx, Palette::of(false)));
        let mut frame = frame;
        let initial = frame(vec![]);
        let pos = initial.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == summary =>
                Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).expect("load failure status");
        let button = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        frame(vec![egui::Event::PointerMoved(pos), button(true)]);
        frame(vec![button(false)]);
        let result = frame(vec![]);
        assert!(result.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
            if text.galley.text().contains(&format!("{file_name}: {error}"))
                && text.pos.y + text.galley.size().y < pos.y)));
    }

    #[test]
    fn ignoring_an_error_does_not_hide_a_repeated_failure() {
        for product in [Product::Test, Product::Analysis] {
            let ctx = egui::Context::default();
            let startup = Options {
                product, startup_path: None, workspace_path: None,
                startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
                report: None, window_size: Some((960, 600)),
            };
            let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
            let fail_save = |app: &mut VnaEguiApp| {
                let previous = app.runtime.snapshot().revision;
                app.runtime.request(Request::Save {
                    path: PathBuf::from("unused.vna"),
                    vna_display: None,
                    notes: Some("a".repeat(1024 * 1024 + 1)),
                });
                let deadline = Instant::now() + Duration::from_secs(5);
                loop {
                    app.sync_snapshot();
                    if app.snapshot.revision > previous
                        && app.snapshot.error.as_deref() == Some("工况说明超过 1 MiB")
                    {
                        break;
                    }
                    assert!(Instant::now() < deadline, "{:?}", app.snapshot.error);
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            let frame = |app: &mut VnaEguiApp, events| ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events, ..Default::default()
            }, |ctx| app.render_bottom_bar(ctx, Palette::of(false)));
            let label_center = |output: &egui::FullOutput, label: &str| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label =>
                        Some(text.pos + text.galley.size() / 2.),
                    _ => None,
                })
            };
            fail_save(&mut app);
            let long_error = format!("Cannot open MAT file: C:\\{}bad.vna", "nested-folder\\".repeat(24));
            app.snapshot.error = Some(long_error.clone());
            let output = frame(&mut app, vec![]);
            assert!(label_center(&output, "错误详情").is_some());
            let dismiss = label_center(&output, "忽略").expect("long error leaves room to dismiss");
            assert!(dismiss.x < 960.);
            let click = |app: &mut VnaEguiApp, pos| {
                let button = |pressed| egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                };
                frame(app, vec![egui::Event::PointerMoved(pos), button(true)]);
                frame(app, vec![button(false)]);
            };
            click(&mut app, dismiss);
            let dismissed = frame(&mut app, vec![]);
            assert!(label_center(&dismissed, "忽略").is_none());

            fail_save(&mut app);
            app.snapshot.error = Some(long_error.clone());
            let repeated = frame(&mut app, vec![]);
            assert!(label_center(&repeated, "忽略").is_some());
            let details = label_center(&repeated, "错误详情").expect("repeated error can be expanded");
            click(&mut app, details);
            let expanded = frame(&mut app, vec![]);
            assert!(label_center(&expanded, &format!("错误: {long_error}"))
                .is_some_and(|position| position.y < details.y));
        }
    }

    #[test]
    fn acquisition_top_bar_matches_legacy_average_progress() {
        use vna_ui::runtime::AverageProgress;

        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        let statuses = [
            None,
            Some((0, 6, AveragePhase::Starting, "平均  0 / 6  （等待采集）")),
            Some((0, 6, AveragePhase::WaitingForTrigger, "平均  0 / 6  （等待触发）")),
            Some((2, 6, AveragePhase::Capturing, "平均  2 / 6  （采集中）")),
            Some((2, 6, AveragePhase::Rejected, "平均  2 / 6  （本帧剔除）")),
            Some((0, 6, AveragePhase::Stopping, "平均  0 / 6  （停止中）")),
            Some((2, 6, AveragePhase::Incomplete, "平均  2 / 6  （未完成）")),
            Some((6, 6, AveragePhase::Complete, "平均  6 / 6  （完成）")),
            Some((0, 0, AveragePhase::Stopped, "平均  0 次  （已停止）")),
            None,
            None,
            Some((2, 6, AveragePhase::Pending, "平均  2 / 6  （暂存）")),
            Some((0, 6, AveragePhase::Failed, "平均  0 / 6  （采集失败）")),
        ];
        for size in [(960., 600.), (1366., 768.)] {
            let paint = |app: &mut VnaEguiApp, events| ctx.run(egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(size.0, size.1))),
                events,
                ..Default::default()
            }, |ctx| app.render_top_bar(ctx, Palette::of(false))).shapes;
            let mut observations = Vec::new();
            for (index, state) in statuses.into_iter().enumerate() {
                if index == 9 {
                    app.backend_index = BACKENDS.iter().position(|(name, _)| *name == "replay").unwrap();
                }
                app.snapshot.average_count = if index == 10 { 18 } else { 0 };
                app.snapshot.average_progress = state.map(|(count, target, phase, _)| AverageProgress { count, target, phase });
                let shapes = paint(&mut app, vec![]);
                let label = shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text.starts_with("平均  ") =>
                        Some(text.galley.job.text.as_str()),
                    _ => None,
                }).unwrap_or("");
                assert_eq!(label, state.map_or("", |(_, _, _, text)| text));
                if index == 9 {
                    let pos = shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.job.text == "设置" =>
                            Some(text.pos + text.galley.size() / 2.),
                        _ => None,
                    }).unwrap();
                    let event = |pressed| egui::Event::PointerButton {
                        pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                    };
                    paint(&mut app, vec![egui::Event::PointerMoved(pos), event(true)]);
                    paint(&mut app, vec![event(false)]);
                    let opened = u8::from(app.acquisition_setup.is_some());
                    assert_eq!(opened, 0);
                    observations.push(format!("{opened}:{opened}"));
                } else {
                    observations.push(label.to_owned());
                }
            }
            if size.0 == 960. {
                println!("acquisition_menu_progress={}", observations.join("|"));
            }
        }
    }

    #[test]
    fn advanced_display_settings_act_on_the_selected_plot_in_both_products() {
        for (product, size) in [
            (Product::Test, egui::vec2(960., 600.)),
            (Product::Test, egui::vec2(1366., 768.)),
            (Product::Analysis, egui::vec2(960., 600.)),
            (Product::Analysis, egui::vec2(1366., 768.)),
        ] {
            let ctx = egui::Context::default();
            let startup = Options {
                product, startup_path: None, workspace_path: None,
                startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
                report: None, window_size: None,
            };
            let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
            app.active_plot = if product == Product::Test { PlotSlot::Lower } else { PlotSlot::Third };
            app.upper.marker_a = Some([0., 2.]);
            app.lower.marker_a = Some([0., 4.]);
            app.third.marker_a = Some([0., 6.]);
            let shapes = |app: &mut VnaEguiApp, events| {
                ctx.run(egui::RawInput {
                    events,
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                }, |ctx| app.render_top_bar(ctx, Palette::of(false))).shapes
            };
            let click_with = |app: &mut VnaEguiApp, label, button| {
                let pos = shapes(app, vec![]).iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label =>
                        Some(text.pos + text.galley.size() / 2.),
                    _ => None,
                }).unwrap_or_else(|| panic!("missing menu label {label}"));
                let event = |pressed| egui::Event::PointerButton {
                    pos, pressed, button, modifiers: egui::Modifiers::NONE,
                };
                shapes(app, vec![egui::Event::PointerMoved(pos), event(true)]);
                shapes(app, vec![event(false)]);
            };
            let click = |app: &mut VnaEguiApp, label| click_with(app, label, egui::PointerButton::Primary);
            let labels = |shapes: Vec<egui::epaint::ClippedShape>| shapes.into_iter().filter_map(|shape| {
                match shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
                    _ => None,
                }
            }).collect::<Vec<_>>();
            if product == Product::Test {
                click(&mut app, "显示");
                assert_eq!(app.lower.trace, TraceKind::Frf);
                assert_eq!(app.lower.value_mode, ValueMode::Db);
                assert_eq!(app.lower.log_axes(), [true, false]);
                let display = labels(shapes(&mut app, vec![]));
                let menu: Vec<&str> = display.iter().map(String::as_str)
                    .filter(|label| ["叠加上图", "叠加下图", "清除叠加", "标记",
                        "打开当前图像", "高级图像", "滚动刷新", "浅色主题"].contains(label)).collect();
                assert_eq!(menu, ["叠加上图", "叠加下图", "清除叠加", "标记",
                    "打开当前图像", "高级图像", "滚动刷新", "浅色主题"]);
                assert!(!app.rolling_preview);
                click(&mut app, "滚动刷新");
                assert!(app.rolling_preview);
                click(&mut app, "滚动刷新");
                assert!(!app.rolling_preview);
                for extra in ["Single", "Control Panel", "联锁横轴", "Grids", "重置双图视角"] {
                    assert!(!display.iter().any(|label| label == extra));
                }
                click(&mut app, "高级图像");
                let advanced = labels(shapes(&mut app, vec![]));
                let modes: Vec<&str> = advanced.iter().map(String::as_str)
                    .filter(|label| ["cspec", "acor", "ccor", "impulse", "fft"].contains(label)).collect();
                assert_eq!(modes, ["cspec", "acor", "ccor", "impulse", "fft"]);
                assert!(!advanced.iter().any(|label| ["导出 CSV", "放置 A 标记", "坐标轴与刻度"]
                    .contains(&label.as_str())));
                click(&mut app, "cspec");
                assert_eq!(app.upper.trace, TraceKind::Time);
                assert_eq!(app.lower.trace, TraceKind::CrossSpectrum);
                assert_eq!(app.lower.value_mode, ValueMode::Real);
                assert!(app.lower.log_x && !app.lower.log_y);
                assert!(app.lower.marker_a.is_none());
                assert_eq!(app.third.marker_a, Some([0., 6.]));
                for (label, trace) in [
                    ("acor", TraceKind::AutoCorrelation),
                    ("ccor", TraceKind::CrossCorrelation),
                    ("impulse", TraceKind::ImpulseResponse),
                    ("fft", TraceKind::Fft),
                ] {
                    click(&mut app, "显示");
                    click(&mut app, "高级图像");
                    click(&mut app, label);
                    assert_eq!(app.lower.trace, trace);
                    assert_eq!(app.lower.value_mode, ValueMode::Real);
                    assert_eq!(app.lower.log_axes(), [false, false]);
                    assert_eq!(app.upper.trace, TraceKind::Time);
                }
                click(&mut app, "显示");
                click(&mut app, "高级图像");
                click(&mut app, "cspec");
                click_with(&mut app, "显示", egui::PointerButton::Secondary);
                click(&mut app, "图窗工具");
                assert!(labels(shapes(&mut app, vec![])).iter().any(|label| label == "导出 CSV"));
                app.lower.value_mode = ValueMode::Mag;
                app.lower.acquisition_value_log = Some(true);
                app.lower.log_y = false;
                let display = serde_json::to_vec(&app.current_display()).unwrap();
                app.apply_display(&serde_json::from_slice(&display).unwrap(), false);
                assert_eq!(app.lower.acquisition_value_log, Some(true));
                assert_eq!(app.lower.log_axes(), [true, false]);
                assert_eq!(app.upper.marker_a, Some([0., 2.]));
            } else {
                let bar = labels(shapes(&mut app, vec![]));
                assert_eq!(bar, ["帮助"]);
                click(&mut app, "帮助");
                click(&mut app, "工程和文件");
                let file = labels(shapes(&mut app, vec![]));
                assert!(file.iter().any(|label| label == "打开工程…"));
                assert!(file.iter().any(|label| label == "保存工程…"));
                assert!(!file.iter().any(|label| ["单图显示", "联锁横轴"].contains(&label.as_str())));
                click(&mut app, "显示设置");
                let display = labels(shapes(&mut app, vec![]));
                assert!(display.iter().any(|label| label == "单图显示"));
                click(&mut app, "联锁横轴");
                assert!(app.link_x_axes);
                click(&mut app, "高级图像");
                click(&mut app, "清除标记");
                assert!(app.third.marker_a.is_none());
                assert_eq!(app.lower.marker_a, Some([0., 4.]));
                app.snapshot.channels = vec!["ai0".into(), "ai1".into()];
                for &(kind, fallback) in crate::plot::ALL_TRACES {
                    click(&mut app, "帮助");
                    click(&mut app, "显示设置");
                    click(&mut app, "高级图像");
                    click(&mut app, "曲线类型");
                    click(&mut app, crate::analysis_main_controls::trace_name(kind).unwrap_or(fallback));
                    assert_eq!(app.third.trace, kind);
                    assert_eq!(app.upper.trace, TraceKind::Time);
                    assert_eq!(app.lower.trace, TraceKind::Psd);
                }
                click(&mut app, "帮助");
                click(&mut app, "显示设置");
                click(&mut app, "高级图像");
                click(&mut app, "曲线类型");
                click(&mut app, "FFT 频谱");
                assert_eq!(app.third.trace, TraceKind::Fft);
                click(&mut app, "帮助");
                click(&mut app, "显示设置");
                click(&mut app, "高级图像");
                click(&mut app, "数据源与通道平面");
                click(&mut app, "FFT 通道平面");
                assert!(app.third.fft_channel_plane);
                click(&mut app, "X 通道");
                click(&mut app, "ai1");
                assert_eq!(app.third.xy_channel, 1);
                click(&mut app, "X 分量");
                click(&mut app, "虚部");
                assert_eq!(app.third.xy_x_mode, ValueMode::Imag);
                assert_eq!(app.upper.trace, TraceKind::Time);
                shapes(&mut app, vec![egui::Event::Key {
                    key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]);
                app.page = NavPage::Workspace;
                click(&mut app, "帮助");
                click(&mut app, "显示设置");
                let display = labels(shapes(&mut app, vec![]));
                assert!(display.iter().any(|label| label == "浅色主题"));
                assert!(!display.iter().any(|label| {
                    ["数据/处理栏", "单图显示", "联锁横轴", "高级图像"].contains(&label.as_str())
                }));
                assert_eq!(app.upper.marker_a, Some([0., 2.]));
                app.analysis_tab = AnalysisTab::Foundation;
                let profile = vna_formats::legacy_vna::LegacyDisplay { single: true, ..Default::default() };
                app.snapshot.dataset = Some(Arc::new(vna_core::Dataset {
                    title: "VNA".into(), sample_rate: 1024., channel_names: vec!["ai0".into()],
                    values: vec![vec![1., 2.]], units: vec!["V".into()],
                    metadata: [("legacy_display".into(), serde_json::to_value(profile).unwrap())].into(),
                }));
                click(&mut app, "工程和文件");
                assert!(labels(shapes(&mut app, vec![])).iter().any(|label| label == "曲线工作区"));
                click(&mut app, "应用 VNA 图形设置");
                assert!(app.page == NavPage::MainPlots && app.analysis_tab == AnalysisTab::MainPlots);
                assert!(app.single_plot);
            }
        }
    }

    #[test]
    fn analysis_third_view_is_independent_of_the_first_two_and_reopens() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        assert_eq!([app.upper.trace, app.lower.trace, app.third.trace], [TraceKind::Time, TraceKind::Psd, TraceKind::Frf]);
        app.change_analysis_scale(2.5);
        app.active_plot = PlotSlot::Third;
        assert_eq!(app.active_plot_slot(), PlotSlot::Third);
        app.third.change_view([Some([0., 2.]), Some([-50., 10.])]);
        for (index, panel) in [&mut app.upper, &mut app.lower, &mut app.third].into_iter().enumerate() {
            let capture = vna_core::overlays::Capture::from_display(
                panel.trace, &vna_core::traces::PowerDisplay { mode: panel.value_mode, ..Default::default() },
                format!("Reference {}", index + 1), index, vec![1., 2., 3.], &[1., f64::NAN, 3.], None,
            ).unwrap();
            panel.overlays.push(capture);
            panel.show_overlays = index != 2;
        }
        let display = app.current_display();
        display.validate().unwrap();
        let stored = serde_json::to_vec(&display).unwrap();
        app.upper.overlays.clear();
        app.lower.overlays.clear();
        app.third = third_analysis_plot();
        app.apply_display(&serde_json::from_slice(&stored).unwrap(), true);
        assert_eq!(app.third.ranges(), [Some([0., 2.]), Some([-50., 10.])]);
        assert_eq!(app.third.history.previous, [[None; 2]]);
        assert_eq!(app.lower.ranges(), [None; 2]);
        assert_eq!([app.upper.analysis_scale, app.lower.analysis_scale, app.third.analysis_scale], [2.5; 3]);
        assert_eq!(app.upper.overlays[0].name, "Reference 1");
        assert_eq!(app.lower.overlays[0].name, "Reference 2");
        assert_eq!(app.third.overlays[0].name, "Reference 3");
        assert_eq!(app.third.overlays[0].y, [Some(1.), None, Some(3.)]);
        assert!(!app.third.show_overlays);
        app.third.show_overlays = true;
        let mut csv = Vec::new();
        app.third.write_csv(&app.snapshot, PlotSlot::Third, &[], false, &mut csv).unwrap();
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.contains("Reference 3"), "{csv}");
        assert!(!csv.contains("Reference 1") && !csv.contains("Reference 2"), "{csv}");
        let mut old = serde_json::to_value(&display).unwrap();
        old.as_object_mut().unwrap().remove("analysis_third_overlays");
        app.apply_display(&serde_json::from_value(old).unwrap(), true);
        assert!(app.third.overlays.is_empty());
        assert_eq!(app.upper.overlays[0].name, "Reference 1");
        assert_eq!(app.lower.overlays[0].name, "Reference 2");
        app.apply_display(&Default::default(), true);
        assert_eq!(app.third.trace, TraceKind::Frf);
        assert_eq!(app.third.ranges(), [None; 2]);
        assert_eq!(app.analysis_scale, 1.);
    }

    #[test]
    fn analysis_project_does_not_restore_cursors_invalidated_before_a_redraw() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        app.upper.restore_cursor(Some(0.25));
        app.lower.restore_cursor(Some(42.));
        let initial = app.current_display();
        assert_eq!(initial.views.each_ref().map(|view| view.cursor), [Some(0.25), Some(42.)]);

        app.analysis_plot_mode.restore_tracking(false);
        let disabled = app.current_display();
        assert!(disabled.views.iter().all(|view| !view.tracking && view.cursor.is_none()));
        app.analysis_plot_mode.restore_tracking(true);
        assert!(app.third.sync_analysis_interaction());
        app.third.restore_cursor(Some(36.));
        let saved = app.current_display();
        assert!(saved.views.iter().all(|view| view.tracking && view.cursor.is_none()));

        let json = serde_json::to_vec(&saved).unwrap();
        app.apply_display(&serde_json::from_slice(&json).unwrap(), true);
        assert_eq!([app.upper.cursor, app.lower.cursor, app.third.cursor], [None, None, Some(36.)]);
    }

    #[test]
    fn test_window_close_defaults_to_cancel_and_preserves_the_session() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        let mut close = egui::RawInput::default();
        close.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().events.push(egui::ViewportEvent::Close);
        let output = ctx.run(close, |ctx| {
            assert!(app.handle_close_request(ctx));
            assert_eq!(close_dialog(ctx, Palette::of(false), true), None);
        });
        assert!(app.close_prompt && !app.closing);
        assert!(output.viewport_output[&egui::ViewportId::ROOT].commands
            .contains(&egui::ViewportCommand::CancelClose));
        for key in [egui::Key::Enter, egui::Key::Escape] {
            let event = egui::Event::Key {
                key, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE,
            };
            let input = egui::RawInput { events: vec![event], ..Default::default() };
            let _ = ctx.run(input, |ctx| {
                assert_eq!(close_dialog(ctx, Palette::of(false), false), Some(CloseAction::Cancel));
            });
        }
        assert!(!app.closing);
        app.begin_close();
        assert!(!app.close_prompt && app.closing);
    }

    #[test]
    fn passive_hardware_detection_defers_application_until_channel_popup_closes() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        let mut detection = crate::device_choice::Detection::load();
        detection.enabled = true;
        detection.next_probe = Instant::now() + Duration::from_secs(60);
        app.device_detection = Some(detection);
        app.snapshot.detected_hardware = Some(Arc::from([]));
        let popup = egui::Id::new("channel_coupling_combo");

        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            ctx.memory_mut(|memory| memory.open_popup(popup));
            app.refresh_hardware_detection(ctx);
            assert!(app.can_start_with_device());
            assert!(app.device_detection.as_ref().unwrap().last_applied.is_none());
            assert!(ctx.memory(|memory| memory.is_popup_open(popup)));
        });
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            ctx.memory_mut(|memory| memory.close_popup());
            app.refresh_hardware_detection(ctx);
            assert!(!app.can_start_with_device());
            assert!(app.device_detection.as_ref().unwrap().last_applied.is_some());
        });
        app.device_detection.as_mut().unwrap().enabled = false;
        assert!(app.can_start_with_device());
    }

    #[test]
    fn running_usb_channel_controls_keep_range_editable_and_coupling_locked() {
        use egui::{epaint::ClippedShape, Event, Modifiers, PointerButton, Pos2, RawInput, Rect, Shape};

        fn find_text(shapes: &[ClippedShape], label: &str) -> Option<Pos2> {
            shapes.iter().find_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() * 0.5),
                _ => None,
            })
        }
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((960, 600)),
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        app.backend_index = BACKENDS.iter().position(|(backend, _)| *backend == "usb").unwrap();
        let profile = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../profiles/USB2404_DASP_modes.json");
        app.channel_hardware.refresh("usb", Some(&profile)).unwrap();
        app.snapshot.backend = "usb".into();
        app.snapshot.running = true;
        app.session_draft.ai_channels[0].coupling = "dc".into();
        let paint = |app: &mut VnaEguiApp, events| {
            ctx.run(RawInput {
                events, screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| {
                egui::SidePanel::left("channel_controls_test").exact_width(415.).show(ctx, |ui| {
                    app.render_acquisition_inspector(ui, Palette::of(false));
                });
            }).shapes
        };
        let click = |app: &mut VnaEguiApp, position| {
            let pointer = |pressed| Event::PointerButton {
                pos: position, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            paint(app, vec![Event::PointerMoved(position), pointer(true)]);
            paint(app, vec![pointer(false)]);
            paint(app, vec![])
        };
        paint(&mut app, vec![]);
        let shapes = paint(&mut app, vec![]);
        let coupling = find_text(&shapes, "DC").expect("expected coupling control");
        let shapes = click(&mut app, coupling);
        assert!(find_text(&shapes, "IEPE").is_none());
        let range = find_text(&shapes, "10 V").expect("expected full-scale control");
        let shapes = click(&mut app, range);
        let option = find_text(&shapes, "1.25 V").expect("range menu should open during USB acquisition");
        click(&mut app, option);
        assert_eq!(app.snapshot.session.ai_channels[0].full_scale, 10.);
        assert_eq!(app.session_draft.ai_channels[0].full_scale, 10.);
        assert_eq!(app.acq_state.usb_ranges.axis_range(&app.session_draft, &app.snapshot.session),
            Some(("ai0", acquisition_view::UsbAxisRange::Fixed([-1.5625, 1.5625]))));
        app.acq_state.usb_ranges.commit(&mut app.session_draft, None);
        assert_eq!(app.session_draft.ai_channels[0].full_scale, 1.25);
    }

    pub(crate) fn plot_bounds_id() -> egui::Id {
        egui::Id::new("reference-layout-plot-bounds")
    }

    pub(crate) fn render_trace_layout(
        app: &mut VnaEguiApp, ctx: &egui::Context, trace: &mut crate::trace_view::View,
    ) {
        app.page = NavPage::TraceTools;
        app.trace_state = Some(std::mem::take(trace));
        let palette = Palette::of(app.dark);
        app.render_top_bar(ctx, palette);
        app.render_bottom_bar(ctx, palette);
        app.render_nav_rail(ctx, palette);
        app.render_main_area(ctx, palette, false);
        *trace = app.trace_state.take().unwrap();
    }

    pub(crate) fn trace_layout_app(ctx: &egui::Context) -> VnaEguiApp {
        let mut app = VnaEguiApp::new_with_context(ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        }, Instant::now());
        app.startup_default_pending = false;
        app
    }

    pub(crate) fn record_plot_bounds(ui: &egui::Ui, rect: egui::Rect) {
        ui.ctx().data_mut(|data| {
            let id = plot_bounds_id();
            if data.get_temp::<Vec<(egui::Rect, egui::Rect)>>(id).is_some() {
                data.get_temp_mut_or_default::<Vec<_>>(id).push((rect, ui.clip_rect()));
            }
        });
    }

    pub(crate) fn record_plot_data_bounds(ui: &egui::Ui, rect: egui::Rect) {
        ui.ctx().data_mut(|data| {
            if let Some(bounds) = data.get_temp_mut_or::<Option<Vec<egui::Rect>>>(
                plot_bounds_id().with("data"), None,
            ) {
                bounds.push(rect);
            }
        });
    }

    #[test]
    fn populated_foundation_fits_all_axes_and_keeps_warning_details() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dsa/vna/sample.vna");
        for (width, height) in [(960., 600.), (1366., 768.)] {
            for scale in [1., 2.] {
                let ctx = egui::Context::default();
                let mut app = trace_layout_app(&ctx);
                app.load_user_paths(vec![source.clone()]);
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))),
                    ..Default::default()
                };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                let paint = |app: &mut VnaEguiApp, events| {
                    app.sync_snapshot();
                    let palette = Palette::of(app.dark);
                    let mut input = input.clone();
                    input.events = events;
                    ctx.run(input, |ctx| {
                        ctx.data_mut(|data| {
                            data.insert_temp(plot_bounds_id(), Vec::<(egui::Rect, egui::Rect)>::new());
                            data.insert_temp(plot_bounds_id().with("data"), Some(Vec::<egui::Rect>::new()));
                        });
                        app.render_top_bar(ctx, palette);
                        app.render_bottom_bar(ctx, palette);
                        app.render_nav_rail(ctx, palette);
                        app.render_inspector(ctx, palette);
                        app.render_main_area(ctx, palette, app.snapshot.busy);
                    })
                };
                let limit = Instant::now() + Duration::from_secs(8);
                while app.snapshot.busy || app.snapshot.datasets.is_empty() {
                    paint(&mut app, vec![]);
                    assert!(Instant::now() < limit, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                    std::thread::sleep(Duration::from_millis(5));
                }
                app.analysis_tab = AnalysisTab::Foundation;
                while app.snapshot.foundation_report.is_none() {
                    paint(&mut app, vec![]);
                    assert!(Instant::now() < limit, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                    std::thread::sleep(Duration::from_millis(5));
                }
                let warnings = app.snapshot.foundation_report.as_ref().unwrap().warnings.clone();
                assert!(!warnings.is_empty());
                let warning_label = format!("地面振动提示 ({})", warnings.len());
                for _ in 0..3 {
                    paint(&mut app, vec![]);
                }
                let output = paint(&mut app, vec![]);
                let plots = ctx.data(|data| data.get_temp::<Vec<(egui::Rect, egui::Rect)>>(plot_bounds_id()).unwrap());
                let bounds = ctx.data(|data| data.get_temp::<Option<Vec<egui::Rect>>>(plot_bounds_id().with("data")).flatten().unwrap());
                assert_eq!(plots.len(), 3);
                assert_eq!(bounds.len(), 3);
                for (((plot, clip), rect), tick) in plots.into_iter().zip(bounds).zip(["10", "10⁶", "0.2"]) {
                    assert!(clip.contains_rect(plot) && plot.bottom() <= height - 38., "{plot:?}, {clip:?}");
                    assert!(output.shapes.iter().any(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == tick => {
                            let center = text.pos + text.galley.size() / 2.;
                            center.x < rect.left() && center.x > plot.left()
                                && rect.y_range().contains(center.y) && shape.clip_rect.contains(center)
                        }
                        _ => false,
                    }), "{width}x{height} @{scale}: missing vertical tick {tick} in {rect:?}");
                    if tick == "0.2" {
                        let mut labels: Vec<_> = output.shapes.iter().filter_map(|shape| {
                            let egui::Shape::Text(text) = &shape.shape else { return None; };
                            let center = text.pos + text.galley.size() / 2.;
                            (center.x < rect.left() && center.x > plot.left()
                                && rect.y_range().contains(center.y)
                                && text.galley.text().parse::<f32>().is_ok())
                                .then_some(center.y)
                        }).collect();
                        labels.sort_by(f32::total_cmp);
                        assert_eq!(labels.len(), if width == 960. { 2 } else { 4 });
                        assert!(labels.windows(2).all(|pair| pair[1] - pair[0] >= 10.));
                    }
                }
                let warning_button = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == warning_label =>
                        Some(text.pos + text.galley.size() / 2.),
                    _ => None,
                }).unwrap();
                for pressed in [true, false] {
                    paint(&mut app, vec![egui::Event::PointerMoved(warning_button), egui::Event::PointerButton {
                        pos: warning_button, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                    }]);
                }
                let details = paint(&mut app, vec![]);
                assert!(details.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == warnings.join("\n")
                )));
            }
        }
    }

    #[test]
    fn reference_page_layouts_keep_plots_visible_at_both_sizes() {
        let pages = [
            ("VNA", NavPage::MainPlots, AnalysisTab::MainPlots, tools_view::ToolsTab::TableImport, 3),
            ("Foundation", NavPage::MainPlots, AnalysisTab::Foundation, tools_view::ToolsTab::TableImport, 3),
            ("Workspace", NavPage::Workspace, AnalysisTab::MainPlots, tools_view::ToolsTab::TableImport, 2),
            ("Modal", NavPage::Modal, AnalysisTab::MainPlots, tools_view::ToolsTab::TableImport, 2),
            ("Host frequency", NavPage::DataTools, AnalysisTab::MainPlots, tools_view::ToolsTab::TableImport, 1),
            ("Host logs", NavPage::DataTools, AnalysisTab::MainPlots, tools_view::ToolsTab::LogGroups, 1),
            ("IDE Trace", NavPage::TraceTools, AnalysisTab::MainPlots, tools_view::ToolsTab::TableImport, 2),
        ];
        for (width, height) in [(960, 600), (1366, 768)] {
            for pixels_per_point in [1.0, 2.0] {
                let ctx = egui::Context::default();
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
                for product in [Product::Test, Product::Analysis] {
                    let startup = Options {
                        product, startup_path: None, workspace_path: None,
                        startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
                        report: None, window_size: Some((width, height)),
                    };
                    let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
                    app.startup_default_pending = false;
                    let p = Palette::of(app.dark);
                    let test_page = [("Acquisition", NavPage::MainPlots, AnalysisTab::MainPlots,
                        tools_view::ToolsTab::TableImport, 2)];
                    let cases = if product == Product::Test { &test_page[..] } else { &pages[..] };
                    for &(name, page, tab, tools_tab, count) in cases {
                        app.page = page;
                        app.analysis_tab = tab;
                        app.tools_state.tab = tools_tab;
                        let mut pane = None;
                        let mut output = None;
                        let mut paint = |events| {
                            let mut input = egui::RawInput { events, screen_rect: Some(screen), ..Default::default() };
                            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point =
                                Some(pixels_per_point);
                            ctx.run(input, |ctx| {
                                ctx.data_mut(|data| {
                                    data.insert_temp(plot_bounds_id(), Vec::<(egui::Rect, egui::Rect)>::new());
                                    data.insert_temp(plot_bounds_id().with("data"), Some(Vec::<egui::Rect>::new()));
                                });
                                app.render_top_bar(ctx, p);
                                app.render_bottom_bar(ctx, p);
                                app.render_nav_rail(ctx, p);
                                let panel_left = ctx.available_rect().left();
                                app.render_inspector(ctx, p);
                                pane = Some((panel_left, ctx.available_rect().left(), ctx.available_rect().bottom()));
                                app.render_main_area(ctx, p, false);
                            })
                        };
                        for _ in 0..3 {
                            output = Some(paint(vec![]));
                        }
                        if name == "Workspace" && width == 960 {
                            let splitter_id = egui::Id::new("workspace_plot_splitter");
                            let start = ctx.read_response(splitter_id).unwrap().rect.center();
                            let pointer = |pos, pressed| egui::Event::PointerButton {
                                pos, pressed, modifiers: egui::Modifiers::NONE, button: egui::PointerButton::Primary,
                            };
                            let end = start + egui::vec2(35., 0.);
                            paint(vec![egui::Event::PointerMoved(start), pointer(start, true),
                                egui::Event::PointerMoved(end), pointer(end, false)]);
                            paint(vec![]);
                            assert!(ctx.read_response(splitter_id).unwrap().rect.center().x >= start.x + 30.,
                                "the plot divider should widen the plots");
                            paint(vec![egui::Event::PointerMoved(end), pointer(end, true)]);
                            paint(vec![egui::Event::PointerMoved(start)]);
                            paint(vec![pointer(start, false)]);
                            output = Some(paint(vec![]));
                        }
                        let plots = ctx.data(|data| data.get_temp::<Vec<(egui::Rect, egui::Rect)>>(plot_bounds_id()).unwrap());
                        if matches!(name, "Acquisition" | "VNA" | "Foundation" | "Workspace" | "IDE Trace") {
                            let bounds = ctx.data(|data| data.get_temp::<Option<Vec<egui::Rect>>>(
                                plot_bounds_id().with("data"),
                            ).flatten().unwrap());
                            assert_eq!(bounds.len(), count);
                            if name == "VNA" {
                                let reference_height = if width == 960 { 108.4 } else { 164.4 };
                                let step = if bounds.len() >= 2 { bounds[1].top() - bounds[0].top() } else { 0. };
                                for (index, rect) in bounds.iter().enumerate() {
                                    assert!(rect.height() >= reference_height
                                        && (rect.height() - bounds[0].height()).abs() <= 1.
                                        && (rect.top() - (bounds[0].top() + index as f32 * step)).abs() <= 2.
                                        && (rect.left() - 562.).abs() <= 4.
                                        && (rect.right() - (width as f32 - 19.)).abs() <= 4.,
                                        "{width}x{height} @{pixels_per_point} analysis data area {index}: {rect:?}");
                                    let labels: Vec<_> = output.as_ref().unwrap().shapes.iter().filter_map(|shape| {
                                        let egui::Shape::Text(text) = &shape.shape else { return None; };
                                        let center = text.pos + text.galley.size() / 2.;
                                        (center.x < rect.left() && center.x > rect.left() - 36.
                                            && rect.y_range().contains(center.y)
                                            && text.galley.job.text.parse::<f32>().is_ok())
                                            .then_some(text.galley.job.text.as_str())
                                    }).collect();
                                    assert_eq!(labels, ["0.2", "0.4", "0.6", "0.8"],
                                        "{width}x{height} @{pixels_per_point} vertical ticks for plot {index}");
                                    let axis_lines = [[rect.left_top(), rect.left_bottom()],
                                        [rect.left_bottom(), rect.right_bottom()]];
                                    for line in axis_lines {
                                        assert!(output.as_ref().unwrap().shapes.iter().any(|shape| matches!(
                                            &shape.shape, egui::Shape::LineSegment { points, stroke }
                                                if *points == line && stroke.color == p.axis
                                                    && stroke.width * pixels_per_point == 1.
                                        )), "{width}x{height} @{pixels_per_point} missing axis {line:?}");
                                    }
                                    if index == 0 {
                                        println!("empty_main_y_ticks_{width}x{height}@{pixels_per_point}={}", labels.join(","));
                                    }
                                }
                            }
                            let first = bounds[0];
                            for rect in &bounds[1..] {
                                assert!((rect.height() - first.height()).abs() <= 1.5,
                                    "{width}x{height} @{pixels_per_point} {name}: uneven drawing areas {bounds:?}");
                                assert!((rect.left() - first.left()).abs() <= 1.5
                                    && (rect.right() - first.right()).abs() <= 1.5,
                                    "{width}x{height} @{pixels_per_point} {name}: unaligned drawing areas {bounds:?}");
                            }
                        }
                        let (left, right, bottom) = pane.unwrap();
                        println!("{width}x{height} @{pixels_per_point} {name}: {plots:?}");
                        assert_eq!(plots.len(), count);
                        let (reference_left, reference_right) = match name {
                            "Acquisition" => (524.0, 11.0),
                            "VNA" | "Foundation" => (520.0, 13.0),
                            "Workspace" if width == 960 => (545.0, 315.0),
                            "Workspace" => (545.0, 315.0),
                            "Modal" => (if width == 960 { 604.0 } else { 667.0 }, 20.0),
                            "Host frequency" | "Host logs" => (534.0, 14.0),
                            "IDE Trace" => (522.0, 15.0),
                            _ => unreachable!(),
                        };
                        let mut previous_bottom = 0.0;
                        for (rect, clip) in plots {
                            assert!(rect.width() >= 75.0 && rect.height() >= 60.0, "{rect:?}");
                            let visible = screen.intersect(clip)
                                .expand(if name == "Workspace" && width == 960 { 0.0 } else { 3.0 });
                            assert!(visible.contains_rect(rect), "{name}: {rect:?} clipped by {visible:?}");
                            assert!((rect.left() - reference_left).abs() <= 10.0, "{name}: {rect:?}");
                            assert!((screen.right() - rect.right() - reference_right).abs() <= 10.0, "{name}: {rect:?}");
                            if name == "IDE Trace" && previous_bottom == 0. {
                                assert!((rect.top() - 130.).abs() <= 3.,
                                    "{name} first drawing row at {width}x{height} @{pixels_per_point}: {rect:?}");
                            }
                            assert!(rect.top() >= previous_bottom, "{name}: stacked plots overlap");
                            previous_bottom = rect.bottom();
                        }
                        if product == Product::Test {
                            assert!((right - left - 516.0).abs() <= 1.0, "{left}..{right}");
                            let shapes = output.unwrap().shapes;
                            let channel_shapes: Vec<_> = shapes.iter().filter_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) if text.galley.job.text.contains("CH ") =>
                                    Some((&text.galley.job.text, text.pos, shape.clip_rect)),
                                _ => None,
                            }).collect();
                            for (label, expected) in [("1  CH 1", 1), ("2  CH 2", 1), ("3  CH 3", 1), ("4  CH 4", 1),
                                ("1  CH 2", 1), ("2  CH 3", 1), ("3  CH 4", 1)]
                            {
                                assert_eq!(shapes.iter().filter(|shape| match &shape.shape {
                                    egui::Shape::Text(text) => text.galley.job.text == label
                                        && shape.clip_rect.contains(text.pos + text.galley.size() * 0.5),
                                    _ => false,
                                }).count(), expected, "{label} at {width}x{height}: {channel_shapes:?}");
                            }
                            let arm = shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) if text.galley.job.text == "预备" => Some(text.pos + text.galley.size()),
                                _ => None,
                            }).expect("trigger controls below processing panel");
                            assert!(arm.y < bottom);
                        } else {
                            assert!((left - 204.0).abs() <= 1.0, "{left}");
                            if name == "VNA" {
                                assert!((right - 513.).abs() <= 1.);
                                let [start, end] = ["analysis_time_start", "analysis_time_end"]
                                    .map(|id| ctx.read_response(egui::Id::new(id)).unwrap().rect);
                                assert!((start.center().y - end.center().y).abs() <= 1.
                                    && (start.width() - end.width()).abs() <= 1. && end.right() < right,
                                    "unaligned time inputs at {width}x{height} @{pixels_per_point}: {start:?} {end:?}");
                                let shapes = &output.as_ref().unwrap().shapes;
                                let label_left = |label| shapes.iter().find_map(|shape| match &shape.shape {
                                    egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos.x),
                                    _ => None,
                                }).unwrap();
                                assert!((label_left("起始时间") - label_left("PSD 来源")).abs() <= 1.);
                                for label in ["加载文件", "FFT块长", "数据列表", "重命名", "起始时间",
                                    "结束时间", "PSD 来源", "物理量", "主图倍率", "Low", "High",
                                    "Detrend", "Order", "绘图", "保持:关", "清空图像", "导出数据"]
                                {
                                    assert!(shapes.iter().any(|shape| match &shape.shape {
                                        egui::Shape::Text(text) if text.galley.job.text == label => {
                                            let pos = text.pos + text.galley.size() * 0.5;
                                            pos.x >= 210. && pos.x < 510. && pos.y < bottom && shape.clip_rect.contains(pos)
                                        }
                                        _ => false,
                                    }), "{label} clipped at {width}x{height} @{pixels_per_point}: {:?}",
                                        shapes.iter().filter_map(|shape| match &shape.shape {
                                            egui::Shape::Text(text) if text.galley.job.text == label =>
                                                Some((text.pos, shape.clip_rect)),
                                            _ => None,
                                        }).collect::<Vec<_>>());
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn analysis_readme_wraps_and_copies_without_squeezing_the_plots() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dsa/vna/sample.vna");
        let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let directory = std::env::temp_dir().join(format!("vna-readme-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        let sample = directory.join(format!("{}004.vna", "长文件名".repeat(12)));
        let readme = directory.join("readme.txt");
        let body = format!("004: 工况 A\n{}{}\n{}", "中文记录".repeat(36), "a".repeat(90), "短行\n".repeat(50));
        std::fs::copy(source, &sample).unwrap();
        std::fs::write(&readme, &body).unwrap();

        for (width, height) in [(960, 600), (1366, 768)] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(2.);
            let mut app = VnaEguiApp::new_with_context(&ctx, Options {
                product: Product::Analysis, startup_path: Some(sample.clone()), workspace_path: None,
                startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
                report: None, window_size: Some((width, height)),
            }, Instant::now());
            let deadline = Instant::now() + Duration::from_secs(5);
            while app.snapshot.datasets.is_empty() {
                app.sync_snapshot();
                assert!(Instant::now() < deadline, "{}: {:?}", app.snapshot.status, app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width as f32, height as f32));
            let p = Palette::of(false);
            let paint = |app: &mut VnaEguiApp, events| {
                let mut plot_column = egui::Rect::NOTHING;
                let output = ctx.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                    ctx.data_mut(|data| {
                        data.insert_temp(plot_bounds_id().with("data"), Some(Vec::<egui::Rect>::new()));
                    });
                    app.render_top_bar(ctx, p);
                    app.render_bottom_bar(ctx, p);
                    app.render_nav_rail(ctx, p);
                    app.render_inspector(ctx, p);
                    plot_column = ctx.available_rect();
                    app.render_main_area(ctx, p, false);
                });
                (plot_column, output)
            };
            let click = |app: &mut VnaEguiApp, pos| {
                let event = |pressed| egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                };
                paint(app, vec![egui::Event::PointerMoved(pos), event(true)]);
                paint(app, vec![event(false)]);
                paint(app, vec![])
            };
            let text = |output: &egui::FullOutput, pattern: &dyn Fn(&str) -> bool| {
                output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if pattern(&text.galley.job.text) =>
                        Some((egui::Rect::from_min_size(text.pos, text.galley.size()),
                            shape.clip_rect, text.galley.rows.len())),
                    _ => None,
                }).unwrap()
            };
            paint(&mut app, vec![]);
            let (closed_column, output) = paint(&mut app, vec![]);
            let button = text(&output, &|text| text == "查看 readme").0.center();
            let (open_column, output) = click(&mut app, button);
            assert!(app.show_readme_panel);
            let (summary, summary_clip, summary_rows) = text(&output, &|text| text.starts_with("文件: 长文件名"));
            let (preview, preview_clip, preview_rows) = text(&output, &|text| text.starts_with("004: 工况 A"));
            assert!(summary_rows > 4 && preview_rows > body.lines().count());
            assert!(summary.right() <= summary_clip.right() + 1.);
            assert!(preview.right() <= preview_clip.right() + 1.);
            assert!(preview_clip.height() >= 150.);
            assert!(preview_clip.bottom() <= open_column.bottom() + 3., "{preview_clip:?} vs {open_column:?}");
            let plots = ctx.data(|data| data.get_temp::<Option<Vec<egui::Rect>>>(
                plot_bounds_id().with("data")).flatten().unwrap());
            assert_eq!(plots.len(), 3);
            assert!(plots.iter().all(|rect| rect.width() > 150. && open_column.contains_rect(*rect)), "{plots:?}");
            assert!(plots.iter().all(|rect| (rect.height() - plots[0].height()).abs() <= 1.), "{plots:?}");
            let readme_width = egui::containers::panel::PanelState::load(&ctx, egui::Id::new("readme_side_panel"))
                .unwrap().rect.width();
            assert!((readme_width - 245.).abs() <= 1., "readme width {readme_width}");
            assert!(open_column.width() >= if width == 960 { 240. } else { 600. }, "{open_column:?}");
            let point = preview.min + egui::vec2(8., 8.);
            click(&mut app, point);
            let select_all = egui::Event::Key {
                key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::COMMAND,
            };
            let (_, copied) = paint(&mut app, vec![select_all, egui::Event::Copy]);
            assert_eq!(copied.platform_output.copied_text, body);
            let (_, output) = paint(&mut app, vec![egui::Event::Text("不能修改".into())]);
            assert_eq!(app.analysis_readme().unwrap().text(), body);
            let close = text(&output, &|text| text == "收起 readme").0.center();
            let (reopened_column, _) = click(&mut app, close);
            assert!(!app.show_readme_panel);
            assert_eq!(reopened_column, closed_column);
            println!("readme_panel_{width}x{height}=wrapped/copied/restored");
            println!("readme_plot_column_{width}x{height}={:.1}->{:.1}->{:.1}",
                closed_column.width(), open_column.width(), reopened_column.width());
        }
        std::fs::remove_file(readme).unwrap();
        std::fs::remove_file(sample).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn analysis_plot_stack_keeps_room_for_wrapped_controls_at_minimum_width() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(760., 520.));
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: Some((760, 520)),
        }, Instant::now());
        let p = Palette::of(false);
        for _ in 0..3 {
            let _ = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
                ctx.data_mut(|data| data.insert_temp(plot_bounds_id(), Vec::<(egui::Rect, egui::Rect)>::new()));
                app.render_top_bar(ctx, p);
                app.render_bottom_bar(ctx, p);
                app.render_nav_rail(ctx, p);
                app.render_inspector(ctx, p);
                app.render_main_area(ctx, p, false);
            });
        }
        let plots = ctx.data(|data| data.get_temp::<Vec<(egui::Rect, egui::Rect)>>(plot_bounds_id()).unwrap());
        assert_eq!(plots.len(), 3);
        assert!(plots[0].1.contains_rect(plots[0].0));
        assert!(plots.windows(2).all(|pair| pair[0].0.bottom() < pair[1].0.top()), "{plots:?}");
        assert!(plots.iter().all(|(rect, _)| rect.height() >= 80.0), "{plots:?}");
    }

    #[test]
    fn test_product_layout_fits_960x600() {
        let ctx = egui::Context::default();
        let startup = Options {
            product: Product::Test,
            startup_path: None,
            workspace_path: None,
            startup_measurement_stdin: false,
            startup_acquisition: None,
            smoke_ms: None,
            report: None,
            window_size: Some((960, 600)),
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
        app.startup_default_pending = false;
        let channels: Vec<String> = app.snapshot.session.ai_channels.iter().map(|c| c.name.clone()).collect();
        if !channels.is_empty() {
            app.snapshot.channels = channels.clone();
            let samples: Vec<Vec<f64>> = (0..channels.len())
                .map(|c| (0..128).map(|i| ((i as f64) * 0.1 + c as f64).sin()).collect())
                .collect();
            let mut s = app.snapshot.session.clone();
            s.acquisition.frame_size = 128;
            let frame = vna_core::Frame {
                sample_rate: s.acquisition.sample_rate,
                channel_names: channels,
                volts: samples,
                frame_index: 0,
                start_unix_ns: 0,
                metadata: Default::default(),
            };
            if let Ok(mut proc) = vna_core::dsp::Processor::new(s, false) {
                if let Ok(meas) = proc.process(&frame) {
                    app.snapshot.measurement = Some(std::sync::Arc::new(meas));
                    app.snapshot.time = std::sync::Arc::new(frame.volts);
                }
            }
        }
        let p = Palette::of(false);
        let draw = |app: &mut VnaEguiApp, events| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960.0, 600.0))),
                events,
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(2.);
            let mut divider_id = egui::Id::NULL;
            let mut content_rect = egui::Rect::NOTHING;
            let _ = ctx.run(input, |ctx| {
                app.render_top_bar(ctx, p);
                app.render_bottom_bar(ctx, p);
                app.render_inspector(ctx, p);
                let panel = egui::CentralPanel::default()
                    .frame(egui::Frame::none().fill(p.window_bg).inner_margin(Margin::same(8.0)))
                    .show(ctx, |ui| {
                        app.render_test_toolbar(ui, p);
                        ui.add_space(4.0);
                        divider_id = ui.make_persistent_id("acquisition-plot-divider");
                        app.render_main_plots(ui, p);
                        ui.min_rect()
                    });
                content_rect = panel.inner;
            });
            assert!(
                ctx.screen_rect().expand(1.0).contains_rect(content_rect),
                "PythonVNATest 960x600 overflow: content_rect={:?}, screen={:?}",
                content_rect, ctx.screen_rect()
            );
            ctx.read_response(divider_id).expect("acquisition plot divider").rect
        };
        for _ in 0..3 {
            draw(&mut app, vec![]);
        }
        let before = draw(&mut app, vec![]);
        let start = before.center();
        let end = start + egui::vec2(0., 42.);
        let event = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        draw(&mut app, vec![egui::Event::PointerMoved(start), event(start, true)]);
        draw(&mut app, vec![egui::Event::PointerMoved(end)]);
        draw(&mut app, vec![event(end, false)]);
        let after = draw(&mut app, vec![]);
        assert!(after.center().y > before.center().y + 30.);
        assert!(app.upper.cursor.is_none() && app.lower.cursor.is_none());
        assert!(app.upper.history.previous.is_empty() && app.lower.history.previous.is_empty());
    }

    #[test]
    fn batch1_busy_cancel_error_and_all_trace_slots_work_across_both_apps() {
        let ctx = egui::Context::default();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1366., 768.));

        // 1. PythonVNATest busy, error details/dismiss/retry, and disabled "分析".
        let mut test_app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None,
            smoke_ms: None, report: None, window_size: Some((1366, 768)),
        }, Instant::now());
        test_app.startup_default_pending = false;
        let paint_test = |app: &mut VnaEguiApp, events| {
            ctx.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                let p = Palette::of(app.dark);
                app.render_top_bar(ctx, p);
                app.render_bottom_bar(ctx, p);
                egui::CentralPanel::default().show(ctx, |ui| app.render_test_toolbar(ui, p));
            }).shapes
        };
        test_app.snapshot.running = true;
        test_app.snapshot.acquisition_can_stop = true;
        test_app.snapshot.error = Some("采集错误样本".into());
        test_app.snapshot.error_revision = 1;
        let shapes = paint_test(&mut test_app, vec![]);
        let pos = |shapes: &[egui::epaint::ClippedShape], label: &str| {
            shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label => Some(text.pos + text.galley.size() * 0.5),
                _ => None,
            })
        };
        let click_at = |paint_fn: &mut dyn FnMut(Vec<egui::Event>) -> Vec<egui::epaint::ClippedShape>, p: egui::Pos2| {
            paint_fn(vec![egui::Event::PointerMoved(p), egui::Event::PointerButton {
                pos: p, pressed: true, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            }]);
            paint_fn(vec![egui::Event::PointerButton {
                pos: p, pressed: false, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            }]);
        };
        let analysis_pos = pos(&shapes, "分析").unwrap();
        click_at(&mut |ev| paint_test(&mut test_app, ev), analysis_pos);
        assert!(test_app.snapshot.error.is_some());
        assert!(pos(&shapes, "错误详情").is_some());
        let ignore_pos = pos(&shapes, "忽略").unwrap();
        click_at(&mut |ev| paint_test(&mut test_app, ev), ignore_pos);
        let after_ignore = paint_test(&mut test_app, vec![]);
        assert!(pos(&after_ignore, "错误详情").is_none());
        test_app.snapshot.error_revision = 2;
        let after_new_err = paint_test(&mut test_app, vec![]);
        assert!(pos(&after_new_err, "错误详情").is_some());
        let file_pos = pos(&after_new_err, "文件").unwrap();
        for pressed in [true, false] {
            paint_test(&mut test_app, vec![egui::Event::PointerMoved(file_pos),
                egui::Event::PointerButton {
                    pos: file_pos, pressed, button: egui::PointerButton::Secondary,
                    modifiers: egui::Modifiers::NONE,
                }]);
        }
        let file_tools = paint_test(&mut test_app, vec![]);
        assert!(pos(&file_tools, "扩展采集工具").is_some());

        // 2. VIanalysis busy -> "取消任务" visible, menu/inspector disabled, and all 14 traces across 3 slots.
        let mut vi_app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None,
            smoke_ms: None, report: None, window_size: Some((1366, 768)),
        }, Instant::now());
        vi_app.startup_default_pending = false;
        let paint_vi = |app: &mut VnaEguiApp, events| {
            ctx.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                let p = Palette::of(app.dark);
                app.render_top_bar(ctx, p);
                app.render_bottom_bar(ctx, p);
                app.render_nav_rail(ctx, p);
                app.render_inspector(ctx, p);
                app.render_main_area(ctx, p, app.snapshot.busy);
            }).shapes
        };
        vi_app.snapshot.busy = true;
        vi_app.snapshot.status = "正在计算…".into();
        let busy_shapes = paint_vi(&mut vi_app, vec![]);
        assert!(pos(&busy_shapes, "取消任务").is_some());
        let clear_pos = pos(&busy_shapes, "清空图像").unwrap();
        vi_app.upper.cleared = false;
        click_at(&mut |ev| paint_vi(&mut vi_app, ev), clear_pos);
        assert!(!vi_app.upper.cleared, "清空图像 must be disabled while busy");
        vi_app.snapshot.busy = false;

        // Verify all 14 traces can be chosen across slots cleanly via the header bar combos.
        for &(kind, _) in crate::plot::ALL_TRACES {
            vi_app.third.replace_trace(kind);
            assert_eq!(vi_app.third.trace, kind);
            assert_eq!(vi_app.upper.trace, TraceKind::Time);
            assert_eq!(vi_app.lower.trace, TraceKind::Psd);
        }
        let _ = paint_vi(&mut vi_app, vec![]);
    }

    #[test]
    fn host_loaded_files_stay_isolated_from_vna_data_list() {
        let dir = std::env::temp_dir().join(format!(
            "vna_host_iso_{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let host_csv = dir.join("host_sensor_isolated.csv");
        std::fs::write(&host_csv, "Freq,Mag\n1.0,2.0\n2.0,4.0\n3.0,6.0\n").unwrap();

        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None,
            smoke_ms: None, report: None, window_size: Some((1366, 768)),
        }, Instant::now());
        app.startup_default_pending = false;
        app.runtime.request(Request::LoadHostFiles { paths: vec![host_csv.clone()] });
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            app.sync_snapshot();
            if app.snapshot.load_report.as_ref().is_some_and(|r| r.finished) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(app.snapshot.load_report.as_ref().is_some_and(|r| r.finished), "host file load timed out");
        assert!(
            !app.snapshot.tables.is_empty() || !app.snapshot.datasets.is_empty(),
            "host file should be stored for ToolsView"
        );
        assert!(
            analysis_series::rows(&app.snapshot.datasets).is_empty(),
            "host datasets must not appear in VNA analysis_series::rows"
        );
        assert!(
            app.snapshot.tables.iter().all(analysis_series::is_host_table),
            "host tables must be tagged host_analysis"
        );
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1366., 768.));
        let output = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
            let p = Palette::of(app.dark);
            app.render_inspector(ctx, p);
        });
        let found_host_in_vna_list = output.shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Text(text) => text.galley.job.text.contains("host_sensor_isolated"),
            _ => false,
        });
        assert!(!found_host_in_vna_list, "host file must not render in VNA 数据列表");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drag_channel_to_single_plot_updates_only_target_slot() {
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Analysis, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None,
            smoke_ms: None, report: None, window_size: Some((1366, 768)),
        }, Instant::now());
        app.startup_default_pending = false;

        let ch1 = AnalysisChannelKey { dataset: 1, channel: "CH1".into() };
        let ch2 = AnalysisChannelKey { dataset: 1, channel: "CH2".into() };
        app.set_plotted_analysis_channels(Some(vec![ch1.clone()]));
        app.analysis_plot_open[1] = false; // collapsed target plot should auto-expand on drop

        app.plot_channels_in_single_slot(PlotSlot::Lower, vec![ch2.clone()], "CH2");

        assert!(app.analysis_plot_open[1], "dropping onto a collapsed plot should expand it");
        assert_eq!(app.active_plot, PlotSlot::Lower);
        assert_eq!(app.upper.analysis_channels.as_deref(), Some(&[ch1.clone()][..]));
        assert_eq!(app.lower.analysis_channels.as_deref(), Some(&[ch2][..]));
        assert_eq!(app.third.analysis_channels.as_deref(), Some(&[ch1][..]));
    }

    #[test]
    fn dragging_a_channel_keeps_the_other_plots_legends_visible() {
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let mut app = trace_layout_app(&ctx);
        let path = std::env::temp_dir().join(format!("vna-drag-legend-{}.csv", std::process::id()));
        std::fs::write(&path, "Time,Ref,Resp\n0,1,4\n0.01,2,3\n0.02,3,2\n0.03,4,1\n").unwrap();
        app.load_user_paths(vec![path.clone()]);
        fn wait_for(app: &mut VnaEguiApp, ready: impl Fn(&Snapshot) -> bool) {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                app.sync_snapshot();
                if !app.snapshot.busy && ready(&app.snapshot) { break; }
                assert!(Instant::now() < deadline, "{:?}", app.snapshot.error);
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        wait_for(&mut app, |state| !state.datasets.is_empty());
        std::fs::remove_file(path).unwrap();
        let rows = analysis_series::rows(&app.snapshot.datasets);
        let [first, dragged] = rows.as_slice() else { panic!("expected two data channels"); };
        let curve = vna_core::workspace::WorkspaceCurve {
            id: 0, name: "Saved trace".into(), trace: TraceKind::Time, unit: "V".into(),
            data: vna_core::workspace::CurveData::Real { x: vec![0., 0.01], y: vec![Some(0.), Some(2.)] },
            provenance: Default::default(), nonpositive_clipped: false,
        };
        app.runtime.request(Request::Workspace(WorkspaceRequest::AddCurves(vec![curve])));
        wait_for(&mut app, |state| state.workspace.curves.iter().any(|curve| curve.name == "Saved trace"));
        let id = app.snapshot.workspace.curves.iter().find(|curve| curve.name == "Saved trace").unwrap().id;
        app.runtime.request(Request::Workspace(WorkspaceRequest::Plot { ids: vec![id], slot: PlotSlot::Lower }));
        wait_for(&mut app, |state| state.plot_curves(PlotSlot::Lower).as_slice() == [id]);
        for panel in [&mut app.upper, &mut app.lower, &mut app.third] {
            panel.replace_trace(TraceKind::Time);
        }
        app.set_plotted_analysis_channels(Some(vec![first.key.clone()]));
        app.analysis_plot_open[1] = false;
        let time = std::cell::Cell::new(0.);
        let next_frame = || {
            time.set(time.get() + 0.04);
            Some(time.get())
        };
        let paint = |app: &mut VnaEguiApp, events| {
            ctx.run(egui::RawInput {
                events,
                time: next_frame(),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            }, |ctx| app.update_with_hwnd(ctx, None, "test"))
        };
        let check_legend = |app: &VnaEguiApp, shapes: &[egui::epaint::ClippedShape]| {
            for panel in [&app.upper, &app.third] {
                let plot = panel.smoke_report(&[]);
                let rect = plot["data_rect"].as_array().unwrap();
                let coord = |index: usize| rect[index].as_f64().unwrap() as f32;
                let frame = egui::Rect::from_min_max(egui::pos2(coord(0), coord(1)), egui::pos2(coord(2), coord(3)));
                assert!(shapes.iter().any(|shape| match &shape.shape {
                    egui::Shape::Text(text) => text.galley.job.text == first.label
                        && frame.contains(text.pos) && shape.clip_rect.expand(1.).contains_rect(
                            egui::Rect::from_min_size(text.pos, text.galley.size())),
                    _ => false,
                }), "legend missing in {}: {plot}", panel.id);
            }
        };
        paint(&mut app, vec![]);
        let before = paint(&mut app, vec![]);
        check_legend(&app, &before.shapes);
        let button = |pos, pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        let open_window = plot::tests::shape_label(&before.shapes, "图窗").unwrap();
        paint(&mut app, vec![egui::Event::PointerMoved(open_window)]);
        paint(&mut app, vec![button(open_window, true)]);
        paint(&mut app, vec![button(open_window, false)]);
        let check_detached = |output: &egui::FullOutput| {
            let (id, viewport) = output.viewport_output.iter().find(|(_, window)| window.viewport_ui_cb.is_some())
                .expect("the independent plot should stay open");
            let mut input = egui::RawInput {
                viewport_id: *id,
                time: next_frame(),
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900., 560.))),
                ..Default::default()
            };
            input.viewports.insert(*id, egui::ViewportInfo { parent: Some(egui::ViewportId::ROOT), ..Default::default() });
            let detached = ctx.run(input, |ctx| viewport.viewport_ui_cb.as_ref().unwrap()(ctx));
            assert!(plot::tests::shape_label(&detached.shapes, &first.label).is_some());
        };
        let before = paint(&mut app, vec![]);
        check_detached(&before);
        let before = paint(&mut app, vec![]);
        let origin = before.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == dragged.label => {
                let center = text.pos + text.galley.size() / 2.;
                (center.x < app.content_rect.left() && shape.clip_rect.contains(center)).then_some(center)
            }
            _ => None,
        }).expect("visible channel row in the data list");
        let upper = app.upper.smoke_report(&[]);
        let third = app.third.smoke_report(&[]);
        let upper_bottom = upper["plot_rect"][3].as_f64().unwrap() as f32;
        let third_top = third["plot_rect"][1].as_f64().unwrap() as f32;
        let destination = before.shapes.iter().find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.job.text == "2"
                && text.pos.x > origin.x && (upper_bottom..third_top).contains(&text.pos.y) =>
                Some(text.pos + text.galley.size() / 2.),
            _ => None,
        }).expect("collapsed plot badge");
        paint(&mut app, vec![egui::Event::PointerMoved(origin)]);
        paint(&mut app, vec![button(origin, true)]);
        paint(&mut app, vec![egui::Event::PointerMoved(origin + egui::vec2(16., 0.))]);
        assert!(app.dragging_analysis_channels.is_some(), "drag should start in the data list");
        paint(&mut app, vec![egui::Event::PointerMoved(destination)]);
        paint(&mut app, vec![button(destination, false)]);
        assert!(app.analysis_plot_open[1], "the target plot must expand");
        assert_eq!(app.lower.analysis_channels.as_deref(), Some(std::slice::from_ref(&dragged.key)));
        wait_for(&mut app, |state| state.plot_curves(PlotSlot::Lower).is_empty());
        let after = paint(&mut app, vec![]);
        check_legend(&app, &after.shapes);
        check_detached(&after);
    }

    #[test]
    fn acquisition_singleline_parameter_fields_center_text_vertically() {
        let ctx = egui::Context::default();
        let mut app = VnaEguiApp::new_with_context(&ctx, Options {
            product: Product::Test, startup_path: None, workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None,
            smoke_ms: None, report: None, window_size: Some((1366, 768)),
        }, Instant::now());
        app.startup_default_pending = false;
        app.session_draft.ai_channels[0].label = "CH_CENTER_TEST".into();
        app.session_draft.ai_channels[0].engineering_unit = "m/s2".into();

        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1366., 768.));
        let output = ctx.run(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ctx| {
            let p = Palette::of(app.dark);
            app.render_inspector(ctx, p);
        });
        for needle in ["CH_CENTER_TEST", "m/s2"] {
            let text_rect = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == needle => {
                    Some(egui::Rect::from_min_size(text.pos, text.galley.size()))
                }
                _ => None,
            }).unwrap_or_else(|| panic!("missing text {needle}"));
            let box_rect = output.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.rect.contains_rect(text_rect.shrink(1.0))
                        && rect.rect.height() >= 20.0
                        && rect.rect.height() <= 32.0 =>
                {
                    Some(rect.rect)
                }
                _ => None,
            }).min_by(|a, b| a.area().total_cmp(&b.area()))
                .unwrap_or_else(|| panic!("missing enclosing input box for {needle} ({text_rect:?})"));
            let dy = (text_rect.center().y - box_rect.center().y).abs();
            assert!(
                dy <= 1.5,
                "text {needle} is not vertically centered in box {box_rect:?}: text={text_rect:?}, dy={dy}"
            );
        }
    }
}

impl VnaEguiApp {
    fn render_main_area(&mut self, ctx: &egui::Context, p: Palette, working: bool) -> egui::Rect {
        let margin = if self.product == Product::Analysis && self.page == NavPage::MainPlots {
            let top = if self.analysis_tab == AnalysisTab::MainPlots { 0. } else { 4. };
            Margin { left: 0., right: 5., top, bottom: 2. }
        } else if self.product == Product::Analysis {
            let top = if self.page == NavPage::TraceTools { 1. } else { 4. };
            Margin { left: 6., right: 6., top, bottom: 4. }
        } else {
            Margin { left: 2., right: 6., top: 4., bottom: 2. }
        };
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(p.window_bg).inner_margin(margin))
            .show(ctx, |ui| {
                if self.product == Product::Test && (!self.show_inspector || self.page != NavPage::MainPlots) {
                    self.render_test_toolbar(ui, p);
                    ui.add_space(4.0);
                }
                match self.page {
                    NavPage::MainPlots => {
                        if self.product == Product::Analysis {
                            let main_plots = self.analysis_tab == AnalysisTab::MainPlots;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                ui.spacing_mut().interact_size.y = if main_plots { 19. } else { 29. };
                                self.analysis_tab = theme::tab_group(ui, self.analysis_tab,
                                    [(AnalysisTab::MainPlots, "主界面"), (AnalysisTab::Foundation, "地面振动")], p);
                            });
                            egui::Frame::none()
                                .inner_margin(if main_plots {
                                    Margin { left: 6., right: 6., top: 0., bottom: 0. }
                                } else {
                                    Margin { left: 6., right: 6., top: 4., bottom: 4. }
                                })
                                .show(ui, |ui| match self.analysis_tab {
                                    AnalysisTab::MainPlots => {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        self.render_main_plots(ui, p);
                                    }
                                    AnalysisTab::Foundation => {
                                        egui::ScrollArea::vertical().show(ui, |ui| {
                                            foundation_view::render(ui, &mut self.foundation_state, &self.snapshot,
                                                &self.runtime, p, self.analysis_hold_plots, &mut self.status_toast);
                                        });
                                    }
                                });
                        } else {
                            self.render_main_plots(ui, p);
                        }
                    }
                NavPage::Workspace => {
                    self.workspace_state.set_analysis_options(&self.workspace_analysis_opts);
                    let mut filter_message = None;
                    let settings = self.mimo_dataset_psd_settings();
                    let display = vna_ui::mimo_display::MimoDisplay {
                        quantity: self.analysis_opts.quantity,
                        highpass: settings.filter.highpass_enabled.then_some(settings.filter.highpass_hz),
                    };
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        workspace_view::render_workspace_page(
                            ui,
                            &mut self.workspace_state,
                            &self.snapshot,
                            &self.runtime,
                            p,
                            &mut self.status_toast,
                            &mut self.mimo_state,
                            display,
                            |ui, state| {
                                self.workspace_time_window_edit.render(ui, self.snapshot.dataset.as_deref(),
                                    &mut self.workspace_analysis_opts, &[], working, &mut filter_message);
                                analysis_view::render_time_filter(ui, &mut self.workspace_analysis_opts, working);
                                state.set_analysis_options(&self.workspace_analysis_opts);
                            },
                        );
                    });
                    if let Some(message) = filter_message {
                        self.status_toast = Some(message);
                    }
                    let settings = self.mimo_dataset_psd_settings();
                    mimo_view::render_dialog(ctx, &mut self.mimo_state, &self.snapshot, &self.runtime, p, settings);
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
                NavPage::TraceTools => {
                    self.trace_state.get_or_insert_with(Default::default)
                        .render(ui, p, &mut self.status_toast);
                }
                NavPage::AcqSettings => {
                    let backend_id = BACKENDS[self.backend_index].0;
                    let display = if self.acq_state.tab == acquisition_view::AcqTab::DefaultsDasp {
                        self.acquisition_display()
                    } else {
                        Default::default()
                    };
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        if backend_id == "usb" && self.acq_state.tab == acquisition_view::AcqTab::Channels {
                            self.render_usb_display_ranges(ui);
                        }
                        acquisition_view::render_acquisition_settings_page(
                            ui,
                            &mut self.acq_state,
                            &mut self.session_draft,
                            backend_id,
                            &self.channel_hardware,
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
            }).inner
    }
}

const THIRD_PARTY_NOTICES: &str = include_str!(concat!(env!("OUT_DIR"), "/third-party-notices.txt"));

impl eframe::App for VnaEguiApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.update_with_hwnd(ctx, Tray::hwnd_from_frame(frame), "opengl");
    }
}

impl VnaEguiApp {
    pub(crate) fn update_with_hwnd(
        &mut self,
        ctx: &egui::Context,
        hwnd: Option<windows_sys::Win32::Foundation::HWND>,
        renderer: &str,
    ) {
        self.sync_snapshot();
        self.mimo_state.observe_results(&self.snapshot);
        if self.dark != ctx.style().visuals.dark_mode {
            theme::apply_theme(ctx, self.dark);
        }
        let p = Palette::of(self.dark);

        let working = self.snapshot.running || self.snapshot.busy || self.update_ui.is_active();
        if working || self.closing {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.modal_state.playing {
            ctx.request_repaint_after(Duration::from_millis(50));
        } else {
            let now_tick = Instant::now();
            if let Some(timeout) = self.smoke_timeout {
                let remaining = timeout.saturating_sub(self.entered.elapsed());
                ctx.request_repaint_after(remaining.min(Duration::from_millis(100)));
            }
            if let Some(AnalysisRedraw::AfterEdit(deadline)) = self.analysis_redraw {
                ctx.request_repaint_after(deadline.saturating_duration_since(now_tick).max(Duration::from_millis(16)));
            }
            if self.product == Product::Test {
                if let Some(detection) = &self.device_detection {
                    if detection.enabled {
                        let wait = detection.next_probe.saturating_duration_since(now_tick).max(Duration::from_millis(250));
                        ctx.request_repaint_after(wait);
                    }
                }
            }
        }
        match self.update_ui.poll(self.runtime.shutdown_finished()) {
            crate::update_ui::UpdateTick::None => {}
            crate::update_ui::UpdateTick::CloseAppNow => {
                self.update_exit_bypass = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            crate::update_ui::UpdateTick::LaunchFailed => {
                self.closing = false;
                self.update_exit_bypass = false;
            }
        }
        let close_prompt_opened = self.handle_close_request(ctx);
        if !self.closing {
            self.refresh_hardware_detection(ctx);
            if self.product == Product::Test && !working {
                self.refresh_channel_hardware();
            }
            self.update_acquisition_title(ctx);
        }

        self.render_top_bar(ctx, p);
        self.render_bottom_bar(ctx, p);
        self.render_nav_rail(ctx, p);
        let previous_options = (self.product == Product::Analysis).then(|| self.analysis_opts.clone());
        self.render_inspector(ctx, p);
        self.render_analysis_advanced(ctx, p);
        let now = Instant::now();
        if previous_options.is_some_and(|previous| previous != self.analysis_opts)
            && !matches!(self.analysis_redraw, Some(AnalysisRedraw::Immediate)) {
            self.analysis_redraw = Some(AnalysisRedraw::AfterEdit(now + Duration::from_millis(180)));
        }
        let analysis_work_pending = if self.analysis_redraw.is_some() {
            self.submit_analysis_redraw(now, ctx.input(|input| input.pointer.any_down()));
            true
        } else {
            self.request_selected_transfer()
        };

        self.content_rect = self.render_main_area(ctx, p, working);
        if let Some((_, ref drag_label)) = self.dragging_analysis_channels {
            let still_down = ctx.input(|i| i.pointer.primary_down() && !i.key_pressed(egui::Key::Escape));
            if !still_down {
                self.dragging_analysis_channels = None;
            } else if let Some(pos) = ctx.input(|i| i.pointer.hover_pos().or_else(|| i.pointer.interact_pos())) {
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                let text = format!("拖放至目标图窗：{drag_label}");
                egui::Area::new(egui::Id::new("analysis_channel_drag_ghost"))
                    .order(egui::Order::Tooltip)
                    .fixed_pos(pos + egui::vec2(14.0, 14.0))
                    .interactable(false)
                    .show(ctx, |ui| {
                        egui::Frame::none()
                            .fill(p.card_bg)
                            .stroke(Stroke::new(1.2, p.accent))
                            .rounding(Rounding::same(6.0))
                            .inner_margin(Margin::symmetric(8.0, 4.0))
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(text).size(11.5).strong().color(p.accent));
                            });
                    });
            }
        }
        self.upper.render_detached(ctx, PlotSlot::Upper, p, &mut self.status_toast);
        self.lower.render_detached(ctx, PlotSlot::Lower, p, &mut self.status_toast);
        self.third.render_detached(ctx, PlotSlot::Third, p, &mut self.status_toast);
        if let Some((source, range)) = [&self.upper, &self.lower, &self.third].into_iter()
            .find_map(PlotPanelState::take_detached_recording_export)
        {
            self.export_recording(&source, range);
        }
        self.workspace_state.render_detached(ctx, p, &mut self.status_toast);
        if let Some(trace) = &mut self.trace_state {
            trace.render_detached(ctx, p, &mut self.status_toast);
        }
        if self.product == Product::Analysis
            && !(self.page == NavPage::MainPlots && self.analysis_tab == AnalysisTab::Foundation)
            && !analysis_work_pending
        {
            self.foundation_state.sync_background(&self.snapshot, &self.runtime, p,
                self.analysis_hold_plots, &mut self.status_toast);
        }
        self.foundation_state.render_detached(ctx, p, &mut self.status_toast);
        self.mimo_state.render_detached(ctx, p, &mut self.status_toast);
        if self.device_dialog.is_none() { self.handle_dropped_files(ctx); }
        if self.modal_state.render_session_import_confirmation(ctx, &self.snapshot, &self.runtime) {
            self.page = NavPage::Modal;
        }
        self.render_device_dialog(ctx);
        self.render_analysis_import_prompt(ctx);
        self.render_acquisition_setup(ctx, p);
        if let Some((session, path)) = self.acq_state.render_dasp_dialog(ctx, &self.session_draft, !working, p, &mut self.status_toast) {
            if let Some(directory) = path.parent().filter(|directory| !directory.as_os_str().is_empty()) {
                self.last_test_directory = Some(directory.to_owned());
            }
            self.apply_acquisition_session(session);
        }
        if self.quality_dialog.as_ref().is_some_and(|dialog| {
            !dialog.render(ctx, &mut self.last_test_export_directory, &mut self.status_toast)
        }) {
            self.quality_dialog = None;
        }
        self.render_close_prompt(ctx, hwnd, p, close_prompt_opened);
        self.render_third_party_notices(ctx);
        if self.update_ui.render(ctx, p, self.product, self.snapshot.running || self.snapshot.busy)
            == crate::update_ui::UpdateUiAction::BeginUpdateShutdown
        {
            self.update_exit_bypass = true;
            self.begin_close();
        }
        if self.product == Product::Analysis {
            if let Some(report) = self.batch_progress.visible_report(
                self.snapshot.derivation_report.as_deref(), now,
            ) {
                if workspace_view::batch_progress_dialog(ctx, report, p) {
                    self.status_toast = None;
                    self.runtime.request(Request::CancelDerivationBatch);
                }
            }
        }
        if let Some(toast) = self.status_toast.clone() {
            let is_trace_failure = self
                .trace_state
                .as_ref()
                .and_then(|view| view.load_failure_details(&toast))
                .is_some();
            if !is_trace_failure {
                let shown_at = match &self.toast_tracker {
                    Some((prev, at)) if *prev == toast => *at,
                    _ => {
                        self.toast_tracker = Some((toast.clone(), now));
                        now
                    }
                };
                let elapsed = now.saturating_duration_since(shown_at);
                if elapsed >= Duration::from_secs(4) {
                    self.status_toast = None;
                    self.toast_tracker = None;
                } else {
                    ctx.request_repaint_after(Duration::from_secs(4) - elapsed);
                    let screen = ctx.screen_rect();
                    egui::Area::new(egui::Id::new("floating_status_toast"))
                        .order(egui::Order::Foreground)
                        .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-14.0, -34.0))
                        .show(ctx, |ui| {
                            egui::Frame::popup(ui.style())
                                .fill(p.card_bg)
                                .stroke(Stroke::new(1.0, p.accent))
                                .rounding(Rounding::same(6.0))
                                .inner_margin(Margin::symmetric(12.0, 7.0))
                                .show(ui, |ui| {
                                    ui.set_max_width((screen.width() * 0.45).max(200.0));
                                    ui.horizontal(|ui| {
                                        ui.add(egui::Label::new(
                                            egui::RichText::new(&toast).size(12.0).color(p.text),
                                        ).wrap(true));
                                        if ui.small_button("×").clicked() {
                                            self.status_toast = None;
                                            self.toast_tracker = None;
                                        }
                                    });
                                });
                        });
                }
            } else {
                self.toast_tracker = None;
            }
        } else {
            self.toast_tracker = None;
        }
        let first_frame = self.frames_painted == 0;
        self.frames_painted += 1;
        self.first_frame_ms.get_or_insert_with(|| self.entered.elapsed().as_secs_f64() * 1000.0);
        if self.startup_default_pending && !self.closing {
            self.startup_default_pending = false;
            self.device_detection = Some(crate::device_choice::Detection::load());
            if let Ok(directory) = acquisition_defaults::directory() {
                self.runtime.request(Request::LoadAcquisitionDefault { directory, backend: None, quiet: true });
            }
        }
        if first_frame || self.snapshot.revision != self.last_session_rev || self.closing {
            self.write_report(ctx, renderer);
        }
        self.last_session_rev = self.snapshot.revision;
        if self.closing && self.runtime.shutdown_finished() && !self.update_ui.blocks_close() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

}
