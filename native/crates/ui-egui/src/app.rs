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
use std::{collections::HashSet, path::PathBuf, sync::Arc, time::{Duration, Instant}};
use vna_core::{
    analysis::{AnalysisOptions, SpectralMethod, SpectralWindow},
    ground::Quantity,
    traces::{self, TraceKind, ValueMode},
    SessionConfig,
};
use vna_formats::project::AnalysisChannelKey;
use vna_ui::{
    acquisition_defaults,
    runtime::{LogPlot, MimoRequest, Mode, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest},
    Options, Product,
};

struct AnalysisReadme<'a> {
    name: &'a str,
    details: Option<&'a vna_formats::text::ConditionReadme>,
    notes: &'a str,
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
            .filter(|value| !value.is_empty()).unwrap_or(if path.is_some() {
                "readme.txt 中未匹配到当前编号"
            } else {
                "未找到 readme.txt"
            });
        let path = path.map_or_else(|| "未找到".into(), |path| path.to_string_lossy());
        format!("文件: {}\n编号: {number}\n工况: {condition}\nreadme: {path}", self.name)
    }

    fn text(&self) -> &str {
        self.details.map(|details| details.text.as_str()).filter(|text| !text.is_empty())
            .unwrap_or(self.notes)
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
    analysis_hold_plots: bool,
    analysis_plot_mode: AnalysisPlotMode,
    processing_plot_mode: AnalysisPlotMode,
    single_plot: bool,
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
    batch_progress: BatchProgress,
    dismissed_error: Option<String>,
    startup_default_pending: bool,
    report: Option<PathBuf>,
    smoke_timeout: Option<Duration>,
    entered: Instant,
    first_frame_ms: Option<f64>,
    frames_painted: u64,
    closing: bool,
    close_prompt: bool,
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

    fn new_with_context(ctx: &egui::Context, startup: Options, entered: Instant) -> Self {
        let product = startup.product;
        theme::install_cjk_fonts(ctx);
        let dark = false;
        theme::apply_theme(ctx, dark);

        let runtime = match product {
            Product::Analysis => Runtime::start_three_plot_analysis(),
            Product::Test => Runtime::start(product),
        };
        let mut startup_default_pending = false;
        let mut page = NavPage::MainPlots;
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
            let (request, destination) = open_path(product, path);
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
            analysis_proc_open: true,
            show_analysis_advanced: false,
            time_window_edit: TimeWindowEdit::default(),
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
            analysis_hold_plots: false,
            analysis_plot_mode: AnalysisPlotMode::default(),
            processing_plot_mode: AnalysisPlotMode::default(),
            single_plot: false,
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
            batch_progress: BatchProgress::default(),
            dismissed_error: None,
            startup_default_pending,
            report: startup.report,
            smoke_timeout: startup.smoke_ms.map(Duration::from_millis),
            entered,
            first_frame_ms: None,
            frames_painted: 0,
            closing: false,
            close_prompt: false,
            tray: None,
            window_title: String::new(),
            content_rect: egui::Rect::NOTHING,
        };
        if product == Product::Analysis {
            app.bind_analysis_plot_interaction();
        }
        app.sync_analysis_psd_source();
        app
    }

    fn sync_snapshot(&mut self) {
        let previous_revision = self.snapshot.revision;
        let mut previous_session = self.snapshot.session.clone();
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
        self.snapshot = self.runtime.snapshot();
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
        previous_session.notes.clone_from(&self.snapshot.session.notes);
        if self.snapshot.session != previous_session || self.frames_painted == 0 {
            self.session_draft = self.snapshot.session.clone();
        } else {
            self.session_draft.notes.clone_from(&self.snapshot.session.notes);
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
        if restored_project {
            self.analysis_redraw = None;
        }
        let deleted_sources = self.snapshot.analysis_delete_revision > previous_revision;
        let active_source_removed = deleted_sources && new_source
            && self.snapshot.active_dataset.is_none() && self.snapshot.active_table.is_none();
        if self.product == Product::Analysis && !restored_project {
            let keep_channel = |key: &AnalysisChannelKey| self.snapshot.datasets.iter().any(|entry| {
                entry.id == key.dataset && entry.archived_channels().contains(&key.channel)
            });
            self.analysis_selection.retain(keep_channel);
            let old_keys = self.upper.analysis_channels.clone();
            let surviving = old_keys.as_deref().map(|keys| {
                keys.iter().filter(|key| keep_channel(key)).cloned().collect::<Vec<_>>()
            });
            let explicit_sources_changed = old_keys.as_deref().is_some_and(|keys| keys.iter().any(|key| {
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
            }));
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
                (if old_keys.is_some() { explicit_sources_changed } else { active_source_changed })
                    || new_log || workspace_plots[slot] != &self.workspace_plots[slot]
            });
            let plotted_source_removed = old_keys.as_deref().zip(surviving.as_deref())
                .is_some_and(|(old, new)| old.len() != new.len());
            if deleted_sources && (active_source_removed || plotted_source_removed) {
                for (slot, panel) in [&mut self.upper, &mut self.lower, &mut self.third].into_iter().enumerate() {
                    if !changed[slot] {
                        panel.retain_displayed_after_source_delete();
                    }
                }
            }
            self.prepare_replot(changed, previous_logs.each_ref().map(Option::is_some));
            if !imported_modal && ((!active_source_removed && new_source) || new_analysis || explicit_sources_changed)
                && !self.snapshot.datasets.is_empty()
            {
                self.foundation_state.request_redraw();
            }
            if !previous_datasets.is_empty() && self.snapshot.datasets.is_empty() {
                self.analysis_selection.restore(None);
                self.set_plotted_analysis_channels(None);
            } else if old_keys.as_deref() != surviving.as_deref() {
                self.set_plotted_analysis_channels(surviving);
            }
        }
        for ((slot, panel), previous) in PlotSlot::ALL.into_iter()
            .zip([&mut self.upper, &mut self.lower, &mut self.third]).zip(&mut self.workspace_plots)
        {
            sync_workspace_plot(panel, slot, self.snapshot.plot_curves(slot), previous, &self.snapshot);
        }
        if let Some(display) = self.snapshot.project_display.clone() {
            if restored_project {
                self.apply_display(&display, true);
                self.modal_state.restore_project(self.snapshot.project_modal_draft.as_deref(), &self.snapshot);
                self.foundation_state.restore(self.snapshot.foundation_report.as_deref());
                self.workspace_state = WorkspaceViewState::default();
                self.bind_analysis_plot_interaction();
                self.ide_calibration = IdeCalibrationDraft::default();
                self.project_display = Some(display);
            }
        } else {
            self.project_display = None;
            if self.snapshot.dataset.as_ref().is_some_and(|dataset| {
                previous_dataset.as_ref().map_or(true, |previous| !Arc::ptr_eq(dataset, previous))
            }) {
                if self.product == Product::Test || self.snapshot.analysis.is_none() {
                    let _ = self.restore_legacy_display();
                }
                if self.snapshot.analysis.is_none() && plot::has_vna_spectra(&self.snapshot) {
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
                if new_source && !active_source_removed {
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
            .map(|(trace, view)| (&mut self.third, *trace, view, &[][..]));
        let panels = [
            (&mut self.upper, display.top, &display.views[0], display.overlays.slots[0].as_slice()),
            (&mut self.lower, display.bottom, &display.views[1], display.overlays.slots[1].as_slice()),
        ];
        for (panel, trace, view, overlays) in panels.into_iter().chain(third) {
            panel.replace_trace(trace);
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
        let profile = serde_json::from_value(value.clone())?;
        self.apply_display(&display_from_legacy(profile, self.dark), false);
        Ok(())
    }

    fn save_measurement(&self, path: PathBuf) {
        use vna_formats::legacy_vna::{LegacyDisplay, LegacyPanel};
        let vna_display = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vna")).then(|| {
            let channels = &self.snapshot.channels;
            let visible = || channels.iter().enumerate()
                .filter_map(|(index, channel)| self.channel_visible(index, channel).then(|| channel.clone())).collect();
            let panels = [&self.upper, &self.lower].map(|panel| {
                let logs = panel.log_axes();
                let [x, y] = plot::transform_ranges(panel.ranges(), logs, false).unwrap_or_default();
                let plane = panel.channel_plane();
                let plot_channels = plot::channels_for_plot(&self.snapshot, panel);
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
                        else { Some(self.snapshot.session.acquisition.reference_channel.clone()) },
                    integration_index: panel.integration_index,
                    window_correction: panel.legacy_window_correction,
                })
            });
            LegacyDisplay { panels, single: self.single_plot }
        });
        let notes = (self.product == Product::Test && (self.condition_notes_edited
            || self.condition_readme.is_none() && self.notes_draft != self.snapshot.notes))
            .then(|| self.notes_draft.clone());
        if let Some((_, editor, text)) = &self.condition_readme {
            if self.product == Product::Test && vna_display.is_some() {
                self.runtime.request(Request::SaveTestWithReadme {
                    path, vna_display, notes, fallback_notes: self.notes_draft.clone(),
                    editor: editor.clone(), text: text.clone(),
                });
                return;
            }
        }
        self.runtime.request(Request::Save { path, vna_display, notes });
    }

    fn write_report(&self, ctx: &egui::Context) {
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
        if self.product == Product::Analysis {
            document["selected_analysis_channels"] = serde_json::json!(self.analysis_selection.keys);
            document["plotted_analysis_channels"] = serde_json::json!(self.upper.analysis_channels);
            document["third_trace"] = serde_json::json!(self.third.trace);
            document["third_plot"] = self.third.smoke_report(plot::channels_for_plot(view, &self.third));
        }
        document["modal_shape_points"] = serde_json::json!(self.modal_state.preview_shape.as_ref().map(|shape| shape.points.len()));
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

    fn load_user_paths(&mut self, mut paths: Vec<PathBuf>) {
        if paths.is_empty() { return; }
        if paths.len() > 1 {
            self.begin_manual_analysis_import();
            self.runtime.request(Request::LoadMany { paths });
            return;
        }
        let Some(path) = paths.pop() else { return; };
        let project = path.extension().is_some_and(|value| value.eq_ignore_ascii_case("vnaproject"));
        let (mut request, destination) = open_path(self.product, path);
        if let Request::LoadModalSession { previous_dataset_ids, .. } = &mut request {
            let Some(ids) = self.modal_state.confirm_session_import(&self.snapshot) else {
                return;
            };
            *previous_dataset_ids = ids;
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
        let nav_w = if ctx.screen_rect().width() < 1060.0 { 182.0 } else { 204.0 };
        egui::SidePanel::left("nav_rail")
            .resizable(false)
            .exact_width(nav_w)
            .frame(
                egui::Frame::none()
                    .fill(p.nav_bg)
                    .inner_margin(Margin::symmetric(8.0, 14.0)),
            )
            .show(ctx, |ui| {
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
                            egui::RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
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

                let items: &[(NavPage, &str)] = &[
                    (NavPage::MainPlots, "VNA数据分析"),
                    (NavPage::Workspace, "数据处理"),
                    (NavPage::Modal, "模态振型"),
                    (NavPage::DataTools, "上位机数据分析"),
                    (NavPage::TraceTools, "减振器软件测试数据分析"),
                ];

                for &(target, title) in items {
                    let selected = self.page == target;
                    let desired = Vec2::new(ui.available_width(), 40.0);
                    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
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
                        egui::pos2(rect.left() + 12.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        title,
                        egui::FontId::proportional(12.5),
                        fg,
                    );
                    if resp.clicked() {
                        self.page = target;
                    }
                    ui.add_space(4.0);
                }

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
                                if let Some(path) = dialogs::open_file("打开测量文件", dialogs::DATA_FILTERS) {
                                    self.runtime.request(Request::Load { path });
                                }
                                ui.close_menu();
                            }
                            let archive_only = self.snapshot.dataset.is_some() && self.snapshot.frame.is_none();
                            if ui.add_enabled(!busy && (self.snapshot.measurement.is_some() || archive_only), egui::Button::new("保存 VNA")).clicked() {
                                let filters = if archive_only { &dialogs::SAVE_MEASUREMENT_FILTERS[..1] } else { dialogs::SAVE_MEASUREMENT_FILTERS };
                                if let Some(path) = dialogs::save_file("保存测量", "capture.vna", "vna", filters) {
                                    self.save_measurement(path);
                                }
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
                            if let Some(detection) = &mut self.device_detection {
                                if ui.checkbox(&mut detection.enabled, "自动识别采集设备").changed() {
                                    detection.last_applied = self.snapshot.detected_hardware.clone();
                                    detection.hardware_present = None;
                                    detection.next_probe = Instant::now();
                                    if let Err(error) = detection.save() {
                                        self.status_toast = Some(format!("自动识别设置无法保存：{error}"));
                                    }
                                    ui.close_menu();
                                }
                            }
                            if ui.add_enabled(!busy, egui::Button::new("导入 DASP 通道参数...")).clicked() {
                                self.acq_state.choose_dasp(&self.session_draft, &mut self.status_toast);
                                ui.close_menu();
                            }
                            let backend = BACKENDS[self.backend_index].0;
                            if ui.add_enabled(!busy && acquisition_setup::supports_dc_removal(backend), egui::Button::new("自动去直流...")).clicked() {
                                self.acquisition_setup = Some(SetupDialog::new(ctx, SetupKind::DcRemoval, &self.session_draft));
                                ui.close_menu();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("离线回放数据文件...")).clicked() {
                                if let Some(path) = dialogs::open_file("选择回放数据", dialogs::DATA_FILTERS) {
                                    if let Some(idx) = BACKENDS.iter().position(|(id, _)| *id == "replay") {
                                        self.backend_index = idx;
                                    }
                                    self.replay_path = Some(path);
                                }
                                ui.close_menu();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("离线回放记录目录...")).clicked() {
                                if let Some(dir) = dialogs::pick_folder("选择连续记录或 DASP 目录") {
                                    if let Some(idx) = BACKENDS.iter().position(|(id, _)| *id == "replay") {
                                        self.backend_index = idx;
                                    }
                                    self.replay_path = Some(dir);
                                }
                                ui.close_menu();
                            }
                            if ui.add_enabled(!busy, egui::Button::new("采集质量报告...")).clicked() {
                                match QualityDialog::open(self.snapshot.acquisition_quality.as_deref()) {
                                    Ok(dialog) => self.quality_dialog = Some(dialog),
                                    Err(message) => self.status_toast = Some(message),
                                }
                                ui.close_menu();
                            }
                            ui.separator();
                            if ui.button("退出").clicked() {
                                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                                ui.close_menu();
                            }
                        });
                        file_menu.response.context_menu(|ui| {
                            if ui.add_enabled(!busy, egui::Button::new("恢复采集默认")).clicked() {
                                if let Ok(directory) = acquisition_defaults::directory() {
                                    self.runtime.request(Request::LoadAcquisitionDefault { directory, backend: None, quiet: false });
                                }
                                ui.close_menu();
                            }
                            if ui.button("扩展采集设置").clicked() {
                                self.page = NavPage::AcqSettings;
                                ui.close_menu();
                            }
                            if ui.button("采集与选锤历史").clicked() {
                                self.page = NavPage::AcqQuality;
                                ui.close_menu();
                            }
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
                                if !self.upper.open_acquisition_window(&self.lower, &self.snapshot, &visible, self.dark) {
                                    self.status_toast = Some("当前没有可显示的曲线".into());
                                }
                                ui.close_menu();
                            }
                            let slot = self.active_plot_slot();
                            let panel = if slot == PlotSlot::Lower { &mut self.lower } else { &mut self.upper };
                            panel.render_acquisition_trace_menu(ui, &self.snapshot);
                            ui.separator();
                            let mut light = !self.dark;
                            if ui.checkbox(&mut light, "浅色主题").changed() {
                                self.dark = !light;
                                theme::apply_theme(ctx, self.dark);
                            }
                        });
                        display_menu.response.context_menu(|ui| {
                            if ui.selectable_label(self.single_plot, "Single").clicked() {
                                self.single_plot = true;
                                ui.close_menu();
                            }
                            if ui.selectable_label(!self.single_plot, "Dual").clicked() {
                                self.single_plot = false;
                                ui.close_menu();
                            }
                            ui.checkbox(&mut self.show_inspector, "Control Panel");
                            ui.checkbox(&mut self.link_x_axes, "联锁横轴");
                            ui.separator();
                            let tips = self.upper.data_tips_active() || self.lower.data_tips_active();
                            let mut tracking = self.upper.tracking;
                            if ui.add_enabled(!tips, egui::Checkbox::new(&mut tracking, "Cursor Readout")).changed() {
                                self.upper.set_tracking(tracking);
                                self.lower.set_tracking(tracking);
                            }
                            let visible = acquisition_view::plot_visibility(
                                &self.snapshot.channels, &self.hidden_acquisition_channels);
                            let slot = self.active_plot_slot();
                            let panel = if slot == PlotSlot::Lower { &mut self.lower } else { &mut self.upper };
                            panel.render_display_settings(ui, &self.snapshot, slot, &visible, p, false, &mut self.status_toast);
                            ui.checkbox(&mut self.upper.appearance.show_grid, "Grids");
                            ui.checkbox(&mut self.upper.appearance.show_axis_labels, "Axis Labels");
                            self.lower.appearance.show_grid = self.upper.appearance.show_grid;
                            self.lower.appearance.show_axis_labels = self.upper.appearance.show_axis_labels;
                            if ui.button("重置双图视角").clicked() {
                                self.upper.change_view([None, None]);
                                self.lower.change_view([None, None]);
                                ui.close_menu();
                            }
                        });
                        if ui.button("模态").clicked() {
                            self.acquisition_setup = Some(SetupDialog::new(ctx, SetupKind::Modal, &self.session_draft));
                        }
                        if ui.button("分析").clicked() {
                            self.runtime.request(Request::OpenInAnalysis {
                                display: self.current_display(),
                                notes: self.notes_draft.clone(),
                            });
                        }

                        if self.snapshot.running || self.snapshot.busy {
                            ui.spinner();
                        }
                        if self.snapshot.session.acquisition.averaging.count > 0 && self.snapshot.average_count > 0 {
                            let target = self.snapshot.session.acquisition.averaging.count.max(1);
                            let frac = (self.snapshot.average_count as f32 / target as f32).clamp(0.0, 1.0);
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                ui.add(
                                    egui::ProgressBar::new(frac)
                                        .desired_width(120.0)
                                        .text(format!("Ave: {}/{}", self.snapshot.average_count, target)),
                                );
                            });
                        }
                    });
                });
        } else {
            egui::TopBottomPanel::top("vi_menu_bar")
                .frame(
                    egui::Frame::none()
                        .fill(p.panel_bg)
                        .stroke(Stroke::new(1.0, p.border))
                        .inner_margin(Margin::symmetric(8.0, 3.0)),
                )
                .show(ctx, |ui| {
                    egui::menu::bar(ui, |ui| {
                        ui.menu_button("文件", |ui| {
                            if ui.add_enabled(!self.snapshot.busy, egui::Button::new("打开工程…")).clicked() {
                                if let Some(path) = dialogs::open_file("打开分析工程", dialogs::PROJECT_FILTERS) {
                                    self.runtime.request(Request::Load { path });
                                }
                                ui.close_menu();
                            }
                            if ui.button("保存工程…").clicked() {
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
                            if ui.add_enabled(self.snapshot.dataset.is_some(), egui::Button::new("导出测量…")).clicked() {
                                let filters = if self.snapshot.analysis.is_none() {
                                    &dialogs::SAVE_MEASUREMENT_FILTERS[..1]
                                } else { dialogs::SAVE_MEASUREMENT_FILTERS };
                                if let Some(path) = dialogs::save_file("导出测量数据", "measurement.vna", "vna", filters) {
                                    self.save_measurement(path);
                                }
                                ui.close_menu();
                            }
                            if self.legacy_display().is_some() && ui.button("应用 VNA 图形设置").clicked() {
                                match self.restore_legacy_display() {
                                    Ok(()) => {
                                        for (slot, log) in [(PlotSlot::Upper, &self.snapshot.log_upper),
                                            (PlotSlot::Lower, &self.snapshot.log_lower)] {
                                            if log.is_some() {
                                                self.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
                                            }
                                        }
                                        self.page = NavPage::MainPlots;
                                    }
                                    Err(error) => self.status_toast = Some(error.to_string()),
                                }
                                ui.close_menu();
                            }
                            ui.separator();
                            ui.checkbox(&mut self.single_plot, "单图显示");
                            ui.checkbox(&mut self.link_x_axes, "联锁横轴");
                        });
                        ui.menu_button("显示", |ui| {
                            ui.checkbox(&mut self.show_inspector, "数据/处理栏");
                            if self.page == NavPage::MainPlots && self.analysis_tab == AnalysisTab::MainPlots {
                                let slot = self.active_plot_slot();
                                let panel = match slot {
                                    PlotSlot::Upper => &mut self.upper,
                                    PlotSlot::Lower => &mut self.lower,
                                    PlotSlot::Third => &mut self.third,
                                };
                                panel.render_display_settings(ui, &self.snapshot, slot, &self.visible_channels,
                                    p, true, &mut self.status_toast);
                            }
                            let mut light = !self.dark;
                            if ui.checkbox(&mut light, "浅色主题").changed() {
                                self.dark = !light;
                                theme::apply_theme(ctx, self.dark);
                            }
                        });
                        ui.menu_button("帮助", |ui| {
                            if ui.button("关于 VIanalysis").clicked() {
                                self.status_toast = Some(format!("VIanalysis · Rust egui v{}", env!("CARGO_PKG_VERSION")));
                                ui.close_menu();
                            }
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

    fn render_test_toolbar(&mut self, ui: &mut egui::Ui, p: Palette) {
        let busy = self.snapshot.running || self.snapshot.busy;
        let can_start = !busy && self.can_start_with_device();
        theme::group_box_frame(p)
            .inner_margin(Margin::symmetric(8.0, 5.0))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    // Group 1: 控件 | 工况 (emerald green when active, matches py_test_main.png)
                    let ctrl_active = self.show_inspector && self.test_left_mode == TestLeftMode::Controls && self.page == NavPage::MainPlots;
                    if theme::success_toggle_button(ui, ctrl_active, "控件", p).clicked() {
                        self.show_inspector = !ctrl_active;
                        self.test_left_mode = TestLeftMode::Controls;
                        self.page = NavPage::MainPlots;
                    }
                    let cond_active = self.show_inspector && self.test_left_mode == TestLeftMode::Condition && self.page == NavPage::MainPlots;
                    if theme::success_toggle_button(ui, cond_active, "工况", p).clicked() {
                        self.show_inspector = !cond_active;
                        self.test_left_mode = TestLeftMode::Condition;
                        self.page = NavPage::MainPlots;
                        if self.show_inspector {
                            self.refresh_condition_readme();
                        }
                    }
                    ui.label(egui::RichText::new("|").color(p.border));
                    // Group 2: 打开 | 保存 | 数据标注
                    if ui.add_enabled(!busy, egui::Button::new("打开")).clicked() {
                        if let Some(path) = dialogs::open_file("打开测量文件", dialogs::DATA_FILTERS) {
                            self.runtime.request(Request::Load { path });
                            self.page = NavPage::MainPlots;
                        }
                    }
                    let archive_only = self.snapshot.dataset.is_some() && self.snapshot.frame.is_none();
                    if ui.add_enabled(!busy && (self.snapshot.measurement.is_some() || archive_only), egui::Button::new("保存")).clicked() {
                        let filters = if archive_only { &dialogs::SAVE_MEASUREMENT_FILTERS[..1] }
                            else { dialogs::SAVE_MEASUREMENT_FILTERS };
                        if let Some(path) = dialogs::save_file("保存测量", "capture.vna", "vna", filters) {
                            self.save_measurement(path);
                        }
                    }
                    let mut tips = self.upper.data_tips_active() || self.lower.data_tips_active();
                    if theme::success_toggle_button(ui, tips, "数据标注", p).clicked() {
                        tips = !tips;
                        self.upper.toggle_data_tips(tips);
                        self.lower.toggle_data_tips(tips);
                    }
                    ui.label(egui::RichText::new("|").color(p.border));
                    // Group 3: 瞬时 (primary) | 平均 (primary) | 连续记录 (secondary) | 停止 (danger)
                    if ui.add_enabled(can_start, egui::Button::new(egui::RichText::new("瞬时").color(Color32::WHITE).strong()).fill(p.accent)).clicked() {
                        self.page = NavPage::MainPlots;
                        self.start_acquisition(Mode::Instant, None);
                    }
                    if ui.add_enabled(can_start, egui::Button::new(egui::RichText::new("平均").color(Color32::WHITE).strong()).fill(p.accent)).clicked() {
                        self.page = NavPage::MainPlots;
                        self.start_acquisition(Mode::Average, None);
                    }
                    if ui.add_enabled(can_start, egui::Button::new("连续记录")).clicked() {
                        if let Some(dir) = dialogs::pick_folder("选择连续记录保存目录") {
                            self.page = NavPage::MainPlots;
                            self.start_acquisition(Mode::Record, Some(dir));
                        }
                    }
                    if ui.add_enabled(busy, egui::Button::new(egui::RichText::new("停止").color(Color32::WHITE).strong()).fill(p.danger)).clicked() {
                        self.runtime.request(Request::Stop);
                    }
                    if self.page != NavPage::MainPlots {
                        ui.label(egui::RichText::new("|").color(p.border));
                        if theme::primary_button(ui, "← 返回采集主界面", p).clicked() {
                            self.page = NavPage::MainPlots;
                        }
                    }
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
                    if self.snapshot.frame.is_some() || path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("vna")) {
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
        if self.product == Product::Analysis && self.show_readme_panel && self.page == NavPage::MainPlots {
            if let Some(readme) = self.analysis_readme().filter(AnalysisReadme::has_preview) {
                let summary = readme.summary();
                let mut text = readme.text();
                egui::SidePanel::left("readme_side_panel")
                    .resizable(true)
                    .default_width(248.0)
                    .width_range(200.0..=320.0)
                    .frame(
                        egui::Frame::none()
                            .fill(p.panel_bg)
                            .stroke(Stroke::new(1.0, p.border))
                            .inner_margin(Margin::symmetric(8.0, 8.0)),
                    )
                    .show(ctx, |ui| {
                        ui.label(egui::RichText::new("readme / 工况").strong().color(p.accent));
                        ui.label(egui::RichText::new(summary).size(11.5).color(p.text));
                        ui.separator();
                        egui::ScrollArea::vertical().id_source("readme_drawer_scroll").show(ui, |ui| {
                            ui.add(egui::TextEdit::multiline(&mut text).desired_width(f32::INFINITY).interactive(false));
                        });
                    });
            } else {
                self.show_readme_panel = false;
            }
        }
        if !self.show_inspector || self.page != NavPage::MainPlots {
            return;
        }
        let screen_w = ctx.screen_rect().width();
        let (default_w, min_w, max_w) = if self.product == Product::Test {
            if screen_w < 720.0 {
                let w = (screen_w * 0.42).clamp(160.0, 290.0);
                (w, 140.0, (screen_w * 0.55).max(180.0))
            } else if screen_w < 1060.0 {
                (316.0, 250.0, 360.0)
            } else {
                (412.0, 360.0, 460.0)
            }
        } else {
            let max_a = (screen_w * 0.40).clamp(200.0, 320.0);
            (286.0_f32.min(max_a), 220.0_f32.min(max_a), max_a)
        };
        egui::SidePanel::left("inspector_panel")
            .resizable(true)
            .default_width(default_w)
            .width_range(min_w..=max_w)
            .frame(
                egui::Frame::none()
                    .fill(p.window_bg)
                    .inner_margin(Margin::symmetric(8.0, 6.0)),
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
        let count = self.snapshot.datasets.len() + self.snapshot.tables.len();
        let rows = analysis_series::rows(&self.snapshot.datasets);
        let fallback = self.default_analysis_channels(&rows);
        let selected = self.analysis_selection.keys.as_deref().unwrap_or(&fallback).to_vec();

        // Group 1: [-] 数据 (matches py_vi_p0_tab0.png)
        let data_title = if self.analysis_data_open { "[-] 数据" } else { "[+] 数据" };
        if ui.add(egui::Button::new(egui::RichText::new(data_title).size(11.5).strong().color(p.text)).frame(false)).clicked() {
            self.analysis_data_open = !self.analysis_data_open;
        }
        if self.analysis_data_open {
            theme::group_box_frame(p).show(ui, |ui| {
                ui.add_enabled_ui(!self.snapshot.busy, |ui| {
                    ui.columns(3, |cols| {
                        if cols[0].add_sized([cols[0].available_width(), 24.0],
                            egui::Button::new(egui::RichText::new("加载文件").color(Color32::WHITE).strong()).fill(p.accent)).clicked()
                        {
                            let paths = dialogs::open_files("打开振动/频谱数据文件", dialogs::DATA_FILTERS, true);
                            self.load_user_paths(paths);
                        }
                        if cols[1].add_sized([cols[1].available_width(), 24.0],
                            egui::Button::new("加载文件夹").wrap(false)).clicked() {
                            if let Some(dir) = dialogs::pick_folder("选择数据、连续记录或 DASP 目录") {
                                self.load_user_paths(vec![dir]);
                                self.page = NavPage::MainPlots;
                            }
                        }
                        if cols[2].add_enabled(count > 0, egui::Button::new(egui::RichText::new("删除所选").color(Color32::WHITE).strong()).fill(p.danger).min_size(Vec2::new(cols[2].available_width(), 24.0))).clicked() {
                            let mut unique = HashSet::new();
                            let datasets: Vec<_> = selected.iter().map(|key| key.dataset).filter(|id| unique.insert(*id)).collect();
                            let tables = if datasets.is_empty() { self.snapshot.active_table.into_iter().collect() } else { Vec::new() };
                            self.runtime.request(Request::DeleteAnalysisSources { datasets, tables });
                        }
                    });
                    ui.add_space(4.0);
                    ui.columns(3, |cols| {
                        theme::gray_cell_bar(&mut cols[0], "FFT块长", p);
                        cols[1].add(egui::DragValue::new(&mut self.analysis_opts.block_size)
                            .speed(analysis_main_controls::FFT_STEP)
                            .clamp_range(analysis_main_controls::FFT_RANGE)
                            .update_while_editing(false));
                        if cols[2].add_enabled(count > 0, egui::Button::new(egui::RichText::new("清空全部").color(Color32::WHITE).strong()).fill(p.danger).min_size(Vec2::new(cols[2].available_width(), 24.0)))
                            .on_hover_text("关闭数据集和原始表格，保留曲线工作区").clicked()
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
            });
        }

        ui.add_space(5.0);

        // Group 2: 数据列表 (matches py_vi_p0_tab0.png)
        theme::group_label_above(ui, "数据列表", p);
        let list_height = (ui.ctx().screen_rect().height() - 484.0).clamp(84.0, 185.0);
        theme::group_box_frame(p).show(ui, |ui| {
            theme::white_list_frame(p).show(ui, |ui| {
                egui::ScrollArea::vertical().id_source("analysis_series_scroll")
                    .min_scrolled_height(84.0).max_height(list_height).auto_shrink([false, false]).show(ui, |ui| {
                    if count == 0 {
                        ui.label(egui::RichText::new("可点击「加载文件」或拖入数据文件。").size(11.5).color(p.muted_text));
                    } else {
                        ui.add_enabled_ui(!self.snapshot.busy, |ui| {
                            for (index, row) in rows.iter().enumerate() {
                                let label = if row.condition.is_empty() { row.label.clone() }
                                    else { format!("{}（{}）", row.label, row.condition) };
                                if ui.selectable_label(selected.contains(&row.key), label).clicked() {
                                    self.analysis_selection.click(&rows, index, ui.input(|input| input.modifiers), &fallback);
                                    self.plot_selected_analysis_channels();
                                }
                            }
                            for entry in &self.snapshot.tables {
                                let active = self.snapshot.active_table == Some(entry.id);
                                if ui.selectable_label(active, entry.title())
                                    .on_hover_text(entry.source.display().to_string()).clicked() && !active {
                                    self.runtime.request(Request::SelectTable { id: entry.id });
                                }
                            }
                        });
                    }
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
                ui.spacing_mut().item_spacing.x = 4.0;
                ui.spacing_mut().button_padding.x = 5.0;
                if ui.button("全选").clicked() {
                    self.analysis_selection.restore(Some(rows.iter().map(|row| row.key.clone()).collect()));
                    self.plot_selected_analysis_channels();
                    self.status_toast = Some(format!("已选择 {} 个通道", rows.len()));
                }
                if ui.button("全不选").clicked() {
                    self.analysis_selection.restore(Some(Vec::new()));
                    self.status_toast = Some("已取消选择所有通道".into());
                }
                if ui.add_enabled(count > 0 && !self.snapshot.busy, egui::Button::new("刷新")).clicked() {
                    self.runtime.request(Request::RefreshDataSources);
                }
                let preview = self.analysis_readme();
                let available = preview.as_ref().is_some_and(AnalysisReadme::has_preview);
                let summary = preview.map_or_else(|| "未加载数据".to_owned(), |readme| readme.summary());
                let label = if self.show_readme_panel && available { "收起 readme" } else { "查看 readme" };
                if ui.add_enabled(available, egui::Button::new(label).selected(self.show_readme_panel).wrap(false))
                    .on_hover_text(summary).clicked() {
                    self.show_readme_panel = !self.show_readme_panel;
                }
            });
        });

        ui.add_space(5.0);

        // Group 3: [+] 主处理 (matches py_vi_p0_tab0.png)
        let proc_header = ui.add(egui::Button::new(egui::RichText::new("[+] 主处理")
            .size(11.5).strong().color(p.text)).frame(false))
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
            theme::group_box_frame(p).show(ui, |ui| {
                self.time_window_edit.render(ui, self.snapshot.dataset.as_deref(), &mut self.analysis_opts,
                    self.snapshot.busy, &mut self.status_toast);
                ui.add_space(3.0);
                egui::Grid::new("analysis_main_proc_grid").spacing([6.0, 4.0]).show(ui, |ui| {
                    theme::gray_cell_label(ui, "PSD 来源", p);
                    let mut from_time = self.analysis_psd_from_time;
                    let psd_label = if from_time { "Periodogram from time" } else { "VNA raw aspec" };
                    egui::ComboBox::from_id_source("vi_psd_src")
                        .selected_text(psd_label)
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut from_time, false, "VNA raw aspec");
                            ui.selectable_value(&mut from_time, true, "Periodogram from time");
                        });
                    if from_time != self.analysis_psd_from_time {
                        self.change_analysis_psd_source(from_time);
                    }
                    ui.end_row();

                    theme::gray_cell_label(ui, "物理量", p);
                    egui::ComboBox::from_id_source("vi_proc_qty")
                        .selected_text(match self.analysis_opts.quantity {
                            Quantity::Original => "Original",
                            Quantity::Acceleration => "Acceleration",
                            Quantity::Velocity => "Velocity",
                            Quantity::Displacement => "Displacement",
                            Quantity::Force => "Force",
                        })
                        .width(150.0)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Acceleration, "Acceleration");
                            ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Velocity, "Velocity");
                            ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Displacement, "Displacement");
                            ui.selectable_value(&mut self.analysis_opts.quantity, Quantity::Force, "Force");
                        });
                    ui.end_row();

                    theme::gray_cell_label(ui, "主图倍率", p);
                    let mut scale = self.analysis_scale;
                    if ui.add(egui::DragValue::new(&mut scale).speed(0.1).max_decimals(12)
                        .clamp_range(vna_formats::project::ANALYSIS_SCALE_RANGE).update_while_editing(false))
                        .on_hover_text("作用于主界面的时域、谱和传递率").changed()
                    {
                        self.change_analysis_scale(scale);
                    }
                    ui.end_row();

                    ui.checkbox(&mut self.analysis_opts.filter.lowpass_enabled, "Low");
                    ui.add(egui::DragValue::new(&mut self.analysis_opts.filter.lowpass_hz)
                        .update_while_editing(false).suffix(" Hz")
                        .clamp_range(analysis_main_controls::FILTER_FREQUENCY_RANGE));
                    ui.end_row();

                    ui.checkbox(&mut self.analysis_opts.filter.highpass_enabled, "High");
                    ui.add(egui::DragValue::new(&mut self.analysis_opts.filter.highpass_hz)
                        .update_while_editing(false).suffix(" Hz")
                        .clamp_range(analysis_main_controls::FILTER_FREQUENCY_RANGE));
                    ui.end_row();

                    ui.checkbox(&mut self.analysis_opts.filter.detrend_enabled, "Detrend");
                    ui.horizontal(|ui| {
                        theme::gray_cell_label(ui, "Order", p);
                        ui.add(egui::DragValue::new(&mut self.analysis_opts.filter.order)
                            .update_while_editing(false).clamp_range(1..=12));
                    });
                    ui.end_row();
                });

                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    let has_data = self.snapshot.analysis.is_some();
                    let selected_data = self.analysis_selection.keys.as_ref().is_some_and(|keys| !keys.is_empty());
                    let can_redraw = [&self.upper, &self.lower, &self.third].iter().any(|panel| panel.cleared);
                    ui.add_enabled_ui((has_data || selected_data || can_redraw) && !self.snapshot.busy, |ui| {
                        if theme::primary_button(ui, "绘图", p).clicked() {
                            if self.analysis_selection.keys.is_some() {
                                self.analysis_redraw = Some(AnalysisRedraw::Immediate);
                            } else if has_data {
                                self.analysis_redraw = Some(AnalysisRedraw::Immediate);
                            } else {
                                for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
                                    panel.cleared = false;
                                }
                                self.prepare_replot([true; 3], PlotSlot::ALL.map(|slot| self.snapshot.plot_log(slot).is_some()));
                                self.foundation_state.request_redraw();
                            }
                        }
                    });
                    let hold_txt = if self.analysis_hold_plots { "保持:开" } else { "保持:关" };
                    if ui.add_enabled(!self.snapshot.busy, egui::SelectableLabel::new(self.analysis_hold_plots, hold_txt)).clicked() {
                        self.analysis_hold_plots = !self.analysis_hold_plots;
                        self.status_toast = Some(if self.analysis_hold_plots {
                            "下一次绘图将保留当前曲线".into()
                        } else {
                            "下一次绘图将替换当前曲线".into()
                        });
                    }
                    if ui.button("清空图像").clicked() {
                        self.analysis_redraw = None;
                        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
                            panel.clear_curves();
                        }
                        self.foundation_state.clear_plots();
                    }
                    if ui.button("导出数据").clicked() {
                        self.export_active_analysis_plot();
                    }
                });
            });
        }
    }

    fn render_analysis_advanced(&mut self, ctx: &egui::Context, p: Palette) {
        if !self.show_analysis_advanced { return; }
        let mut open = self.show_analysis_advanced;
        egui::Window::new("更多参数与 IDE 标定").open(&mut open)
            .default_width(410.).vscroll(true).show(ctx, |ui| self.render_processing_controls(ui, p));
        self.show_analysis_advanced = open;
    }

    fn active_plot_slot(&self) -> PlotSlot {
        if self.single_plot { PlotSlot::Upper } else { self.active_plot }
    }

    fn export_active_analysis_plot(&mut self) {
        use plot::AnalysisPlotTarget::{Detached, Panel};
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

    fn default_analysis_channels(&self, rows: &[analysis_series::Row]) -> Vec<AnalysisChannelKey> {
        rows.iter().filter(|row| {
            Some(row.key.dataset) == self.snapshot.active_dataset
                && self.snapshot.channels.iter().position(|name| name == &row.key.channel)
                    .map_or(self.visible_channels.iter().any(|visible| *visible),
                        |index| self.channel_visible(index, &row.key.channel))
        }).map(|row| row.key.clone()).collect()
    }

    fn analysis_readme(&self) -> Option<AnalysisReadme<'_>> {
        if let Some(table) = self.snapshot.tables.iter().find(|table| Some(table.id) == self.snapshot.active_table) {
            return Some(AnalysisReadme {
                name: table.source.file_name().and_then(|name| name.to_str()).unwrap_or(&self.snapshot.session.title),
                details: table.readme.as_deref(),
                notes: &table.notes,
            });
        }
        let entry = match self.analysis_selection.keys.as_deref() {
            Some(keys) => self.snapshot.datasets.iter().find(|entry| {
                keys.iter().any(|key| key.dataset == entry.id)
            }).or_else(|| self.snapshot.datasets.last()),
            None => self.snapshot.datasets.iter().find(|entry| Some(entry.id) == self.snapshot.active_dataset)
                .or_else(|| self.snapshot.datasets.last()),
        };
        let entry = entry?;
        Some(AnalysisReadme {
            name: entry.source.file_name().and_then(|name| name.to_str()).unwrap_or(&entry.dataset.title),
            details: entry.readme.as_deref(),
            notes: &entry.notes,
        })
    }

    fn set_plotted_analysis_channels(&mut self, keys: Option<Vec<AnalysisChannelKey>>) {
        let keys = keys.map(Arc::<[AnalysisChannelKey]>::from);
        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
            panel.analysis_channels.clone_from(&keys);
        }
    }

    fn plot_selected_analysis_channels(&mut self) {
        let Some(keys) = self.analysis_selection.keys.clone().filter(|keys| !keys.is_empty()) else { return; };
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
        if let Some(keys) = &self.analysis_selection.keys {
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
                    &self.analysis_opts, reference, entry, Some(entry.id) == self.snapshot.active_dataset,
                );
                (options != entry.options).then_some((entry.id, options))
            }).collect::<Vec<_>>();
            if jobs.is_empty() {
                if matches!(redraw, AnalysisRedraw::Immediate) {
                    self.plot_selected_analysis_channels();
                }
            } else {
                self.runtime.request(Request::AnalyzeSelection { jobs });
                self.status_toast = Some("已提交所选数据后台重算…".into());
            }
            return;
        }
        let Some(current) = &self.snapshot.analysis else { return; };
        if matches!(redraw, AnalysisRedraw::AfterEdit(_)) && current.options == self.analysis_opts { return; }
        for panel in [&mut self.upper, &mut self.lower, &mut self.third] {
            panel.cleared = false;
        }
        let options = self.analysis_opts.clone();
        if let Some(id) = self.snapshot.active_dataset.filter(|_| {
            options.time_window_seconds.is_some()
                && self.snapshot.dataset.as_ref().is_some_and(|data| data.metadata.contains_key("recording_source"))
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
        if !visible.iter().any(|panel| !panel.cleared && panel.trace == TraceKind::Frf
            && !panel.source_delete_pending_replot()) { return false; }
        let Some(keys) = self.upper.analysis_channels.as_deref() else { return false; };
        let Some(input) = self.snapshot.selected_transfer_input(keys) else { return false; };
        if self.snapshot.selected_transfer(&input).is_none() {
            self.runtime.request(Request::CalculateSelectedTransfer { input });
            return true;
        }
        false
    }

    fn render_main_plots(&mut self, ui: &mut egui::Ui, p: Palette) {
        let acquisition_visibility: Vec<_>;
        let visible = if self.product == Product::Test {
            acquisition_visibility = acquisition_view::plot_visibility(
                &self.snapshot.channels, &self.hidden_acquisition_channels);
            &acquisition_visibility
        } else {
            &self.visible_channels
        };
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
        let mut panels = [&mut self.upper, &mut self.lower, &mut self.third];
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
        let gap = 8.;
        const HANDLE: f32 = 5.;
        const MIN_PANE_HEIGHT: f32 = 150.;
        let split = self.product == Product::Test && count == 2;
        let split_room = (available - HANDLE - 2. * ui.spacing().item_spacing.y).max(1.);
        let upper_height = crate::acquisition_plot_split::upper_height;
        let split_upper = upper_height(split_room, self.acquisition_plot_split * split_room, MIN_PANE_HEIGHT);
        let height = (available - gap * (count - 1) as f32) / count as f32;
        let mut render = |ui: &mut egui::Ui, height| {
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
                    } else {
                        ui.add_space(gap);
                    }
                }
                let height = if split {
                    if index == 0 { split_upper } else { split_room - split_upper }
                } else {
                    height
                };
                if let Some(mode) = updated_mode { panel.set_interaction_mode(mode); }
                let before = panel.interaction_mode();
                let slot = PlotSlot::ALL[index];
                let active = if self.product == Product::Test {
                    plot::render_plot_panel_with_axis_strip(ui, panel, &self.snapshot, slot,
                        visible, p, height, links[index], &mut self.status_toast)
                } else {
                    plot::render_plot_panel_analysis_style(ui, panel, &self.snapshot, slot,
                        visible, p, height, links[index], &mut self.status_toast)
                };
                if active { self.active_plot = slot; }
                if self.product == Product::Test && before != panel.interaction_mode() {
                    updated_mode = Some(panel.interaction_mode());
                }
            }
            if let Some(mode) = updated_mode {
                for panel in &mut panels { panel.set_interaction_mode(mode); }
            }
        };
        if count == 3 && height < 110. {
            egui::ScrollArea::vertical().id_source("analysis_plot_stack").show(ui, |ui| render(ui, 110.));
        } else {
            render(ui, height);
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
                if let Some(condition) = condition {
                    self.notes_draft = condition.to_owned();
                }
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

        // Exact Python MainWindow 2x2 full-height equal-row grid (matches py_test_main.png):
        let avail_h = ui.available_height().max(440.0);
        let row_h = ((avail_h - 6.0) * 0.5).max(210.0);
        ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
        ui.spacing_mut().button_padding = Vec2::new(5.0, 3.0);
        ui.spacing_mut().interact_size.x = 28.0;
        let dense_frame = |p: Palette| theme::group_box_frame(p).inner_margin(Margin::symmetric(7.0, 6.0));
        // Row 1: (0,0) 通道设置 | (0,1) 频率范围
        ui.columns(2, |cols| {
            // (0,0) 通道设置 (_build_legacy_channel_panel)
            cols[0].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    ui.set_min_height((row_h - 14.0).max(190.0));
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
                            let d = if ch.label.is_empty() { ch.name.clone() } else { format!("{}  {}", ch.name, ch.label) };
                            (d, ch.enabled)
                        };
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_source("legacy_ch_sel")
                                .width((ui.available_width() - 56.0).max(48.0))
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
                        // Push bottom 4 channel-label/sensitivity rows cleanly toward card bottom (like py_test_main.png)
                        let rem = (ui.available_height() - 102.0).max(6.0);
                        ui.add_space(rem);
                        let ch = &mut self.session_draft.ai_channels[idx];
                        theme::gray_cell_bar(ui, "通道标签", p);
                        ui.add_enabled_ui(idle, |ui| {
                            ui.add(egui::TextEdit::singleline(&mut ch.label).desired_width(f32::INFINITY).hint_text(&ch.name));
                            ui.horizontal(|ui| {
                                ui.add(egui::DragValue::new(&mut ch.sensitivity).speed(0.1).clamp_range(1e-6..=1e6));
                                ui.add(egui::TextEdit::singleline(&mut ch.engineering_unit).desired_width((ui.available_width() - 32.0).max(32.0)));
                                theme::gray_cell_label(ui, "/V", p);
                            });
                            ui.horizontal(|ui| {
                                ui.add(egui::DragValue::new(&mut ch.db_reference).speed(0.01).clamp_range(1e-12..=1e12));
                                theme::gray_cell_label(ui, "0dB", p);
                            });
                        });
                    }
                });
            });

            // (0,1) 频率范围 (_build_legacy_frequency_panel)
            cols[1].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    ui.set_min_height((row_h - 14.0).max(190.0));
                    theme::legacy_panel_header(ui, "频率范围", p);
                    ui.add_space(2.0);
                    ui.set_enabled(idle);
                    let acq = &mut self.session_draft.acquisition;
                    let bw_text = if acq.bandwidth_hz >= 1000.0 {
                        format!("BW={:.2}KHz", acq.bandwidth_hz / 1000.0)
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
                    theme::gray_cell_bar(ui, "抗混叠滤波", p);
                    theme::gray_cell_bar(ui, "记录长度", p);
                    ui.horizontal(|ui| {
                        theme::gray_cell_label(ui, "2048", p);
                        ui.add(egui::DragValue::new(&mut acq.frame_size).speed(128.0).clamp_range(128..=65536));
                        theme::gray_cell_label(ui, "8192", p);
                    });
                    let mut slider_val = (acq.frame_size as i32).clamp(128, 16384);
                    if ui.add(egui::Slider::new(&mut slider_val, 512..=8192).show_value(false)).changed() {
                        acq.frame_size = ((slider_val / 256).max(1) * 256) as usize;
                    }
                    let rem = (ui.available_height() - 28.0).max(6.0);
                    ui.add_space(rem);
                    let df = acq.sample_rate / acq.frame_size.max(1) as f64;
                    theme::gray_cell_bar(ui, &format!("dF={df:.3} Hz"), p);
                });
            });
        });

        ui.add_space(6.0);

        // Row 2: (1,0) 处理 | (1,1) 触发
        ui.columns(2, |cols| {
            // (1,0) 处理 (_build_legacy_processing_panel)
            cols[0].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    ui.set_min_height((row_h - 14.0).max(190.0));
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
                    theme::gray_cell_bar(ui, "平均次数", p);
                    ui.horizontal(|ui| {
                        theme::gray_cell_label(ui, "1", p);
                        ui.add(egui::DragValue::new(&mut acq.averaging.count).clamp_range(1..=10000));
                        theme::gray_cell_label(ui, "1000", p);
                    });
                    let mut cnt = (acq.averaging.count as i32).clamp(1, 1000);
                    if ui.add(egui::Slider::new(&mut cnt, 1..=1000).show_value(false)).changed() {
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
                        .selected_text(win_name)
                        .show_ui(ui, |ui| {
                            for w in vna_core::dsp::ACQUISITION_WINDOWS {
                                ui.selectable_value(&mut acq.processing_window, w.name.into(), w.name);
                            }
                        });
                });
            });

            // (1,1) 触发 (_build_legacy_trigger_panel)
            cols[1].vertical(|ui| {
                dense_frame(p).show(ui, |ui| {
                    ui.set_min_height((row_h - 14.0).max(190.0));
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
                                .width((ui.available_width() * 0.48).max(46.0))
                                .selected_text(&trig.source)
                                .show_ui(ui, |ui| {
                                    for name in &ai_channels {
                                        ui.selectable_value(&mut trig.source, name.clone(), name);
                                    }
                                });
                            let saved_percent = trig.level_percent;
                            let preset = saved_percent.and_then(acquisition_view::trigger_percent_preset);
                            let pct_label = preset.or(saved_percent).map_or("绝对".into(), |v| format!("{v}%"));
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
                        theme::gray_cell_bar(ui, "绝对阈值", p);
                        theme::gray_cell_bar(ui, "延迟", p);
                        ui.horizontal(|ui| {
                            theme::gray_cell_label(ui, "-100", p);
                            ui.add(egui::DragValue::new(&mut trig.pretrigger_samples).speed(1.0).clamp_range(-99..=100));
                            theme::gray_cell_label(ui, "100", p);
                        });
                        let mut delay = trig.pretrigger_samples.clamp(-99, 100);
                        if ui.add(egui::Slider::new(&mut delay, -99..=100).show_value(false)).changed() {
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
            .frame(
                egui::Frame::none()
                    .fill(p.card_bg)
                    .stroke(Stroke::new(1.0, p.border))
                    .inner_margin(Margin::symmetric(12.0, 4.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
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
            let bypass = self.product != Product::Test || exit_from_tray || smoke_done;
            if crate::close_flow::requires_confirmation(visible, self.closing, bypass) {
                self.close_prompt = true;
            } else {
                self.begin_close();
            }
        }
        if self.close_prompt || (self.closing && !self.runtime.shutdown_finished()) {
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

    fn render_close_prompt(&mut self, ctx: &egui::Context, frame: &eframe::Frame, p: Palette, opened: bool) {
        if !self.close_prompt { return; }
        match close_dialog(ctx, p, opened) {
            Some(CloseAction::Cancel) => self.close_prompt = false,
            Some(CloseAction::Exit) => self.begin_close(),
            Some(CloseAction::Minimize) => {
                self.close_prompt = false;
                if self.tray.is_none() {
                    self.tray = Tray::install(frame);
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

fn close_dialog(ctx: &egui::Context, p: Palette, opened: bool) -> Option<CloseAction> {
    if ctx.input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
        return Some(CloseAction::Cancel);
    }
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("close_confirmation")).order(egui::Order::Foreground)
        .fixed_pos(screen.min).show(ctx, |ui| {
            let (backdrop, _) = ui.allocate_exact_size(screen.size(), egui::Sense::click_and_drag());
            ui.painter().rect_filled(backdrop, 0., Color32::from_black_alpha(90));
            let rect = egui::Rect::from_center_size(screen.center(), egui::vec2(370., 130.));
            ui.allocate_ui_at_rect(rect, |ui| {
                egui::Frame::popup(ui.style()).inner_margin(Margin::same(14.)).show(ui, |ui| {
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

fn sync_workspace_plot(panel: &mut PlotPanelState, slot: PlotSlot, ids: &[u64], previous: &mut Vec<u64>, state: &Snapshot) {
    if ids == previous { return; }
    previous.clear();
    previous.extend_from_slice(ids);
    if let Some(curve) = ids.first().and_then(|id| state.workspace.curves.iter().find(|curve| curve.id == *id)) {
        panel.replace_trace(curve.trace);
        if slot == PlotSlot::Third && curve.trace == TraceKind::Frf {
            panel.log_x = true;
            panel.value_mode = ValueMode::Db;
        }
        panel.reset_view_once = true;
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
mod tests {
    use super::*;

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
        assert_eq!(rows.iter().map(|row| row.label.as_str()).collect::<Vec<_>>(),
            ["before.json+ch1", "before.json+ch2", "after.json+ch1", "after.json+ch2"]);

        let preview = app.analysis_readme().unwrap();
        assert!(preview.has_preview());
        assert_eq!(preview.text(), "第二工况");
        app.analysis_selection.click(&rows, 0, egui::Modifiers::NONE, &[]);
        assert!(!app.analysis_readme().unwrap().has_preview());
        app.show_readme_panel = true;
        let _ = ctx.run(egui::RawInput::default(), |ctx| app.render_inspector(ctx, Palette::of(false)));
        assert!(!app.show_readme_panel);
        app.analysis_selection.click(&rows, 2, egui::Modifiers::SHIFT, &[]);
        assert_eq!(app.analysis_selection.keys.as_ref().unwrap().len(), 3);
        app.analysis_selection.click(&rows, 1, egui::Modifiers::COMMAND, &[]);
        assert_eq!(app.analysis_selection.keys.as_ref().unwrap().len(), 2);
        app.analysis_selection.click(&rows, 0, egui::Modifiers::NONE, &[]);
        app.analysis_selection.click(&rows, 2, egui::Modifiers::COMMAND, &[]);
        app.plot_selected_analysis_channels();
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
                        &app.visible_channels, Palette::of(false), 300., None, &mut None);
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
            product: Product::Analysis, startup_path: Some(sample), workspace_path: None,
            startup_measurement_stdin: false, startup_acquisition: None, smoke_ms: None,
            report: None, window_size: None,
        };
        let mut app = VnaEguiApp::new_with_context(&ctx, startup, Instant::now());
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
        let header = locate(&initial, "[+] 主处理").unwrap();
        let range = locate(&initial, "起始时间").unwrap();
        assert!(range.y > header.y && range.y < 520.);
        assert!(locate(&initial, "更多参数与 IDE 标定").is_none());
        let menu = click(&mut app, header, egui::PointerButton::Secondary);
        let advanced = locate(&menu, "更多参数与 IDE 标定").unwrap();
        let dialog = click(&mut app, advanced, egui::PointerButton::Primary);
        assert!(app.show_analysis_advanced);
        assert!(locate(&dialog, "谱估计:").is_some());
    }

    #[test]
    fn advanced_display_settings_act_on_the_selected_plot_in_both_products() {
        for product in [Product::Test, Product::Analysis] {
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
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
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
            click(&mut app, "显示");
            if product == Product::Test {
                assert_eq!(app.lower.trace, TraceKind::Frf);
                assert_eq!(app.lower.value_mode, ValueMode::Db);
                assert_eq!(app.lower.log_axes(), [true, false]);
                let labels = |shapes: Vec<egui::epaint::ClippedShape>| shapes.into_iter().filter_map(|shape| {
                    match shape.shape {
                        egui::Shape::Text(text) => Some(text.galley.job.text.clone()),
                        _ => None,
                    }
                }).collect::<Vec<_>>();
                let display = labels(shapes(&mut app, vec![]));
                let menu: Vec<&str> = display.iter().map(String::as_str)
                    .filter(|label| ["叠加上图", "叠加下图", "清除叠加", "标记",
                        "打开当前图像", "高级图像", "浅色主题"].contains(label)).collect();
                assert_eq!(menu, ["叠加上图", "叠加下图", "清除叠加", "标记",
                    "打开当前图像", "高级图像", "浅色主题"]);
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
            } else {
                click(&mut app, "高级图像");
                click(&mut app, "清除标记");
                assert!(app.third.marker_a.is_none());
                assert_eq!(app.lower.marker_a, Some([0., 4.]));
            }
            assert_eq!(app.upper.marker_a, Some([0., 2.]));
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
        let display = app.current_display();
        display.validate().unwrap();
        let stored = serde_json::to_vec(&display).unwrap();
        app.third = third_analysis_plot();
        app.apply_display(&serde_json::from_slice(&stored).unwrap(), true);
        assert_eq!(app.third.ranges(), [Some([0., 2.]), Some([-50., 10.])]);
        assert_eq!(app.third.history.previous, [[None; 2]]);
        assert_eq!(app.lower.ranges(), [None; 2]);
        assert_eq!([app.upper.analysis_scale, app.lower.analysis_scale, app.third.analysis_scale], [2.5; 3]);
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
}

impl eframe::App for VnaEguiApp {
    fn update(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.sync_snapshot();
        self.mimo_state.observe_results(&self.snapshot);
        if self.dark != ctx.style().visuals.dark_mode {
            theme::apply_theme(ctx, self.dark);
        }
        let p = Palette::of(self.dark);

        let working = self.snapshot.running || self.snapshot.busy;
        ctx.request_repaint_after(Duration::from_millis(if working { 33 } else { 100 }));
        let close_prompt_opened = self.handle_close_request(ctx);
        if !self.closing {
            self.refresh_hardware_detection(ctx);
            if self.product == Product::Test && !working {
                self.refresh_channel_hardware();
            }
            self.update_acquisition_title(ctx);
        }

        self.render_nav_rail(ctx, p);
        self.render_top_bar(ctx, p);
        self.render_bottom_bar(ctx, p);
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

        let panel = egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(p.window_bg).inner_margin(Margin::same(8.0)))
            .show(ctx, |ui| {
                if self.product == Product::Test {
                    self.render_test_toolbar(ui, p);
                    ui.add_space(4.0);
                }
                match self.page {
                NavPage::MainPlots => {
                    if self.product == Product::Analysis {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 4.0;
                            if theme::tab_button(ui, self.analysis_tab == AnalysisTab::MainPlots, "主界面", p).clicked() {
                                self.analysis_tab = AnalysisTab::MainPlots;
                            }
                            if theme::tab_button(ui, self.analysis_tab == AnalysisTab::Foundation, "地面振动", p).clicked() {
                                self.analysis_tab = AnalysisTab::Foundation;
                            }
                        });
                        ui.add_space(2.0);
                    }
                    let active_tab = if self.product == Product::Analysis {
                        self.analysis_tab
                    } else {
                        AnalysisTab::MainPlots
                    };
                    match active_tab {
                        AnalysisTab::MainPlots => self.render_main_plots(ui, p),
                        AnalysisTab::Foundation => {
                            egui::ScrollArea::vertical().show(ui, |ui| {
                                foundation_view::render(ui, &mut self.foundation_state, &self.snapshot, &self.runtime, p,
                                    self.analysis_hold_plots, &mut self.status_toast);
                            });
                        }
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
                                    &mut self.workspace_analysis_opts, working, &mut filter_message);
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
            });

        self.upper.render_detached(ctx, PlotSlot::Upper, p, &mut self.status_toast);
        self.lower.render_detached(ctx, PlotSlot::Lower, p, &mut self.status_toast);
        self.third.render_detached(ctx, PlotSlot::Third, p, &mut self.status_toast);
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
        self.render_device_dialog(ctx);
        self.render_acquisition_setup(ctx, p);
        if let Some(session) = self.acq_state.render_dasp_dialog(ctx, &self.session_draft, !working, p, &mut self.status_toast) {
            self.apply_acquisition_session(session);
        }
        if self.quality_dialog.as_ref().is_some_and(|dialog| !dialog.render(ctx, &mut self.status_toast)) {
            self.quality_dialog = None;
        }
        self.render_close_prompt(ctx, frame, p, close_prompt_opened);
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
        let first_frame = self.frames_painted == 0;
        self.frames_painted += 1;
        self.first_frame_ms.get_or_insert_with(|| self.entered.elapsed().as_secs_f64() * 1000.0);
        self.content_rect = panel.inner;
        if self.startup_default_pending && !self.closing {
            self.startup_default_pending = false;
            self.device_detection = Some(crate::device_choice::Detection::load());
            if let Ok(directory) = acquisition_defaults::directory() {
                self.runtime.request(Request::LoadAcquisitionDefault { directory, backend: None, quiet: true });
            }
        }
        if first_frame || self.snapshot.revision != self.last_session_rev || self.closing {
            self.write_report(ctx);
        }
        self.last_session_rev = self.snapshot.revision;
        if self.closing && self.runtime.shutdown_finished() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

}
