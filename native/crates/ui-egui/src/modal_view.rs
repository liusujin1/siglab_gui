use crate::{
    dialogs,
    plot::format_eng,
    theme::{self, Palette},
};
use egui::{Color32, Pos2, Rect, Sense, Stroke, Vec2};
use egui_plot::{Corner, Legend, Line, LineStyle, MarkerShape, Plot, PlotPoints, Points};
use num_complex::Complex64;
use std::{collections::BTreeSet, f64::consts::{PI, TAU}, path::Path, sync::{Arc, Weak}};
use vna_core::{
    modal::{
        candidates::{Method as CandidateMethod, Request as CandidateRequest, Settings as CandidateSettings},
        shape::{self, Camera, Shape},
        Measurement, Request as ModalRequest, Settings as ModalSettings,
    },
    Error, Result,
};
use vna_formats::{
    modal::{Document as ModalDocument, PreviewPlayback, PreviewResult, PreviewViews, ReferenceGroup, ResponseQuantity, SingleFrequencyPreview},
    point_map::{self, Row as GeometryPoint},
    project::ModalDraft,
};
use vna_ui::runtime::{Request, Runtime, Snapshot};

const AMPLITUDE_PER_GAIN: f64 = 0.2 / 3.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModalVisualTab {
    Shape3D,
    Candidates,
    Stability,
    AutoMac,
    Reconstruction,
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
    pub lines: Vec<[String; 2]>,
    pub edge_a: String,
    pub edge_b: String,
    pub selected_mode: usize,
    pub checked_modes_for_delete: BTreeSet<usize>,
    pub selected_pole_indices: BTreeSet<usize>,
    pub left_tab: ModalLeftTab,
    pub freq_tab_results: bool,
    pub right_top_tab: ModalVisualTab,
    pub split_right_view: bool,
    pub visual_tab: ModalVisualTab,
    pub recon_channel: usize,
    pub recon_phase: bool,
    recon_quantity: ResponseQuantity,
    pub preview_shape: Option<Shape>,
    pub camera: Camera,
    skeleton: Option<Shape>,
    skeleton_camera: Option<Camera>,
    showing_skeleton: bool,
    has_mode_camera: bool,
    geometry_points: Vec<GeometryPoint>,
    single_frequency: Option<SingleFrequencyPreview>,
    preview_result: Option<PreviewResult>,
    last_document: Option<Weak<ModalDocument>>,
    pending_identification: Option<ModalRequest>,
    fit_stale: bool,
    candidates_stale: bool,
    local_stale: bool,
    last_candidates: Option<Weak<vna_core::modal::candidates::SearchResult>>,
    pub playing: bool,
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
        Self {
            rows: Vec::new(),
            driving_index: 0,
            reference_axis: None,
            settings: ModalSettings::default(),
            candidate_settings: CandidateSettings::default(),
            target_freq_hz: 20.0,
            lines: Vec::new(),
            edge_a: String::new(),
            edge_b: String::new(),
            selected_mode: 0,
            checked_modes_for_delete: BTreeSet::new(),
            selected_pole_indices: BTreeSet::new(),
            left_tab: ModalLeftTab::Control,
            freq_tab_results: false,
            right_top_tab: ModalVisualTab::Reconstruction,
            split_right_view: true,
            visual_tab: ModalVisualTab::Shape3D,
            recon_channel: 0,
            recon_phase: false,
            recon_quantity: ResponseQuantity::Acceleration,
            preview_shape: None,
            camera: Camera {
                center: [0.0; 3],
                distance: 4.0,
                azimuth: -38.0,
                elevation: 26.0,
                fov: 45.0,
                pan: [0.0; 2],
                zoom: 1.0,
                legacy_projection: false,
            },
            skeleton: None,
            skeleton_camera: None,
            showing_skeleton: true,
            has_mode_camera: false,
            geometry_points: Vec::new(),
            single_frequency: None,
            preview_result: None,
            last_document: None,
            pending_identification: None,
            fit_stale: false,
            candidates_stale: false,
            local_stale: false,
            last_candidates: None,
            playing: true,
            phase: 0.0,
            speed: 1.0,
            amplitude: PreviewPlayback::default().gain,
            gif_frames: PreviewPlayback::default().gif_frames,
            show_undeformed: true,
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
        self.camera = Camera::fit_animation(&demo, self.amplitude * AMPLITUDE_PER_GAIN);
        self.has_mode_camera = true;
        self.preview_shape = Some(demo);
        self.showing_skeleton = false;
        self.playing = true;
        self.visual_tab = ModalVisualTab::Shape3D;
    }

    pub fn load_from_workspace(&mut self, snapshot: &Snapshot) -> usize {
        let measurements = vna_ui::modal_inputs::workspace_measurements(&snapshot.workspace.curves);
        if measurements.is_empty() { return 0; }
        self.rows = measurements.into_iter().map(|measurement| ModalRow { enabled: true, measurement }).collect();
        self.driving_index = 0;
        self.reference_axis = None;
        self.lines.clear();
        self.geometry_points.clear();
        self.reset_preview();
        self.mark_input_changed();
        self.rebuild_skeleton(true);
        self.rows.len()
    }

    fn measurements(&self) -> (Vec<Measurement>, Vec<bool>) {
        self.rows.iter().map(|row| (row.measurement.clone(), row.enabled)).unzip()
    }

    fn reference_group(&self) -> ReferenceGroup<'_> {
        ReferenceGroup::new(self.rows.iter().map(|row| (&row.measurement, row.enabled)),
            self.driving_index, self.reference_axis)
    }

    fn set_reference_axis(&mut self, axis: usize) {
        self.reference_axis = Some(axis);
        let previous_point = self.rows.get(self.driving_index).map(|row| &row.measurement.point);
        if let Some(index) = self.rows.iter().position(|row| {
            row.enabled && row.measurement.axis == axis
                && row.measurement.force_axis.map_or(true, |force| force == axis)
                && previous_point.is_some_and(|point| point.eq_ignore_ascii_case(&row.measurement.point))
        }) {
            self.driving_index = index;
        }
        self.candidates_stale = true;
        self.mark_fit_changed();
    }

    fn active_modal_request(&self) -> Option<ModalRequest> {
        self.reference_group().identification_request(&self.settings)
    }

    fn reset_preview(&mut self) {
        self.preview_shape = None;
        self.skeleton = None;
        self.skeleton_camera = None;
        self.has_mode_camera = false;
        self.single_frequency = None;
        self.preview_result = None;
        self.showing_skeleton = true;
    }

    fn mark_input_changed(&mut self) {
        self.candidates_stale = true;
        self.mark_fit_changed();
        self.drop_preview();
    }

    fn mark_fit_changed(&mut self) {
        self.fit_stale = true;
        self.local_stale = true;
        self.pending_identification = None;
        self.checked_modes_for_delete.clear();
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
    }

    fn set_target_frequency(&mut self, frequency: f64) {
        if self.target_freq_hz == frequency { return; }
        self.target_freq_hz = frequency;
        self.local_stale = true;
        if self.single_frequency.is_some() || matches!(self.preview_result, Some(PreviewResult::Local)) {
            self.drop_preview();
        }
    }

    fn candidate_request(&self) -> CandidateRequest {
        self.reference_group().candidate_request(&self.settings, &self.candidate_settings)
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
        if self.rows.is_empty() && self.geometry_points.is_empty() { return None; }
        let (measurements, included) = self.measurements();
        Some(ModalDraft {
            measurements, included, driving: self.driving_index, reference_axis: self.reference_axis,
            settings: self.settings.clone(),
            candidate_settings: self.candidate_settings.clone(),
            lines: self.lines.iter().map(|[a, b]| format!("{a}\t{b}")).collect::<Vec<_>>().join("\n"),
            camera: None,
            preview_views: PreviewViews {
                skeleton: self.skeleton_camera.clone(),
                mode_shape: self.has_mode_camera.then(|| self.camera.clone()),
                mode_selected: !self.showing_skeleton,
                playback: Some(self.playback()),
                single_frequency: self.single_frequency.clone(),
                result_selection: self.preview_result.filter(|source| match source {
                    PreviewResult::Fitted(_) => !self.fit_stale,
                    PreviewResult::Local => !self.local_stale,
                }),
                playback_speed: Some(self.speed),
                show_labels: Some(self.show_labels),
            },
            local_frequency_hz: Some(self.target_freq_hz),
            geometry_points: self.geometry_points.clone(),
        })
    }

    pub fn restore_project(&mut self, draft: Option<&ModalDraft>, snapshot: &Snapshot) {
        *self = Self::default();
        let Some(draft) = draft else { return };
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
            &draft.geometry_points, &draft.preview_views, draft.camera.as_ref(), snapshot,
        );
    }

    fn restore(
        &mut self, measurements: &[Measurement], included: &[bool], driving: usize, reference_axis: Option<usize>,
        settings: &ModalSettings, candidates: &CandidateSettings, local_frequency: Option<f64>,
        lines: Vec<[String; 2]>, geometry: &[GeometryPoint], views: &PreviewViews,
        legacy_camera: Option<&Camera>, snapshot: &Snapshot,
    ) {
        self.reset_preview();
        self.rows = measurements.iter().cloned().zip(included.iter().copied())
            .map(|(measurement, enabled)| ModalRow { measurement, enabled }).collect();
        self.driving_index = driving;
        self.reference_axis = reference_axis;
        self.settings = settings.clone();
        self.candidate_settings = candidates.clone();
        self.target_freq_hz = local_frequency.unwrap_or(20.);
        self.lines = lines;
        self.geometry_points = geometry.to_vec();
        self.selected_mode = 0;
        self.checked_modes_for_delete.clear();
        self.selected_pole_indices.clear();
        self.pending_identification = None;
        self.visual_tab = ModalVisualTab::Shape3D;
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
            self.single_frequency = Some(preview.clone());
            Some(preview.shape.clone())
        } else {
            let default = if snapshot.modal_local.is_some() { PreviewResult::Local } else { PreviewResult::Fitted(0) };
            let selection = views.result_selection.unwrap_or(default);
            let shape = self.result_shape(snapshot, selection);
            if shape.is_some() {
                self.preview_result = Some(selection);
                if let PreviewResult::Fitted(index) = selection {
                    self.selected_mode = index;
                }
            }
            shape
        };
        if let Some(shape) = &self.preview_shape {
            self.camera = views.mode_shape.clone().or_else(|| legacy_camera.cloned().filter(|_| views.mode_selected))
                .unwrap_or_else(|| Camera::fit_animation(shape, self.display_amplitude()));
            self.has_mode_camera = true;
        }
        self.showing_skeleton = self.preview_shape.is_none() || (!views.mode_selected && self.skeleton.is_some());
        self.last_local_ptr = snapshot.modal_local.as_ref().map_or(0, |result| Arc::as_ptr(result) as usize);
        self.last_result_ptr = snapshot.modal_result.as_ref().map_or(0, |result| Arc::as_ptr(result) as usize);
        self.fit_stale = snapshot.modal_result.as_ref().is_some_and(|result| result.is_historical());
        self.last_candidates = snapshot.modal_candidates.as_ref().map(Arc::downgrade);
    }

    fn display_amplitude(&self) -> f64 {
        self.amplitude * self.single_frequency.as_ref()
            .map_or(AMPLITUDE_PER_GAIN, SingleFrequencyPreview::amplitude_per_gain)
    }

    fn result_shape(&self, snapshot: &Snapshot, source: PreviewResult) -> Option<Shape> {
        let lines = |input: &vna_core::modal::Input| {
            let points: BTreeSet<_> = input.measurements.iter().map(|measurement| measurement.point.to_uppercase()).collect();
            self.lines.iter().filter(|[a, b]| points.contains(&a.to_uppercase()) && points.contains(&b.to_uppercase()))
                .cloned().collect::<Vec<_>>()
        };
        match source {
            PreviewResult::Local => {
                let input = snapshot.modal_local_input.as_deref()?;
                Shape::from_local(input, snapshot.modal_local.as_deref()?, &lines(input)).ok()
            }
            PreviewResult::Fitted(index) => {
                let input = snapshot.modal_input.as_deref()?;
                let mode = snapshot.modal_result.as_ref()?.modes.get(index)?;
                Shape::from_mode(input, mode, &lines(input)).ok()
            }
        }
    }

    fn refresh_preview_lines(&mut self, snapshot: &Snapshot) {
        if let Some(preview) = &mut self.single_frequency {
            let points = &preview.shape.points;
            let index = |name: &str| points.iter().position(|point| point.label.eq_ignore_ascii_case(name));
            let mut edges = BTreeSet::new();
            preview.shape.lines = self.lines.iter().filter_map(|[left, right]| {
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

    fn export_scene(&self) -> Option<vna_ui::ModalShapeScene> {
        let (shape, camera) = if self.showing_skeleton {
            (self.skeleton.as_ref()?, self.skeleton_camera.as_ref()?)
        } else {
            (self.preview_shape.as_ref()?, &self.camera)
        };
        Some(vna_ui::ModalShapeScene {
            shape: shape.clone(), camera: camera.clone(),
            amplitude: if self.showing_skeleton { 0. } else { self.display_amplitude() },
            original: self.show_undeformed && !self.showing_skeleton,
            labels: self.show_labels,
        })
    }

    fn can_export_gif(&self) -> bool {
        !self.showing_skeleton && self.preview_shape.is_some()
            && match self.preview_result {
                Some(PreviewResult::Fitted(_)) => !self.fit_stale,
                Some(PreviewResult::Local) => !self.local_stale,
                None => !self.single_frequency.as_ref().is_some_and(|preview| preview.historical_fit.is_some()),
            }
    }

    fn build_skeleton(&self) -> Result<Shape> {
        let rows = self.rows.iter().map(|row| (row.measurement.point.as_str(), row.measurement.coordinates, row.enabled));
        Shape::from_skeleton_with_geometry(&[], &[], rows.chain(self.geometry()), &self.lines)
    }

    pub fn rebuild_skeleton(&mut self, auto_fill_lines: bool) {
        if let Ok(skel) = self.build_skeleton() {
            if auto_fill_lines {
                if let Ok(auto) = shape::infer_lines(&skel) {
                    for edge in auto {
                        if !self.lines.contains(&edge) && !self.lines.contains(&[edge[1].clone(), edge[0].clone()]) {
                            self.lines.push(edge);
                        }
                    }
                }
            }
            let updated = if auto_fill_lines { self.build_skeleton() } else { Ok(skel) };
            if let Ok(skeleton) = updated {
                self.skeleton_camera.get_or_insert_with(|| Camera::fit(&skeleton));
                self.skeleton = Some(skeleton);
            }
        } else {
            self.skeleton = None;
        }
    }

    pub fn sync_from_snapshot(&mut self, snapshot: &Snapshot) {
        if let Some(document) = &snapshot.modal_document {
            let identity = Arc::downgrade(document);
            if !self.last_document.as_ref().is_some_and(|previous| previous.ptr_eq(&identity)) {
                *self = Self::default();
                self.restore(
                    &document.measurements, &document.included, document.driving, document.reference_axis, &document.settings,
                    &document.candidate_settings, document.local_frequency_hz, document.lines.clone(),
                    &document.geometry_points, &document.preview_views, document.camera.as_ref(), snapshot,
                );
                self.last_document = Some(identity);
            }
        }
        let ptr = snapshot.modal_result.as_ref().map_or(0, |r| Arc::as_ptr(r) as usize);
        if ptr != self.last_result_ptr {
            self.last_result_ptr = ptr;
            self.fit_stale = snapshot.modal_result.as_ref().is_some_and(|result| result.is_historical());
            self.selected_mode = 0;
            self.checked_modes_for_delete.clear();
            self.selected_pole_indices.clear();
            if ptr != 0 {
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
                self.visual_tab = ModalVisualTab::Shape3D;
            } else if matches!(self.preview_result, Some(PreviewResult::Local)) {
                self.drop_preview();
            }
        }
        if let Some(result) = &snapshot.modal_candidates {
            let identity = Arc::downgrade(result);
            if !self.last_candidates.as_ref().is_some_and(|old| old.ptr_eq(&identity)) {
                self.candidates_stale = result.stale;
                if !result.stale {
                    self.right_top_tab = ModalVisualTab::Candidates;
                    self.visual_tab = ModalVisualTab::Candidates;
                    if let Some(first) = result.candidates.first() {
                        self.set_target_frequency(first.frequency_hz);
                    }
                }
            }
            self.last_candidates = Some(identity);
        } else {
            self.last_candidates = None;
        }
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

    fn set_result_shape(&mut self, shape: Shape, source: PreviewResult) {
        self.single_frequency = None;
        self.preview_result = Some(source);
        if !self.has_mode_camera {
            self.camera = Camera::fit_animation(&shape, self.display_amplitude());
            self.has_mode_camera = true;
        }
        self.preview_shape = Some(shape);
        self.showing_skeleton = false;
    }

    fn load_mapping(&mut self, path: &Path, snapshot: &Snapshot) -> Result<(usize, usize)> {
        let (geometry, bound): (Vec<_>, Vec<_>) = point_map::load(path)?.into_iter().partition(GeometryPoint::is_geometry_only);
        let workspace = vna_ui::modal_inputs::workspace_measurements(&snapshot.workspace.curves);
        let existing;
        let sources = if workspace.iter().any(|measurement| measurement.response_key.starts_with("ai")) {
            &workspace
        } else {
            existing = self.measurements().0;
            &existing
        };
        let (measurements, included, _) = point_map::bind(&bound, sources)?;
        if measurements.len() > 256 {
            return Err(Error::Invalid("模态识别最多支持 256 条测点响应".into()));
        }
        let previous_driver = self.rows.get(self.driving_index).map(|row| &row.measurement);
        let driving = measurements.iter().enumerate().position(|(index, measurement)| included[index]
            && previous_driver.is_some_and(|previous| previous.file_name == measurement.file_name
                && previous.force_key == measurement.force_key && previous.response_key == measurement.response_key
                && previous.axis == measurement.axis))
            .or_else(|| included.iter().position(|&enabled| enabled)).unwrap_or(0);
        let points: BTreeSet<_> = measurements.iter().map(|measurement| measurement.point.to_uppercase())
            .chain(geometry.iter().map(|point| point.point.to_uppercase())).collect();
        let mut lines = self.lines.clone();
        lines.retain(|line| line.iter().all(|point| points.contains(&point.to_uppercase())));
        if included.iter().any(|&enabled| enabled) || geometry.iter().any(|point| point.enabled) {
            Shape::from_skeleton_with_geometry(&measurements, &included,
                geometry.iter().map(|point| (point.point.as_str(), point.coordinates, point.enabled)), &lines)?;
        }
        self.rows = measurements.into_iter().zip(included)
            .map(|(measurement, enabled)| ModalRow { measurement, enabled }).collect();
        self.geometry_points = geometry;
        self.driving_index = driving;
        self.lines = lines;
        self.reset_preview();
        self.mark_input_changed();
        self.rebuild_skeleton(true);
        Ok((self.rows.len(), self.geometry_points.len()))
    }
}

fn displacement_color(ratio: f64, dark: bool) -> Color32 {
    let t = ratio.clamp(0.0, 1.0) as f32;
    if dark {
        if t < 0.5 {
            let k = t * 2.0;
            Color32::from_rgb(
                (58.0 + (245.0 - 58.0) * k) as u8,
                (180.0 + (215.0 - 180.0) * k) as u8,
                (196.0 + (66.0 - 196.0) * k) as u8,
            )
        } else {
            let k = (t - 0.5) * 2.0;
            Color32::from_rgb(
                (245.0 + (240.0 - 245.0) * k) as u8,
                (215.0 + (78.0 - 215.0) * k) as u8,
                (66.0 + (98.0 - 66.0) * k) as u8,
            )
        }
    } else if t < 0.5 {
        let k = t * 2.0;
        Color32::from_rgb(
            (15.0 + (205.0 - 15.0) * k) as u8,
            (107.0 + (140.0 - 107.0) * k) as u8,
            (120.0 + (32.0 - 120.0) * k) as u8,
        )
    } else {
        let k = (t - 0.5) * 2.0;
        Color32::from_rgb(
            (205.0 + (196.0 - 205.0) * k) as u8,
            (140.0 + (45.0 - 140.0) * k) as u8,
            (32.0 + (68.0 - 32.0) * k) as u8,
        )
    }
}

fn render_3d_canvas(ui: &mut egui::Ui, state: &mut ModalViewState, p: Palette, height: f32) {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::click_and_drag());
    let painter = ui.painter_at(rect);

    painter.rect_filled(rect, 6.0, p.plot_bg);
    painter.rect_stroke(rect, 6.0, Stroke::new(1.0, p.border));

    let grid_color = if p.dark {
        Color32::from_rgba_unmultiplied(120, 160, 180, 16)
    } else {
        Color32::from_rgba_unmultiplied(15, 107, 120, 16)
    };
    let step = 40.0;
    let mut gx = rect.left() + step;
    while gx < rect.right() {
        painter.line_segment([Pos2::new(gx, rect.top()), Pos2::new(gx, rect.bottom())], Stroke::new(1.0, grid_color));
        gx += step;
    }
    let mut gy = rect.top() + step;
    while gy < rect.bottom() {
        painter.line_segment([Pos2::new(rect.left(), gy), Pos2::new(rect.right(), gy)], Stroke::new(1.0, grid_color));
        gy += step;
    }

    let amplitude = state.display_amplitude();
    let camera = if state.showing_skeleton {
        state.skeleton_camera.as_mut().unwrap_or(&mut state.camera)
    } else { &mut state.camera };
    if response.dragged_by(egui::PointerButton::Primary) {
        let d = response.drag_delta();
        camera.azimuth = (camera.azimuth - d.x as f64 * 0.55) % 360.0;
        camera.elevation = (camera.elevation + d.y as f64 * 0.45).clamp(-89.0, 89.0);
    }
    if response.dragged_by(egui::PointerButton::Secondary) || response.dragged_by(egui::PointerButton::Middle) {
        let d = response.drag_delta();
        camera.pan[0] += d.x as f64 / rect.width().max(1.0) as f64;
        camera.pan[1] += d.y as f64 / rect.height().max(1.0) as f64;
    }
    if response.hovered() {
        let scroll = ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta.y));
        if scroll.abs() > 0.1 {
            let factor = (1.0 + scroll as f64 * 0.002).clamp(0.7, 1.4);
            camera.zoom = (camera.zoom * factor).clamp(0.2, 8.0);
        }
    }

    let shape = if state.showing_skeleton { &state.skeleton } else { &state.preview_shape };
    let Some(shape) = shape else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "暂无三维骨架或振型",
            egui::FontId::proportional(14.0),
            p.muted_text,
        );
        return;
    };

    if state.playing && shape.frequency_hz > 0.0 {
        let dt = ui.input(|i| i.stable_dt) as f64;
        state.phase = (state.phase + dt * 2.0 * PI * 0.65 * state.speed) % (2.0 * PI);
        ui.ctx().request_repaint();
    }

    let w = rect.width() as f64;
    let h = rect.height() as f64;
    let to_screen = |pt: [f64; 2]| Pos2::new(rect.left() + pt[0] as f32, rect.top() + pt[1] as f32);

    let base_coords: Vec<[f64; 3]> = shape.points.iter().map(|pt| pt.coordinates).collect();
    if state.show_undeformed {
        if let Ok(proj) = camera.project(&base_coords, w, h) {
            let ghost_color = if p.dark {
                Color32::from_rgba_unmultiplied(130, 165, 180, 70)
            } else {
                Color32::from_rgba_unmultiplied(90, 120, 130, 80)
            };
            for &[a, b] in &shape.lines {
                if let (Some(pa), Some(pb)) = (proj.get(a).copied().flatten(), proj.get(b).copied().flatten()) {
                    painter.line_segment([to_screen(pa), to_screen(pb)], Stroke::new(1.2, ghost_color));
                }
            }
        }
    }

    let deformed = shape
        .positions(state.phase, amplitude)
        .unwrap_or_else(|_| base_coords.clone());
    let max_disp = shape.maximum_displacement().max(1e-12);
    let harmonic = Complex64::from_polar(1.0, state.phase);

    if let Ok(proj) = camera.project(&deformed, w, h) {
        for &[a, b] in &shape.lines {
            if let (Some(pa), Some(pb)) = (proj.get(a).copied().flatten(), proj.get(b).copied().flatten()) {
                let da = shape.points[a].displacement.iter().map(|c| (c * harmonic).re.abs()).fold(0.0, f64::hypot);
                let db = shape.points[b].displacement.iter().map(|c| (c * harmonic).re.abs()).fold(0.0, f64::hypot);
                let ratio = ((da + db) * 0.5 / max_disp).clamp(0.0, 1.0);
                let col = displacement_color(ratio, p.dark);
                painter.line_segment([to_screen(pa), to_screen(pb)], Stroke::new(2.6, col));
            }
        }
        for (i, pt) in shape.points.iter().enumerate() {
            if let Some(sp) = proj.get(i).copied().flatten() {
                let center = to_screen(sp);
                let d = pt.displacement.iter().map(|c| (c * harmonic).re.abs()).fold(0.0, f64::hypot);
                let ratio = (d / max_disp).clamp(0.0, 1.0);
                let col = displacement_color(ratio, p.dark);
                painter.circle_filled(center, 5.5, col);
                painter.circle_stroke(center, 5.5, Stroke::new(1.5, p.card_bg));
                if state.show_labels {
                    painter.text(
                        center + Vec2::new(8.0, -8.0),
                        egui::Align2::LEFT_BOTTOM,
                        &pt.label,
                        egui::FontId::proportional(11.5),
                        p.text,
                    );
                }
            }
        }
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
        legacy_projection: false,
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

    let hud = if shape.frequency_hz > 0.0 {
        format!(
            "{:.2} Hz · {:>3.0}° · {} 点 · {} 边",
            shape.frequency_hz,
            state.phase.to_degrees(),
            shape.points.len(),
            shape.lines.len()
        )
    } else {
        format!(
            "测点骨架 · {} 点 · {} 边",
            shape.points.len(),
            shape.lines.len()
        )
    };
    painter.text(
        Pos2::new(rect.left() + 12.0, rect.top() + 10.0),
        egui::Align2::LEFT_TOP,
        hud,
        egui::FontId::proportional(11.5),
        p.muted_text,
    );
}

fn render_candidate_indicator(
    ui: &mut egui::Ui,
    state: &ModalViewState,
    snapshot: &Snapshot,
    p: Palette,
    height: f32,
) {
    let Some(result) = &snapshot.modal_candidates else {
        ui.label("请先搜索模态候选。");
        return;
    };
    let stale = state.candidates_stale || result.stale;
    ui.label(if stale { "历史候选指标" } else { "候选指标（非正式模态）" });
    let indicator: Vec<_> = result.indicator_db.iter().map(|value| value.unwrap_or(f64::NAN)).collect();
    let segments = crate::plot::draw_segments(&result.frequency_hz, &indicator, [false, false], 3000);
    Plot::new("modal_candidate_indicator")
        .height((height - 25.).max(80.))
        .x_axis_label("频率 (Hz)").y_axis_label("候选指标 (dB)")
        .show(ui, |plot| {
            for points in segments {
                plot.line(Line::new(PlotPoints::new(points)).color(p.accent));
            }
            for candidate in &result.candidates {
                plot.vline(egui_plot::VLine::new(candidate.frequency_hz)
                    .color(p.warning).style(LineStyle::Dashed { length: 6. }));
            }
        });
}

fn render_stability_diagram(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    p: Palette,
    height: f32,
) {
    let Some(res) = &snapshot.modal_result else {
        ui.label(egui::RichText::new("执行联合识别后显示稳定图。").color(p.muted_text));
        return;
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(format!("总极点 {} · 稳定极点 {} · 已勾选 {}",
            res.poles.len(),
            res.poles.iter().filter(|pole| pole.stable).count(),
            state.selected_pole_indices.len()
        )).color(p.muted_text));
        ui.add_enabled_ui(!snapshot.busy && !state.fit_stale && !state.selected_pole_indices.is_empty(), |ui| {
            if theme::primary_button(ui, "按选中极点手动拟合", p).clicked() {
                if let Some(mut req) = state.active_modal_request() {
                    let poles: Vec<_> = state
                        .selected_pole_indices
                        .iter()
                        .filter_map(|&idx| res.poles.get(idx).cloned())
                        .collect();
                    req.selected_poles = Some(poles);
                    state.pending_identification = Some(req);
                }
            }
            if ui.small_button("清空勾选").clicked() {
                state.selected_pole_indices.clear();
            }
        });
    });
    ui.add_space(4.0);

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

    let mut clicked: Option<[f64; 2]> = None;
    Plot::new("modal_stability_plot")
        .height((height - 40.0).max(240.0))
        .x_axis_label("频率 (Hz)")
        .y_axis_label("模型阶次")
        .legend(Legend::default().position(Corner::RightTop))
        .show(ui, |plot_ui| {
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
            if plot_ui.response().clicked() {
                if let Some(pos) = plot_ui.pointer_coordinate() {
                    clicked = Some([pos.x, pos.y]);
                }
            }
        });

    if let Some([fx, oy]) = clicked.filter(|_| !snapshot.busy && !state.fit_stale) {
        if let Some((best_idx, _)) = res.poles.iter().enumerate().min_by(|(_, a), (_, b)| {
            let da = ((a.frequency_hz - fx) / fx.abs().max(1.0)).hypot((a.order as f64 - oy) * 0.05);
            let db = ((b.frequency_hz - fx) / fx.abs().max(1.0)).hypot((b.order as f64 - oy) * 0.05);
            da.total_cmp(&db)
        }) {
            if !state.selected_pole_indices.remove(&best_idx) {
                state.selected_pole_indices.insert(best_idx);
            }
        }
    }
}

fn render_automac_heatmap(ui: &mut egui::Ui, snapshot: &Snapshot, p: Palette, height: f32) {
    let Some(res) = &snapshot.modal_result else {
        ui.label(egui::RichText::new("执行模态识别后将在此显示 AutoMAC 相关矩阵热力图。").color(p.muted_text));
        return;
    };
    let n = res.automac.len();
    if n == 0 {
        ui.label(egui::RichText::new("当前无拟合模态，AutoMAC 为空。").color(p.muted_text));
        return;
    }

    let side = height.min(ui.available_width() - 40.0).clamp(200.0, 520.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(side + 40.0, side + 40.0), Sense::hover());
    let painter = ui.painter_at(rect);
    let grid_rect = Rect::from_min_size(Pos2::new(rect.left() + 34.0, rect.top() + 26.0), Vec2::splat(side));
    let cell = side / n as f32;

    for i in 0..n {
        let label = format!("M{}", i + 1);
        painter.text(
            Pos2::new(grid_rect.left() + (i as f32 + 0.5) * cell, grid_rect.top() - 10.0),
            egui::Align2::CENTER_CENTER,
            &label,
            egui::FontId::proportional(11.0),
            p.muted_text,
        );
        painter.text(
            Pos2::new(grid_rect.left() - 16.0, grid_rect.top() + (i as f32 + 0.5) * cell),
            egui::Align2::CENTER_CENTER,
            &label,
            egui::FontId::proportional(11.0),
            p.muted_text,
        );
        for j in 0..n {
            let val = res.automac[i].get(j).copied().unwrap_or(0.0).clamp(0.0, 1.0);
            let cr = Rect::from_min_size(
                Pos2::new(grid_rect.left() + j as f32 * cell, grid_rect.top() + i as f32 * cell),
                Vec2::splat(cell),
            );
            let t = val as f32;
            let fill = Color32::from_rgb(
                (235.0 - 220.0 * t) as u8,
                (242.0 - 135.0 * t) as u8,
                (245.0 - 125.0 * t) as u8,
            );
            painter.rect_filled(cr.shrink(1.0), 3.0, fill);
            let off_diag_warn = i != j && val >= 0.25;
            let stroke = if off_diag_warn {
                Stroke::new(2.0, p.danger)
            } else {
                Stroke::new(0.8, p.border)
            };
            painter.rect_stroke(cr.shrink(1.0), 3.0, stroke);
            if cell >= 28.0 {
                let txt_col = if t > 0.55 { Color32::WHITE } else { Color32::from_rgb(20, 35, 42) };
                painter.text(
                    cr.center(),
                    egui::Align2::CENTER_CENTER,
                    format!("{val:.2}"),
                    egui::FontId::proportional((cell * 0.28).clamp(9.0, 13.0)),
                    txt_col,
                );
            }
        }
    }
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
        ui.label(egui::RichText::new("执行模态识别后将在此对比实测与重构 FRF。").color(p.muted_text));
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
        ui.selectable_value(&mut state.recon_phase, false, "幅值 (dB)");
        ui.selectable_value(&mut state.recon_phase, true, "相位 (°)");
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
    ui.add_space(4.0);

    let eval_y = |f: f64, c: Complex64, phase_mode: bool| -> f64 {
        let c = state.recon_quantity.convert(f, c);
        if phase_mode {
            c.arg().to_degrees()
        } else {
            20.0 * c.norm().max(1e-20).log10()
        }
    };
    let ch = state.recon_channel;
    let meas_pts: Vec<[f64; 2]> = res
        .frequency_hz
        .iter()
        .zip(&res.measured)
        .map(|(&f, row)| [f, eval_y(f, row[ch], state.recon_phase)])
        .collect();
    let recon_pts: Vec<[f64; 2]> = res
        .reconstructed
        .as_ref()
        .map(|rec| {
            res.frequency_hz
                .iter()
                .zip(rec)
                .map(|(&f, row)| [f, eval_y(f, row[ch], state.recon_phase)])
                .collect()
        })
        .unwrap_or_default();

    Plot::new("modal_recon_plot")
        .height((height - 40.0).max(240.0))
        .x_axis_label("频率 (Hz)")
        .y_axis_label(if state.recon_phase { "相位 (°)".into() } else { format!("幅值 (dB re 1 {})", state.recon_quantity.unit()) })
        .legend(Legend::default().position(Corner::RightTop))
        .show(ui, |plot_ui| {
            plot_ui.line(Line::new(PlotPoints::new(meas_pts)).name("实测 FRF").color(p.accent).width(1.9));
            if !recon_pts.is_empty() {
                plot_ui.line(
                    Line::new(PlotPoints::new(recon_pts))
                        .name("模态重构 FRF")
                        .color(p.danger)
                        .style(LineStyle::Dashed { length: 7.0 })
                        .width(1.8),
                );
            }
        });
}

fn render_fit_settings(ui: &mut egui::Ui, state: &mut ModalViewState) {
    let mut changed = false;
    ui.menu_button("拟合质量参数", |ui| {
        let settings = &mut state.settings;
        for (label, value, low, high) in [
            ("频率稳定容差", &mut settings.frequency_tolerance, 0.000001, 0.999999),
            ("阻尼稳定容差", &mut settings.damping_tolerance, 0.000001, 0.999999),
            ("振型 MAC 下限", &mut settings.mac_tolerance, 0.000001, 1.),
            ("拟合误差上限", &mut settings.maximum_fit_error, 0.000001, 0.999999),
            ("振型复杂度上限", &mut settings.maximum_complexity, 0.000001, 0.999999),
        ] {
            ui.horizontal(|ui| {
                ui.label(label);
                changed |= ui.add(egui::DragValue::new(value).speed(0.001).clamp_range(low..=high)).changed();
            });
        }
    });
    if changed { state.mark_fit_changed(); }

    let before = state.candidate_settings.clone();
    ui.menu_button("候选搜索参数", |ui| {
        let settings = &mut state.candidate_settings;
        for (label, value, limit) in [
            ("峰值突出度 dB", &mut settings.prominence_db, 100.),
            ("最小间距 Hz", &mut settings.minimum_spacing_hz, 50000.),
            ("相对间距", &mut settings.relative_spacing, 1.),
            ("分段宽度 Hz", &mut settings.band_width_hz, 50000.),
            ("分段重叠比例", &mut settings.band_overlap, 0.7999),
        ] {
            ui.horizontal(|ui| {
                ui.label(label);
                ui.add(egui::DragValue::new(value).speed(0.01).clamp_range(0.0..=limit));
            });
        }
        ui.horizontal(|ui| {
            ui.label("候选数量");
            ui.add(egui::DragValue::new(&mut settings.maximum_candidates).clamp_range(1..=200));
        });
        ui.horizontal(|ui| {
            ui.label("极点最大阶次");
            if ui.add(egui::DragValue::new(&mut settings.maximum_order).speed(2).clamp_range(6..=40)).changed() {
                settings.maximum_order -= settings.maximum_order % 2;
            }
        });
        ui.horizontal(|ui| {
            ui.label("稳定阶数");
            ui.add(egui::DragValue::new(&mut settings.stable_orders).clamp_range(3..=10));
        });
        for (label, value) in [
            ("频率稳定容差", &mut settings.frequency_tolerance),
            ("阻尼稳定容差", &mut settings.damping_tolerance),
        ] {
            ui.horizontal(|ui| {
                ui.label(label);
                ui.add(egui::DragValue::new(value).speed(0.001).clamp_range(0.000001..=0.999999));
            });
        }
    });
    state.candidates_stale |= before != state.candidate_settings;
    if ui.button("恢复算法默认值").on_hover_text("恢复候选搜索和拟合参数，保留测点标定、驱动点和分析频段").clicked() {
        state.reset_algorithm_settings();
    }
}

pub fn render_modal_page(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    if snapshot.busy || (state.fit_stale && snapshot.modal_result.is_some()) {
        ui.horizontal_wrapped(|ui| {
            if snapshot.busy {
                ui.spinner();
                ui.label(&snapshot.status);
                if ui.button("取消").clicked() {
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
    let left_w = (total_w * 0.39).clamp(240.0, 440.0).min(total_w * 0.46);

    ui.horizontal_top(|ui| {
        // LEFT PANE (matches py_vi_p2.png: Top Tabs 控制区|测点表|连线表|识别设置 + Bottom 频率区)
        ui.allocate_ui_with_layout(egui::vec2(left_w, avail_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::ScrollArea::both().id_source("modal_left_scroll")
                .max_width(left_w).max_height(avail_h)
                .auto_shrink([false, false]).show(ui, |ui| {
                // Zone 1: 控制区 | 测点表 | 连线表 | 识别设置
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if theme::tab_button(ui, state.left_tab == ModalLeftTab::Control, "控制区", p).clicked() {
                        state.left_tab = ModalLeftTab::Control;
                    }
                    if theme::tab_button(ui, state.left_tab == ModalLeftTab::Points, "测点表", p).clicked() {
                        state.left_tab = ModalLeftTab::Points;
                    }
                    if theme::tab_button(ui, state.left_tab == ModalLeftTab::Lines, "连线表", p).clicked() {
                        state.left_tab = ModalLeftTab::Lines;
                    }
                    if theme::tab_button(ui, state.left_tab == ModalLeftTab::Identify, "识别设置", p).clicked() {
                        state.left_tab = ModalLeftTab::Identify;
                    }
                });
                theme::group_box_frame(p).show(ui, |ui| {
                    match state.left_tab {
                        ModalLeftTab::Control => {
                            ui.columns(3, |cols| {
                                if cols[0].add_enabled(!snapshot.busy, egui::Button::new(egui::RichText::new("从工作区载入").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                                    let count = state.load_from_workspace(snapshot);
                                    *status_toast = Some(if count > 0 {
                                        format!("已从曲线工作区载入 {count} 条复数 FRF")
                                    } else {
                                        "当前曲线工作区没有复数 FRF，可先在分析页加入 FRF 或加载演示振型".into()
                                    });
                                }
                                if cols[1].add_enabled(!snapshot.busy, egui::Button::new("加载 3D 演示").min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                                    state.load_demo_plate();
                                    state.fit_stale = true;
                                    state.candidates_stale = true;
                                    state.local_stale = true;
                                    *status_toast = Some("已加载 5×3 悬臂板复数模态演示".into());
                                }
                                if cols[2].add_enabled(!snapshot.busy && !state.rows.is_empty(), egui::Button::new(egui::RichText::new("删除禁用").color(egui::Color32::WHITE).strong()).fill(p.danger).min_size(egui::vec2(cols[2].available_width(), 24.0))).clicked() {
                                    state.rows.retain(|r| r.enabled);
                                    state.mark_input_changed();
                                    state.rebuild_skeleton(false);
                                }
                            });
                            ui.add_space(4.0);
                            ui.columns(3, |cols| {
                                if cols[0].add_enabled(!snapshot.busy, egui::Button::new("导入映射表").min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                                    if let Some(path) = dialogs::open_file("导入测点映射", &[("CSV/Excel (*.csv;*.xlsx)", "*.csv;*.xlsx")]) {
                                        *status_toast = Some(match state.load_mapping(&path, snapshot) {
                                            Ok((mapped, geometry)) => format!("已绑定 {mapped} 条 FRF，保留 {geometry} 个骨架测点"),
                                            Err(error) => format!("导入映射表失败：{error}"),
                                        });
                                    }
                                }
                                if cols[1].add_enabled(!state.rows.is_empty() || !state.geometry_points.is_empty(), egui::Button::new("导出映射表").min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                                    if let Some(path) = dialogs::save_file("导出测点映射", "point_map.csv", "csv", &[("CSV (*.csv)", "*.csv"), ("Excel (*.xlsx)", "*.xlsx")]) {
                                        let (ms, inc) = state.measurements();
                                        let res = point_map::from_measurements(&ms, &inc).and_then(|mut rows| {
                                            rows.extend(state.geometry_points.iter().cloned());
                                            point_map::save(&path, &rows)
                                        });
                                        *status_toast = Some(match res {
                                            Ok(()) => format!("已导出映射表：{}", path.display()),
                                            Err(e) => format!("导出失败：{e}"),
                                        });
                                    }
                                }
                                if cols[2].add_enabled(!snapshot.busy && (!state.rows.is_empty() || !state.geometry_points.is_empty()), egui::Button::new("清空").min_size(egui::vec2(cols[2].available_width(), 24.0))).clicked() {
                                    state.rows.clear();
                                    state.geometry_points.clear();
                                    state.lines.clear();
                                    state.preview_shape = None;
                                    state.skeleton = None;
                                    state.mark_input_changed();
                                }
                            });
                            ui.add_space(4.0);
                            ui.columns(3, |cols| {
                                if cols[0].add_sized([cols[0].available_width(), 24.0], egui::Button::new("导入模态会话")).clicked() {
                                    if let Some(path) = dialogs::open_file("打开模态会话", dialogs::MODAL_FILTERS) {
                                        runtime.request(Request::LoadModalSession { path });
                                    }
                                }
                                if cols[1].add_enabled(!snapshot.busy && (!state.rows.is_empty() || !state.geometry_points.is_empty()),
                                    egui::Button::new("导出模态会话").min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                                    if let Some(path) = dialogs::save_file("保存模态会话", "modal-session.vnamodal", "vnamodal", dialogs::MODAL_FILTERS) {
                                        if let Some(draft) = state.for_project() {
                                            runtime.request(Request::SaveModalSession { path, draft, lines: state.lines.clone() });
                                        }
                                    }
                                }
                                if cols[2].add_enabled(!snapshot.busy && !state.fit_stale && snapshot.modal_result.as_ref().is_some_and(|result| !result.modes.is_empty()),
                                    egui::Button::new("导出汇总").min_size(egui::vec2(cols[2].available_width(), 24.0))).clicked() {
                                    if let Some(path) = dialogs::save_file("导出模态汇总", "modal_summary.csv", "csv", dialogs::CSV_FILTERS) {
                                        runtime.request(Request::SaveModalResult { path });
                                    }
                                }
                            });

                            ui.add_space(5.0);
                            theme::white_list_frame(p).show(ui, |ui| {
                                egui::ScrollArea::vertical().id_source("modal_file_list").max_height(88.0).auto_shrink([false, false]).show(ui, |ui| {
                                    if state.rows.is_empty() {
                                        ui.label(egui::RichText::new("暂无测点 FRF，点击上方「从工作区载入」或「加载 3D 演示」。").size(11.0).color(p.muted_text));
                                    } else {
                                        for (i, row) in state.rows.iter().enumerate() {
                                            let m = &row.measurement;
                                            let prefix = if state.driving_index == i { "★" } else { "•" };
                                            ui.label(egui::RichText::new(format!("{prefix} {} ({}) - {}", m.point, ["X","Y","Z"][m.axis.min(2)], m.label)).size(11.0));
                                        }
                                    }
                                });
                            });
                        }
                        ModalLeftTab::Identify => {
                            ui.set_enabled(!snapshot.busy);
                            ui.horizontal_wrapped(|ui| {
                                ui.label("敲击方向:");
                                let previous = state.reference_axis
                                    .or_else(|| state.rows.get(state.driving_index).map(|row| row.measurement.axis))
                                    .unwrap_or(0);
                                let mut axis = previous;
                                for (index, label) in ["X", "Y", "Z"].into_iter().enumerate() {
                                    ui.selectable_value(&mut axis, index, label);
                                }
                                if axis != previous {
                                    state.set_reference_axis(axis);
                                }
                                let group = state.reference_group();
                                if group.excluded > 0 {
                                    ui.label(format!("其他方向 {} 条", group.excluded));
                                }
                            });
                            let band_before = (state.settings.minimum_hz, state.settings.maximum_hz);
                            ui.horizontal_wrapped(|ui| {
                                ui.label("分析频段 Hz:");
                                ui.add(egui::DragValue::new(&mut state.settings.minimum_hz).speed(0.5).clamp_range(0.0..=50000.0).prefix("起 "));
                                ui.add(egui::DragValue::new(&mut state.settings.maximum_hz).speed(1.0).clamp_range(0.0..=50000.0).prefix("止 "));
                                let method = state.candidate_settings.method;
                                egui::ComboBox::from_id_source("cand_method")
                                    .width(86.0)
                                    .selected_text(match state.candidate_settings.method {
                                        CandidateMethod::Cmif => "CMIF",
                                        CandidateMethod::Prominence => "突出度",
                                        CandidateMethod::Segmented => "分频极点",
                                        CandidateMethod::Consensus => "共识搜索",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Cmif, "CMIF");
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Prominence, "突出度");
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Segmented, "分频段极点");
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Consensus, "共识搜索");
                                    });
                                if method != state.candidate_settings.method { state.candidates_stale = true; }
                            });
                            if band_before != (state.settings.minimum_hz, state.settings.maximum_hz) {
                                state.mark_input_changed();
                            }
                            let order_before = (state.settings.maximum_order, state.settings.stable_orders);
                            ui.horizontal_wrapped(|ui| {
                                ui.label("最大阶次:");
                                let mut order = state.settings.maximum_order as i32;
                                if ui.add(egui::DragValue::new(&mut order).speed(2.0).clamp_range(6..=80)).changed() {
                                    state.settings.maximum_order = ((order / 2) * 2).clamp(6, 80) as usize;
                                }
                                ui.label("稳定阶:");
                                ui.add(egui::DragValue::new(&mut state.settings.stable_orders).clamp_range(3..=40));
                                if ui.add_enabled(!state.rows.is_empty() && !snapshot.busy,
                                    egui::Button::new(egui::RichText::new("识别模态").color(egui::Color32::WHITE).strong()).fill(p.accent)).clicked() {
                                    match state.active_modal_request() {
                                        Some(request) => state.pending_identification = Some(request),
                                        None => *status_toast = Some("请选择已启用且与力参考同向的驱动点响应".into()),
                                    }
                                }
                            });
                            if order_before != (state.settings.maximum_order, state.settings.stable_orders) {
                                state.mark_fit_changed();
                            }
                            ui.horizontal_wrapped(|ui| render_fit_settings(ui, state));
                        }
                        ModalLeftTab::Points => {
                            let mut geometry_edited = false;
                            let mut input_edited = false;
                            let mut candidate_edited = false;
                            egui::ScrollArea::both().id_source("modal_rows_scroll").max_height(240.0).show(ui, |ui| {
                                ui.set_enabled(!snapshot.busy);
                                if state.rows.is_empty() && state.geometry_points.is_empty() {
                                    ui.label(egui::RichText::new("尚未载入测点 FRF。请先在「控制区」载入工作区复数 FRF，或点击「加载 3D 演示振型」。").color(p.muted_text));
                                } else {
                                    egui::Grid::new("modal_rows_grid").striped(true).spacing([6.0, 4.0]).show(ui, |ui| {
                                        ui.strong("启");
                                        ui.strong("驱");
                                        ui.strong("测点");
                                        ui.strong("轴");
                                        ui.strong("X");
                                        ui.strong("Y");
                                        ui.strong("Z");
                                        ui.strong("响应单位");
                                        ui.strong("力单位");
                                        ui.strong("力方向");
                                        ui.strong("响应系数");
                                        ui.strong("力系数");
                                        ui.end_row();
                                        for (i, row) in state.rows.iter_mut().enumerate() {
                                            let m = &mut row.measurement;
                                            let enabled_changed = ui.checkbox(&mut row.enabled, "").changed();
                                            geometry_edited |= enabled_changed;
                                            candidate_edited |= enabled_changed;
                                            let can_drive = row.enabled && state.reference_axis.map_or(true, |axis|
                                                m.axis == axis && m.force_axis.map_or(true, |force| force == axis));
                                            ui.add_enabled_ui(can_drive, |ui| {
                                                candidate_edited |= ui.radio_value(&mut state.driving_index, i, "").changed();
                                            });
                                            let point = ui.add(egui::TextEdit::singleline(&mut m.point).desired_width(48.0))
                                                .on_hover_text(&m.label);
                                            geometry_edited |= point.changed();
                                            let axis = m.axis;
                                            egui::ComboBox::from_id_source(("modal_ax", i))
                                                .width(42.0)
                                                .selected_text(["X", "Y", "Z"][m.axis.min(2)])
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(&mut m.axis, 0, "X");
                                                    ui.selectable_value(&mut m.axis, 1, "Y");
                                                    ui.selectable_value(&mut m.axis, 2, "Z");
                                                });
                                            candidate_edited |= axis != m.axis && state.driving_index == i;
                                            input_edited |= axis != m.axis;
                                            for coordinate in &mut m.coordinates {
                                                geometry_edited |= ui.add(egui::DragValue::new(coordinate).speed(0.1).max_decimals(2)).changed();
                                            }
                                            input_edited |= ui.add(egui::TextEdit::singleline(&mut m.response_unit).desired_width(64.0)).changed();
                                            input_edited |= ui.add(egui::TextEdit::singleline(&mut m.force_unit).desired_width(42.0)).changed();
                                            let force_axis = m.force_axis;
                                            egui::ComboBox::from_id_source(("modal_force_ax", i))
                                                .selected_text(m.force_axis.and_then(|axis| ["X", "Y", "Z"].get(axis).copied()).unwrap_or("未确认"))
                                                .show_ui(ui, |ui| {
                                                    ui.selectable_value(&mut m.force_axis, None, "未确认");
                                                    for (axis, label) in ["X", "Y", "Z"].into_iter().enumerate() {
                                                        ui.selectable_value(&mut m.force_axis, Some(axis), label);
                                                    }
                                                });
                                            candidate_edited |= force_axis != m.force_axis;
                                            candidate_edited |= ui.add(egui::DragValue::new(&mut m.response_factor).speed(0.01)).changed();
                                            candidate_edited |= ui.add(egui::DragValue::new(&mut m.force_factor).speed(0.01)).changed();
                                            ui.end_row();
                                        }
                                        for row in &mut state.geometry_points {
                                            geometry_edited |= ui.checkbox(&mut row.enabled, "").changed();
                                            ui.label("");
                                            geometry_edited |= ui.add(egui::TextEdit::singleline(&mut row.point).desired_width(48.0)).changed();
                                            ui.label("骨架");
                                            for coordinate in &mut row.coordinates {
                                                geometry_edited |= ui.add(egui::DragValue::new(coordinate).speed(0.1).max_decimals(2)).changed();
                                            }
                                            ui.end_row();
                                        }
                                    });
                                }
                            });
                            if geometry_edited || input_edited || candidate_edited {
                                let previous_candidates = state.candidates_stale;
                                state.mark_input_changed();
                                state.candidates_stale = previous_candidates || candidate_edited;
                                if geometry_edited { state.rebuild_skeleton(false); }
                            }
                        }
                        ModalLeftTab::Lines => {
                            let mut lines_changed = false;
                            ui.horizontal_wrapped(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut state.edge_a).desired_width(48.0).hint_text("P1"));
                                ui.label("—");
                                ui.add(egui::TextEdit::singleline(&mut state.edge_b).desired_width(48.0).hint_text("P2"));
                                if ui.button("添加").clicked() {
                                    let a = state.edge_a.trim();
                                    let b = state.edge_b.trim();
                                    let has_point = |name: &str| state.rows.iter().any(|row| row.measurement.point.eq_ignore_ascii_case(name))
                                        || state.geometry_points.iter().any(|row| row.point.eq_ignore_ascii_case(name));
                                    if a.eq_ignore_ascii_case(b) || !has_point(a) || !has_point(b) {
                                        *status_toast = Some("请选择两个不同的已有测点".into());
                                    } else if !state.lines.iter().any(|[x, y]|
                                        (a.eq_ignore_ascii_case(x) && b.eq_ignore_ascii_case(y))
                                            || (a.eq_ignore_ascii_case(y) && b.eq_ignore_ascii_case(x))) {
                                        state.lines.push([a.into(), b.into()]);
                                        lines_changed = true;
                                    }
                                    state.rebuild_skeleton(false);
                                }
                                if ui.small_button("自动连线").clicked() {
                                    state.rebuild_skeleton(true);
                                    lines_changed = true;
                                }
                                if !state.lines.is_empty() && ui.small_button("清空").clicked() {
                                    state.lines.clear();
                                    state.rebuild_skeleton(false);
                                    lines_changed = true;
                                }
                            });
                            ui.add_space(4.0);
                            let mut remove_idx = None;
                            egui::ScrollArea::vertical().id_source("modal_lines_scroll").max_height(180.0).show(ui, |ui| {
                                if state.lines.is_empty() {
                                    ui.label(egui::RichText::new("暂无骨架连线，可点击「自动连线」或手动添加。").color(p.muted_text));
                                } else {
                                    for (idx, [a, b]) in state.lines.iter().enumerate() {
                                        ui.horizontal(|ui| {
                                            ui.label(format!("{}. {a} — {b}", idx + 1));
                                            if ui.small_button("删").clicked() {
                                                remove_idx = Some(idx);
                                            }
                                        });
                                    }
                                }
                            });
                            if let Some(idx) = remove_idx {
                                state.lines.remove(idx);
                                state.rebuild_skeleton(false);
                                lines_changed = true;
                            }
                            if lines_changed {
                                state.refresh_preview_lines(snapshot);
                            }
                        }
                    }
                });

                ui.add_space(6.0);

                // Zone 2: 频率区 (matches py_vi_p2.png)
                theme::group_label_above(ui, "频率区", p);
                theme::group_box_frame(p).show(ui, |ui| {
                    ui.set_enabled(!snapshot.busy);
                    ui.horizontal(|ui| {
                        ui.label("模态频率");
                        let mut frequency = state.target_freq_hz;
                        if ui.add(egui::DragValue::new(&mut frequency).speed(0.5).clamp_range(0.05..=50000.0).suffix(" Hz")).changed() {
                            state.set_target_frequency(frequency);
                        }
                        if ui.add_enabled(!state.rows.is_empty(), egui::Button::new("应用频率")).clicked() {
                            state.set_target_frequency(state.target_freq_hz);
                        }
                    });
                    egui::Grid::new("modal_view_settings_grid").spacing([6.0, 4.0]).show(ui, |ui| {
                        ui.label("方位角");
                        {
                            let cam = state.camera_mut();
                            let mut az = cam.azimuth as i32;
                            if ui.add(egui::DragValue::new(&mut az).clamp_range(-180..=180).suffix("°")).changed() {
                                cam.azimuth = az as f64;
                            }
                        }
                        ui.label("俯仰角");
                        {
                            let cam = state.camera_mut();
                            let mut el = cam.elevation as i32;
                            if ui.add(egui::DragValue::new(&mut el).clamp_range(-89..=89).suffix("°")).changed() {
                                cam.elevation = el as f64;
                            }
                        }
                        ui.end_row();
                        ui.label("振型放大");
                        ui.add(egui::DragValue::new(&mut state.amplitude).speed(0.5).clamp_range(0.1..=20.0).suffix(" x"));
                        ui.label("GIF 帧数");
                        ui.add(egui::DragValue::new(&mut state.gif_frames).clamp_range(8..=96).suffix(" 帧"));
                        ui.end_row();
                    });
                    ui.add_space(4.0);
                    let enabled = !state.rows.is_empty() && !snapshot.busy;
                    ui.columns(3, |cols| {
                        if cols[0].add_enabled(enabled, egui::Button::new("自动找峰").min_size(egui::vec2(cols[0].available_width(), 24.0))).clicked() {
                            let request = state.candidate_request();
                            if !request.curves.is_empty() {
                                runtime.request(Request::ModalCandidates { request });
                            } else {
                                *status_toast = Some("所选方向没有可用于搜索的测点 FRF".into());
                            }
                        }
                        if cols[1].add_enabled(enabled, egui::Button::new(egui::RichText::new("单频振型预览").color(egui::Color32::WHITE).strong()).fill(p.accent).min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                            let (ms, inc) = state.measurements();
                            let geometry = state.geometry().filter_map(|(point, coordinates, enabled)|
                                enabled.then_some((point, coordinates)));
                            let preview = Shape::from_frequency(&ms, &inc, state.target_freq_hz, geometry, &state.lines);
                            match preview {
                                Ok((s, base_scale)) => {
                                    state.single_frequency = Some(SingleFrequencyPreview {
                                        shape: s.clone(), requested_frequency_hz: state.target_freq_hz, base_scale,
                                        historical_fit: None,
                                    });
                                    state.preview_result = None;
                                    state.camera = Camera::fit_animation(&s, state.display_amplitude());
                                    state.has_mode_camera = true;
                                    state.preview_shape = Some(s);
                                    state.showing_skeleton = false;
                                    state.visual_tab = ModalVisualTab::Shape3D;
                                    *status_toast = Some(format!("已生成 {:.2} Hz 单频点振型预览", state.target_freq_hz));
                                }
                                Err(e) => *status_toast = Some(format!("单频点预览失败：{e}")),
                            }
                        }
                        if cols[2].add_sized([cols[2].available_width(), 24.0], egui::Button::new(if state.playing { "暂停动画" } else { "动画预览" })).clicked() {
                            state.playing = !state.playing;
                        }
                    });
                    ui.add_space(4.0);
                    ui.columns(3, |cols| {
                        if cols[0].add_enabled(!snapshot.busy && state.can_export_gif(), egui::Button::new("导出 GIF").min_size(egui::vec2(cols[0].available_width(), 24.0)))
                            .on_disabled_hover_text("请选择当前振型，历史拟合需要重新计算").clicked() {
                            if let Some(path) = dialogs::save_file("导出振型动画", "modal-shape.gif", "gif", &[("GIF (*.gif)", "*.gif")]) {
                                if let Some(scene) = state.export_scene() {
                                    runtime.request(Request::ExportModalShape {
                                        path, scene, phase: state.phase, gif_frames: Some(state.gif_frames),
                                    });
                                }
                            }
                        }
                        if cols[1].add_enabled(enabled, egui::Button::new(egui::RichText::new("局部拟合").color(egui::Color32::WHITE).strong()).fill(p.danger).min_size(egui::vec2(cols[1].available_width(), 24.0))).clicked() {
                            if let Some(req) = state.active_modal_request() {
                                runtime.request(Request::ModalLocal {
                                    request: req,
                                    frequency: state.target_freq_hz,
                                });
                            } else {
                                *status_toast = Some("请选择已启用且与力参考同向的驱动点响应".into());
                            }
                        }
                        if cols[2].add_sized([cols[2].available_width(), 24.0], egui::Button::new("重置视角")).clicked() {
                            if state.showing_skeleton {
                                state.skeleton_camera = state.skeleton.as_ref().map(Camera::fit);
                            } else if let Some(s) = &state.preview_shape {
                                state.camera = Camera::fit_animation(s, state.display_amplitude());
                            }
                        }
                    });

                    ui.add_space(6.0);
                    // Bottom tabs inside 频率区: 频率候选 | 模态结果 (matches py_vi_p2.png)
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if theme::tab_button(ui, !state.freq_tab_results, "频率候选", p).clicked() {
                            state.freq_tab_results = false;
                        }
                        if theme::tab_button(ui, state.freq_tab_results, "模态结果", p).clicked() {
                            state.freq_tab_results = true;
                        }
                    });
                    theme::white_list_frame(p).show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        if !state.freq_tab_results {
                            if let Some(cands) = &snapshot.modal_candidates {
                                let current = !state.candidates_stale && !cands.stale;
                                ui.horizontal_wrapped(|ui| {
                                    ui.strong(format!("候选模态（{}）", cands.candidates.len()));
                                    if ui.add_enabled(current && !snapshot.busy, egui::Button::new("导出候选")).clicked() {
                                        if let Some(path) = dialogs::save_file("导出候选及来源", "modal_candidates.csv", "csv", dialogs::CSV_FILTERS) {
                                            runtime.request(Request::ExportModalCandidates { path, request: state.candidate_request() });
                                        }
                                    }
                                });
                                if !current {
                                    ui.colored_label(p.warning, "历史候选仅供比较，请重新搜索后拟合。");
                                }
                                for warning in &cands.warnings { ui.colored_label(p.warning, warning); }
                                egui::ScrollArea::vertical().id_source("modal_cand_list_scroll").max_height(210.0).auto_shrink([false, false]).show(ui, |ui| {
                                    ui.horizontal_wrapped(|ui| {
                                        for c in &cands.candidates {
                                            let txt = format!("{:.2} Hz ({:.1})", c.frequency_hz, c.score);
                                            let channels = c.channels.iter().filter_map(|&index| cands.labels.get(index).map(String::as_str))
                                                .collect::<Vec<_>>().join(" | ");
                                            if ui.add_enabled(!snapshot.busy && current,
                                                egui::SelectableLabel::new(state.target_freq_hz == c.frequency_hz, txt))
                                                .on_hover_text(format!("{}\n连续稳定阶次 {}\n{}", c.methods.join(" + "), c.stable_orders, channels))
                                                .clicked() {
                                                state.set_target_frequency(c.frequency_hz);
                                            }
                                        }
                                    });
                                });
                            } else {
                                ui.allocate_space(egui::vec2(ui.available_width(), 140.0));
                            }
                        } else {
                            if !state.fit_stale && !state.checked_modes_for_delete.is_empty() && !snapshot.busy {
                                if let Some(expected) = snapshot.modal_result.clone() {
                                    if theme::danger_button(ui, "删除选中并重拟合", p).clicked() {
                                        if let Some(req) = state.active_modal_request() {
                                            let rows: Vec<_> = state.checked_modes_for_delete.iter().copied().collect();
                                            state.checked_modes_for_delete.clear();
                                            runtime.request(Request::RemoveModalModes { request: req, expected, rows });
                                        }
                                    }
                                }
                            }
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
                                    egui::ScrollArea::vertical().id_source("modal_result_scroll").max_height(210.0).auto_shrink([false, false]).show(ui, |ui| {
                                        egui::Grid::new("modal_modes_grid").striped(true).spacing([6.0, 4.0]).show(ui, |ui| {
                                            ui.strong("删");
                                            ui.strong("#");
                                            ui.strong("频率");
                                            ui.strong("阻尼");
                                            ui.strong("质量");
                                            ui.strong("误差");
                                            ui.strong("状态");
                                            ui.end_row();
                                            for (idx, m) in res.modes.iter().enumerate() {
                                                let mut del = state.checked_modes_for_delete.contains(&idx);
                                                if ui.add_enabled(!state.fit_stale && !snapshot.busy, egui::Checkbox::new(&mut del, "")).changed() {
                                                    if del {
                                                        state.checked_modes_for_delete.insert(idx);
                                                    } else {
                                                        state.checked_modes_for_delete.remove(&idx);
                                                    }
                                                }
                                                let selected = state.selected_mode == idx;
                                                if ui.add_enabled(!state.fit_stale, egui::SelectableLabel::new(selected, format!("M{}", idx + 1))).clicked() {
                                                    state.selected_mode = idx;
                                                    state.select_mode_shape(snapshot, idx);
                                                    state.visual_tab = ModalVisualTab::Shape3D;
                                                }
                                                ui.label(format!("{:.3}", m.frequency_hz));
                                                ui.label(format!("{:.3}%", m.damping_ratio * 100.0));
                                                ui.label(m.mass_kg.map_or("—".into(), format_eng)).on_hover_text(format!(
                                                    "刚度：{} N/m\n阻尼系数：{} N·s/m",
                                                    m.stiffness_n_m.map_or("—".into(), format_eng),
                                                    m.damping_n_s_m.map_or("—".into(), format_eng),
                                                ));
                                                ui.label(format!("{:.2}%", m.fit_error * 100.0)).on_hover_text(format!(
                                                    "局部拟合误差：{:.2}%\n驱动点相干性：{}",
                                                    m.local_error * 100.0,
                                                    m.coherence.map_or("未提供".into(), |value| format!("{value:.3}")),
                                                ));
                                                modal_mode_status(ui, m, p);
                                                ui.end_row();
                                            }
                                        });
                                    });
                                }
                            } else {
                                ui.label(egui::RichText::new("尚未运行模态识别，可在「识别设置」页启动联合识别。").size(11.0).color(p.muted_text));
                                ui.allocate_space(egui::vec2(ui.available_width(), 120.0));
                            }
                        }
                    });
                });
            });
        });

        ui.add_space(6.0);

        // RIGHT PANE (matches py_vi_p2.png: Top FRF图 + Bottom 3D预览区)
        let right_w = ui.available_width().max(100.0);
        ui.allocate_ui_with_layout(egui::vec2(right_w, avail_h), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::ScrollArea::both().id_source("modal_right_scroll")
                .max_width(right_w).max_height(avail_h)
                .auto_shrink([false, false]).show(ui, |ui| {
            ui.set_max_width(right_w - ui.spacing().scroll.allocated_width());
            let render_3d_box = |ui: &mut egui::Ui, state: &mut ModalViewState, height: f32| {
                theme::group_label_above(ui, "3D预览区", p);
                theme::group_box_frame(p).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if theme::tab_button(ui, state.showing_skeleton, "测点骨架图", p).clicked() && state.skeleton.is_some() {
                            state.showing_skeleton = true;
                        }
                        if theme::tab_button(ui, !state.showing_skeleton, "振型预览", p).clicked() && state.preview_shape.is_some() {
                            state.showing_skeleton = false;
                        }
                        ui.add_space(8.0);
                        ui.checkbox(&mut state.show_labels, "测点号");
                        let has_shape = if state.showing_skeleton { state.skeleton.is_some() } else { state.preview_shape.is_some() };
                        if ui.add_enabled(!snapshot.busy && has_shape, egui::Button::new("导出 BMP")).clicked() {
                            if let Some(path) = dialogs::save_file("导出模态图像", "modal-shape.bmp", "bmp", &[("BMP (*.bmp)", "*.bmp")]) {
                                if let Some(scene) = state.export_scene() {
                                    runtime.request(Request::ExportModalShape { path, scene, phase: state.phase, gif_frames: None });
                                }
                            }
                        }
                        if !state.showing_skeleton && state.preview_shape.is_some() {
                            ui.add(egui::DragValue::new(&mut state.gif_frames).clamp_range(8..=96).suffix(" 帧"));
                            if ui.add_enabled(!snapshot.busy && state.can_export_gif(), egui::Button::new("导出 GIF"))
                                .on_disabled_hover_text("历史拟合需要重新计算后才能导出").clicked() {
                                if let Some(path) = dialogs::save_file("导出振型动画", "modal-shape.gif", "gif", &[("GIF (*.gif)", "*.gif")]) {
                                    if let Some(scene) = state.export_scene() {
                                        runtime.request(Request::ExportModalShape {
                                            path, scene, phase: state.phase, gif_frames: Some(state.gif_frames),
                                        });
                                    }
                                }
                            }
                        }
                    });
                    if !state.showing_skeleton && state.preview_shape.is_some() {
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(if state.playing { "暂停动画" } else { "播放动画" }).clicked() {
                                state.playing = !state.playing;
                            }
                            for (label, value, range) in [
                                ("幅值", &mut state.amplitude, 0.1..=20.),
                                ("速度", &mut state.speed, 0.2..=2.5),
                            ] {
                                ui.horizontal(|ui| {
                                    ui.label(label);
                                    ui.add(egui::DragValue::new(value).speed(0.05).clamp_range(range).fixed_decimals(1));
                                });
                            }
                            let mut deg = state.phase.to_degrees();
                            let changed = ui.horizontal(|ui| {
                                ui.label("相位");
                                ui.add(egui::DragValue::new(&mut deg).speed(1.).clamp_range(0.0..=360.0)
                                    .fixed_decimals(0).suffix("°")).changed()
                            }).inner;
                            if changed {
                                state.phase = deg.to_radians();
                                state.playing = false;
                            }
                            ui.checkbox(&mut state.show_undeformed, "原骨架");
                        });
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label(egui::RichText::new("视角:").color(p.muted_text));
                        for (label, azimuth, elevation) in [
                            ("等轴测", -38., 26.), ("XY", 0., 89.), ("XZ", 0., 0.), ("YZ", -90., 0.),
                        ] {
                            if ui.small_button(label).clicked() {
                                let camera = state.camera_mut();
                                camera.azimuth = azimuth;
                                camera.elevation = elevation;
                            }
                        }
                        if ui.small_button("自适应").clicked() {
                            if state.showing_skeleton {
                                state.skeleton_camera = state.skeleton.as_ref().map(Camera::fit);
                            } else if let Some(s) = &state.preview_shape {
                                state.camera = Camera::fit_animation(s, state.display_amplitude());
                            }
                        }
                    });
                    ui.add_space(4.0);
                    let canvas_h = (height - 92.0).max(100.0);
                    render_3d_canvas(ui, state, p, canvas_h);
                });
            };

            if state.split_right_view {
                if state.right_top_tab == ModalVisualTab::Shape3D {
                    state.right_top_tab = ModalVisualTab::Candidates;
                }
                let top_h = (avail_h * 0.45).clamp(150.0, 350.0);
                let bot_h = (avail_h - top_h - 14.0).max(160.0);
                theme::group_label_above(ui, "FRF图", p);
                theme::group_box_frame(p).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if theme::tab_button(ui, state.right_top_tab == ModalVisualTab::Candidates, "FRF / CMIF", p).clicked() {
                            state.right_top_tab = ModalVisualTab::Candidates;
                        }
                        if theme::tab_button(ui, state.right_top_tab == ModalVisualTab::Stability, "稳定图", p).clicked() {
                            state.right_top_tab = ModalVisualTab::Stability;
                        }
                        if theme::tab_button(ui, state.right_top_tab == ModalVisualTab::Reconstruction, "拟合校核", p).clicked() {
                            state.right_top_tab = ModalVisualTab::Reconstruction;
                        }
                        if theme::tab_button(ui, state.right_top_tab == ModalVisualTab::AutoMac, "AutoMAC", p).clicked() {
                            state.right_top_tab = ModalVisualTab::AutoMac;
                        }
                    });
                    ui.add_space(2.0);
                    let plot_h = (top_h - 52.0).max(95.0);
                    match state.right_top_tab {
                        ModalVisualTab::Candidates => render_candidate_indicator(ui, state, snapshot, p, plot_h),
                        ModalVisualTab::Stability => render_stability_diagram(ui, state, snapshot, p, plot_h),
                        ModalVisualTab::AutoMac => render_automac_heatmap(ui, snapshot, p, plot_h),
                        ModalVisualTab::Reconstruction | ModalVisualTab::Shape3D => {
                            render_reconstruction_plot(ui, state, snapshot, runtime, p, plot_h);
                        }
                    }
                });
                ui.add_space(4.0);
                render_3d_box(ui, state, bot_h);
            } else {
                theme::card_frame(p).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.selectable_value(&mut state.visual_tab, ModalVisualTab::Shape3D, "3D 振型视口");
                        ui.selectable_value(&mut state.visual_tab, ModalVisualTab::Reconstruction, "实测 vs 重构 FRF");
                        ui.selectable_value(&mut state.visual_tab, ModalVisualTab::Candidates, "候选指标");
                        ui.selectable_value(&mut state.visual_tab, ModalVisualTab::Stability, "稳定图");
                        ui.selectable_value(&mut state.visual_tab, ModalVisualTab::AutoMac, "AutoMAC 热力图");
                    });
                    ui.separator();
                    match state.visual_tab {
                        ModalVisualTab::Candidates => render_candidate_indicator(ui, state, snapshot, p, (avail_h - 56.).max(120.)),
                        ModalVisualTab::Shape3D => {
                            let h = (avail_h - 48.0).max(150.0);
                            render_3d_box(ui, state, h);
                        }
                        ModalVisualTab::Stability => {
                            render_stability_diagram(ui, state, snapshot, p, (avail_h - 56.0).max(120.0));
                        }
                        ModalVisualTab::AutoMac => {
                            render_automac_heatmap(ui, snapshot, p, (avail_h - 56.0).max(120.0));
                        }
                        ModalVisualTab::Reconstruction => {
                            render_reconstruction_plot(ui, state, snapshot, runtime, p, (avail_h - 56.0).max(120.0));
                        }
                    }
                });
            }
            });
        });
    });

    if let Some(request) = state.pending_identification.as_ref() {
        let driving = &request.measurements[request.driving_index];
        let group = state.reference_group();
        let excluded = group.excluded;
        let unassigned = group.unassigned;
        let mut accepted = false;
        let mut cancelled = false;
        let mut open = true;
        egui::Window::new("确认模态识别输入").open(&mut open).collapsible(false).resizable(false).show(ui.ctx(), |ui| {
            ui.label(format!("驱动点 {} · 响应方向 {} · 参考通道 {}",
                driving.point, ["X", "Y", "Z"][driving.axis], driving.force_key));
            if excluded > 0 || unassigned > 0 {
                ui.label(format!("其他方向 {} 条已排除，未指定方向 {} 条按当前参考处理", excluded, unassigned));
            }
            ui.label("请确认激励力已标定，各次施力位置、方向及工况一致，当前驱动点为同点同向的响应。");
            ui.horizontal(|ui| {
                accepted = ui.add_enabled(!snapshot.busy, egui::Button::new("确认并计算")).clicked();
                cancelled = ui.button("取消").clicked();
            });
        });
        if accepted {
            if let Some(request) = state.pending_identification.take() {
                runtime.request(Request::Modal { request });
            }
        } else if cancelled || !open {
            state.pending_identification = None;
        }
    }
}

fn modal_mode_status(ui: &mut egui::Ui, mode: &vna_core::modal::Mode, p: Palette) {
    if mode.status == "有效" {
        ui.label(&mode.status);
    } else {
        ui.colored_label(p.warning, "待校核").on_hover_text(&mode.status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(state.export_scene().is_some());
        state.preview_result = Some(PreviewResult::Local);
        assert!(state.can_export_gif());
        state.local_stale = true;
        assert!(!state.can_export_gif());
    }

    #[test]
    fn resetting_modal_algorithms_preserves_inputs_and_invalidates_only_changed_results() {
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
        assert!(!state.candidates_stale && state.fit_stale && state.local_stale);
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
        assert!(state.right_top_tab == ModalVisualTab::Candidates && state.visual_tab == ModalVisualTab::Candidates);
        assert_eq!(state.target_freq_hz, 11.);
        assert!(!state.fit_stale);
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960., 600.))), ..Default::default() };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                render_candidate_indicator(ui, &state, &snapshot, Palette::of(false), 220.);
            });
        });
        assert!(!output.shapes.is_empty());
        state.right_top_tab = ModalVisualTab::Stability;
        state.sync_from_snapshot(&snapshot);
        assert!(state.right_top_tab == ModalVisualTab::Stability);
    }

    #[test]
    fn modal_input_changes_drop_stale_previews_and_connections_keep_single_frequency_shape() {
        let measurements = [measurement("P0", 0.), measurement("P1", 1.)];
        let (mut shape, base_scale) = Shape::from_frequency(&measurements, &[true; 2], 10.5, [], &[]).unwrap();
        shape.points[0].displacement[0] *= 2.;
        let saved_displacement = shape.points[0].displacement;
        let mut state = ModalViewState {
            rows: measurements.into_iter().map(|measurement| ModalRow { measurement, enabled: true }).collect(),
            preview_shape: Some(shape.clone()), showing_skeleton: false,
            single_frequency: Some(SingleFrequencyPreview {
                shape, requested_frequency_hz: 10.5, base_scale, historical_fit: None,
            }),
            ..Default::default()
        };
        state.lines = vec![["P0".into(), "P1".into()]];
        state.refresh_preview_lines(&Snapshot::default());
        assert_eq!(state.preview_shape.as_ref().unwrap().lines, [[0, 1]]);
        assert_eq!(state.preview_shape.as_ref().unwrap().points[0].displacement, saved_displacement);
        assert_eq!(state.for_project().unwrap().preview_views.single_frequency.unwrap().shape.lines, [[0, 1]]);
        state.mark_fit_changed();
        assert!(state.fit_stale && state.local_stale && !state.candidates_stale);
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
        let (shape, base_scale) = Shape::from_frequency(&measurements, &included, 10.5, [], &lines).unwrap();
        let skeleton = Camera { azimuth: 23., ..Camera::fit(&shape) };
        let mode = Camera { zoom: 1.2, azimuth: 51., ..skeleton.clone() };
        let draft = ModalDraft {
            measurements: measurements.to_vec(), included: included.to_vec(), driving: 1,
            lines: "P0 P1".into(), local_frequency_hz: Some(10.5),
            preview_views: PreviewViews {
                skeleton: Some(skeleton), mode_shape: Some(mode), mode_selected: true,
                playback: Some(PreviewPlayback {
                    gain: 4., gif_frames: 36, phase_turns: 0.25, animate: false, original: false,
                }),
                single_frequency: Some(SingleFrequencyPreview {
                    shape, requested_frequency_hz: 10.5, base_scale, historical_fit: None,
                }),
                playback_speed: Some(1.4), show_labels: Some(false),
                ..Default::default()
            },
            ..Default::default()
        };
        let mut state = ModalViewState::default();
        state.restore_project(Some(&draft), &Snapshot::default());
        assert_eq!(state.lines, lines);
        assert!(!state.showing_skeleton);
        assert_eq!(state.skeleton.as_ref().unwrap().lines, [[0, 1]]);
        assert_eq!(state.camera.azimuth, 51.);
        assert_eq!(state.skeleton_camera.as_ref().unwrap().azimuth, 23.);
        assert_eq!(state.speed, 1.4);
        let saved = state.for_project().unwrap();
        assert_eq!(serde_json::to_value(saved.preview_views).unwrap(),
            serde_json::to_value(draft.preview_views).unwrap());
        state.restore_project(None, &Snapshot::default());
        assert!(state.for_project().is_none());
    }
}
