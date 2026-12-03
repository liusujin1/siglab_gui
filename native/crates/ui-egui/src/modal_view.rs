use crate::{
    dialogs,
    modal_line_table::{self, LineTable},
    plot::{format_eng, DisplaySeries, PlotPanelState, StrokeKind},
    theme::{self, Palette},
};
use egui::{Color32, Pos2, Sense, Stroke, Vec2};
use egui_plot::{Corner, Legend, Line, LineStyle, MarkerShape, Plot, PlotPoints, Points};
use num_complex::Complex64;
use std::{collections::BTreeSet, f64::consts::TAU, path::{Path, PathBuf}, sync::{Arc, Weak}};
use vna_core::{
    modal::{
        candidates::{Request as CandidateRequest, SearchResult, Settings as CandidateSettings},
        shape::{self, Camera, Shape},
        Measurement, Request as ModalRequest, Settings as ModalSettings,
    },
    Error, Result,
};
use vna_formats::{
    modal::{active_lines, CandidateList, Document as ModalDocument, FileOptionsMap, IdentificationControls, LineRow, PreviewPlayback, PreviewResult, PreviewViews, ReferenceGroup, ResponseQuantity, SingleFrequencyPreview},
    point_map::{self, Row as GeometryPoint},
    project::ModalDraft,
};
use vna_ui::runtime::{Request, Runtime, Snapshot};

#[path = "modal_playback.rs"]
mod playback;
#[path = "modal_point_table.rs"]
mod point_table;
#[path = "modal_point_defaults.rs"]
mod defaults;
#[path = "modal_sources.rs"]
mod sources;
#[path = "modal_frf_aggregate.rs"]
mod frf_aggregate;
#[path = "modal_identify_sources.rs"]
mod identify_sources;
#[path = "modal_identify_controls.rs"]
mod identify_controls;
#[path = "modal_frequency_range.rs"]
mod frequency_range;
#[path = "modal_peak_rules.rs"]
mod peak_rules;
#[path = "modal_peak_list.rs"]
mod peak_list;
#[path = "modal_camera.rs"]
mod camera;
#[path = "modal_camera_motion.rs"]
mod camera_motion;
#[path = "modal_result_table.rs"]
mod result_table;
use crate::table_selection as result_selection;
#[path = "modal_preview_fit.rs"]
mod preview_fit;
use peak_rules::{frequencies_match, merge_frequency_candidates};

const AMPLITUDE_PER_GAIN: f64 = 0.2 / 3.;
const DEFAULT_FREQUENCY_HZ: f64 = 10.0;
const DEFAULT_VIEW_ANGLES: [f64; 2] = [35.0, 24.0];
const ANIMATION_INTERVAL: f64 = 0.08;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModalVisualTab {
    Candidates,
    Stability,
    Reconstruction,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FitCheck {
    Magnitude,
    Phase,
    AutoMac,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModalLeftTab {
    Control,
    Points,
    Lines,
    Identify,
}

#[derive(Clone)]
pub struct ModalRow {
    pub enabled: bool,
    pub measurement: Measurement,
}

pub struct ModalViewState {
    pub rows: Vec<ModalRow>,
    pub driving_index: usize,
    reference_axis: Option<usize>,
    pub settings: ModalSettings,
    pub candidate_settings: CandidateSettings,
    pub target_freq_hz: f64,
    frequency_draft_hz: f64,
    frequency_applied: bool,
    manual_candidates: Vec<f64>,
    automatic_candidates: Option<Vec<f64>>,
    line_table: LineTable,
    point_table: point_table::PointTable,
    sources: sources::ModalSources,
    session_picker: Option<sources::SessionPicker>,
    session_directory: Option<PathBuf>,
    pending_session_import: Option<(PathBuf, bool)>,
    mapping_report: Option<String>,
    file_options: FileOptionsMap,
    identification: IdentificationControls,
    identify_panel: identify_controls::Panel,
    selected_mode: Option<usize>,
    result_rows: result_selection::Selection,
    pub selected_pole_indices: BTreeSet<usize>,
    pub left_tab: ModalLeftTab,
    pub freq_tab_results: bool,
    pub right_top_tab: ModalVisualTab,
    visual_split: Option<f32>,
    pub recon_channel: usize,
    fit_check: FitCheck,
    recon_quantity: ResponseQuantity,
    pub preview_shape: Option<Shape>,
    refresh_restored_frequency_preview: bool,
    pub camera: Camera,
    skeleton: Option<Shape>,
    skeleton_camera: Option<Camera>,
    view_angles: Option<[f64; 2]>,
    showing_skeleton: bool,
    has_mode_camera: bool,
    geometry_points: Vec<GeometryPoint>,
    point_order: Vec<[String; 2]>,
    single_frequency: Option<SingleFrequencyPreview>,
    preview_result: Option<PreviewResult>,
    last_document: Option<Weak<ModalDocument>>,
    fit_stale: bool,
    candidates_stale: bool,
    local_stale: bool,
    last_candidates: Option<Weak<vna_core::modal::candidates::SearchResult>>,
    aggregate_frf: Option<AggregateFrfPlot>,
    candidate_plot: PlotPanelState,
    candidate_plot_data: Option<CandidatePlotData>,
    show_smoothed_frf: bool,
    fitted_cmif: Vec<[f64; 2]>,
    historical_cmif: Vec<[f64; 2]>,
    pub playing: bool,
    next_animation_tick: Option<f64>,
    pub phase: f64,
    pub speed: f64,
    pub amplitude: f64,
    gif_frames: usize,
    pub show_undeformed: bool,
    pub show_labels: bool,
    pub last_result_ptr: usize,
    pub last_local_ptr: usize,
}

impl Default for ModalViewState {
    fn default() -> Self {
        let mut candidate_plot = PlotPanelState::new(
            "modal_candidate_indicator", "模态 FRF 候选图", vna_core::traces::TraceKind::Frf,
        );
        candidate_plot.log_x = true;
        Self {
            rows: Vec::new(),
            driving_index: 0,
            reference_axis: None,
            settings: ModalSettings::default(),
            candidate_settings: CandidateSettings::default(),
            target_freq_hz: DEFAULT_FREQUENCY_HZ,
            frequency_draft_hz: DEFAULT_FREQUENCY_HZ,
            frequency_applied: false,
            manual_candidates: Vec::new(),
            automatic_candidates: None,
            line_table: LineTable::default(),
            point_table: point_table::PointTable::default(),
            sources: sources::ModalSources::default(),
            session_picker: None,
            session_directory: None,
            pending_session_import: None,
            mapping_report: None,
            file_options: FileOptionsMap::default(),
            identification: IdentificationControls::default(),
            identify_panel: identify_controls::Panel::default(),
            selected_mode: None,
            result_rows: result_selection::Selection::default(),
            selected_pole_indices: BTreeSet::new(),
            left_tab: ModalLeftTab::Control,
            freq_tab_results: false,
            right_top_tab: ModalVisualTab::Candidates,
            visual_split: None,
            recon_channel: 0,
            fit_check: FitCheck::Magnitude,
            recon_quantity: ResponseQuantity::Displacement,
            preview_shape: None,
            refresh_restored_frequency_preview: false,
            camera: Camera {
                center: [0.0; 3],
                distance: 4.0,
                azimuth: DEFAULT_VIEW_ANGLES[0],
                elevation: DEFAULT_VIEW_ANGLES[1],
                fov: 55.0,
                pan: [0.0; 2],
                zoom: 1.0,
                legacy_projection: true,
            },
            skeleton: None,
            skeleton_camera: None,
            view_angles: None,
            showing_skeleton: true,
            has_mode_camera: false,
            geometry_points: Vec::new(),
            point_order: Vec::new(),
            single_frequency: None,
            preview_result: None,
            last_document: None,
            fit_stale: false,
            candidates_stale: false,
            local_stale: false,
            last_candidates: None,
            aggregate_frf: None,
            candidate_plot,
            candidate_plot_data: None,
            show_smoothed_frf: false,
            fitted_cmif: Vec::new(),
            historical_cmif: Vec::new(),
            playing: false,
            next_animation_tick: None,
            phase: 0.0,
            speed: 1.0,
            amplitude: PreviewPlayback::default().gain,
            gif_frames: PreviewPlayback::default().gif_frames,
            show_undeformed: false,
            show_labels: true,
            last_result_ptr: 0,
            last_local_ptr: 0,
        }
    }
}

impl ModalViewState {
    pub(crate) fn result_is_stale(&self) -> bool {
        self.fit_stale
    }

    #[cfg(test)]
    pub fn load_demo_plate(&mut self) {
        let mut points = Vec::new();
        let mut lines = Vec::new();
        let nx = 5;
        let ny = 3;
        for iy in 0..ny {
            for ix in 0..nx {
                let x = ix as f64 * 0.5;
                let y = iy as f64 * 0.45;
                let norm_x = ix as f64 / (nx - 1) as f64;
                let norm_y = (iy as f64 / (ny - 1) as f64) - 0.5;
                let bend = norm_x * norm_x;
                let twist = norm_x * norm_y * 0.85;
                let dz = Complex64::new(bend, twist);
                let dy = Complex64::new(0.0, -0.12 * bend);
                points.push(shape::Point {
                    label: format!("P{}{}", iy + 1, ix + 1),
                    coordinates: [x, y, 0.0],
                    displacement: [Complex64::new(0.0, 0.0), dy, dz],
                });
                let idx = iy * nx + ix;
                if ix + 1 < nx {
                    lines.push([idx, idx + 1]);
                }
                if iy + 1 < ny {
                    lines.push([idx, idx + nx]);
                }
            }
        }
        let demo = Shape {
            points,
            lines,
            frequency_hz: 42.6,
            preview_only: true,
        };
        self.single_frequency = None;
        self.preview_result = None;
        self.camera = camera::fit(&demo, DEFAULT_VIEW_ANGLES);
        self.has_mode_camera = true;
        self.preview_shape = Some(demo);
        self.showing_skeleton = false;
        self.playing = true;
    }

    fn measurements(&self) -> (Vec<Measurement>, Vec<bool>) {
        self.rows.iter().map(|row| (row.measurement.clone(), row.enabled)).unzip()
    }

    fn reference_group(&self) -> ReferenceGroup<'_> {
        ReferenceGroup::configured(self.rows.iter().map(|row| (&row.measurement, row.enabled)),
            self.selected_driver_index().unwrap_or(self.driving_index), self.reference_axis, Some(&self.file_options))
    }

    fn set_reference_axis(&mut self, axis: usize) {
        self.reference_axis = Some(axis);
        let previous_point = self.rows.get(self.driving_index).map(|row| &row.measurement.point);
        if let Some(index) = self.rows.iter().position(|row| {
            row.enabled && row.measurement.axis == axis
                && self.force_axis_for(&row.measurement).map_or(true, |force| force == axis)
                && previous_point.is_some_and(|point| point.eq_ignore_ascii_case(&row.measurement.point))
        }) {
            self.driving_index = index;
        }
        self.aggregate_frf = None;
        self.candidate_plot_data = None;
        if self.single_frequency.is_some() {
            self.drop_preview();
        }
        self.mark_fit_changed();
    }

    fn active_modal_request(&self) -> Option<ModalRequest> {
        self.reference_group().identification_request(&self.settings)
    }

    fn checked_modal_request(&self, snapshot: &Snapshot) -> Result<ModalRequest> {
        self.check_file_references(snapshot, true)?;
        self.active_modal_request().ok_or_else(|| {
            Error::Invalid("请选择已启用且与力参考同向的驱动点响应".into())
        })
    }

    fn confirmed_modal_request(&self, snapshot: &Snapshot) -> Result<ModalRequest> {
        if !self.identification.force_confirmed {
            return Err(Error::Invalid("请确认力已标定且测试施力位置、方向和工况一致".into()));
        }
        if !self.identification.driver_confirmed || self.identification.driver.is_none() {
            return Err(Error::Invalid("请选择并确认同点同向驱动点响应".into()));
        }
        if self.selected_driver_index().is_none() {
            let axis = ["X", "Y", "Z"][self.identification_axis()];
            return Err(Error::Invalid(format!("{axis} 力参考组缺少同点同向驱动点 FRF；请检查文件敲击方向、驱动点及响应通道")));
        }
        self.checked_modal_request(snapshot)
    }

    fn reset_preview(&mut self) {
        self.preview_shape = None;
        self.skeleton = None;
        self.skeleton_camera = None;
        self.has_mode_camera = false;
        self.single_frequency = None;
        self.preview_result = None;
        self.showing_skeleton = true;
        self.playing = false;
        self.phase = 0.0;
        self.next_animation_tick = None;
    }

    fn mark_input_changed(&mut self) {
        self.update_configured_force_axes();
        self.aggregate_frf = None;
        self.candidate_plot_data = None;
        self.candidates_stale = true;
        self.mark_fit_changed();
        self.drop_preview();
    }

    fn mark_fit_changed(&mut self) {
        self.identify_panel.clear_validation();
        self.fit_stale = true;
        self.local_stale = true;
        self.candidates_stale = true;
        self.selected_pole_indices.clear();
        if self.preview_result.is_some() { self.drop_preview(); }
    }

    fn reset_algorithm_settings(&mut self) {
        let defaults = ModalSettings {
            minimum_hz: self.settings.minimum_hz,
            maximum_hz: self.settings.maximum_hz,
            ..Default::default()
        };
        if self.settings != defaults {
            self.settings = defaults;
            self.mark_fit_changed();
        }
        let defaults = CandidateSettings {
            minimum_hz: self.candidate_settings.minimum_hz,
            maximum_hz: self.candidate_settings.maximum_hz,
            ..Default::default()
        };
        if self.candidate_settings != defaults {
            self.candidate_settings = defaults;
            self.candidates_stale = true;
        }
    }

    fn drop_preview(&mut self) {
        self.single_frequency = None;
        self.preview_result = None;
        self.preview_shape = None;
        self.showing_skeleton = true;
        self.playing = false;
        self.phase = 0.0;
        self.next_animation_tick = None;
    }

    fn set_target_frequency(&mut self, frequency: f64) {
        self.frequency_draft_hz = frequency;
        self.frequency_applied = true;
        if self.target_freq_hz == frequency { return; }
        self.target_freq_hz = frequency;
        self.local_stale = true;
        if self.single_frequency.is_some() || matches!(self.preview_result, Some(PreviewResult::Local)) {
            self.drop_preview();
        }
    }

    fn apply_frequency(&mut self) -> Result<()> {
        let frequency = self.frequency_draft_hz;
        if !frequency.is_finite() || frequency <= 0.0 {
            return Err(Error::Invalid("模态频率必须为正数".into()));
        }
        self.manual_candidates = merge_frequency_candidates(
            self.manual_candidates.iter().copied().chain([frequency]), 24,
        );
        let showing_skeleton = self.showing_skeleton;
        self.set_target_frequency(frequency);
        self.freq_tab_results = false;
        self.drop_preview();
        self.showing_skeleton = showing_skeleton;
        self.show_smoothed_frf = true;
        Ok(())
    }

    fn current_candidate(&self) -> Option<f64> {
        let rows = peak_rules::candidate_rows(&self.manual_candidates, self.automatic_candidates());
        let index = peak_rules::selected_row(&rows, self.frequency_applied.then_some(self.target_freq_hz))?;
        Some(rows[index].frequency)
    }

    fn select_candidate(&mut self, frequency: f64, snapshot: &Snapshot) -> Result<()> {
        let showing_skeleton = self.showing_skeleton;
        self.drop_preview();
        self.set_target_frequency(frequency);
        let result = self.extract_frequency_shape(snapshot);
        self.showing_skeleton = showing_skeleton;
        result
    }

    fn delete_candidate(&mut self, frequency: f64) {
        self.manual_candidates.retain(|value| !frequencies_match(*value, frequency));
        if let Some(automatic) = &mut self.automatic_candidates {
            automatic.retain(|value| !frequencies_match(*value, frequency));
        }
        if self.frequency_applied && frequencies_match(self.target_freq_hz, frequency) {
            let showing_skeleton = self.showing_skeleton;
            self.frequency_applied = false;
            self.drop_preview();
            self.showing_skeleton = showing_skeleton;
        }
        self.show_smoothed_frf = true;
    }

    fn automatic_candidates(&self) -> &[f64] {
        self.automatic_candidates.as_deref().unwrap_or_default()
    }

    fn restore_candidate_list(&mut self, list: Option<&CandidateList>, snapshot: &Snapshot) {
        if let Some(list) = list {
            self.manual_candidates.clone_from(&list.manual);
            self.automatic_candidates.clone_from(&list.automatic);
            self.frequency_applied = list.active_hz.is_some();
            self.target_freq_hz = list.active_hz.unwrap_or(self.target_freq_hz);
            self.frequency_draft_hz = list.editor_hz.unwrap_or(self.target_freq_hz);
        }
        self.show_smoothed_frf = true;
        if let Some(result) = &snapshot.modal_candidates {
            self.automatic_candidates.get_or_insert_with(|| result.candidates.iter()
                .map(|candidate| candidate.frequency_hz).collect());
            self.candidates_stale = result.stale;
            self.last_candidates = Some(Arc::downgrade(result));
        }
    }

    fn candidate_request(&self) -> CandidateRequest {
        self.reference_group().candidate_request(&self.settings, &self.candidate_settings)
    }

    fn visible_candidates<'a>(&self, snapshot: &'a Snapshot) -> Option<&'a vna_core::modal::candidates::SearchResult> {
        if self.sources.hide_candidates { None } else { snapshot.modal_candidates.as_deref() }
    }

    fn geometry(&self) -> impl Iterator<Item = (&str, [f64; 3], bool)> {
        self.geometry_points.iter().map(|row| (row.point.as_str(), row.coordinates, row.enabled))
    }

    fn playback(&self) -> PreviewPlayback {
        PreviewPlayback {
            gain: self.amplitude, gif_frames: self.gif_frames, phase_turns: (self.phase / TAU).rem_euclid(1.),
            animate: self.playing, original: self.show_undeformed,
        }
    }

    pub fn for_project(&self) -> Option<ModalDraft> {
        if self.rows.is_empty() && self.geometry_points.is_empty() && self.file_paths().is_empty() { return None; }
        let (measurements, included) = self.measurements();
        Some(ModalDraft {
            measurements, included, driving: self.selected_driver_index().unwrap_or(self.driving_index), reference_axis: self.reference_axis,
            embedded_sources: self.sources.embedded.clone(),
            embedded_autospectra: self.sources.autospectra.clone(),
            file_options: self.file_options.clone(),
            identification_controls: Some(self.identification.clone()),
            candidate_list: Some(CandidateList {
                manual: self.manual_candidates.clone(),
                automatic: self.automatic_candidates.clone(),
                active_hz: self.frequency_applied.then_some(self.target_freq_hz),
                editor_hz: Some(self.frequency_draft_hz),
            }),
            settings: self.settings.clone(),
            candidate_settings: self.candidate_settings.clone(),
            candidates_stale: self.candidates_stale,
            fit_stale: self.fit_stale,
            local_stale: self.local_stale,
            lines: self.active_lines().iter().map(|[a, b]| format!("{a}\t{b}")).collect::<Vec<_>>().join("\n"),
            line_rows: self.line_table.rows.clone(),
            camera: None,
            preview_views: PreviewViews {
                skeleton: self.skeleton_camera.clone(),
                mode_shape: self.has_mode_camera.then(|| self.camera.clone()),
                view_angles: self.view_angles,
                mode_selected: !self.showing_skeleton,
                playback: Some(self.playback()),
                single_frequency: self.single_frequency.clone(),
                result_selection: self.preview_result.filter(|source| match source {
                    PreviewResult::Fitted(_) => !self.fit_stale,
                    PreviewResult::Local => !self.local_stale,
                }),
                current_result_row: self.selected_mode,
                playback_speed: Some(self.speed),
                show_labels: Some(self.show_labels),
                historical_cmif: self.historical_cmif.clone(),
            },
            local_frequency_hz: Some(self.target_freq_hz),
            geometry_points: self.geometry_points.clone(),
            point_order: self.point_order.clone(),
        })
    }

    pub fn restore_project(&mut self, draft: Option<&ModalDraft>, snapshot: &Snapshot) {
        *self = Self::default();
        let Some(draft) = draft else { return };
        self.sources.embedded.clone_from(&draft.embedded_sources);
        self.sources.autospectra.clone_from(&draft.embedded_autospectra);
        self.file_options.clone_from(&draft.file_options);
        self.restore(
            &draft.measurements, &draft.included, draft.driving, draft.reference_axis,
            &draft.settings, &draft.candidate_settings, draft.local_frequency_hz,
            draft.lines.lines().filter_map(|line| {
                let (a, b) = if let Some(pair) = line.split_once('\t').or_else(|| line.split_once(','))
                    .or_else(|| line.split_once('，')).or_else(|| line.split_once(';')) {
                    pair
                } else {
                    let mut parts = line.split_whitespace();
                    let a = parts.next()?;
                    let b = parts.next()?;
                    if parts.next().is_some() { return None; }
                    (a, b)
                };
                Some([a.trim().into(), b.trim().into()])
            }).collect(),
            &draft.line_rows, &draft.geometry_points, &draft.preview_views, draft.camera.as_ref(), snapshot,
        );
        self.restore_identification_controls(draft.identification_controls.as_ref());
        self.restore_candidate_list(draft.candidate_list.as_ref(), snapshot);
        self.restore_point_order(&draft.point_order);
    }

    fn restore(
        &mut self, measurements: &[Measurement], included: &[bool], driving: usize, reference_axis: Option<usize>,
        settings: &ModalSettings, candidates: &CandidateSettings, local_frequency: Option<f64>,
        lines: Vec<[String; 2]>, line_rows: &[LineRow], geometry: &[GeometryPoint], views: &PreviewViews,
        legacy_camera: Option<&Camera>, snapshot: &Snapshot,
    ) {
        self.reset_preview();
        self.rows = measurements.iter().cloned().zip(included.iter().copied())
            .map(|(measurement, enabled)| ModalRow { measurement, enabled }).collect();
        self.driving_index = driving;
        self.reference_axis = reference_axis;
        self.settings = settings.clone();
        self.candidate_settings = candidates.clone();
        self.target_freq_hz = local_frequency.unwrap_or(DEFAULT_FREQUENCY_HZ);
        self.frequency_draft_hz = self.target_freq_hz;
        self.frequency_applied = local_frequency.is_some();
        self.manual_candidates.clear();
        self.automatic_candidates = None;
        self.line_table.replace(if line_rows.is_empty() {
            lines.into_iter().map(|line| LineRow::new(line, "native")).collect()
        } else {
            line_rows.to_vec()
        });
        self.geometry_points = geometry.to_vec();
        self.point_table = point_table::PointTable::default();
        let restored_row = views.current_result_row.or(match views.result_selection {
            Some(PreviewResult::Fitted(index)) => Some(index),
            _ => None,
        });
        self.selected_mode = snapshot.modal_result.as_ref().filter(|result| !result.modes.is_empty())
            .map(|result| restored_row.filter(|&index| index < result.modes.len()).unwrap_or(0));
        self.selected_pole_indices = snapshot.modal_result.as_deref().map_or_else(BTreeSet::new, default_pole_selection);
        self.view_angles = views.view_angles;
        if let Some([azimuth, elevation]) = self.view_angles {
            self.camera.azimuth = azimuth;
            self.camera.elevation = elevation;
        }
        self.rebuild_skeleton(false);
        if let Some(playback) = views.playback {
            self.amplitude = playback.gain;
            self.gif_frames = playback.gif_frames;
            self.phase = playback.phase_turns * TAU;
            self.playing = playback.animate;
            self.show_undeformed = playback.original;
        }
        self.speed = views.playback_speed.unwrap_or(1.);
        self.show_labels = views.show_labels.unwrap_or(true);
        self.skeleton_camera = views.skeleton.clone()
            .or_else(|| legacy_camera.cloned().filter(|_| !views.mode_selected))
            .or_else(|| self.skeleton_camera.take());
        self.preview_shape = if let Some(preview) = &views.single_frequency {
            self.refresh_restored_frequency_preview = preview.historical_fit.is_none();
            self.single_frequency = Some(preview.clone());
            Some(preview.shape.clone())
        } else {
            let default = if snapshot.modal_local.is_some() { PreviewResult::Local }
                else { PreviewResult::Fitted(self.selected_mode.unwrap_or(0)) };
            let selection = views.result_selection.unwrap_or(default);
            let shape = self.result_shape(snapshot, selection);
            if shape.is_some() {
                self.preview_result = Some(selection);
            }
            shape
        };
        if let Some(shape) = &self.preview_shape {
            self.camera = views.mode_shape.clone().or_else(|| legacy_camera.cloned().filter(|_| views.mode_selected))
                .unwrap_or_else(|| camera::fit(shape, [self.camera.azimuth, self.camera.elevation]));
            self.has_mode_camera = true;
        }
        self.reset_result_rows(snapshot);
        if self.amplitude_only_preview() {
            self.playing = false;
            self.phase = 0.;
        }
        self.showing_skeleton = self.preview_shape.is_none() || (!views.mode_selected && self.skeleton.is_some());
        self.last_local_ptr = snapshot.modal_local.as_ref().map_or(0, |result| Arc::as_ptr(result) as usize);
        self.last_result_ptr = snapshot.modal_result.as_ref().map_or(0, |result| Arc::as_ptr(result) as usize);
        self.historical_cmif.clone_from(&views.historical_cmif);
        self.refresh_cmif(snapshot);
        self.last_candidates = snapshot.modal_candidates.as_ref().map(Arc::downgrade);
    }

    fn display_amplitude(&self) -> f64 {
        let base = if let Some(preview) = &self.single_frequency {
            preview.amplitude_per_gain()
        } else if let Some(shape) = self.preview_shape.as_ref().filter(|_| self.preview_result.is_some()) {
            preview_fit::amplitude_per_gain(shape)
        } else {
            AMPLITUDE_PER_GAIN
        };
        self.amplitude * base
    }

    fn result_shape(&self, snapshot: &Snapshot, source: PreviewResult) -> Option<Shape> {
        let lines = |input: &vna_core::modal::Input| {
            active_lines(&self.line_table.rows, input.measurements.iter().map(|row| row.point.as_str()))
        };
        let mut shape = match source {
            PreviewResult::Local => {
                let input = snapshot.modal_local_input.as_deref()?;
                let mut shape = Shape::from_local(input, snapshot.modal_local.as_deref()?, &lines(input)).ok()?;
                preview_fit::normalize_local(&mut shape)?;
                Some(shape)
            }
            PreviewResult::Fitted(index) => {
                let input = snapshot.modal_input.as_deref()?;
                let mode = snapshot.modal_result.as_ref()?.modes.get(index)?;
                Shape::from_mode(input, mode, &lines(input)).ok()
            }
        }?;
        let mappings: Vec<_> = self.point_mappings().map(|(mapping, _)| mapping).collect();
        let coordinates = point_map::resolved_coordinates(&mappings);
        for point in &mut shape.points {
            if let Some(position) = coordinates.get(&point.label.trim().to_uppercase()) {
                point.coordinates = *position;
            }
        }
        Some(shape)
    }

    fn refresh_preview_lines(&mut self, snapshot: &Snapshot) {
        let lines = self.active_lines();
        if let Some(preview) = &mut self.single_frequency {
            let points = &preview.shape.points;
            let index = |name: &str| {
                let key = name.to_uppercase();
                points.iter().position(|point| point.label.to_uppercase() == key)
            };
            let mut edges = BTreeSet::new();
            preview.shape.lines = lines.iter().filter_map(|[left, right]| {
                let (left, right) = (index(left)?, index(right)?);
                (left != right && edges.insert((left.min(right), left.max(right)))).then_some([left, right])
            }).collect();
            self.preview_shape = Some(preview.shape.clone());
        } else if let Some(selection) = self.preview_result {
            self.preview_shape = self.result_shape(snapshot, selection);
        }
    }

    fn camera_mut(&mut self) -> &mut Camera {
        if self.showing_skeleton {
            self.skeleton_camera.get_or_insert_with(|| self.camera.clone())
        } else {
            &mut self.camera
        }
    }

    fn view_camera(&self) -> &Camera {
        if self.showing_skeleton {
            self.skeleton_camera.as_ref().unwrap_or(&self.camera)
        } else {
            &self.camera
        }
    }

    pub(crate) fn camera_report(&self) -> serde_json::Value {
        let current = self.view_camera();
        serde_json::json!({
            "angle_controls": self.view_angles.unwrap_or([current.azimuth, current.elevation]),
            "layout_plot": self.skeleton_camera,
            "mode_plot": self.has_mode_camera.then_some(&self.camera),
        })
    }

    fn sync_view_angles(&mut self, azimuth: f64, elevation: f64) {
        self.view_angles = Some([azimuth.clamp(-180., 180.), elevation.clamp(-89., 89.)]);
        self.camera.azimuth = azimuth;
        self.camera.elevation = elevation;
        if let Some(camera) = &mut self.skeleton_camera {
            camera.azimuth = azimuth;
            camera.elevation = elevation;
        }
    }

    fn reset_view(&mut self) {
        if let Some(shape) = &self.skeleton {
            let fitted = camera::fit(shape, DEFAULT_VIEW_ANGLES);
            let camera = self.skeleton_camera.get_or_insert_with(|| fitted.clone());
            camera.distance = fitted.distance;
            camera.zoom = 1.;
        }
        if let Some(shape) = &self.preview_shape {
            self.camera.distance = camera::fit(shape, DEFAULT_VIEW_ANGLES).distance;
            self.camera.zoom = 1.;
        }
        self.sync_view_angles(DEFAULT_VIEW_ANGLES[0], DEFAULT_VIEW_ANGLES[1]);
    }

    fn extract_frequency_shape(&mut self, snapshot: &Snapshot) -> Result<()> {
        if !self.frequency_applied {
            self.apply_frequency()?;
        }
        let geometry = self.geometry().map(|(point, coordinates, _)| (point, coordinates))
            .chain(self.rows.iter().map(|row| (row.measurement.point.as_str(), row.measurement.coordinates)));
        let rows = self.preview_rows(snapshot);
        let coordinates = point_map::resolved_coordinates(rows.iter().map(|row| &row.mapping));
        let samples = rows.iter().flat_map(|row| row.axes.iter().enumerate().filter_map(move |(axis, source)| {
            Some(match source.as_ref()? {
                sources::PreviewAxis::Transfer(source) => shape::PreviewSpectrum {
                    // Engineering/reference calibration belongs to formal identification.
                    point: &row.mapping.point, coordinates: row.mapping.coordinates, axis,
                    factor: row.mapping.factors[axis], force_factor: 1.,
                    ..source.as_ref().into()
                },
                sources::PreviewAxis::Spectrum(source) => shape::PreviewSpectrum {
                    point: &row.mapping.point, coordinates: row.mapping.coordinates, axis,
                    factor: row.mapping.factors[axis], force_factor: 1.,
                    frequency: &source.frequency_hz, values: &source.values, coherence: &[],
                    autospectrum: true,
                },
            })
        }));
        let point_rows = rows.iter().map(|row| shape::PreviewPointRow {
            point: &row.mapping.point,
            coordinates: coordinates.get(&row.mapping.point.trim().to_uppercase()).copied(),
            expected: row.expected,
        }).collect::<Vec<_>>();
        let (shape, base_scale, quality) = Shape::from_frequency_rows(
            samples, self.target_freq_hz, geometry, &self.active_lines(), &point_rows,
        )?;
        let angles = {
            let camera = self.view_camera();
            (camera.azimuth, camera.elevation)
        };
        self.single_frequency = Some(SingleFrequencyPreview {
            shape: shape.clone(),
            requested_frequency_hz: self.target_freq_hz,
            base_scale,
            historical_fit: None,
            quality,
        });
        self.refresh_restored_frequency_preview = false;
        self.preview_result = None;
        if !self.has_mode_camera {
            self.camera = camera::fit(&shape, [angles.0, angles.1]);
            self.sync_view_angles(angles.0, angles.1);
            self.has_mode_camera = true;
        }
        self.preview_shape = Some(shape);
        self.freq_tab_results = false;
        self.playing = false;
        self.phase = 0.0;
        self.next_animation_tick = None;
        Ok(())
    }

    fn amplitude_only_preview(&self) -> bool {
        self.single_frequency.as_ref().is_some_and(|preview| preview.quality.amplitude_only)
    }

    fn prepare_animation_shape(&mut self, snapshot: &Snapshot) -> Result<()> {
        if self.freq_tab_results && snapshot.modal_result.as_ref().is_some_and(|result| !result.modes.is_empty()) {
            if self.fit_stale {
                return Err(Error::Invalid("模态结果待更新，请重新识别后导出或预览".into()));
            }
            if !matches!(self.preview_result, Some(PreviewResult::Fitted(_))) {
                if let Some(index) = self.selected_mode {
                    self.select_mode_shape(snapshot, index);
                }
            }
            if !matches!(self.preview_result, Some(PreviewResult::Fitted(_))) {
                return Err(Error::Invalid("没有可导出的模态振型".into()));
            }
        } else {
            let refresh_from_measurements = self.refresh_restored_frequency_preview && self.single_frequency.is_some()
                && self.rows.iter().any(|row| row.enabled && !row.measurement.values.is_empty());
            if self.preview_shape.is_none() || self.amplitude_only_preview() || refresh_from_measurements {
                self.extract_frequency_shape(snapshot)?;
            }
        }
        if self.amplitude_only_preview() {
            return Err(Error::Invalid("当前频点只有自谱幅值，动画和 GIF 需要复数 FRF".into()));
        }
        if !self.can_export_gif() {
            return Err(Error::Invalid("结果待更新，请重新计算后预览".into()));
        }
        Ok(())
    }

    fn start_animation(&mut self, snapshot: &Snapshot) -> Result<()> {
        self.prepare_animation_shape(snapshot)?;
        self.showing_skeleton = false;
        self.phase = 0.0;
        self.next_animation_tick = None;
        self.playing = true;
        Ok(())
    }

    fn tick_animation(&mut self, now: f64) -> Option<f64> {
        if !self.playing || self.preview_shape.is_none() {
            return None;
        }
        let interval = ANIMATION_INTERVAL / self.speed;
        let next = self.next_animation_tick.get_or_insert(now + interval);
        if now >= *next {
            let frame_count = self.gif_frames as i64;
            let frame = (self.phase / TAU * frame_count as f64).round() as i64;
            self.phase = TAU * playback::advance_frame(frame, frame_count) as f64 / frame_count as f64;
            *next = now + interval;
        }
        Some(*next - now)
    }

    fn scene_for_tab(&self, skeleton: bool) -> Option<vna_ui::ModalShapeScene> {
        let (shape, camera) = if skeleton {
            (self.skeleton.as_ref()?, self.skeleton_camera.as_ref()?)
        } else {
            (self.preview_shape.as_ref()?, &self.camera)
        };
        Some(vna_ui::ModalShapeScene {
            shape: shape.clone(), camera: camera::for_scene(camera, shape),
            amplitude: if skeleton { 0. } else { self.display_amplitude() },
            original: self.show_undeformed && !skeleton,
            labels: skeleton && self.show_labels,
        })
    }

    fn can_export_gif(&self) -> bool {
        self.preview_shape.is_some() && !self.amplitude_only_preview()
            && match self.preview_result {
                Some(PreviewResult::Fitted(_)) => !self.fit_stale,
                Some(PreviewResult::Local) => !self.local_stale,
                None => !self.single_frequency.as_ref().is_some_and(|preview| preview.historical_fit.is_some()),
            }
    }

    fn active_lines(&self) -> Vec<[String; 2]> {
        active_lines(&self.line_table.rows, self.rows.iter().map(|row| row.measurement.point.as_str())
            .chain(self.geometry_points.iter().map(|row| row.point.as_str())))
    }

    fn build_skeleton(&self, lines: &[[String; 2]]) -> Result<Shape> {
        let mappings: Vec<_> = self.point_mappings().map(|(row, _)| row).collect();
        let coordinates = point_map::resolved_coordinates(&mappings);
        let rows = mappings.iter().map(|row| (row.point.as_str(),
            coordinates.get(&row.point.trim().to_uppercase()).copied().unwrap_or(row.coordinates), row.enabled));
        Shape::from_skeleton_with_geometry(&[], &[], rows, lines)
    }

    pub fn rebuild_skeleton(&mut self, auto_fill_lines: bool) {
        if auto_fill_lines {
            let manual = self.line_table.manual_lines();
            if let Ok(inferred) = self.build_skeleton(&[]).and_then(|shape| shape::infer_lines_with_existing(&shape, &manual)) {
                self.line_table.regenerate(inferred);
            }
        }
        if let Ok(skeleton) = self.build_skeleton(&self.active_lines()) {
            self.skeleton_camera.get_or_insert_with(|| {
                camera::fit(&skeleton, [self.camera.azimuth, self.camera.elevation])
            });
            self.skeleton = Some(skeleton);
        } else {
            self.skeleton = None;
        }
    }

    pub fn sync_from_snapshot(&mut self, snapshot: &Snapshot) {
        if let Some(document) = &snapshot.modal_document {
            let identity = Arc::downgrade(document);
            if !self.last_document.as_ref().is_some_and(|previous| previous.ptr_eq(&identity)) {
                let session_directory = self.session_directory.take();
                *self = Self::default();
                self.session_directory = session_directory;
                self.sources.embedded.clone_from(&document.embedded_sources);
                self.sources.autospectra.clone_from(&document.embedded_autospectra);
                self.file_options.clone_from(&document.file_options);
                self.restore(
                    &document.measurements, &document.included, document.driving, document.reference_axis, &document.settings,
                    &document.candidate_settings, document.local_frequency_hz, document.lines.clone(),
                    &document.line_rows, &document.geometry_points, &document.preview_views, document.camera.as_ref(), snapshot,
                );
                self.restore_identification_controls(document.identification_controls.as_ref());
                self.restore_candidate_list(document.candidate_list.as_ref(), snapshot);
                self.restore_point_order(&document.point_order);
                self.last_document = Some(identity);
            }
        }
        let ptr = snapshot.modal_result.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize);
        if ptr != self.last_result_ptr {
            self.last_result_ptr = ptr;
            self.refresh_cmif(snapshot);
            self.selected_mode = snapshot.modal_result.as_ref().filter(|result| !result.modes.is_empty()).map(|_| 0);
            self.reset_result_rows(snapshot);
            self.selected_pole_indices.clear();
            if let Some(result) = &snapshot.modal_result {
                self.selected_pole_indices = default_pole_selection(result);
                if !self.fit_stale {
                    self.freq_tab_results = true;
                    if result.modes.is_empty() {
                        self.right_top_tab = ModalVisualTab::Stability;
                    }
                }
                self.select_mode_shape(snapshot, 0);
            } else if matches!(self.preview_result, Some(PreviewResult::Fitted(_))) {
                self.preview_result = None;
                self.preview_shape = None;
                self.showing_skeleton = true;
            }
        }
        let lptr = snapshot.modal_local.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize);
        if lptr != self.last_local_ptr {
            self.last_local_ptr = lptr;
            self.local_stale = false;
            if let Some(shape) = self.result_shape(snapshot, PreviewResult::Local) {
                self.set_result_shape(shape, PreviewResult::Local);
                self.showing_skeleton = false;
                self.freq_tab_results = false;
            } else if matches!(self.preview_result, Some(PreviewResult::Local)) {
                self.drop_preview();
            }
        }
        if let Some(result) = &snapshot.modal_candidates {
            let identity = Arc::downgrade(result);
            if !self.last_candidates.as_ref().is_some_and(|old| old.ptr_eq(&identity)) {
                self.candidates_stale = result.stale;
                self.automatic_candidates = Some(result.candidates.iter().map(|candidate| candidate.frequency_hz).collect());
                if !result.stale {
                    self.sources.hide_candidates = false;
                    self.right_top_tab = ModalVisualTab::Candidates;
                    self.show_smoothed_frf = false;
                    if let Some(first) = result.candidates.first() {
                        self.set_target_frequency(first.frequency_hz);
                    }
                }
            }
            self.last_candidates = Some(identity);
        } else {
            self.last_candidates = None;
        }
        self.sync_observed_modal_sources(snapshot);
    }

    fn select_mode_shape(&mut self, snapshot: &Snapshot, index: usize) {
        let selection = PreviewResult::Fitted(index);
        if let Some(shape) = self.result_shape(snapshot, selection) {
            self.set_result_shape(shape, selection);
        } else if matches!(self.preview_result, Some(PreviewResult::Fitted(_))) {
            self.preview_result = None;
            self.preview_shape = None;
            self.showing_skeleton = true;
        }
    }

    fn reset_result_rows(&mut self, snapshot: &Snapshot) {
        let selected = self.selected_mode.filter(|&index| {
            snapshot.modal_result.as_ref().is_some_and(|result| index < result.modes.len())
        });
        self.result_rows.reset(selected);
    }

    fn render_result_rows(&mut self, ui: &mut egui::Ui, snapshot: &Snapshot, p: Palette) {
        let Some(result) = &snapshot.modal_result else { return };
        let preview_row = result_table::render(ui, &result.modes, &mut self.result_rows, p);
        self.selected_mode = self.result_rows.current.map(|(row, _)| row);
        if let Some(index) = preview_row {
            self.select_mode_shape(snapshot, index);
        }
    }

    fn set_result_shape(&mut self, shape: Shape, source: PreviewResult) {
        self.single_frequency = None;
        self.preview_result = Some(source);
        if !self.has_mode_camera {
            self.camera = camera::fit(&shape, [self.camera.azimuth, self.camera.elevation]);
            self.has_mode_camera = true;
        }
        self.preview_shape = Some(shape);
        self.playing = false;
        self.phase = 0.0;
        self.next_animation_tick = None;
    }

    fn load_mapping(&mut self, path: &Path, snapshot: &Snapshot) -> Result<(usize, Vec<String>, Vec<String>)> {
        let mappings = point_map::load_numbered(path)?;
        let conflicts = point_map::coordinate_conflicts(&mappings);
        let points: BTreeSet<_> = mappings.iter().map(|(_, row)| row.point.to_uppercase()).collect();
        let lines = active_lines(&self.line_table.rows, points.iter().map(String::as_str));
        if mappings.iter().any(|(_, row)| row.enabled) {
            let points_for_shape = mappings.iter().map(|(_, row)| (row.point.as_str(), row.coordinates, row.enabled));
            Shape::from_skeleton_with_geometry(&[], &[], points_for_shape, &lines)?;
        }
        let (rows, geometry, diagnostics) = self.resolve_mapping(mappings, snapshot)?;
        let previous_driver = self.rows.get(self.driving_index).map(|row| &row.measurement);
        let driving = rows.iter().position(|row| row.enabled
            && previous_driver.is_some_and(|previous| previous.file_name == row.measurement.file_name
                && previous.force_key == row.measurement.force_key && previous.response_key == row.measurement.response_key
                && previous.axis == row.measurement.axis && previous.point == row.measurement.point))
            .or_else(|| rows.iter().position(|row| row.enabled)).unwrap_or(0);
        self.rows = rows;
        self.geometry_points = geometry;
        self.point_order = self.geometry_points.iter().map(point_map::Row::order_key).collect();
        self.point_table = point_table::PointTable::default();
        self.driving_index = driving;
        let line_rows = self.line_table.rows.iter().filter(|row| {
            row.endpoints.iter().all(|point| points.contains(&point.trim().to_uppercase()))
        }).cloned().collect();
        self.line_table.replace(line_rows);
        self.reset_preview();
        self.mark_input_changed();
        self.rebuild_skeleton(true);
        Ok((self.rows.len(), diagnostics, conflicts))
    }
}

fn default_pole_selection(result: &vna_core::modal::Identification) -> BTreeSet<usize> {
    let mut frequencies = Vec::new();
    let mut selection = BTreeSet::new();
    for (index, pole) in result.poles.iter().enumerate().filter(|(_, pole)| pole.stable) {
        if !frequencies.iter().any(|frequency: &f64|
            (pole.frequency_hz / *frequency - 1.0).abs() < result.settings.frequency_tolerance)
        {
            frequencies.push(pole.frequency_hz);
            selection.insert(index);
        }
    }
    selection
}

fn render_3d_canvas(ui: &mut egui::Ui, state: &mut ModalViewState, p: Palette, height: f32) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click_and_drag());
    #[cfg(test)]
    crate::app::tests::record_plot_bounds(ui, rect);
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 0.0, p.plot_bg);
    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, p.border));
    let has_shape = if state.showing_skeleton { state.skeleton.is_some() } else { state.preview_shape.is_some() };
    if !has_shape {
        return response;
    }

    let amplitude = state.display_amplitude();
    if let Some([azimuth, elevation]) = camera::update(ui, &response, state.camera_mut()) {
        state.sync_view_angles(azimuth, elevation);
    }

    let shape = if state.showing_skeleton { &state.skeleton } else { &state.preview_shape };
    let Some(shape) = shape else { return response };
    let camera = camera::for_scene(state.view_camera(), shape);

    let w = rect.width() as f64;
    let h = rect.height() as f64;
    let to_screen = |pt: [f64; 2]| Pos2::new(rect.left() + pt[0] as f32, rect.top() + pt[1] as f32);

    let base_coords: Vec<[f64; 3]> = shape.points.iter().map(|pt| pt.coordinates).collect();
    let deformed = shape
        .positions(state.phase, amplitude)
        .unwrap_or_else(|_| base_coords.clone());

    let base_proj = if state.show_undeformed && !state.showing_skeleton {
        camera.project(&base_coords, w, h).ok()
    } else {
        None
    };
    if let Some(proj) = &base_proj {
        let ghost_color = if p.dark {
            Color32::from_rgba_unmultiplied(148, 185, 210, 78)
        } else {
            Color32::from_rgba_unmultiplied(90, 120, 138, 86)
        };
        for &[a, b] in &shape.lines {
            if let (Some(pa), Some(pb)) = (proj.get(a).copied().flatten(), proj.get(b).copied().flatten()) {
                let p0 = to_screen(pa);
                let p1 = to_screen(pb);
                // Dashed undeformed reference wireframe
                let dist = p0.distance(p1);
                let segs = ((dist / 7.0).floor() as usize).max(1);
                for s in (0..segs).step_by(2) {
                    let t0 = s as f32 / segs as f32;
                    let t1 = ((s + 1) as f32 / segs as f32).min(1.0);
                    painter.line_segment([p0.lerp(p1, t0), p0.lerp(p1, t1)], Stroke::new(1.15, ghost_color));
                }
            }
        }
    }

    // Compute view-space depth for Painter's algorithm occlusion, depth cueing, and normalized displacement heat colors.
    let az = camera.azimuth.to_radians();
    let el = camera.elevation.to_radians();
    let view_dir = [el.cos() * az.cos(), el.cos() * az.sin(), el.sin()];
    let point_depth = |pt: [f64; 3]| {
        (pt[0] - camera.center[0]) * view_dir[0]
            + (pt[1] - camera.center[1]) * view_dir[1]
            + (pt[2] - camera.center[2]) * view_dir[2]
    };
    let depths: Vec<f64> = deformed.iter().map(|&pt| point_depth(pt)).collect();
    let min_depth = depths.iter().copied().fold(f64::INFINITY, f64::min);
    let max_depth = depths.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let depth_span = (max_depth - min_depth).max(1e-9);
    let depth_factor = |d: f64| -> f32 { ((d - min_depth) / depth_span).clamp(0.0, 1.0) as f32 };

    let disp_mags: Vec<f64> = deformed
        .iter()
        .zip(&base_coords)
        .map(|(d, b)| {
            ((d[0] - b[0]).powi(2) + (d[1] - b[1]).powi(2) + (d[2] - b[2]).powi(2)).sqrt()
        })
        .collect();
    let max_disp = disp_mags.iter().copied().fold(0.0_f64, f64::max);
    let heat_color = |t: f64| -> Color32 {
        let t = t.clamp(0.0, 1.0) as f32;
        if t < 0.35 {
            let u = t / 0.35;
            Color32::from_rgb(
                (28.0 + u * 24.0) as u8,
                (118.0 + u * 66.0) as u8,
                (196.0 - u * 30.0) as u8,
            )
        } else if t < 0.7 {
            let u = (t - 0.35) / 0.35;
            Color32::from_rgb(
                (52.0 + u * 184.0) as u8,
                (184.0 - u * 24.0) as u8,
                (166.0 - u * 126.0) as u8,
            )
        } else {
            let u = (t - 0.7) / 0.3;
            Color32::from_rgb(
                (236.0 - u * 16.0) as u8,
                (160.0 - u * 120.0) as u8,
                (40.0 + u * 20.0) as u8,
            )
        }
    };
    let shade_depth = |col: Color32, near: f32| -> Color32 {
        // Closer elements are full brightness; farther elements fade softly toward background for depth cueing.
        let blend = 0.62 + 0.38 * near;
        let bg = p.plot_bg;
        let lerp_u8 = |a: u8, b: u8| ((a as f32 * (1.0 - blend) + b as f32 * blend).round() as u8);
        Color32::from_rgb(lerp_u8(bg.r(), col.r()), lerp_u8(bg.g(), col.g()), lerp_u8(bg.b(), col.b()))
    };
    let mode_color = Color32::from_rgb(214, 38, 61);
    if let Ok(proj) = camera.project(&deformed, w, h) {
        // Displacement motion trails from undeformed rest node to current deformed position
        if let Some(ref bproj) = base_proj {
            for i in 0..deformed.len() {
                if let (Some(pb), Some(pd)) = (bproj.get(i).copied().flatten(), proj.get(i).copied().flatten()) {
                    let s0 = to_screen(pb);
                    let s1 = to_screen(pd);
                    if s0.distance(s1) > 3.5 {
                        let t = if max_disp > 1e-12 { disp_mags[i] / max_disp } else { 0.5 };
                        let trail_c = heat_color(t);
                        let trail = Color32::from_rgba_unmultiplied(trail_c.r(), trail_c.g(), trail_c.b(), 120);
                        painter.line_segment([s0, s1], Stroke::new(1.3, trail));
                    }
                }
            }
        }
        let mut sorted_lines: Vec<(f64, usize, usize)> = shape
            .lines
            .iter()
            .filter_map(|&[a, b]| {
                let da = deformed.get(a)?;
                let db = deformed.get(b)?;
                Some(((point_depth(*da) + point_depth(*db)) * 0.5, a, b))
            })
            .collect();
        sorted_lines.sort_by(|x, y| x.0.total_cmp(&y.0));
        for (depth, a, b) in sorted_lines {
            if let (Some(pa), Some(pb)) = (proj.get(a).copied().flatten(), proj.get(b).copied().flatten()) {
                let near = depth_factor(depth);
                let stroke = if state.showing_skeleton {
                    Stroke::new(1.3 + 0.9 * near, shade_depth(Color32::from_rgb(120, 138, 160), near))
                } else if max_disp > 1e-12 {
                    let avg_t = (disp_mags[a] + disp_mags[b]) * 0.5 / max_disp;
                    let width = 1.9 + 1.9 * near + 0.6 * avg_t as f32;
                    Stroke::new(width, shade_depth(heat_color(avg_t), near))
                } else {
                    Stroke::new(2.0 + 1.4 * near, shade_depth(mode_color, near))
                };
                painter.line_segment([to_screen(pa), to_screen(pb)], stroke);
            }
        }
        let mut sorted_pts: Vec<(f64, usize)> = (0..shape.points.len())
            .filter_map(|i| Some((point_depth(*deformed.get(i)?), i)))
            .collect();
        sorted_pts.sort_by(|x, y| x.0.total_cmp(&y.0));
        for (depth, i) in sorted_pts {
            let pt = &shape.points[i];
            if let Some(sp) = proj.get(i).copied().flatten() {
                let center = to_screen(sp);
                let near = depth_factor(depth);
                if state.showing_skeleton {
                    let outer_r = 6.5 + 3.0 * near;
                    let inner_r = 4.2 + 2.0 * near;
                    painter.circle_filled(center, outer_r, shade_depth(Color32::from_rgb(10, 51, 153), near));
                    painter.circle_filled(center, inner_r, shade_depth(Color32::from_rgb(5, 122, 250), near));
                    painter.circle_filled(center + Vec2::new(-inner_r * 0.3, -inner_r * 0.3), inner_r * 0.3, Color32::from_rgba_unmultiplied(255, 255, 255, 145));
                } else {
                    let t = if max_disp > 1e-12 { disp_mags[i] / max_disp } else { 0.0 };
                    let fill = shade_depth(if max_disp > 1e-12 { heat_color(t) } else { mode_color }, near);
                    let r = 4.2 + 2.6 * near + 1.0 * t as f32;
                    painter.circle_filled(center, r + 1.5, p.plot_bg);
                    painter.circle_filled(center, r, fill);
                    // 3D sphere highlight for stronger volumetric depth perception
                    painter.circle_filled(
                        center + Vec2::new(-r * 0.32, -r * 0.32),
                        (r * 0.32).max(1.2),
                        Color32::from_rgba_unmultiplied(255, 255, 255, (120.0 + 70.0 * near) as u8),
                    );
                }
                if state.showing_skeleton && state.show_labels {
                    painter.text(
                        center + Vec2::new(7.5, -7.5),
                        egui::Align2::LEFT_BOTTOM,
                        &pt.label,
                        egui::FontId::proportional(11.5),
                        p.text,
                    );
                }
            }
        }
    }

    // Dynamic phase & amplitude legend HUD pill in top-right corner when previewing mode shape
    if !state.showing_skeleton && rect.width() > 180.0 && rect.height() > 110.0 {
        let deg = (state.phase.to_degrees().rem_euclid(360.0)).round() as i32;
        let hud = if state.amplitude_only_preview() { "幅值预览".into() } else { format!("相位 {deg:03}°") };
        let hud_pos = Pos2::new(rect.right() - 10.0, rect.top() + 10.0);
        let galley = painter.layout_no_wrap(hud, egui::FontId::monospace(10.5), p.text);
        let pill = egui::Rect::from_min_size(
            Pos2::new(hud_pos.x - galley.size().x - 12.0, hud_pos.y),
            Vec2::new(galley.size().x + 12.0, galley.size().y + 6.0),
        );
        painter.rect(pill, 4.0, p.legend_bg, Stroke::new(0.8, p.legend_border));
        painter.galley(pill.min + Vec2::new(6.0, 3.0), galley, p.text);
    }

    // Orientation triad
    let origin_center = Pos2::new(rect.left() + 48.0, rect.bottom() - 44.0);
    let triad_cam = Camera {
        center: [0.0; 3],
        distance: 4.0,
        azimuth: camera.azimuth,
        elevation: camera.elevation,
        fov: 40.0,
        pan: [0.0; 2],
        zoom: 1.0,
        legacy_projection: camera.legacy_projection,
    };
    if let Ok(pts) = triad_cam.project(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]], 70.0, 70.0) {
        if let Some(o) = pts[0] {
            for (end_opt, name, color) in [
                (pts[1], "X", Color32::from_rgb(220, 72, 72)),
                (pts[2], "Y", Color32::from_rgb(64, 185, 96)),
                (pts[3], "Z", Color32::from_rgb(66, 148, 240)),
            ] {
                if let Some(e) = end_opt {
                    let v = Vec2::new((e[0] - o[0]) as f32, (e[1] - o[1]) as f32);
                    let target = origin_center + v * 0.9;
                    painter.line_segment([origin_center, target], Stroke::new(2.0, color));
                    painter.text(target + v.normalized() * 6.0, egui::Align2::CENTER_CENTER, name, egui::FontId::proportional(11.0), color);
                }
            }
        }
    }

    response
}

fn render_candidate_indicator(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    p: Palette,
    height: f32,
    status: &mut Option<String>,
) {
    if state.aggregate_frf.is_none() {
        let rows = state.preview_rows(snapshot);
        let curves = rows.iter().flat_map(|row| row.axes.iter().flatten()).map(|source| {
            let (frequency, values) = source.bins();
            frequency.iter().zip(values).filter_map(|(&x, value)| {
                value.map(|value| [x, value.norm()])
            }).collect()
        });
        let points = frf_aggregate::aggregate(curves);
        state.aggregate_frf = Some(AggregateFrfPlot { points, smoothed: None });
    }
    let fresh = snapshot.modal_candidates.as_ref().filter(|result| {
        !state.sources.hide_candidates && !state.candidates_stale && !result.stale
    });
    let peaks = merge_frequency_candidates(state.manual_candidates.iter().chain(state.automatic_candidates()).copied(), 48);
    let plot_data_current = state.candidate_plot_data.as_ref().is_some_and(|previous| {
        let same_search = match (&previous.search, fresh) {
            (None, None) => true,
            (Some(previous), Some(next)) => previous.ptr_eq(&Arc::downgrade(next)),
            _ => false,
        };
        same_search && previous.smoothed == state.show_smoothed_frf
            && previous.peaks == peaks && previous.dark == p.dark
    });
    if !plot_data_current {
        let aggregate = state.aggregate_frf.as_mut().unwrap();
        let mut curves = Vec::new();
        let mut add_curve = |key: &str, label: &str, (x, y): (Vec<f64>, Vec<f64>), color, width| {
            if !x.is_empty() {
                curves.push(DisplaySeries {
                    key: key.into(), label: label.into(), x, y, color, width,
                    palette_slot: None, stroke: StrokeKind::Solid, is_reference: false,
                });
            }
        };
        let (frequency, magnitude): (Vec<_>, Vec<_>) = aggregate.points.iter().map(|&[x, y]| (x, y)).unzip();
        let smoothed = if state.show_smoothed_frf {
            let smoothed = aggregate.smoothed.get_or_insert_with(|| frf_aggregate::smooth(&magnitude));
            Some((frequency.clone(), smoothed.clone()))
        } else {
            None
        };
        add_curve("aggregate", "综合 FRF", (frequency, magnitude), p.accent, 1.5);
        if let Some(smoothed) = smoothed {
            add_curve("smoothed", "平滑", smoothed, p.success, 1.5);
        }
        add_curve("fitted-cmif", "CMIF（单输入）", state.fitted_cmif.iter().map(|&[x, y]| (x, y)).unzip(),
            if p.dark { p.warning } else { Color32::from_rgb(0xcf, 0x7d, 0x1c) }, 1.5);
        if let Some(result) = fresh {
            let values = result.indicator_db.iter().map(|value| value.unwrap_or(f64::NAN)).collect();
            add_curve("candidate-indicator", "CMIF 候选指标（归一化）",
                (result.frequency_hz.clone(), values), p.warning, 1.5);
        }
        let candidate_points = peaks.iter().filter_map(|&frequency| {
            let i = aggregate.points.partition_point(|p| p[0] < frequency);
            let value = match (i.checked_sub(1).and_then(|i| aggregate.points.get(i)), aggregate.points.get(i)) {
                (Some(&[x0, y0]), Some(&[x1, y1])) if x1 > x0 =>
                    y0 + (y1 - y0) * (frequency - x0) / (x1 - x0),
                (Some(&[_, value]), _) | (_, Some(&[_, value])) => value,
                _ => return None,
            };
            Some((frequency, value))
        });
        add_curve("candidate-peaks", "峰值候选", candidate_points.unzip(), p.danger, 1.5);
        state.candidate_plot.update_diagnostic_curves(curves, ["频率 (Hz)", "幅值 (dB)"], "candidate-peaks");
        state.candidate_plot_data = Some(CandidatePlotData {
            search: fresh.map(Arc::downgrade), smoothed: state.show_smoothed_frf, peaks, dark: p.dark,
        });
    }
    state.candidate_plot.title = if !state.fitted_cmif.is_empty() && state.fit_stale {
        "模态 FRF / CMIF · 结果待更新"
    } else if !state.fitted_cmif.is_empty() {
        "模态 FRF / CMIF"
    } else {
        "模态 FRF 候选图"
    };
    state.candidate_plot.set_diagnostic_frequency(state.frequency_applied.then_some(state.target_freq_hz));
    state.candidate_plot.render_diagnostic_plot(ui, p, height, status);
}

impl ModalViewState {
    fn refresh_cmif(&mut self, snapshot: &Snapshot) {
        let result = snapshot.modal_result.as_deref();
        let current = result.map(|result| result.accelerance_cmif());
        if current.is_some() {
            self.historical_cmif.clear();
        }
        self.fitted_cmif = current.unwrap_or_else(|| self.historical_cmif.clone());
        self.candidate_plot_data = None;
        self.fit_stale = result.map_or(!self.historical_cmif.is_empty(), |result| result.is_historical());
    }
}

struct AggregateFrfPlot {
    points: Vec<[f64; 2]>,
    smoothed: Option<Vec<f64>>,
}

struct CandidatePlotData {
    search: Option<Weak<SearchResult>>,
    smoothed: bool,
    peaks: Vec<f64>,
    dark: bool,
}

fn render_stability_diagram(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    height: f32,
    status: &mut Option<String>,
) {
    let Some(res) = &snapshot.modal_result else {
        ui.label(egui::RichText::new("执行联合识别后显示稳定图。").color(p.muted_text));
        return;
    };

    let editable = !snapshot.busy && !state.fit_stale;
    let table_height = (height * 0.32).clamp(65.0, 100.0);
    let plot_height = (height - table_height - 34.0).max(85.0);
    let stable_pts: Vec<[f64; 2]> = res
        .poles
        .iter()
        .filter(|pole| pole.stable)
        .map(|pole| [pole.frequency_hz, pole.order as f64])
        .collect();
    let unstable_pts: Vec<[f64; 2]> = res
        .poles
        .iter()
        .filter(|pole| !pole.stable)
        .map(|pole| [pole.frequency_hz, pole.order as f64])
        .collect();
    let chosen_pts: Vec<[f64; 2]> = state
        .selected_pole_indices
        .iter()
        .filter_map(|&idx| res.poles.get(idx))
        .map(|pole| [pole.frequency_hz, pole.order as f64])
        .collect();

    let mut clicked = None;
    let id = egui::Id::new("modal_stability_plot");
    let axis = crate::plot::grid_view::NumericAxis::new(ui, id, id, "模型阶次");
    let plot = Plot::new(id)
        .height((plot_height - 10.).max(1.))
        .show_background(false)
        .show_grid(false)
        .x_axis_label("频率 (Hz)")
        .custom_y_axes(vec![axis.hints(ui, |mark| {
            if mark.value.fract() == 0. { mark.value.to_string() } else { String::new() }
        })])
        .legend(Legend::default().position(Corner::RightTop));
    theme::plot_paper_frame(p).show(ui, |ui| {
        let grid_layer = ui.painter().add(egui::Shape::Noop);
        let response = theme::show_plot(ui, plot, |plot_ui| {
            if !unstable_pts.is_empty() {
                plot_ui.points(
                    Points::new(PlotPoints::new(unstable_pts))
                        .name("不稳定极点")
                        .radius(3.0)
                        .color(Color32::from_rgba_unmultiplied(150, 165, 175, 130)),
                );
            }
            if !stable_pts.is_empty() {
                plot_ui.points(
                    Points::new(PlotPoints::new(stable_pts))
                        .name("稳定极点 (S)")
                        .shape(MarkerShape::Diamond)
                        .radius(5.0)
                        .color(p.accent),
                );
            }
            if !chosen_pts.is_empty() {
                plot_ui.points(
                    Points::new(PlotPoints::new(chosen_pts))
                        .name("已选极点")
                        .shape(MarkerShape::Circle)
                        .radius(7.0)
                        .color(p.warning),
                );
            }
            if editable && plot_ui.response().clicked() {
                if let Some(pos) = plot_ui.pointer_coordinate() {
                    let cursor = plot_ui.screen_from_plot(pos);
                    clicked = res.poles.iter().enumerate().filter_map(|(index, pole)| {
                        let point = plot_ui.screen_from_plot(egui_plot::PlotPoint::new(
                            pole.frequency_hz, pole.order as f64,
                        ));
                        let distance = cursor.distance(point);
                        (distance <= 8.0).then_some((index, distance))
                    }).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(index, _)| index);
                }
            }
        });
        let frame = *response.transform.frame();
        crate::plot::grid_view::paint(ui.painter(), grid_layer, &response.transform, [false, false], [true, true], p);
        crate::plot::grid_view::paint_axis_lines(ui.painter(), frame, p.axis);
        axis.finish(ui, frame, p.axis);
    });

    if let Some(index) = clicked {
        if !state.selected_pole_indices.remove(&index) {
            state.selected_pole_indices.insert(index);
        }
    }

    egui::ScrollArea::both().id_source("modal_pole_table").max_height(table_height)
        .show(ui, |ui| {
            egui::Grid::new("modal_pole_rows").striped(true).show(ui, |ui| {
                for label in ["拟合", "模型阶次", "频率 Hz", "阻尼 %", "连续稳定阶次", "稳定性诊断"] {
                    ui.strong(label);
                }
                ui.end_row();
                for (index, pole) in res.poles.iter().enumerate() {
                    let mut selected = state.selected_pole_indices.contains(&index);
                    if ui.add_enabled(editable, egui::Checkbox::new(&mut selected, "")).changed() {
                        if selected {
                            state.selected_pole_indices.insert(index);
                        } else {
                            state.selected_pole_indices.remove(&index);
                        }
                    }
                    ui.label(pole.order.to_string());
                    ui.label(format!("{:.6}", pole.frequency_hz));
                    ui.label(format!("{:.4}", 100.0 * pole.damping_ratio));
                    ui.label(pole.stable_count.to_string());
                    ui.label(&pole.stability_reason);
                    ui.end_row();
                }
            });
        });
    let refit = ui.add_enabled(editable && !state.selected_pole_indices.is_empty(),
        egui::Button::new("拟合所选极点")).clicked();
    if refit {
        let mut request = match state.confirmed_modal_request(snapshot) {
            Ok(request) => request,
            Err(error) => {
                *status = Some(error.to_string());
                return;
            }
        };
        let mut poles: Vec<_> = state.selected_pole_indices.iter()
            .filter_map(|&index| res.poles.get(index).cloned()).collect();
        poles.sort_by(|a, b| a.frequency_hz.total_cmp(&b.frequency_hz));
        if poles.windows(2).any(|pair|
            (pair[1].frequency_hz / pair[0].frequency_hz - 1.0).abs() < 0.001)
        {
            *status = Some("同一稳定列只选一个极点，请取消重复选择".into());
            return;
        }
        request.selected_poles = Some(poles);
        runtime.request(Request::Modal { request });
    }
}

fn render_automac_table(ui: &mut egui::Ui, matrix: &[Vec<f64>], height: f32) {
    egui::ScrollArea::both().id_source("modal_automac_scroll").max_height(height).show(ui, |ui| {
        egui::Grid::new("modal_automac_table").min_col_width(45.0).striped(true).show(ui, |ui| {
            ui.label("");
            for column in 1..=matrix.len() {
                ui.strong(column.to_string());
            }
            ui.end_row();
            for (index, row) in matrix.iter().enumerate() {
                ui.strong((index + 1).to_string());
                for value in row {
                    ui.label(format!("{value:.3}"));
                }
                ui.end_row();
            }
        });
    });
}

fn render_reconstruction_plot(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    height: f32,
) {
    let Some(res) = &snapshot.modal_result else {
        fit_check_tabs(ui, &mut state.fit_check, p);
        ui.label(egui::RichText::new("尚无拟合结果").color(p.muted_text));
        return;
    };
    let n_ch = res.measured.first().map_or(0, Vec::len);
    if n_ch == 0 {
        return;
    }
    state.recon_channel = state.recon_channel.min(n_ch - 1);

    ui.horizontal_wrapped(|ui| {
        let ch_name = snapshot
            .modal_input
            .as_ref()
            .and_then(|inp| inp.measurements.get(state.recon_channel))
            .map(|m| format!("{} ({})", m.point, ["X", "Y", "Z"][m.axis.min(2)]))
            .unwrap_or_else(|| format!("通道 {}", state.recon_channel + 1));
        ui.label("对比测点:");
        egui::ComboBox::from_id_source("modal_recon_ch")
            .selected_text(&ch_name)
            .show_ui(ui, |ui| {
                for idx in 0..n_ch {
                    let lbl = snapshot
                        .modal_input
                        .as_ref()
                        .and_then(|inp| inp.measurements.get(idx))
                        .map(|m| format!("{} ({})", m.point, ["X", "Y", "Z"][m.axis.min(2)]))
                        .unwrap_or_else(|| format!("通道 {}", idx + 1));
                    ui.selectable_value(&mut state.recon_channel, idx, lbl);
                }
            });
        egui::ComboBox::from_id_source("modal_recon_quantity")
            .selected_text(state.recon_quantity.unit()).show_ui(ui, |ui| {
                for quantity in ResponseQuantity::ALL {
                    ui.selectable_value(&mut state.recon_quantity, quantity, quantity.unit());
                }
            });
        if ui.add_enabled(!snapshot.busy && !state.fit_stale && res.reconstructed.is_some(), egui::Button::new("导出复数 CSV")).clicked() {
            if let Some(path) = dialogs::save_file("导出实测和重构 FRF", "modal-reconstruction.csv", "csv", dialogs::CSV_FILTERS) {
                runtime.request(Request::ExportModalReconstruction {
                    path, channel: state.recon_channel, quantity: state.recon_quantity, expected: res.clone(),
                });
            }
        }
        if let Some(errs) = &res.channel_errors {
            if let Some(&err) = errs.get(state.recon_channel) {
                theme::pill_badge(ui, &format!("通道拟合误差 {:.2}%", err * 100.0), p.accent_soft, p.accent);
            }
        }
    });
    fit_check_tabs(ui, &mut state.fit_check, p);
    let height = (height - 56.0).max(70.0);
    if state.fit_check == FitCheck::AutoMac {
        render_automac_table(ui, &res.automac, height);
        return;
    }
    let phase_check = state.fit_check == FitCheck::Phase;

    let eval_y = |f: f64, c: Complex64| -> f64 {
        let c = state.recon_quantity.convert(f, c);
        if phase_check {
            c.arg().to_degrees()
        } else {
            c.norm()
        }
    };
    let ch = state.recon_channel;
    let segments = |values: &[Vec<Complex64>]| {
        let y: Vec<_> = res.frequency_hz.iter().zip(values).map(|(&frequency, row)|
            row.get(ch).map_or(f64::NAN, |&value| eval_y(frequency, value))).collect();
        crate::plot::draw_segments(&res.frequency_hz, &y, [false, !phase_check])
    };
    let measured = segments(&res.measured);
    let reconstructed = res.reconstructed.as_ref().map_or_else(Vec::new, |values| segments(values));
    let id = egui::Id::new(if phase_check { "modal_phase_check" } else { "modal_magnitude_check" });
    let title = if phase_check { "相位 (°)" } else { state.recon_quantity.unit() };
    let axis = crate::plot::grid_view::NumericAxis::new(ui, id, id, title);
    let plot = Plot::new(id)
        .height((height - 10.).max(1.))
        .show_background(false)
        .show_grid(false)
        .x_axis_label("频率 (Hz)")
        .custom_y_axes(vec![axis.hints(ui,
            move |mark| if phase_check { crate::plot::ticks::y_tick(mark.value) }
                else { crate::plot::ticks::log_y_tick(mark.value) })])
        .legend(Legend::default().position(Corner::RightTop));
    let plot = if phase_check { plot } else {
        plot.label_formatter(|name, point| format!("{name}\n{} Hz\n{}", format_eng(point.x), format_eng(10.0_f64.powf(point.y))))
    };
    theme::plot_paper_frame(p).show(ui, |ui| {
        let grid_layer = ui.painter().add(egui::Shape::Noop);
        let response = theme::show_plot(ui, plot, |plot_ui| {
            for points in measured {
                plot_ui.line(Line::new(PlotPoints::new(points)).name("实测").color(p.accent).width(1.9));
            }
            for points in reconstructed {
                plot_ui.line(
                    Line::new(PlotPoints::new(points))
                        .name("重构")
                        .color(p.danger)
                        .style(LineStyle::Dashed { length: 7.0 })
                        .width(1.8),
                );
            }
        });
        let frame = *response.transform.frame();
        crate::plot::grid_view::paint(ui.painter(), grid_layer, &response.transform, [false, !phase_check], [true, true], p);
        crate::plot::grid_view::paint_axis_lines(ui.painter(), frame, p.axis);
        axis.finish(ui, frame, p.axis);
    });
}

fn fit_check_tabs(ui: &mut egui::Ui, selected: &mut FitCheck, p: Palette) {
    ui.horizontal(|ui| {
        *selected = theme::tab_group(ui, *selected,
            [(FitCheck::Magnitude, "幅值"), (FitCheck::Phase, "相位"), (FitCheck::AutoMac, "AutoMAC")], p);
    });
}

pub fn render_modal_page(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    state.sync_modal_sources(snapshot);
    state.search_new_sources(runtime, snapshot);
    if snapshot.busy || (state.fit_stale && snapshot.modal_result.is_some()) {
        ui.horizontal_wrapped(|ui| {
            if snapshot.busy {
                ui.spinner();
                ui.label(&snapshot.status);
                if state.left_tab != ModalLeftTab::Identify && ui.button("取消").clicked() {
                    runtime.request(Request::Stop);
                }
            }
            if state.fit_stale && snapshot.modal_result.is_some() {
                ui.colored_label(p.warning, "历史识别结果仅供比较，请重新识别后导出。");
            }
        });
    }

    let total_w = ui.available_width().max(120.0);
    let avail_h = ui.available_height().max(80.0);
    let left_w = (total_w - 363.0).clamp(320.0, 440.0).min(total_w * 0.55);
    let work_height = (avail_h * 0.27).clamp(164., 180.);

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        ui.set_enabled(!state.settings_dialog_open());
        // LEFT PANE (matches py_vi_p2.png: Top Tabs 控制区|测点表|连线表|识别设置 + Bottom 频率区)
        ui.allocate_ui_with_layout(egui::vec2(left_w, avail_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::ScrollArea::both().id_source("modal_left_scroll")
                .max_width(left_w).max_height(avail_h)
                .auto_shrink([false, false]).show(ui, |ui| {
                // Zone 1: 控制区 | 测点表 | 连线表 | 识别设置
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    state.left_tab = theme::tab_group(ui, state.left_tab, [
                        (ModalLeftTab::Control, "控制区"), (ModalLeftTab::Points, "测点表"),
                        (ModalLeftTab::Lines, "连线表"), (ModalLeftTab::Identify, "识别设置"),
                    ], p);
                });
                theme::group_box_frame(p).show(ui, |ui| {
                    let width = ui.available_width();
                    egui::ScrollArea::vertical()
                        .id_source("modal_work_page")
                        .max_height(work_height)
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.allocate_ui(egui::vec2(width, work_height), |ui| {
                                match state.left_tab {
                                    ModalLeftTab::Control => {
                                        state.render_files(ui, runtime, snapshot, p, status_toast);
                                    }
                                    ModalLeftTab::Identify => {
                                        state.render_identification_panel(ui, snapshot, runtime, p.accent, status_toast);
                                    }
                                    ModalLeftTab::Points => {
                                        state.render_points(ui, snapshot, p, status_toast);
                                    }
                                    ModalLeftTab::Lines => {
                                        let rows = state.rows.iter().map(|row| (row.measurement.point.as_str(), row.enabled))
                                            .chain(state.geometry_points.iter().map(|row| (row.point.as_str(), row.enabled)));
                                        let points: Vec<_> = rows.clone().map(|(point, _)| point.trim()).collect();
                                        let mut seen = BTreeSet::new();
                                        let enabled_points: Vec<_> = rows.filter_map(|(point, enabled)| {
                                            let point = point.trim();
                                            (enabled && !point.is_empty() && seen.insert(point.to_uppercase())).then_some(point)
                                        }).take(2).collect();
                                        let action = ui.add_enabled_ui(!snapshot.busy, |ui| {
                                            state.line_table.render(ui, &points, &enabled_points, p, status_toast)
                                        }).inner;
                                        match action {
                                            modal_line_table::Action::None => {}
                                            modal_line_table::Action::Changed => {
                                                state.rebuild_skeleton(false);
                                                state.refresh_preview_lines(snapshot);
                                            }
                                            modal_line_table::Action::Auto => {
                                                state.rebuild_skeleton(true);
                                                state.refresh_preview_lines(snapshot);
                                                let bridges = state.line_table.rows.iter().filter(|row| !row.enabled
                                                    && row.source == modal_line_table::BRIDGE_SOURCE).count();
                                                *status_toast = Some(if bridges == 0 { "已自动生成结构连线".into() }
                                                    else { format!("已自动生成结构连线，{bridges} 条跨区补线待确认") });
                                            }
                                        }
                                    }
                                }
                            });
                        });
                });

                ui.add_space(6.0);

                // Zone 2: 频率区 (matches py_vi_p2.png)
                theme::group_label_above(ui, "频率区", p);
                theme::group_box_frame(p).show(ui, |ui| {
                    ui.set_enabled(!snapshot.busy);
                    let width = ui.available_width();
                    let angle_width = ((width - 130.) * 0.5).max(45.);
                    let field_height = ui.spacing().interact_size.y;
                    ui.horizontal(|ui| {
                        ui.label("模态频率");
                        ui.add_sized([(width - 155.).max(90.), field_height],
                            egui::DragValue::new(&mut state.frequency_draft_hz)
                                .speed(0.5).clamp_range(0.0..=1e9).fixed_decimals(6).suffix(" Hz"));
                        if ui.button("应用频率").clicked() {
                            *status_toast = Some(match state.apply_frequency() {
                                Ok(()) => format!("已应用模态频率：{} Hz", state.target_freq_hz),
                                Err(error) => error.to_string(),
                            });
                        }
                    });
                    egui::Grid::new("modal_view_settings_grid").spacing([6.0, 4.0]).show(ui, |ui| {
                        ui.label("方位角");
                        let (mut azimuth, mut elevation) = {
                            let camera = state.view_camera();
                            let [azimuth, elevation] = state.view_angles.unwrap_or([camera.azimuth, camera.elevation]);
                            (azimuth.clamp(-180., 180.).round() as i32,
                                elevation.clamp(-89., 89.).round() as i32)
                        };
                        let azimuth_changed = ui.add_sized([angle_width, field_height], egui::DragValue::new(&mut azimuth)
                            .clamp_range(-180..=180).suffix("°")).changed();
                        ui.label("俯仰角");
                        let elevation_changed = ui.add_sized([angle_width, field_height], egui::DragValue::new(&mut elevation)
                            .clamp_range(-89..=89).suffix("°")).changed();
                        if azimuth_changed || elevation_changed {
                            state.sync_view_angles(azimuth as f64, elevation as f64);
                        }
                        ui.end_row();
                        ui.label("振型放大");
                        ui.add_sized([angle_width, field_height], egui::DragValue::new(&mut state.amplitude).speed(0.5)
                            .clamp_range(0.1..=20.0).fixed_decimals(1).suffix(" x"));
                        ui.label("GIF 帧数");
                        ui.add_sized([angle_width, field_height],
                            egui::DragValue::new(&mut state.gif_frames).clamp_range(8..=96).suffix(" 帧"));
                        ui.end_row();
                    });
                    ui.add_space(4.0);
                    let enabled = !state.rows.is_empty() && !snapshot.busy;
                    let preview_enabled = enabled || (!snapshot.busy && state.geometry_points.iter().any(|row| {
                        row.enabled && !row.is_geometry_only() && (state.embedded_path(&row.file_name).is_some()
                            || sources::find_entry(snapshot, &row.file_name).is_some())
                    }));
                    ui.columns(3, |cols| {
                        let has_mapping = enabled || (!state.geometry_points.is_empty() && !snapshot.busy);
                        let size = egui::vec2(cols[0].available_width(), 24.);
                        if theme::centered_button(&mut cols[0], size, has_mapping, egui::Button::new("自动找峰")).clicked() {
                            match state.check_file_references(snapshot, false) {
                                Err(error) => *status_toast = Some(error.to_string()),
                                Ok(()) => {
                                    let request = state.candidate_request();
                                    if !request.curves.is_empty() {
                                        runtime.request(Request::ModalCandidates { request });
                                    } else {
                                        *status_toast = Some("所选方向没有可用于搜索的测点 FRF".into());
                                    }
                                }
                            }
                        }
                        if theme::centered_button(&mut cols[1], size, preview_enabled,
                            egui::Button::new(egui::RichText::new("单频振型预览").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked() {
                            *status_toast = Some(match state.extract_frequency_shape(snapshot) {
                                Ok(()) => {
                                    state.showing_skeleton = false;
                                    format!("单频预览：{} Hz", state.preview_shape.as_ref().unwrap().frequency_hz)
                                }
                                Err(error) => format!("单频点预览失败：{error}"),
                            });
                        }
                        if theme::centered_button(&mut cols[2], size,
                            preview_enabled || (state.preview_shape.is_some() && !state.amplitude_only_preview()),
                            egui::Button::new("动画预览")).clicked() {
                            *status_toast = Some(match state.start_animation(snapshot) {
                                Ok(()) => "正在预览模态动画".into(),
                                Err(error) => error.to_string(),
                            });
                        }
                    });
                    ui.add_space(4.0);
                    ui.columns(3, |cols| {
                        let size = egui::vec2(cols[0].available_width(), 24.);
                        if theme::centered_button(&mut cols[0], size, !snapshot.busy && !state.amplitude_only_preview(),
                            egui::Button::new("导出 GIF")).clicked() {
                            if let Some(path) = dialogs::save_file("导出振型动画", "modal-shape.gif", "gif", &[("GIF (*.gif)", "*.gif")]) {
                                match state.prepare_animation_shape(snapshot) {
                                    Ok(()) => {
                                        if let Some(scene) = state.scene_for_tab(false) {
                                            runtime.request(Request::ExportModalShape {
                                                path, scene, phase: state.phase, gif_frames: Some(state.gif_frames),
                                            });
                                        }
                                    }
                                    Err(error) => *status_toast = Some(error.to_string()),
                                }
                            }
                        }
                        let selected = state.current_candidate();
                        if theme::centered_button(&mut cols[1], size, !state.freq_tab_results && selected.is_some(),
                            egui::Button::new(egui::RichText::new("删除候选").color(egui::Color32::WHITE).strong())
                                .fill(p.danger).stroke(egui::Stroke::new(1., p.danger))).clicked() {
                            if let Some(frequency) = selected {
                                state.delete_candidate(frequency);
                                *status_toast = Some(format!("已删除峰值候选：{frequency} Hz"));
                            }
                        }
                        if theme::centered_button(&mut cols[2], size, true, egui::Button::new("重置视角")).clicked() {
                            state.reset_view();
                        }
                    });

                    if let Some(preview) = &state.single_frequency {
                        if preview.quality.amplitude_only {
                            ui.label("当前频点只有幅值");
                        }
                        let missing = &preview.quality.missing_directions;
                        if !missing.is_empty() {
                            ui.label(format!("{} 个方向无有效数据", missing.len()))
                                .on_hover_text(missing.join("、"));
                        }
                    }
                    ui.add_space(6.0);
                    // Bottom tabs inside 频率区: 频率候选 | 模态结果 (matches py_vi_p2.png)
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        state.freq_tab_results = theme::tab_group(ui, state.freq_tab_results,
                            [(false, "频率候选"), (true, "模态结果")], p);
                    });
                    theme::white_list_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if !state.freq_tab_results {
                            if let Some(result) = state.visible_candidates(snapshot) {
                                if state.candidates_stale || result.stale {
                                    ui.colored_label(p.warning, "历史候选仅供比较，请重新搜索后拟合。");
                                }
                            }
                            if let Some(frequency) = state.render_candidate_list(ui, snapshot) {
                                *status_toast = Some(match state.select_candidate(frequency, snapshot) {
                                    Ok(()) => format!("单频振型预览：{frequency} Hz（各通道按同一频率取值）"),
                                    Err(error) => format!("单频点预览失败：{error}"),
                                });
                            }
                        } else {
                            if let Some(res) = &snapshot.modal_result {
                                if !res.warnings.is_empty() || !res.diagnostics.is_empty() {
                                    egui::CollapsingHeader::new("识别诊断").default_open(res.modes.is_empty()).show(ui, |ui| {
                                        if ui.small_button("复制详情").clicked() {
                                            let mut details = format!("{} 阶模态 · {} 个极点", res.modes.len(), res.poles.len());
                                            for note in res.diagnostics.iter().chain(&res.warnings) {
                                                details.push('\n');
                                                details.push_str(note);
                                            }
                                            ui.output_mut(|output| output.copied_text = details);
                                        }
                                        for warning in &res.warnings { ui.colored_label(p.warning, warning); }
                                        for note in &res.diagnostics { ui.label(note); }
                                    });
                                }
                                if res.modes.is_empty() {
                                    ui.label(egui::RichText::new("未识别到满足条件的稳定模态").color(p.muted_text));
                                } else {
                                    state.render_result_rows(ui, snapshot, p);
                                }
                            } else {
                                let message = if state.historical_cmif.is_empty() {
                                    "尚未运行模态识别，可在「识别设置」页启动联合识别。"
                                } else {
                                    "历史识别结果待更新，请在「识别设置」页重新识别。"
                                };
                                ui.label(egui::RichText::new(message).size(11.0).color(p.muted_text));
                                ui.allocate_space(egui::vec2(ui.available_width(), 120.0));
                            }
                            let current = snapshot.modal_result.as_ref().filter(|result| {
                                !snapshot.busy && !state.fit_stale && !result.is_historical() && !result.modes.is_empty()
                            });
                            ui.horizontal(|ui| {
                                if ui.add_enabled(current.is_some() && !state.result_rows.selected.is_empty(),
                                    egui::Button::new("删除结果")).clicked() {
                                    if let (Some(expected), Some(request)) = (current, state.active_modal_request()) {
                                        let rows = state.result_rows.selected.clone();
                                        runtime.request(Request::RemoveModalModes { request, expected: expected.clone(), rows });
                                    }
                                }
                                if ui.add_enabled(current.is_some(), egui::Button::new("导出结果")).clicked() {
                                    if let Some(path) = dialogs::save_file("导出模态结果", "modal_results.csv", "csv", dialogs::CSV_FILTERS) {
                                        runtime.request(Request::SaveModalResult { path });
                                    }
                                }
                            });
                        }
                    });
                });
            });
        });

        // RIGHT PANE (matches py_vi_p2.png: Top FRF图 + Bottom 3D预览区)
        let right_w = ui.available_width().max(100.0);
        ui.allocate_ui_with_layout(egui::vec2(right_w, avail_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            const HANDLE_HEIGHT: f32 = 6.0;
            let start = ui.next_widget_position().y;
            let height = (avail_h - HANDLE_HEIGHT - 2.0 * ui.spacing().item_spacing.y).max(1.0);
            let minimum = (150.0 / height).min(0.5);
            let ratio = state.visual_split.unwrap_or_else(|| (300.0_f32 / 660.0).max(284.0 / height));
            let top_h = height * ratio.clamp(minimum, 1.0 - minimum);
            theme::group_label_above(ui, "FRF图", p);
            let frame = theme::group_box_frame(p);
            frame.show(ui, |ui| {
                ui.horizontal(|ui| {
                    state.right_top_tab = theme::tab_group(ui, state.right_top_tab, [
                        (ModalVisualTab::Candidates, "FRF / CMIF"), (ModalVisualTab::Stability, "稳定图"),
                        (ModalVisualTab::Reconstruction, "拟合校核"),
                    ], p);
                });
                ui.add_space(2.0);
                let plot_h = (start + top_h - ui.next_widget_position().y - frame.inner_margin.bottom).max(70.0);
                ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), plot_h),
                    egui::Layout::top_down(egui::Align::Min), |ui| {
                    #[cfg(test)]
                    if state.right_top_tab != ModalVisualTab::Candidates {
                        crate::app::tests::record_plot_bounds(ui, egui::Rect::from_min_size(
                            ui.next_widget_position(), egui::vec2(ui.available_width(), plot_h),
                        ));
                    }
                    match state.right_top_tab {
                        ModalVisualTab::Candidates => render_candidate_indicator(ui, state, snapshot, p, plot_h, status_toast),
                        ModalVisualTab::Stability => render_stability_diagram(ui, state, snapshot, runtime, p, plot_h, status_toast),
                        ModalVisualTab::Reconstruction => render_reconstruction_plot(ui, state, snapshot, runtime, p, plot_h),
                    }
                });
            });
            let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), HANDLE_HEIGHT));
            let handle = ui.interact(rect, ui.make_persistent_id("modal_visual_divider"), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeVertical);
            if handle.dragged() || handle.drag_stopped() {
                let delta = ui.input(|input| input.pointer.delta().y);
                if delta != 0.0 {
                    state.visual_split = Some(((top_h + delta) / height).clamp(minimum, 1.0 - minimum));
                    ui.ctx().request_repaint();
                }
            }
            let color = if handle.hovered() || handle.dragged() { p.accent } else { p.border };
            ui.painter().hline(rect.x_range(), rect.center().y, Stroke::new(1.0, color));
            render_preview_box(ui, state, p, start + avail_h);
        });
    });

    state.render_identification_dialog(ui.ctx(), snapshot, runtime, status_toast);
    state.render_mapping_report(ui.ctx());
}

fn render_preview_box(ui: &mut egui::Ui, state: &mut ModalViewState, p: Palette, bottom: f32) {
    let now = ui.input(|input| input.time);
    if let Some(delay) = state.tick_animation(now) {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(delay));
    }
    theme::group_label_above(ui, "3D预览区", p);
    let frame = theme::group_box_frame(p);
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            state.showing_skeleton = theme::tab_group(ui, state.showing_skeleton,
                [(true, "测点骨架图"), (false, "振型预览")], p);
        });
        let height = (bottom - ui.next_widget_position().y - frame.inner_margin.bottom).max(48.0);
        render_3d_canvas(ui, state, p, height);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::Rect;

    #[test]
    fn modal_visual_tabs_align_visible_text_at_normal_and_high_dpi() {
        let runtime = Runtime::start_three_plot_analysis();
        for scale in [1., 1.5, 2.] {
            let ctx = egui::Context::default();
            theme::install_cjk_fonts(&ctx);
            theme::apply_theme(&ctx, false);
            let mut state = ModalViewState::default();
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960., 600.))),
                ..Default::default()
            };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
            let output = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_modal_page(ui, &mut state, &Snapshot::default(), &runtime, Palette::of(false), &mut None);
                });
            });
            let centers = ["FRF / CMIF", "稳定图", "拟合校核"].map(|label| {
                output.shapes.iter().find_map(|entry| match &entry.shape {
                    egui::Shape::Text(text) if text.galley.text() == label =>
                        Some(text.pos.y + text.galley.mesh_bounds.center().y),
                    _ => None,
                }).unwrap_or_else(|| panic!("missing tab {label} at {scale}x"))
            });
            assert!(centers.into_iter().all(|y| (y - centers[0]).abs() <= 1. / scale), "{centers:?}");
        }
    }

    #[test]
    fn modal_frf_uses_shared_zoom_menu_and_sample_annotations() {
        use crate::{app::tests::plot_bounds_id, plot::tests::shape_label};
        use egui::{Event, Modifiers, PointerButton};
        let ctx = egui::Context::default();
        theme::install_cjk_fonts(&ctx);
        theme::apply_theme(&ctx, false);
        let mut state = ModalViewState {
            aggregate_frf: Some(AggregateFrfPlot {
                points: vec![[1., -10.], [10., 0.], [100., 10.]],
                smoothed: None,
            }),
            ..Default::default()
        };
        let bounds_id = plot_bounds_id().with("data");
        let paint = |state: &mut ModalViewState, events| {
            ctx.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(760., 430.))),
                events,
                ..Default::default()
            }, |ctx| {
                ctx.data_mut(|data| data.insert_temp(bounds_id, Some(Vec::<Rect>::new())));
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_candidate_indicator(ui, state, &Snapshot::default(), Palette::of(false), 300., &mut None);
                });
            })
        };
        let mouse = |pos, button, pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
        paint(&mut state, vec![]);
        let frame = ctx.data(|data| data.get_temp::<Option<Vec<Rect>>>(bounds_id).flatten().unwrap()[0]);
        let center = frame.center();
        let before = state.candidate_plot.drawn_bounds();
        paint(&mut state, vec![Event::PointerMoved(center)]);
        paint(&mut state, vec![Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line, delta: egui::vec2(0., 1.), modifiers: Modifiers::NONE,
        }]);
        let zoomed = state.candidate_plot.ranges();
        for (after, before) in zoomed.into_iter().zip(before) {
            let [low, high] = after.unwrap();
            let [lo, hi] = before.unwrap();
            assert!(low > lo && high < hi, "{after:?} vs {before:?}");
        }
        assert_eq!(state.candidate_plot.history.previous.len(), 1);
        paint(&mut state, vec![mouse(center, PointerButton::Secondary, true)]);
        paint(&mut state, vec![mouse(center, PointerButton::Secondary, false)]);
        let menu = paint(&mut state, vec![]);
        for label in ["返回上一缩放", "自动缩放", "读数游标", "数据标注", "管理当前图例"] {
            assert!(shape_label(&menu.shapes, label).is_some(), "FRF menu missing {label}");
        }
        let tip = shape_label(&menu.shapes, "数据标注").unwrap();
        paint(&mut state, vec![Event::PointerMoved(tip), mouse(tip, PointerButton::Primary, true)]);
        paint(&mut state, vec![mouse(tip, PointerButton::Primary, false)]);
        assert!(state.candidate_plot.data_tips_active());
        paint(&mut state, vec![Event::PointerMoved(center)]);
        paint(&mut state, vec![mouse(center, PointerButton::Primary, true)]);
        paint(&mut state, vec![mouse(center, PointerButton::Primary, false)]);
        assert_eq!(state.candidate_plot.annotations.len(), 1, "data tip did not reach the FRF plot");
        let annotation = &state.candidate_plot.annotations[0];
        assert_eq!((annotation.x, annotation.y), (10., 0.));
        state.show_smoothed_frf = true;
        paint(&mut state, vec![]);
        assert_eq!(state.candidate_plot.ranges(), zoomed);
        assert_eq!(state.candidate_plot.annotations.len(), 1);
    }

    #[test]
    fn modal_frequency_controls_keep_their_position_across_work_tabs() {
        let runtime = Runtime::start_three_plot_analysis();
        let snapshot = Snapshot::default();
        let palette = Palette::of(false);
        for size in [egui::vec2(960., 600.), egui::vec2(1366., 768.)] {
            for scale in [1., 2.] {
                let ctx = egui::Context::default();
                theme::apply_theme(&ctx, false);
                let mut state = ModalViewState::default();
                let mut positions = Vec::new();
                for tab in [ModalLeftTab::Control, ModalLeftTab::Points, ModalLeftTab::Lines, ModalLeftTab::Identify] {
                    state.left_tab = tab;
                    let mut position = None;
                    for _ in 0..3 {
                        let mut input = egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
                            ..Default::default()
                        };
                        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                            .native_pixels_per_point = Some(scale);
                        let frame = ctx.run(input, |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                ui.horizontal_top(|ui| {
                                    ui.add_space(204.);
                                    ui.vertical(|ui| {
                                        render_modal_page(ui, &mut state, &snapshot, &runtime, palette, &mut None);
                                    });
                                });
                            });
                        });
                        position = frame.shapes.into_iter().find_map(|entry| match entry.shape {
                            egui::Shape::Text(text) if text.galley.job.text == "应用频率"
                                && entry.clip_rect.contains(text.pos) => Some(text.pos.y),
                            _ => None,
                        });
                    }
                    positions.push(position.expect("apply frequency button should be visible"));
                }
                assert!(positions.iter().all(|y| (*y - positions[0]).abs() <= 1.),
                    "{size:?} at {scale}x: {positions:?}");
            }
        }
    }

    fn measurement(name: &str, x: f64) -> Measurement {
        Measurement {
            label: name.into(), file_name: "historical.vna".into(), force_key: "ai0".into(),
            response_key: "ai1".into(), point: name.into(), axis: 0, coordinates: [x, 0., 0.],
            frequency_hz: vec![10., 11.], values: vec![Some(Complex64::new(1., 2.)); 2],
            response_unit: "m/s^2".into(), force_unit: "N".into(), response_factor: 2.,
            force_factor: 1., coherence: vec![Some(0.8); 2], force_axis: Some(0),
            mass_warning: "check calibration".into(),
        }
    }

    #[test]
    fn modal_driver_tracks_original_row_through_disabled_measurements() {
        let mut state = ModalViewState {
            rows: ["P0", "P1", "P2", "P3"].iter().enumerate().map(|(index, name)| ModalRow {
                measurement: measurement(name, index as f64), enabled: index != 0,
            }).collect(),
            driving_index: 2,
            ..Default::default()
        };
        let request = state.active_modal_request().unwrap();
        assert_eq!(request.driving_index, 1);
        let driving = &request.measurements[request.driving_index];
        assert_eq!(driving.point, "P2");
        assert_eq!(driving.coherence, [Some(0.8); 2]);
        assert_eq!(driving.mass_warning, "check calibration");
        state.rows[2].enabled = false;
        assert!(state.active_modal_request().is_none());
    }

    #[test]
    fn modal_force_groups_filter_candidates_and_refits_without_unchecking_points() {
        let mut state = ModalViewState {
            rows: ["X参考", "Y参考", "未确认", "已禁用"].into_iter().enumerate().map(|(index, name)| ModalRow {
                measurement: measurement(name, index as f64), enabled: index != 3,
            }).collect(),
            ..Default::default()
        };
        state.rows[1].measurement.axis = 1;
        state.rows[1].measurement.force_axis = Some(1);
        state.rows[2].measurement.force_axis = None;
        for driver in 0..2 {
            state.driving_index = driver;
            let label = &state.rows[driver].measurement.label;
            let group = state.reference_group();
            assert_eq!((group.excluded, group.unassigned), (1, 1));
            let request = state.active_modal_request().unwrap();
            assert_eq!(request.driving_index, 0);
            assert_eq!(&request.measurements[0].label, label);
            assert_eq!(request.measurements[1].force_axis, Some(driver));
            assert_eq!(state.candidate_request().curves.iter()
                .map(|curve| curve.label.as_str()).collect::<Vec<_>>(), [label.as_str(), "未确认"]);
        }
        assert_eq!(state.for_project().unwrap().included, [true, true, true, false]);
        assert_eq!(state.rows[2].measurement.force_axis, None);
        state.rows[1].measurement.force_axis = Some(0);
        assert!(state.active_modal_request().is_none());
        state.rows[1].measurement.force_axis = Some(2);
        state.set_reference_axis(2);
        assert!(state.active_modal_request().is_none(), "no same-point Z driver is available");
        assert_eq!(state.candidate_request().curves.iter()
            .map(|curve| curve.label.as_str()).collect::<Vec<_>>(), ["Y参考", "未确认"]);
        let draft = state.for_project().unwrap();
        state.restore_project(Some(&draft), &Snapshot::default());
        assert_eq!(state.reference_axis, Some(2));
        assert!(state.active_modal_request().is_none());
    }

    #[test]
    fn modal_gif_export_requires_a_current_fit_or_a_raw_preview() {
        let mut state = ModalViewState::default();
        assert!(!state.can_export_gif());
        state.load_demo_plate();
        assert!(state.can_export_gif());
        state.preview_result = Some(PreviewResult::Fitted(0));
        state.fit_stale = true;
        assert!(!state.can_export_gif());
        assert!(state.scene_for_tab(false).is_some());
        state.preview_result = Some(PreviewResult::Local);
        assert!(state.can_export_gif());
        state.local_stale = true;
        assert!(!state.can_export_gif());
    }

    #[test]
    fn modal_frequency_draft_applies_and_deletes_manual_candidates() {
        let mut state = ModalViewState::default();
        assert_eq!(state.target_freq_hz, 10.0);
        state.frequency_draft_hz = 12.5;
        assert_eq!(state.target_freq_hz, 10.0);
        state.apply_frequency().unwrap();
        assert_eq!(state.target_freq_hz, 12.5);
        assert_eq!(state.manual_candidates, [12.5]);
        state.frequency_draft_hz = 0.0;
        assert!(state.apply_frequency().is_err());
        assert_eq!(state.target_freq_hz, 12.5);
        assert_eq!(state.current_candidate(), Some(12.5));
        state.delete_candidate(12.5);
        assert!(state.manual_candidates.is_empty());
        assert!(state.automatic_candidates().is_empty());
    }

    #[test]
    fn modal_selection_restores_and_deletes_the_highlighted_candidate() {
        let mut state = ModalViewState {
            rows: vec![ModalRow { measurement: measurement("P0", 0.0), enabled: true }],
            ..Default::default()
        };
        let snapshot = Snapshot::default();
        state.restore_candidate_list(Some(&CandidateList {
            manual: vec![9., 13.],
            automatic: Some(vec![9., 11.]),
            active_hz: Some(10.5),
            editor_hz: Some(15.),
        }), &snapshot);
        assert_eq!(state.frequency_draft_hz, 15.);
        assert_eq!(state.current_candidate(), Some(9.));
        assert!(state.show_smoothed_frf);
        state.extract_frequency_shape(&snapshot).unwrap();
        state.delete_candidate(state.current_candidate().unwrap());
        assert_eq!(state.manual_candidates, [13.]);
        assert_eq!(state.automatic_candidates(), [11.]);
        assert_eq!(state.current_candidate(), Some(13.));
        assert!(state.frequency_applied);
        assert_eq!(state.single_frequency.as_ref().unwrap().requested_frequency_hz, 10.5);

        state.showing_skeleton = false;
        {
            let context = egui::Context::default();
            theme::apply_theme(&context, false);
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.));
            let mut paint = |events| context.run(
                egui::RawInput { screen_rect: Some(screen), events, ..Default::default() },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        if let Some(frequency) = state.render_candidate_list(ui, &snapshot) {
                            state.select_candidate(frequency, &snapshot).unwrap();
                        }
                    });
                },
            );
            paint(Vec::new());
            let output = paint(Vec::new());
            let position = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == "01: 11 Hz" =>
                    Some(text.pos + text.galley.size() / 2.),
                _ => None,
            }).unwrap();
            paint(vec![egui::Event::PointerMoved(position)]);
            for pressed in [true, false] {
                paint(vec![egui::Event::PointerButton {
                    pos: position, button: egui::PointerButton::Primary, pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
        }
        assert_eq!(state.current_candidate(), Some(11.));
        assert_eq!(state.frequency_draft_hz, 11.);
        assert_eq!(state.single_frequency.as_ref().unwrap().requested_frequency_hz, 11.);
        assert!(!state.showing_skeleton);
        assert!(!state.playing);

        state.delete_candidate(11.);
        assert!(!state.frequency_applied);
        assert!(state.single_frequency.is_none());
        assert_eq!(state.current_candidate(), Some(13.));
        let list = state.for_project().unwrap().candidate_list.unwrap();
        assert_eq!(list.active_hz, None);
        assert_eq!(list.editor_hz, Some(11.));
    }

    #[test]
    fn modal_candidate_frf_smoothing_keeps_numpy_zero_padded_edges() {
        assert_eq!(frf_aggregate::smooth(&[10., 20.]), [10., 20.]);
        assert_eq!(frf_aggregate::smooth(&[10., 20., 30.]), [10., 20., 50. / 3.]);
        assert_eq!(frf_aggregate::smooth(&[10., 20., 30., 40.]), [7.5, 15., 25., 22.5]);
        assert_eq!(frf_aggregate::smooth(&[10., 20., 30., 40., 50., 60.]), [12., 20., 30., 40., 36., 30.]);
    }

    #[test]
    fn modal_single_frequency_is_static_until_animation_and_reset_preserves_two_views() {
        let mut state = ModalViewState {
            rows: vec![ModalRow { measurement: measurement("P0", 0.0), enabled: true }],
            ..Default::default()
        };
        state.rebuild_skeleton(false);
        state.frequency_draft_hz = 10.5;
        assert!(state.preview_shape.is_none());
        state.prepare_animation_shape(&Snapshot::default()).unwrap();
        assert_eq!(state.target_freq_hz, 10.5);
        assert!(state.showing_skeleton);
        assert!(!state.playing);
        assert_eq!(state.phase, 0.0);
        assert_eq!(state.tick_animation(1.0), None);
        assert!(state.can_export_gif());
        assert!(!state.scene_for_tab(false).unwrap().labels);
        state.start_animation(&Snapshot::default()).unwrap();
        assert!(!state.showing_skeleton);
        assert!(state.tick_animation(2.0).is_some());
        state.tick_animation(2.05);
        assert_eq!(state.phase, 0.0);
        state.tick_animation(2.081);
        assert_eq!(state.phase, TAU / 24.0);
        state.phase = TAU * (23.0 / 24.0);
        state.tick_animation(2.17);
        assert_eq!(state.phase, 0.0);

        state.camera.zoom = 2.0;
        state.camera.distance = 9.;
        state.camera.center = [1., 2., 3.];
        state.camera.fov = 48.;
        state.skeleton_camera.as_mut().unwrap().zoom = 1.5;
        state.skeleton_camera.as_mut().unwrap().distance = 18.;
        state.skeleton_camera.as_mut().unwrap().center = [-1., 4., 2.];
        state.skeleton_camera.as_mut().unwrap().fov = 62.;
        state.sync_view_angles(-62.0, 40.0);
        assert_eq!(state.camera.azimuth, -62.0);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().elevation, 40.0);
        assert_eq!(state.camera.zoom, 2.0);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().zoom, 1.5);
        state.reset_view();
        for camera in [&state.camera, state.skeleton_camera.as_ref().unwrap()] {
            assert_eq!([camera.azimuth, camera.elevation], [35.0, 24.0]);
            assert_eq!(camera.zoom, 1.0);
            assert_eq!(camera.distance, 3.2);
        }
        assert_eq!(state.camera.center, [1., 2., 3.]);
        assert_eq!(state.camera.fov, 48.);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().center, [-1., 4., 2.]);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().fov, 62.);
    }

    #[test]
    fn modal_result_table_selects_from_any_cell_and_restores_the_current_row() {
        use egui::{Event, Modifiers, PointerButton};
        use vna_core::modal::{Identification, Input, Mode};

        let measurements = vec![measurement("P0", 0.), measurement("P1", 1.)];
        let mode = |frequency_hz| Mode {
            frequency_hz, damping_ratio: 0.01124, coefficients: vec![],
            shape: vec![Complex64::new(1., 0.), Complex64::new(0., 0.7)],
            mass_kg: None, stiffness_n_m: None, damping_n_s_m: None, fit_error: 0.0143,
            local_error: 0.02, complexity: 0., coherence: Some(0.8), status: "有效".into(),
            normalization: String::new(), source_order: 8, source_pole_stable: Some(true),
        };
        let mut snapshot = Snapshot::default();
        snapshot.modal_result = Some(Arc::new(Identification {
            fingerprint: "fixture".into(), algorithm: String::new(), settings: ModalSettings::default(),
            frequency_hz: vec![], measured: vec![], reconstructed: None, channel_errors: None,
            residual_coefficients: None, modes: (0..5).map(|i| mode(13.25 + f64::from(i))).collect(),
            automac: vec![], driving_index: 0, warnings: vec![], poles: vec![], diagnostics: vec![],
            historical: false,
        }));
        snapshot.modal_input = Some(Arc::new(Input {
            measurements: measurements.clone(), frequency_hz: vec![], receptance: vec![],
            coherence: vec![], driving_index: 0, settings: ModalSettings::default(),
            fingerprint: "fixture".into(), warnings: vec![],
        }));
        let mut state = ModalViewState {
            rows: measurements.into_iter().map(|measurement| ModalRow { enabled: true, measurement }).collect(),
            ..Default::default()
        };
        state.sync_from_snapshot(&snapshot);
        assert_eq!(state.result_rows.selected, [0]);
        assert_eq!(state.preview_result, Some(PreviewResult::Fitted(0)));
        assert!(state.showing_skeleton);
        assert!(state.right_top_tab == ModalVisualTab::Candidates);
        let scene = state.scene_for_tab(false).unwrap();
        let positions = scene.shape.positions(0., scene.amplitude).unwrap();
        assert!((positions[0][0] - 0.45).abs() < 1e-12);

        let context = egui::Context::default();
        theme::apply_theme(&context, false);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.));
        let paint = |state: &mut ModalViewState, events, modifiers| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, modifiers, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.allocate_ui(egui::vec2(355., 220.), |ui| {
                        state.render_result_rows(ui, &snapshot, Palette::of(false));
                    });
                });
            })
        };
        let position = |output: &egui::FullOutput, label| {
            output.shapes.iter().find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None };
                let center = text.pos + text.galley.size() / 2.;
                (text.galley.job.text == label && shape.clip_rect.contains(center)).then_some(center)
            })
        };
        let output = paint(&mut state, vec![], Modifiers::NONE);
        assert!(position(&output, "频率 Hz").is_some());
        assert!(position(&output, "不可可靠估计").is_some());
        assert!(position(&output, "删").is_none());
        let click = |state: &mut ModalViewState, cell, modifiers| {
            let pos = position(&paint(state, vec![], modifiers), cell).unwrap();
            for pressed in [true, false] {
                let pointer = Event::PointerButton { pos, pressed, button: PointerButton::Primary, modifiers };
                let _ = paint(state, vec![Event::PointerMoved(pos), pointer], modifiers);
            }
        };
        click(&mut state, "15.25", Modifiers::NONE);
        click(&mut state, "17.25", Modifiers::CTRL);
        click(&mut state, "16.25", Modifiers::SHIFT);
        assert_eq!(state.result_rows.selected, [2, 3, 4]);
        click(&mut state, "16.25", Modifiers::CTRL);
        assert_eq!(state.result_rows.selected, [2, 4]);
        assert_eq!(state.selected_mode, Some(3));
        assert_eq!(state.preview_result, Some(PreviewResult::Fitted(3)));
        assert!(state.showing_skeleton);

        click(&mut state, "13.25", Modifiers::NONE);
        click(&mut state, "15.25", Modifiers::CTRL);
        click(&mut state, "17.25", Modifiers::CTRL);
        click(&mut state, "17.25", Modifiers::CTRL);
        click(&mut state, "13.25", Modifiers::SHIFT);
        click(&mut state, "14.25", Modifiers::SHIFT);
        assert_eq!(state.selected_mode, Some(1));
        assert_eq!(state.preview_result, Some(PreviewResult::Fitted(0)));

        let draft = state.for_project().unwrap();
        let mut reopened = ModalViewState::default();
        reopened.restore_project(Some(&draft), &snapshot);
        assert_eq!(reopened.selected_mode, Some(1));
        assert_eq!(reopened.result_rows.selected, [1]);
        assert_eq!(reopened.preview_result, Some(PreviewResult::Fitted(0)));
        assert!(reopened.showing_skeleton);

        let key = |key, modifiers| Event::Key {
            key, physical_key: None, pressed: true, repeat: false, modifiers,
        };
        // A focused table handles consecutive key events in order, including Ctrl navigation.
        click(&mut state, "14.25", Modifiers::NONE);
        let _ = paint(&mut state, vec![
            key(egui::Key::ArrowDown, Modifiers::SHIFT),
            key(egui::Key::ArrowDown, Modifiers::CTRL),
        ], Modifiers::CTRL);
        assert_eq!(state.result_rows.selected, [1, 2]);
        assert_eq!(state.result_rows.current, Some((3, 1)));
        assert_eq!(state.preview_result, Some(PreviewResult::Fitted(2)));

        let _ = paint(&mut state, vec![key(egui::Key::A, Modifiers::CTRL)], Modifiers::CTRL);
        assert_eq!(state.result_rows.selected, [0, 1, 2, 3, 4]);
        assert_eq!(state.preview_result, Some(PreviewResult::Fitted(3)));
        let _ = paint(&mut state, vec![key(egui::Key::Home, Modifiers::CTRL)], Modifiers::CTRL);
        assert_eq!(state.result_rows.current, Some((0, 0)));
        assert_eq!(state.preview_result, Some(PreviewResult::Fitted(3)));
    }

    #[test]
    fn modal_canvas_draws_point_numbers_only_in_the_structure_layout() {
        let context = egui::Context::default();
        let mut state = ModalViewState {
            rows: vec![ModalRow { measurement: measurement("P0", 0.), enabled: true }],
            ..Default::default()
        };
        state.rebuild_skeleton(false);
        state.prepare_animation_shape(&Snapshot::default()).unwrap();
        for showing_skeleton in [true, false] {
            state.showing_skeleton = showing_skeleton;
            let output = context.run(egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640., 430.))),
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_3d_canvas(ui, &mut state, Palette::of(false), 220.);
                });
            });
            assert_eq!(crate::plot::tests::shape_label(&output.shapes, "P0").is_some(), showing_skeleton);
        }
    }

    #[test]
    fn modal_canvas_shares_orbit_and_keeps_pan_and_wheel_local() {
        use egui::{Event, Modifiers, MouseWheelUnit, PointerButton};

        let context = egui::Context::default();
        let mut state = ModalViewState {
            rows: vec![ModalRow { measurement: measurement("P0", 0.), enabled: true }],
            ..Default::default()
        };
        state.rebuild_skeleton(false);
        state.prepare_animation_shape(&Snapshot::default()).unwrap();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.));
        let paint = |state: &mut ModalViewState, events, modifiers| {
            let _ = context.run(egui::RawInput {
                screen_rect: Some(screen), events, modifiers, ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_3d_canvas(ui, state, Palette::of(false), 220.);
                });
            });
            context.input(|input| input.smooth_scroll_delta)
        };
        let start = Pos2::new(150., 100.);
        let end = start + Vec2::new(20., 10.);
        let drag = |state: &mut ModalViewState, button| {
            let modifiers = Modifiers::NONE;
            let pointer = |pos, pressed| Event::PointerButton { pos, pressed, button, modifiers };
            paint(state, vec![Event::PointerMoved(start), pointer(start, true)], modifiers);
            paint(state, vec![Event::PointerMoved(end)], modifiers);
            paint(state, vec![pointer(end, false)], modifiers);
        };
        paint(&mut state, vec![], Modifiers::NONE);
        drag(&mut state, PointerButton::Primary);
        assert_eq!([state.camera.azimuth, state.camera.elevation], [15., 34.]);
        assert_eq!([state.view_camera().azimuth, state.view_camera().elevation], [15., 34.]);

        let quick_drag = |state: &mut ModalViewState, button, modifiers| {
            let pointer = |pos, pressed| Event::PointerButton { pos, pressed, button, modifiers };
            paint(state, vec![
                Event::PointerMoved(start), pointer(start, true),
                Event::PointerMoved(end), pointer(end, false),
            ], modifiers);
        };
        quick_drag(&mut state, PointerButton::Primary, Modifiers::NONE);
        assert_eq!([state.camera.azimuth, state.camera.elevation], [-5., 44.]);
        assert_eq!([state.view_camera().azimuth, state.view_camera().elevation], [-5., 44.]);

        state.showing_skeleton = false;
        drag(&mut state, PointerButton::Middle);
        assert_ne!(state.camera.center, [0.; 3]);
        assert_eq!(state.camera.center[2], 0.);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().center, [0.; 3]);
        let center = state.camera.center;
        quick_drag(&mut state, PointerButton::Primary, Modifiers::CTRL);
        assert_ne!(state.camera.center, center);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().center, [0.; 3]);
        assert_eq!([state.camera.azimuth, state.camera.elevation], [-5., 44.]);
        let before_z = state.camera.center[2];
        quick_drag(&mut state, PointerButton::Middle, Modifiers::CTRL);
        assert_ne!(state.camera.center[2], before_z);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().center, [0.; 3]);
        let wheel = |modifiers| Event::MouseWheel {
            unit: MouseWheelUnit::Line, delta: Vec2::Y, modifiers,
        };
        paint(&mut state, vec![wheel(Modifiers::NONE)], Modifiers::NONE);
        assert!((state.camera.distance - 3.2 * 0.999_f64.powi(120)).abs() < 1e-12);
        assert_eq!(state.camera.fov, 55.);
        assert_eq!(paint(&mut state, vec![], Modifiers::NONE), Vec2::ZERO);
        paint(&mut state, vec![wheel(Modifiers::CTRL)], Modifiers::CTRL);
        assert!((state.camera.fov - 55. * 0.999_f64.powi(120)).abs() < 1e-12);
        let skeleton = state.skeleton_camera.as_ref().unwrap();
        assert_eq!([skeleton.distance, skeleton.fov], [3.2, 55.]);
    }

    #[test]
    fn modal_preview_tabs_switch_and_fit_check_contains_automac() {
        let context = egui::Context::default();
        theme::apply_theme(&context, false);
        let mut state = ModalViewState::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960.0, 600.0));
        let mut paint = |events| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_preview_box(ui, &mut state, Palette::of(false), 220.0);
                    fit_check_tabs(ui, &mut state.fit_check, Palette::of(false));
                });
            })
        };
        let position = |output: &egui::FullOutput, label| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.job.text == label =>
                    Some(text.pos + text.galley.size() / 2.0),
                _ => None,
            })
        };
        let output = paint(vec![]);
        assert!(position(&output, "测点骨架图").is_some());
        assert!(position(&output, "幅值").is_some());
        assert!(position(&output, "相位").is_some());
        assert!(position(&output, "AutoMAC").is_some());
        for label in ["导出 GIF", "导出 BMP", "等轴测", "自适应", "暂停动画"] {
            assert!(position(&output, label).is_none());
        }
        let tab = position(&output, "振型预览").unwrap();
        let pointer = |pressed| egui::Event::PointerButton {
            pos: tab, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        paint(vec![egui::Event::PointerMoved(tab), pointer(true)]);
        paint(vec![pointer(false)]);
        let canvas = tab + Vec2::new(0., 75.);
        let right_click = |pressed| egui::Event::PointerButton {
            pos: canvas, pressed, button: egui::PointerButton::Secondary, modifiers: egui::Modifiers::NONE,
        };
        paint(vec![egui::Event::PointerMoved(canvas), right_click(true)]);
        let output = paint(vec![right_click(false)]);
        for label in ["导出 BMP", "暂停动画", "原骨架", "测点号"] {
            assert!(position(&output, label).is_none());
        }
        assert!(!state.showing_skeleton);
    }

    #[test]
    fn compact_modal_identification_opens_reference_dialogs_and_requires_confirmation() {
        let context = egui::Context::default();
        theme::apply_theme(&context, false);
        let runtime = Runtime::start_three_plot_analysis();
        let snapshot = runtime.snapshot();
        let mut state = ModalViewState {
            left_tab: ModalLeftTab::Identify,
            settings: ModalSettings { minimum_hz: 8., maximum_hz: 21., ..Default::default() },
            ..Default::default()
        };
        state.restore_identification_controls(Some(&IdentificationControls::default()));
        let mut status = None;
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(960., 600.));
        let mut paint = |events| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_modal_page(ui, &mut state, &snapshot, &runtime, Palette::of(false), &mut status);
                });
            })
        };
        let position = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None };
                let center = text.pos + text.galley.size() / 2.;
                (text.galley.job.text == label && shape.clip_rect.contains(center)).then_some(center)
            })
        };
        let mut click = |label| {
            let output = paint(vec![]);
            let pos = position(&output, label).unwrap_or_else(|| panic!("missing visible control: {label}"));
            for pressed in [true, false] {
                paint(vec![egui::Event::PointerMoved(pos), egui::Event::PointerButton {
                    pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                }]);
            }
            if label == "频段（自定义）…" {
                paint(vec![]);
                let id = egui::Id::new(("modal_identification", "分析频段"));
                let rect = || context.memory(|memory| memory.area_rect(id)).unwrap();
                let before = rect();
                assert!((before.width() - 460.).abs() <= 6., "{before:?}");
                let start = before.min + Vec2::new(135., 16.);
                let end = start + Vec2::new(52., 25.);
                paint(vec![egui::Event::PointerMoved(start)]);
                paint(vec![egui::Event::PointerButton { pos: start, pressed: true,
                    button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE }]);
                paint(vec![egui::Event::PointerMoved(end)]);
                paint(vec![egui::Event::PointerButton { pos: end, pressed: false,
                    button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE }]);
                assert!(rect().left() > before.left() + 40., "{before:?} -> {:?}", rect());
            }
            paint(vec![])
        };

        let frame = click("频段（自定义）…");
        assert!(position(&frame, "限定分析频段").is_some());
        click("限定分析频段");
        click("限定分析频段");
        let frame = click("完成");
        assert!(position(&frame, "频段（自定义）…").is_some());
        assert!(position(&frame, "限定分析频段").is_none());
        assert!(position(&frame, "局部拟合预览").is_none());
        let frame = click("算法：CMIF…");
        assert!(position(&frame, "局部拟合预览").is_some());
        assert!(position(&frame, "导出候选").is_some());
        let frame = click("正式识别");
        assert!(position(&frame, "最大模型阶次（偶数）").is_some());
        click("完成");
        let frame = click("识别模态");
        assert!(position(&frame, "确认并计算").is_none());
        let frame = click("诊断详情");
        assert!(position(&frame, "复制详情").is_some());
        assert!(state.confirmed_modal_request(&snapshot).is_err());
        assert_eq!((state.settings.minimum_hz, state.settings.maximum_hz), (8., 21.));
        assert!(status.unwrap().contains("请确认力已标定"));
        assert!(!runtime.snapshot().busy);
    }

    #[test]
    fn resetting_modal_algorithms_preserves_inputs_and_invalidates_only_changed_results() {
        use vna_core::modal::candidates::Method as CandidateMethod;

        let mut state = ModalViewState {
            rows: vec![ModalRow { measurement: measurement("P0", 0.), enabled: true }],
            settings: ModalSettings { minimum_hz: 8., maximum_hz: 21., ..Default::default() },
            candidate_settings: CandidateSettings { method: CandidateMethod::Consensus, ..Default::default() },
            ..Default::default()
        };
        state.rows[0].measurement.response_factor = -1.5;
        state.reset_algorithm_settings();
        assert_eq!(state.candidate_settings.method, CandidateMethod::Cmif);
        assert!(state.candidates_stale && !state.fit_stale && !state.local_stale);
        state.candidates_stale = false;
        state.settings.maximum_order = 40;
        state.reset_algorithm_settings();
        assert_eq!(state.settings.maximum_order, 24);
        assert_eq!((state.settings.minimum_hz, state.settings.maximum_hz), (8., 21.));
        assert_eq!(state.rows[0].measurement.response_factor, -1.5);
        assert!(state.candidates_stale && state.fit_stale && state.local_stale);
    }

    #[test]
    fn fresh_candidate_indicator_renders_independently_of_existing_identification() {
        let identification = vna_core::modal::Identification {
            fingerprint: "identification".into(), algorithm: "test".into(), settings: Default::default(),
            frequency_hz: vec![], measured: vec![], reconstructed: None, channel_errors: None,
            residual_coefficients: None, modes: vec![], automac: vec![], driving_index: 0,
            warnings: vec![], poles: vec![], diagnostics: vec![], historical: false,
        };
        let candidates = vna_core::modal::candidates::SearchResult {
            fingerprint: "candidates".into(), settings: Default::default(),
            frequency_hz: vec![8., 9., 10., 11., 12.],
            indicator_db: vec![Some(-1.), Some(2.), None, Some(5.), Some(-2.)],
            candidates: vec![vna_core::modal::candidates::Candidate {
                frequency_hz: 11., methods: vec!["CMIF".into()], families: vec!["spectral".into()],
                score: 5., channels: vec![0], stable_orders: 0, damping_ratio: None,
                bands: vec![], confirmed: false,
            }],
            poles: vec![], labels: vec!["P0".into()], warnings: vec![], stale: false,
        };
        let mut snapshot = Snapshot::default();
        snapshot.modal_result = Some(Arc::new(identification));
        snapshot.modal_candidates = Some(Arc::new(candidates));
        let mut state = ModalViewState::default();
        state.sync_from_snapshot(&snapshot);
        assert!(state.right_top_tab == ModalVisualTab::Candidates);
        assert_eq!(state.target_freq_hz, 11.);
        assert!(!state.fit_stale);
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960., 600.))), ..Default::default() };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_candidate_indicator(ui, &mut state, &snapshot, Palette::of(false), 220., &mut None);
            });
        });
        assert!(output.shapes.iter().any(|entry| matches!(
            &entry.shape, egui::Shape::Text(text) if text.galley.job.text == "模态 FRF 候选图"
        )));
        state.right_top_tab = ModalVisualTab::Stability;
        state.sync_from_snapshot(&snapshot);
        assert!(state.right_top_tab == ModalVisualTab::Stability);
    }

    #[test]
    fn historical_cmif_renders_as_a_preview_and_is_replaced_by_a_new_fit() {
        let historical_cmif = vec![[10., 5.], [11., 6.]];
        let draft = ModalDraft {
            preview_views: PreviewViews { historical_cmif: historical_cmif.clone(), ..Default::default() },
            ..Default::default()
        };
        let mut snapshot = Snapshot::default();
        let mut state = ModalViewState::default();
        state.restore_project(Some(&draft), &snapshot);
        assert!(state.fit_stale);
        assert!(state.selected_mode.is_none());
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960., 600.))),
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_candidate_indicator(ui, &mut state, &snapshot, Palette::of(false), 220., &mut None);
            });
        });
        assert!(crate::plot::tests::shape_label(&output.shapes, "模态 FRF / CMIF · 结果待更新").is_some());
        assert!(crate::plot::tests::shape_label(&output.shapes, "CMIF（单输入）").is_some());

        snapshot.modal_result = Some(Arc::new(vna_core::modal::Identification {
            fingerprint: "current".into(), algorithm: "test".into(), settings: Default::default(),
            frequency_hz: vec![20., 21.], measured: vec![vec![Complex64::new(1., 0.)]; 2],
            reconstructed: None, channel_errors: None, residual_coefficients: None,
            modes: vec![], automac: vec![], driving_index: 0, warnings: vec![],
            poles: vec![], diagnostics: vec![], historical: false,
        }));
        state.sync_from_snapshot(&snapshot);
        assert!(state.historical_cmif.is_empty());
        assert!(!state.fit_stale);
        assert_eq!(state.fitted_cmif[0][0], 20.);
    }

    #[test]
    fn modal_input_changes_drop_stale_previews_and_connections_keep_single_frequency_shape() {
        let measurements = [measurement("P0", 0.), measurement("P1", 1.)];
        let (mut shape, base_scale, _) = Shape::from_frequency(&measurements, &[true; 2], 10.5, [], &[]).unwrap();
        shape.points[0].displacement[0] *= 2.;
        let saved_displacement = shape.points[0].displacement;
        let mut state = ModalViewState {
            rows: measurements.into_iter().map(|measurement| ModalRow { measurement, enabled: true }).collect(),
            preview_shape: Some(shape.clone()), showing_skeleton: false,
            single_frequency: Some(SingleFrequencyPreview {
                shape, requested_frequency_hz: 10.5, base_scale, historical_fit: None, quality: Default::default(),
            }),
            ..Default::default()
        };
        state.line_table.replace(vec![LineRow::new(["P0".into(), "P1".into()], "manual")]);
        state.refresh_preview_lines(&Snapshot::default());
        assert_eq!(state.preview_shape.as_ref().unwrap().lines, [[0, 1]]);
        assert_eq!(state.preview_shape.as_ref().unwrap().points[0].displacement, saved_displacement);
        assert_eq!(state.for_project().unwrap().preview_views.single_frequency.unwrap().shape.lines, [[0, 1]]);
        state.line_table.rows[0].enabled = false;
        state.rebuild_skeleton(false);
        state.refresh_preview_lines(&Snapshot::default());
        assert!(state.skeleton.as_ref().unwrap().lines.is_empty());
        assert!(state.preview_shape.as_ref().unwrap().lines.is_empty());
        assert_eq!(state.preview_shape.as_ref().unwrap().points[0].displacement, saved_displacement);
        let draft = state.for_project().unwrap();
        assert!(draft.lines.is_empty() && !draft.line_rows[0].enabled);
        let mut restored = ModalViewState::default();
        restored.restore_project(Some(&draft), &Snapshot::default());
        assert_eq!(restored.line_table.rows, draft.line_rows);
        assert!(restored.active_lines().is_empty());
        state.mark_fit_changed();
        assert!(state.fit_stale && state.local_stale && state.candidates_stale);
        assert!(state.preview_shape.is_some());
        state.mark_input_changed();
        assert!(state.fit_stale && state.local_stale && state.candidates_stale);
        assert!(state.showing_skeleton && state.preview_shape.is_none());
        assert!(state.for_project().unwrap().preview_views.single_frequency.is_none());
    }

    #[test]
    fn modal_projects_restore_both_cameras_and_playback_for_single_frequency() {
        let measurements = [measurement("P0", 0.), measurement("P1", 1.)];
        let included = [true; 2];
        let lines = [["P0".into(), "P1".into()]];
        let (shape, base_scale, _) = Shape::from_frequency(&measurements, &included, 10.5, [], &lines).unwrap();
        let skeleton = Camera { azimuth: 23., ..Camera::fit(&shape) };
        let mode = Camera { zoom: 1.2, azimuth: 51., ..skeleton.clone() };
        let draft = ModalDraft {
            measurements: measurements.to_vec(), included: included.to_vec(), driving: 1,
            lines: "P0 P1".into(), local_frequency_hz: Some(10.5),
            preview_views: PreviewViews {
                skeleton: Some(skeleton), mode_shape: Some(mode), mode_selected: true,
                view_angles: Some([-35., 25.]),
                playback: Some(PreviewPlayback {
                    gain: 4., gif_frames: 36, phase_turns: 0.25, animate: false, original: false,
                }),
                single_frequency: Some(SingleFrequencyPreview {
                    shape, requested_frequency_hz: 10.5, base_scale, historical_fit: None, quality: Default::default(),
                }),
                playback_speed: Some(1.4), show_labels: Some(false),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut state = ModalViewState::default();
        state.restore_project(Some(&draft), &Snapshot::default());
        assert_eq!(state.active_lines(), lines);
        assert!(!state.showing_skeleton);
        assert_eq!(state.skeleton.as_ref().unwrap().lines, [[0, 1]]);
        assert_eq!(state.camera.azimuth, 51.);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().azimuth, 23.);
        assert_eq!(state.view_angles, Some([-35., 25.]));
        assert_eq!(state.speed, 1.4);
        let saved = state.for_project().unwrap();
        assert_eq!(serde_json::to_value(saved.preview_views).unwrap(),
            serde_json::to_value(draft.preview_views).unwrap());
        state.restore_project(None, &Snapshot::default());
        assert!(state.for_project().is_none());
    }

    #[test]
    fn modal_stability_diagram_toggles_poles_enforces_single_per_column_and_refits() {
        let frequencies: Vec<f64> = (2..=80).map(|i| i as f64 * 0.5).collect();
        let modes = [(12.0_f64, 0.025_f64, [1.0, 0.8]), (26.0_f64, 0.03_f64, [1.0, -0.9])];
        let mut rows = Vec::new();
        for (idx, point) in ["P0", "P1"].into_iter().enumerate() {
            let values: Vec<Option<Complex64>> = frequencies.iter().map(|&f| {
                let w = TAU * f;
                let mut h = Complex64::new(0., 0.);
                for &(fn_hz, zeta, shape) in &modes {
                    let wn = TAU * fn_hz;
                    let denom = Complex64::new(wn * wn - w * w, 2.0 * zeta * wn * w);
                    h += Complex64::new(-w * w * shape[0] * shape[idx], 0.) / denom;
                }
                Some(h)
            }).collect();
            rows.push(ModalRow {
                enabled: true,
                measurement: Measurement {
                    label: format!("{point} Z"),
                    file_name: "synthetic.vna".into(),
                    force_key: "ai0".into(),
                    response_key: format!("ai{}", idx + 1),
                    point: point.into(),
                    axis: 2,
                    coordinates: [idx as f64, 0., 0.],
                    frequency_hz: frequencies.clone(),
                    values,
                    response_unit: "m/s^2".into(),
                    force_unit: "N".into(),
                    response_factor: 1.,
                    force_factor: 1.,
                    coherence: vec![Some(0.99); frequencies.len()],
                    force_axis: Some(2),
                    mass_warning: String::new(),
                },
            });
        }
        let runtime = Runtime::start_three_plot_analysis();
        let mut state = ModalViewState {
            rows,
            driving_index: 0,
            reference_axis: Some(2),
            left_tab: ModalLeftTab::Identify,
            right_top_tab: ModalVisualTab::Stability,
            ..Default::default()
        };
        state.identification.driver = Some("P0".into());
        state.identification.force_confirmed = true;
        state.identification.driver_confirmed = true;
        let request = state.confirmed_modal_request(&runtime.snapshot()).unwrap();
        runtime.request(Request::Modal { request });
        let wait_idle = |ready: &dyn Fn(&Snapshot) -> bool| {
            let start = std::time::Instant::now();
            loop {
                let snapshot = runtime.snapshot();
                if !snapshot.busy && ready(&snapshot) {
                    return snapshot;
                }
                assert!(start.elapsed() < std::time::Duration::from_secs(10),
                    "timeout: {} {:?}", snapshot.status, snapshot.error);
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let identified = wait_idle(&|s| s.modal_result.is_some());
        state.sync_from_snapshot(&identified);
        let result = identified.modal_result.as_ref().unwrap();
        assert!(!result.poles.is_empty());
        assert!(result.modes.len() >= 2, "expected >=2 modes, got {}", result.modes.len());

        // Find two poles in the same frequency column to verify duplicate-column rejection.
        let mut duplicate_pair = None;
        for (i, a) in result.poles.iter().enumerate() {
            for (j, b) in result.poles.iter().enumerate().skip(i + 1) {
                if (b.frequency_hz / a.frequency_hz - 1.0).abs() < 0.001 {
                    duplicate_pair = Some((i, j));
                    break;
                }
            }
            if duplicate_pair.is_some() { break; }
        }
        let context = egui::Context::default();
        theme::apply_theme(&context, false);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1366., 768.));
        let mut status = None;
        let paint = |state: &mut ModalViewState, snapshot: &Snapshot, status: &mut Option<String>, events| {
            context.run(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    render_modal_page(ui, state, snapshot, &runtime, Palette::of(false), status);
                });
            })
        };
        let position = |output: &egui::FullOutput, label: &str| {
            output.shapes.iter().find_map(|shape| {
                let egui::Shape::Text(text) = &shape.shape else { return None };
                (text.galley.job.text == label).then(|| text.pos + text.galley.size() / 2.)
            })
        };
        if let Some((i, j)) = duplicate_pair {
            state.selected_pole_indices.clear();
            state.selected_pole_indices.insert(i);
            state.selected_pole_indices.insert(j);
            let out = paint(&mut state, &identified, &mut status, vec![]);
            let refit = position(&out, "拟合所选极点").expect("refit button");
            paint(&mut state, &identified, &mut status, vec![
                egui::Event::PointerMoved(refit),
                egui::Event::PointerButton { pos: refit, pressed: true, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
            ]);
            paint(&mut state, &identified, &mut status, vec![
                egui::Event::PointerButton { pos: refit, pressed: false, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
            ]);
            assert_eq!(status.as_deref(), Some("同一稳定列只选一个极点，请取消重复选择"));
        }

        // Now select a single pole and refit via the stabilization diagram button.
        let chosen = result.poles.iter().position(|p| p.stable).unwrap_or(0);
        state.selected_pole_indices.clear();
        state.selected_pole_indices.insert(chosen);
        status = None;
        let out = paint(&mut state, &identified, &mut status, vec![]);
        let refit = position(&out, "拟合所选极点").expect("refit button");
        paint(&mut state, &identified, &mut status, vec![
            egui::Event::PointerMoved(refit),
            egui::Event::PointerButton { pos: refit, pressed: true, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
        ]);
        paint(&mut state, &identified, &mut status, vec![
            egui::Event::PointerButton { pos: refit, pressed: false, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE },
        ]);
        let before_ptr = Arc::as_ptr(result) as usize;
        let refitted = wait_idle(&|s| s.modal_result.as_ref().is_some_and(|r| Arc::as_ptr(r) as usize != before_ptr));
        let new_result = refitted.modal_result.as_ref().unwrap();
        assert_eq!(new_result.modes.len(), 1);
        assert!(new_result.reconstructed.is_some());
    }
}
