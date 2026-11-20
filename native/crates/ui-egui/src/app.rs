use crate::{
    acquisition_view::{self, AcquisitionViewState},
    analysis_view::{self, IdeCalibrationDraft},
    dialogs,
    foundation_view,
    mimo_view::{self, MimoViewState},
    modal_view::{self, ModalViewState},
    plot::{self, PlotPanelState},
    theme::{self, Palette},
    tools_view::{self, ToolsViewState},
    workspace_view::{self, WorkspaceViewState},
};
use egui::{Color32, Margin, Rounding, Stroke, Vec2};
use std::{collections::HashSet, path::PathBuf, sync::Arc, time::{Duration, Instant}};
use vna_core::{
    analysis::{AnalysisOptions, SpectralMethod, SpectralWindow},
    ground::Quantity,
    traces::{self, TraceKind, ValueMode},
    SessionConfig,
};
use vna_ui::{
    acquisition_defaults,
    runtime::{LogPlot, MimoRequest, Mode, PlotSlot, Request, Runtime, Snapshot, WorkspaceRequest},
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
    Foundation,
    AcqSettings,
    AcqQuality,
}

fn open_path(product: Product, path: PathBuf) -> (Request, NavPage) {
    let extension = path.extension().and_then(|value| value.to_str());
    if extension.is_some_and(|extension| extension.eq_ignore_ascii_case("vnamodal")) {
        (Request::LoadModalSession { path }, NavPage::Modal)
    } else if product == Product::Analysis && extension.is_some_and(|extension| extension.eq_ignore_ascii_case("vnamimo")) {
        (Request::Mimo(MimoRequest::Open { path }), NavPage::Mimo)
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
    single_plot: bool,
    link_x_axes: bool,
    show_inspector: bool,
    upper: PlotPanelState,
    lower: PlotPanelState,
    visible_channels: Vec<bool>,
    hidden_acquisition_channels: HashSet<String>,
    // Offline processing draft
    analysis_opts: AnalysisOptions,
    ide_calibration: IdeCalibrationDraft,
    last_analysis_ptr: usize,
    // Acquisition controls draft (PythonVNATest mode)
    backend_index: usize,
    device_text: String,
    replay_path: Option<PathBuf>,
    netdaq_profile: Option<PathBuf>,
    session_draft: SessionConfig,
    last_session_rev: u64,
    last_default_ptr: usize,
    project_display: Option<Arc<vna_formats::project::Display>>,
    workspace_plots: [Vec<u64>; 2],
    notes_draft: String,
    readme_editor: Option<(PathBuf, vna_formats::text::ReadmeEditor, String)>,
    // Subpage states
    modal_state: ModalViewState,
    workspace_state: WorkspaceViewState,
    mimo_state: MimoViewState,
    tools_state: ToolsViewState,
    foundation_state: foundation_view::State,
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
            hidden_acquisition_channels: HashSet::new(),
            analysis_opts: AnalysisOptions::default(),
            ide_calibration: IdeCalibrationDraft::default(),
            last_analysis_ptr: 0,
            backend_index: 0,
            device_text: String::new(),
            replay_path: None,
            netdaq_profile: None,
            session_draft: SessionConfig::default(),
            last_session_rev: u64::MAX,
            last_default_ptr: 0,
            project_display: None,
            workspace_plots: Default::default(),
            notes_draft: String::new(),
            readme_editor: None,
            modal_state: ModalViewState::default(),
            workspace_state: WorkspaceViewState::default(),
            mimo_state: MimoViewState::default(),
            tools_state: ToolsViewState::default(),
            foundation_state: foundation_view::State::default(),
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
        let mut previous_session = self.snapshot.session.clone();
        let previous_dataset = self.snapshot.dataset.clone();
        let previous_import = self.snapshot.imported.clone();
        let previous_logs = [self.snapshot.log_upper.clone(), self.snapshot.log_lower.clone()];
        let previous_notes = std::mem::take(&mut self.snapshot.notes);
        self.snapshot = self.runtime.snapshot();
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
                self.acq_state.usb_ranges = Default::default();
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
                self.modal_state.restore_project(self.snapshot.project_modal_draft.as_deref(), &self.snapshot);
                self.foundation_state.restore(self.snapshot.foundation_report.as_deref());
                self.workspace_state = WorkspaceViewState::default();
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
                    let has_trace = |trace| self.snapshot.datasets.iter().find(|entry| {
                        Some(entry.id) == self.snapshot.active_dataset
                    }).is_some_and(|entry| self.snapshot.workspace.curves.iter().any(|curve| {
                        curve.trace == trace && entry.vna_curves.contains(&curve.id)
                    }));
                    if !has_trace(self.lower.trace) {
                        if let Some(trace) = self.snapshot.workspace_lower.first().and_then(|id| {
                            self.snapshot.workspace.curves.iter().find(|curve| curve.id == *id).map(|curve| curve.trace)
                        }) {
                            self.lower = PlotPanelState::new(self.lower.id, self.lower.title, trace);
                            self.lower.show_vna_spectra = true;
                        }
                    }
                    if self.single_plot && !has_trace(self.upper.trace) {
                        self.single_plot = false;
                    }
                }
            }
        }
        for ((panel, previous), current) in [&mut self.upper, &mut self.lower].into_iter().zip(previous_logs)
            .zip([self.snapshot.log_upper.as_ref(), self.snapshot.log_lower.as_ref()]) {
            sync_log_plot(panel, previous.as_deref(), current.map(Arc::as_ref));
        }
        let new_source = match (&previous_dataset, &self.snapshot.dataset) {
            (Some(previous), Some(current)) => !Arc::ptr_eq(previous, current),
            (None, None) => match (&previous_import, &self.snapshot.imported) {
                (Some(previous), Some(current)) => !Arc::ptr_eq(previous, current),
                (None, None) => false,
                _ => true,
            },
            _ => true,
        };
        if self.snapshot.notes != previous_notes || new_source {
            self.notes_draft = self.snapshot.notes.clone();
        }
        if self.product == Product::Analysis {
            self.modal_state.sync_from_snapshot(&self.snapshot);
        }
    }

    fn apply_display(&mut self, display: &vna_formats::project::Display) {
        self.single_plot = display.single_plot;
        self.link_x_axes = display.link_x_axes;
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
        for (slot, (panel, trace)) in [(&mut self.upper, display.top), (&mut self.lower, display.bottom)].into_iter().enumerate() {
            let view = &display.views[slot];
            *panel = PlotPanelState::new(panel.id, panel.title, trace);
            panel.value_mode = view.value_mode.or(display.value_mode).unwrap_or(panel.value_mode);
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
            panel.overlays.clone_from(&display.overlays.slots[slot]);
            panel.show_overlays = view.overlays_visible.unwrap_or(display.overlays.enabled);
            panel.restore_styles(view, self.dark);
            panel.tracking = view.tracking;
            panel.appearance = view.appearance;
            panel.cursor = view.cursor;
            let x_unit = panel.axis_unit();
            panel.marker_a = view.markers[0].as_ref().map(|marker| [x_unit.display(marker.x), marker.y]);
            panel.marker_b = view.markers[1].as_ref().map(|marker| [x_unit.display(marker.x), marker.y]);
            panel.annotations.clone_from(&view.annotations);
            panel.restore_ranges([view.x, view.y]);
            let levels = display.vc_levels_for_plot(view);
            for (enabled, level) in panel.show_vc.iter_mut().zip(vna_core::vc::LEVELS) {
                *enabled = levels.contains(&level);
            }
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
        let channels: Vec<_> = if self.snapshot.channels.is_empty() {
            self.session_draft.ai_channels.iter().map(|channel| &channel.name).collect()
        } else {
            self.snapshot.channels.iter().collect()
        };
        display.visible_channels = channels.iter().enumerate()
            .filter_map(|(index, &channel)| self.channel_visible(index, channel).then(|| channel.clone())).collect();
        display.all_channels_hidden = !channels.is_empty() && display.visible_channels.is_empty();
        for (view, panel) in display.views.iter_mut().zip([&self.upper, &self.lower]) {
            view.value_mode = Some(panel.value_mode);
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
            view.tracking = panel.tracking;
            view.appearance = panel.appearance;
            view.cursor = panel.cursor;
            view.annotations.clone_from(&panel.annotations);
            view.markers = [panel.marker_a, panel.marker_b].map(|marker| marker.map(|[x, y]| {
                vna_formats::project::Annotation { name: String::new(), x: panel.axis_unit().canonical(x), y }
            }));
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
        self.apply_display(&display_from_legacy(profile, self.dark));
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
        let notes = (self.product == Product::Test && self.notes_draft != self.snapshot.notes)
            .then(|| self.notes_draft.clone());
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
            "visible_channels": view.channels.iter().enumerate()
                .filter_map(|(index, name)| self.channel_visible(index, name).then_some(name)).collect::<Vec<_>>(),
            "plots": ([&self.upper, &self.lower].map(|panel| panel.smoke_report(plot::channels_for_plot(view, panel)))),
        });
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
            if dropped.len() == 1 {
                let (request, destination) = open_path(self.product, dropped[0].clone());
                self.runtime.request(request);
                if destination != NavPage::MainPlots { self.page = destination; }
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
                        (NavPage::Foundation, "地面振动", "倍频程 / 动刚度 / 相干性"),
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
                                let (request, destination) = open_path(self.product, paths[0].clone());
                                self.runtime.request(request);
                                if destination != NavPage::MainPlots { self.page = destination; }
                            } else if paths.len() > 1 {
                                self.runtime.request(Request::LoadMany { paths });
                            }
                        }
                        if ui.add_enabled(!self.snapshot.busy, egui::Button::new("打开数据目录")).clicked() {
                            if let Some(dir) = dialogs::pick_folder("选择数据、连续记录或 DASP 目录") {
                                self.runtime.request(Request::Load { path: dir });
                                self.page = NavPage::MainPlots;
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
                                    modal_draft: self.modal_state.for_project().map(Arc::new),
                                });
                            }
                        }
                        if ui.add_enabled(self.snapshot.dataset.is_some(), egui::Button::new("导出测量")).clicked() {
                            let filters = if self.snapshot.analysis.is_none() {
                                &dialogs::SAVE_MEASUREMENT_FILTERS[..1]
                            } else { dialogs::SAVE_MEASUREMENT_FILTERS };
                            if let Some(path) = dialogs::save_file("导出测量数据", "measurement.vna", "vna", filters) {
                                self.save_measurement(path);
                            }
                        }
                        if self.legacy_display().is_some()
                            && ui.button("应用 VNA 图形设置").clicked()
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
                                }
                                Err(error) => self.status_toast = Some(error.to_string()),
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
                        let can_arm = self.snapshot.running && self.snapshot.trigger.as_ref()
                            .is_some_and(|trigger| trigger.can_arm);
                        if ui.add_enabled(can_arm, egui::Button::new("Arm")).clicked() {
                            self.runtime.request(Request::Arm);
                        }
                        ui.separator();
                        ui.add_enabled_ui(!busy, |ui| {
                            if ui.button("打开").clicked() {
                                if let Some(path) = dialogs::open_file("打开测量文件", dialogs::DATA_FILTERS) {
                                    self.runtime.request(Request::Load { path });
                                }
                            }
                            let archive_only = self.snapshot.dataset.is_some() && self.snapshot.frame.is_none();
                            if ui.add_enabled(self.snapshot.measurement.is_some() || archive_only, egui::Button::new("保存")).clicked() {
                                let filters = if archive_only { &dialogs::SAVE_MEASUREMENT_FILTERS[..1] }
                                    else { dialogs::SAVE_MEASUREMENT_FILTERS };
                                if let Some(path) = dialogs::save_file("保存测量", "capture.vna", "vna", filters) {
                                    self.save_measurement(path);
                                }
                            }
                            if ui.button("打开分析").clicked() {
                                self.runtime.request(Request::OpenInAnalysis {
                                    display: self.current_display(), notes: self.notes_draft.clone(),
                                });
                            }
                        });
                    }

                    ui.separator();
                    ui.selectable_value(&mut self.single_plot, false, "双图");
                    ui.selectable_value(&mut self.single_plot, true, "单图");
                    if !self.single_plot {
                        ui.checkbox(&mut self.link_x_axes, "联锁横轴")
                            .on_hover_text("横轴类型、单位和对数设置一致时，同步缩放和游标。");
                    }

                    {
                        if self.snapshot.running || self.snapshot.busy {
                            if self.product == Product::Analysis && theme::danger_button(ui, "取消任务", p).clicked() {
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

    fn start_acquisition(&mut self, mode: Mode, record_parent: Option<PathBuf>) {
        let backend = BACKENDS[self.backend_index].0;
        let source = match backend {
            "replay" => self.replay_path.as_deref(),
            "netdaq" => self.netdaq_profile.as_deref(),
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
                    panel.marker_a = None;
                    panel.marker_b = None;
                    panel.cursor = None;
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
            let count = self.snapshot.datasets.len() + self.snapshot.tables.len();
            theme::section_title(ui, "已加载数据", Some(&format!("{count} 组")), p);
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if count > 0 && ui.add_enabled(!self.snapshot.busy, egui::Button::new("刷新数据")).clicked() {
                    self.runtime.request(Request::RefreshDataSources);
                }
                let report_label = if self.snapshot.load_report.as_ref().is_some_and(|report| report.refreshing) {
                    "刷新报告"
                } else { "导入报告" };
                if self.snapshot.load_report.is_some() && ui.small_button(report_label).clicked() {
                    self.tools_state.tab = tools_view::ToolsTab::BatchAndReadme;
                    self.page = NavPage::DataTools;
                }
                if count > 1 && ui.add_enabled(!self.snapshot.busy, egui::Button::new("关闭全部"))
                    .on_hover_text("关闭数据集和原始表格，保留曲线工作区").clicked() {
                    self.runtime.request(Request::CloseDataSources);
                    self.upper = PlotPanelState::new("upper_plot", "上图", TraceKind::Time);
                    self.lower = PlotPanelState::new("lower_plot", "下图", TraceKind::Psd);
                }
            });
            if count == 0 {
                ui.label(egui::RichText::new("可点击左上角「打开数据」或直接把数据文件拖入窗口。").size(11.5).color(p.muted_text));
            } else {
                ui.add_enabled_ui(!self.snapshot.busy, |ui| {
                    for ds in &self.snapshot.datasets {
                        let active = self.snapshot.active_dataset == Some(ds.id);
                        ui.horizontal(|ui| {
                            if ui.selectable_label(active, &ds.dataset.title).clicked() && !active {
                                self.runtime.request(Request::SelectDataset { id: ds.id });
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("×").on_hover_text("关闭数据集").clicked() {
                                    self.runtime.request(Request::RemoveDataset { id: ds.id });
                                }
                            });
                        });
                    }
                    for entry in &self.snapshot.tables {
                        let active = self.snapshot.active_table == Some(entry.id);
                        ui.horizontal(|ui| {
                            if ui.selectable_label(active, entry.title())
                                .on_hover_text(entry.source.display().to_string()).clicked() && !active {
                                self.runtime.request(Request::SelectTable { id: entry.id });
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.small_button("×").on_hover_text("关闭原始表格，曲线留在工作区").clicked() {
                                    self.runtime.request(Request::RemoveTable { id: entry.id });
                                }
                            });
                        });
                    }
                });
            }
        });

        ui.add_space(8.0);

        theme::card_frame(p).show(ui, |ui| {
            for (slot, log, name) in [
                (PlotSlot::Upper, &self.snapshot.log_upper, "上图"),
                (PlotSlot::Lower, &self.snapshot.log_lower, "下图"),
            ] {
                if log.is_some() && ui.small_button(format!("清除{name}日志")).clicked() {
                    self.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
                }
            }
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
                if self.snapshot.imported.as_ref().is_some_and(|imported| imported.dataset.is_some()
                    && imported.table.metadata.get("import_kind").is_some_and(|kind| kind == "hac_trace")) {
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
                        self.visible_channels.fill(false);
                        for index in indices { self.visible_channels[index] = true; }
                        for (slot, panel) in [(PlotSlot::Upper, &mut self.upper), (PlotSlot::Lower, &mut self.lower)] {
                            panel.channel_selection = None;
                            self.runtime.request(Request::Workspace(WorkspaceRequest::ClearPlot { slot }));
                        }
                    }
                }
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
            } else if let Some(dataset) = &self.snapshot.dataset {
                ui.label("VNA 存档谱 · 无原始时程");
                for (index, name) in dataset.channel_names.iter().enumerate() {
                    let unit = dataset.units.get(index).map_or("V", String::as_str);
                    ui.checkbox(&mut self.visible_channels[index], format!("{name} [{unit}]"));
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
            if ui.add_enabled(!self.snapshot.busy && self.notes_draft != self.snapshot.notes,
                egui::Button::new("应用工况说明").small()).clicked() {
                self.runtime.request(Request::SetNotes { notes: self.notes_draft.clone() });
            }
        });
    }

    fn render_acquisition_inspector(&mut self, ui: &mut egui::Ui, p: Palette) {
        let idle = !self.snapshot.running && !self.snapshot.busy;
        theme::card_frame(p).show(ui, |ui| {
            ui.set_enabled(idle);
            theme::section_title(ui, "采集设备与后端", None, p);
            ui.add_space(4.0);
            egui::ComboBox::from_id_source("acq_backend")
                .selected_text(BACKENDS[self.backend_index].1)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    for (idx, &(_, label)) in BACKENDS.iter().enumerate() {
                        if ui.selectable_value(&mut self.backend_index, idx, label).changed() {
                            self.device_text.clear();
                            self.acq_state.usb_ranges = Default::default();
                        }
                    }
                });

            ui.add_space(4.0);
            let backend = BACKENDS[self.backend_index].0;
            if backend == "replay" {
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
                    if ui.add_enabled(backend != "netdaq" || !self.device_text.trim().is_empty(),
                        egui::Button::new("查询")).clicked() {
                        if backend == "netdaq" {
                            self.runtime.request(Request::ProbeNetDaq { device: self.device_text.trim().into() });
                        } else {
                            self.runtime.request(Request::Probe);
                        }
                    }
                });
                if backend == "netdaq" {
                    if ui.button("选择已核实的 NetDAQ 配置…").clicked() {
                        if let Some(path) = dialogs::open_file("打开 NetDAQ TCP 已核实配置", &[("NetDAQ 配置 (*.json)", "*.json")]) {
                            self.netdaq_profile = Some(path);
                        }
                    }
                    if let Some(path) = &self.netdaq_profile {
                        ui.label(path.file_name().unwrap_or(path.as_os_str()).to_string_lossy())
                            .on_hover_text(path.display().to_string());
                    }
                } else {
                    for d in self.snapshot.devices.iter().filter(|device| device.backend == backend) {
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
            ui.set_enabled(idle);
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
            if BACKENDS[self.backend_index].0 == "usb" {
                self.render_usb_display_ranges(ui);
            }
            for (i, ch) in self.session_draft.ai_channels.iter_mut().enumerate() {
                let color = theme::trace_color(i, self.dark);
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(10.0), egui::Sense::hover());
                    ui.painter().circle_filled(r.center(), 4.5, color);
                    let mut visible = !self.hidden_acquisition_channels.contains(&ch.name);
                    if ui.checkbox(&mut visible, ch.display_name()).changed() {
                        if visible {
                            self.hidden_acquisition_channels.remove(&ch.name);
                        } else {
                            self.hidden_acquisition_channels.insert(ch.name.clone());
                        }
                        for panel in [&mut self.upper, &mut self.lower] {
                            if let Some(selected) = &mut panel.channel_selection {
                                selected.retain(|name| name != &ch.name);
                                if visible {
                                    selected.push(ch.name.clone());
                                }
                            }
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(idle, egui::Checkbox::new(&mut ch.dc_removal_enabled, "去直流")).changed() {
                            ch.dc_removal_configured = true;
                        }
                    });
                });
            }
        });

        ui.add_space(8.0);
        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "工况备注", None, p);
            ui.add_space(4.0);
            ui.add(egui::TextEdit::multiline(&mut self.notes_draft).desired_rows(3).desired_width(f32::INFINITY));
            if ui.add_enabled(!self.snapshot.running && !self.snapshot.busy && self.notes_draft != self.snapshot.notes,
                egui::Button::new("应用备注").small()).clicked() {
                self.runtime.request(Request::SetNotes { notes: self.notes_draft.clone() });
            }
            if let Some(path) = self.snapshot.test_condition_file.clone() {
                if ui.add_enabled(!self.snapshot.running && !self.snapshot.busy, egui::Button::new("编辑 readme.txt")).clicked() {
                    match vna_formats::text::ReadmeEditor::open(&path) {
                        Ok(editor) => {
                            let text = editor.text().to_owned();
                            self.readme_editor = Some((path, editor, text));
                        }
                        Err(error) => self.status_toast = Some(error.to_string()),
                    }
                }
            }
        });
    }

    fn render_usb_display_ranges(&mut self, ui: &mut egui::Ui) {
        let active = self.snapshot.running || self.snapshot.busy;
        let can_edit = !active || (self.snapshot.running && self.snapshot.backend == "usb");
        ui.add_enabled_ui(can_edit, |ui| {
            self.acq_state.usb_ranges.render(ui, &mut self.session_draft, active);
        });
    }

    fn render_readme_editor(&mut self, ctx: &egui::Context) {
        let Some((path, editor, text)) = self.readme_editor.as_mut() else { return };
        let mut open = true;
        let mut close = false;
        egui::Window::new("编辑 readme.txt").open(&mut open).default_width(540.).show(ctx, |ui| {
            ui.label(editor.path().display().to_string());
            egui::ScrollArea::vertical().max_height(360.).show(ui, |ui| {
                ui.add(egui::TextEdit::multiline(text).desired_rows(12).desired_width(f32::INFINITY));
            });
            ui.horizontal(|ui| {
                let can_save = !self.snapshot.running && !self.snapshot.busy
                    && self.snapshot.test_condition_file.as_ref() == Some(path);
                if ui.add_enabled(can_save, egui::Button::new("保存")).clicked() {
                    match editor.save(text) {
                        Ok(readme) => {
                            self.runtime.request(Request::ApplyTestReadme { vna: path.clone(), readme });
                            close = true;
                        }
                        Err(error) => self.status_toast = Some(error.to_string()),
                    }
                }
                close |= ui.button("取消").clicked();
            });
        });
        if close || !open { self.readme_editor = None; }
    }

    fn render_offline_processing_page(&mut self, ui: &mut egui::Ui, p: Palette) {
        theme::card_frame(p).show(ui, |ui| {
            theme::section_title(ui, "离线信号处理参数", None, p);
            ui.add_space(8.0);
            if self.snapshot.busy {
                ui.horizontal_wrapped(|ui| {
                    ui.spinner();
                    ui.label(&self.snapshot.status);
                    if ui.button("取消").clicked() { self.runtime.request(Request::Stop); }
                });
            }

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
                ui.checkbox(&mut self.analysis_opts.filter.detrend_enabled, "时域线性去趋势");
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut self.analysis_opts.detrend, "频谱分段去均值");
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut self.analysis_opts.trim_filter_edges, "裁切滤波边缘");
                ui.end_row();
                ui.label("");
                ui.checkbox(&mut self.analysis_opts.correlations, "计算相关与冲激响应");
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

            if let Some(dataset) = self.snapshot.dataset.as_ref().filter(|dataset| !dataset.values.is_empty()) {
                analysis_view::render_data_options(ui, &mut self.analysis_opts, dataset, &mut self.status_toast);
            } else if self.snapshot.dataset.is_some() {
                ui.label("当前 VNA 无原始时程，可在主图和曲线工作区查看存档谱。");
            }
            analysis_view::render_ide_calibration(ui, &mut self.ide_calibration, &mut self.analysis_opts,
                &self.snapshot, &self.runtime, &mut self.status_toast);
            ui.add_space(12.0);
            ui.horizontal_wrapped(|ui| {
                let has_data = self.snapshot.analysis.is_some();
                ui.add_enabled_ui(has_data && !self.snapshot.busy, |ui| {
                    if theme::primary_button(ui, "立即重新计算", p).clicked() {
                        self.runtime.request(Request::Analyze { options: self.analysis_opts.clone() });
                        self.status_toast = Some("已提交后台重新计算…".into());
                    }
                });
                if let Some(dataset) = self.snapshot.dataset.as_ref().filter(|_| has_data) {
                    if ui.add_enabled(!self.snapshot.busy, egui::Button::new("恢复源文件默认参数")).clicked() {
                        match AnalysisOptions::for_dataset(dataset) {
                            Ok(options) => self.analysis_opts = options,
                            Err(error) => self.status_toast = Some(error.to_string()),
                        }
                    }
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

fn sync_workspace_plot(panel: &mut PlotPanelState, ids: &[u64], previous: &mut Vec<u64>, state: &Snapshot) {
    if ids == previous { return; }
    previous.clear();
    previous.extend_from_slice(ids);
    if let Some(curve) = ids.first().and_then(|id| state.workspace.curves.iter().find(|curve| curve.id == *id)) {
        *panel = PlotPanelState::new(panel.id, panel.title, curve.trace);
        panel.reset_view_once = true;
    }
}

fn sync_log_plot(panel: &mut PlotPanelState, previous: Option<&LogPlot>, current: Option<&LogPlot>) {
    let Some(current) = current else { return };
    if panel.trace != TraceKind::Time {
        *panel = PlotPanelState::new(panel.id, panel.title, TraceKind::Time);
    } else if previous.is_some_and(|previous| previous.source != current.source) {
        panel.marker_a = None;
        panel.marker_b = None;
        panel.cursor = None;
        panel.annotations.clear();
        panel.history = Default::default();
        panel.restore_ranges([None, None]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                    let acquisition_visibility: Vec<_>;
                    let visible_channels = if self.product == Product::Test {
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
                        panel.sync_usb_display_range(usb_range, &self.snapshot.channels, visible_channels);
                    }
                    let avail = ui.available_height();
                    let axes_match = self.upper.can_link_x_with(&self.lower)
                        && self.snapshot.log_upper.is_none() && self.snapshot.log_lower.is_none();
                    let link_id = (self.link_x_axes && axes_match).then(|| egui::Id::new("dual_plot_x_link"));
                    if self.single_plot {
                        plot::render_plot_panel(
                            ui,
                            &mut self.upper,
                            &self.snapshot,
                            PlotSlot::Upper,
                            visible_channels,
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
                            visible_channels,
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
                            visible_channels,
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
                        mimo_view::render(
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
                NavPage::Foundation => {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        foundation_view::render(ui, &mut self.foundation_state, &self.snapshot, &self.runtime, p, &mut self.status_toast);
                    });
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
        self.handle_dropped_files(ctx);
        self.render_readme_editor(ctx);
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
