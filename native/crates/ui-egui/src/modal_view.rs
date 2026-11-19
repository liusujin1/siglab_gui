use crate::{
    dialogs,
    plot::format_eng,
    theme::{self, Palette},
};
use egui::{Color32, Pos2, Rect, Sense, Stroke, Vec2};
use egui_plot::{Corner, Legend, Line, LineStyle, MarkerShape, Plot, PlotPoints, Points};
use num_complex::Complex64;
use std::{collections::BTreeSet, f64::consts::PI};
use vna_core::{
    modal::{
        candidates::{Curve as CandidateCurve, Method as CandidateMethod, Request as CandidateRequest, Settings as CandidateSettings},
        shape::{self, Camera, Shape},
        Measurement, Request as ModalRequest, Settings as ModalSettings,
    },
    traces::TraceKind,
    workspace::CurveData,
};
use vna_ui::runtime::{Request, Runtime, Snapshot};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ModalVisualTab {
    Shape3D,
    Stability,
    AutoMac,
    Reconstruction,
}

#[derive(Clone)]
pub struct ModalRow {
    pub enabled: bool,
    pub point: String,
    pub coords: [f64; 3],
    pub axis: usize,
    pub response_unit: String,
    pub force_unit: String,
    pub response_factor: f64,
    pub force_factor: f64,
    pub curve_id: Option<u64>,
    pub label: String,
    pub frequency_hz: Vec<f64>,
    pub values: Vec<Option<Complex64>>,
}

pub struct ModalViewState {
    pub rows: Vec<ModalRow>,
    pub driving_index: usize,
    pub settings: ModalSettings,
    pub candidate_settings: CandidateSettings,
    pub target_freq_hz: f64,
    pub lines: Vec<[String; 2]>,
    pub edge_a: String,
    pub edge_b: String,
    pub selected_mode: usize,
    pub checked_modes_for_delete: BTreeSet<usize>,
    pub selected_pole_indices: BTreeSet<usize>,
    pub visual_tab: ModalVisualTab,
    pub recon_channel: usize,
    pub recon_phase: bool,
    pub preview_shape: Option<Shape>,
    pub camera: Camera,
    pub playing: bool,
    pub phase: f64,
    pub speed: f64,
    pub amplitude: f64,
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
            settings: ModalSettings::default(),
            candidate_settings: CandidateSettings::default(),
            target_freq_hz: 20.0,
            lines: Vec::new(),
            edge_a: String::new(),
            edge_b: String::new(),
            selected_mode: 0,
            checked_modes_for_delete: BTreeSet::new(),
            selected_pole_indices: BTreeSet::new(),
            visual_tab: ModalVisualTab::Shape3D,
            recon_channel: 0,
            recon_phase: false,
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
            playing: true,
            phase: 0.0,
            speed: 1.0,
            amplitude: 0.28,
            show_undeformed: true,
            show_labels: true,
            last_result_ptr: 0,
            last_local_ptr: 0,
        }
    }
}

impl ModalViewState {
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
        self.camera = Camera::fit_animation(&demo, self.amplitude);
        self.preview_shape = Some(demo);
        self.playing = true;
        self.visual_tab = ModalVisualTab::Shape3D;
    }

    pub fn load_from_workspace(&mut self, snapshot: &Snapshot) -> usize {
        self.rows.clear();
        let mut idx = 0usize;
        for curve in &snapshot.workspace.curves {
            if curve.trace != TraceKind::Frf {
                continue;
            }
            let CurveData::Complex { x, y } = &curve.data else { continue };
            let (resp_unit, force_unit) = if let Some((r, f)) = curve.unit.split_once('/') {
                (r.trim().to_string(), f.trim().to_string())
            } else {
                ("m/s^2".to_string(), "N".to_string())
            };
            let gx = (idx % 4) as f64;
            let gy = (idx / 4) as f64;
            self.rows.push(ModalRow {
                enabled: true,
                point: format!("P{}", idx + 1),
                coords: [gx, gy, 0.0],
                axis: 2,
                response_unit: if resp_unit.is_empty() { "m/s^2".into() } else { resp_unit },
                force_unit: if force_unit.is_empty() { "N".into() } else { force_unit },
                response_factor: 1.0,
                force_factor: 1.0,
                curve_id: Some(curve.id),
                label: curve.name.clone(),
                frequency_hz: x.clone(),
                values: y.clone(),
            });
            idx += 1;
        }
        self.driving_index = 0;
        self.lines.clear();
        self.rebuild_skeleton(true);
        self.rows.len()
    }

    fn measurements(&self) -> (Vec<Measurement>, Vec<bool>) {
        let mut ms = Vec::new();
        let mut inc = Vec::new();
        let force_axis = self.rows.get(self.driving_index).map(|r| r.axis);
        for (i, r) in self.rows.iter().enumerate() {
            ms.push(Measurement {
                label: r.label.clone(),
                file_name: "workspace".into(),
                force_key: "ref".into(),
                response_key: format!("ch{i}"),
                point: r.point.clone(),
                axis: r.axis,
                coordinates: r.coords,
                frequency_hz: r.frequency_hz.clone(),
                values: r.values.clone(),
                response_unit: r.response_unit.clone(),
                force_unit: r.force_unit.clone(),
                response_factor: r.response_factor,
                force_factor: r.force_factor,
                coherence: Vec::new(),
                force_axis,
                mass_warning: String::new(),
            });
            inc.push(r.enabled);
        }
        (ms, inc)
    }

    fn active_modal_request(&self) -> Option<ModalRequest> {
        let (ms, inc) = self.measurements();
        let active: Vec<_> = ms.into_iter().zip(inc).filter(|(_, e)| *e).map(|(m, _)| m).collect();
        if active.is_empty() {
            return None;
        }
        let driving = self.driving_index.min(active.len() - 1);
        Some(ModalRequest {
            measurements: active,
            driving_index: driving,
            settings: self.settings.clone(),
            selected_poles: None,
        })
    }

    pub fn rebuild_skeleton(&mut self, auto_fill_lines: bool) {
        let (ms, inc) = self.measurements();
        if ms.is_empty() {
            return;
        }
        if let Ok(skel) = Shape::from_skeleton(&ms, &inc, &self.lines) {
            if auto_fill_lines {
                if let Ok(auto) = shape::infer_lines(&skel) {
                    for edge in auto {
                        if !self.lines.contains(&edge) && !self.lines.contains(&[edge[1].clone(), edge[0].clone()]) {
                            self.lines.push(edge);
                        }
                    }
                }
            }
            if let Ok(skel2) = Shape::from_skeleton(&ms, &inc, &self.lines) {
                self.camera = Camera::fit(&skel2);
                self.preview_shape = Some(skel2);
            }
        }
    }

    fn sync_from_snapshot(&mut self, snapshot: &Snapshot) {
        let ptr = snapshot.modal_result.as_ref().map_or(0, |r| std::sync::Arc::as_ptr(r) as usize);
        if ptr != 0 && ptr != self.last_result_ptr {
            self.last_result_ptr = ptr;
            self.selected_mode = 0;
            self.checked_modes_for_delete.clear();
            self.selected_pole_indices.clear();
            self.select_mode_shape(snapshot, 0);
        }
        let lptr = snapshot.modal_local.as_ref().map_or(0, |r| std::sync::Arc::as_ptr(r) as usize);
        if lptr != 0 && lptr != self.last_local_ptr {
            self.last_local_ptr = lptr;
            if let (Some(inp), Some(local)) = (&snapshot.modal_local_input, &snapshot.modal_local) {
                if let Ok(s) = Shape::from_local(inp, local, &self.lines) {
                    self.camera = Camera::fit_animation(&s, self.amplitude);
                    self.preview_shape = Some(s);
                    self.visual_tab = ModalVisualTab::Shape3D;
                }
            }
        }
    }

    fn select_mode_shape(&mut self, snapshot: &Snapshot, index: usize) {
        if let (Some(input), Some(result)) = (&snapshot.modal_input, &snapshot.modal_result) {
            if let Some(mode) = result.modes.get(index) {
                if let Ok(s) = Shape::from_mode(input, mode, &self.lines) {
                    self.camera = Camera::fit_animation(&s, self.amplitude);
                    self.preview_shape = Some(s);
                }
            }
        }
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

    if response.dragged_by(egui::PointerButton::Primary) {
        let d = response.drag_delta();
        state.camera.azimuth = (state.camera.azimuth - d.x as f64 * 0.55) % 360.0;
        state.camera.elevation = (state.camera.elevation + d.y as f64 * 0.45).clamp(-89.0, 89.0);
    }
    if response.dragged_by(egui::PointerButton::Secondary) || response.dragged_by(egui::PointerButton::Middle) {
        let d = response.drag_delta();
        state.camera.pan[0] += d.x as f64 / rect.width().max(1.0) as f64;
        state.camera.pan[1] += d.y as f64 / rect.height().max(1.0) as f64;
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let factor = (1.0 + scroll as f64 * 0.002).clamp(0.7, 1.4);
            state.camera.zoom = (state.camera.zoom * factor).clamp(0.2, 8.0);
        }
    }

    let Some(shape) = &state.preview_shape else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "暂无三维骨架或振型\n点击左侧「从工作区载入 FRF」或「加载 3D 演示振型」",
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
        if let Ok(proj) = state.camera.project(&base_coords, w, h) {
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
        .positions(state.phase, state.amplitude)
        .unwrap_or_else(|_| base_coords.clone());
    let max_disp = shape.maximum_displacement().max(1e-12);
    let harmonic = Complex64::from_polar(1.0, state.phase);

    if let Ok(proj) = state.camera.project(&deformed, w, h) {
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
        azimuth: state.camera.azimuth,
        elevation: state.camera.elevation,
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
            "频率 {:.2} Hz · 相位 {:>3.0}° · 测点 {} · 骨架边 {} · 左键旋转 / 右键平移 / 滚轮缩放",
            shape.frequency_hz,
            state.phase.to_degrees(),
            shape.points.len(),
            shape.lines.len()
        )
    } else {
        format!(
            "三维测点骨架预览 · 测点 {} · 骨架边 {} · 左键旋转 / 右键平移 / 滚轮缩放",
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

fn render_stability_diagram(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    height: f32,
) {
    let Some(res) = &snapshot.modal_result else {
        ui.label(egui::RichText::new("执行 LSCF/LSFD 识别后将在此显示稳定图（频率 vs 模型阶次）。").color(p.muted_text));
        return;
    };

    ui.horizontal_wrapped(|ui| {
        ui.label(egui::RichText::new(format!("总极点 {} · 稳定极点 {} · 已勾选 {}",
            res.poles.len(),
            res.poles.iter().filter(|pole| pole.stable).count(),
            state.selected_pole_indices.len()
        )).color(p.muted_text));
        ui.add_enabled_ui(!state.selected_pole_indices.is_empty(), |ui| {
            if theme::primary_button(ui, "按选中极点手动拟合", p).clicked() {
                if let Some(mut req) = state.active_modal_request() {
                    let poles: Vec<_> = state
                        .selected_pole_indices
                        .iter()
                        .filter_map(|&idx| res.poles.get(idx).cloned())
                        .collect();
                    req.selected_poles = Some(poles);
                    runtime.request(Request::Modal { request: req });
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

    if let Some([fx, oy]) = clicked {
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
        if let Some(errs) = &res.channel_errors {
            if let Some(&err) = errs.get(state.recon_channel) {
                theme::pill_badge(ui, &format!("通道拟合误差 {:.2}%", err * 100.0), p.accent_soft, p.accent);
            }
        }
    });
    ui.add_space(4.0);

    let eval_y = |c: Complex64, phase_mode: bool| -> f64 {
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
        .map(|(&f, row)| [f, eval_y(row[ch], state.recon_phase)])
        .collect();
    let recon_pts: Vec<[f64; 2]> = res
        .reconstructed
        .as_ref()
        .map(|rec| {
            res.frequency_hz
                .iter()
                .zip(rec)
                .map(|(&f, row)| [f, eval_y(row[ch], state.recon_phase)])
                .collect()
        })
        .unwrap_or_default();

    Plot::new("modal_recon_plot")
        .height((height - 40.0).max(240.0))
        .x_axis_label("频率 (Hz)")
        .y_axis_label(if state.recon_phase { "相位 (°)" } else { "柔度幅值 (dB)" })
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

pub fn render_modal_page(
    ui: &mut egui::Ui,
    state: &mut ModalViewState,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    status_toast: &mut Option<String>,
) {
    state.sync_from_snapshot(snapshot);

    ui.columns(2, |cols| {
        // LEFT COLUMN
        cols[0].vertical(|ui| {
            egui::ScrollArea::vertical().id_source("modal_left_scroll").show(ui, |ui| {
                theme::card_frame(p).show(ui, |ui| {
                    theme::section_title(ui, "模态输入与测点映射", Some("LSCF / LSFD 联合识别 · 候选搜索 · 局部拟合"), p);
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if theme::primary_button(ui, "从工作区载入 FRF", p).clicked() {
                            let count = state.load_from_workspace(snapshot);
                            *status_toast = Some(if count > 0 {
                                format!("已从曲线工作区载入 {count} 条复数 FRF")
                            } else {
                                "当前曲线工作区没有复数 FRF，可先在分析页加入 FRF 或体验演示振型".into()
                            });
                        }
                        if ui.button("加载 3D 演示振型").clicked() {
                            state.load_demo_plate();
                            *status_toast = Some("已加载 5×3 悬臂板复数模态演示".into());
                        }
                        if ui.button("导入 PointMap").clicked() {
                            if let Some(path) = dialogs::open_file("导入测点映射", &[("CSV/Excel (*.csv;*.xlsx;*.xls)", "*.csv;*.xlsx;*.xls")]) {
                                match vna_formats::point_map::load(&path) {
                                    Ok(map_rows) => {
                                        let (ms, _) = state.measurements();
                                        if let Ok((bound, inc, _)) = vna_formats::point_map::bind(&map_rows, &ms) {
                                            for (dst, (m, en)) in state.rows.iter_mut().zip(bound.into_iter().zip(inc)) {
                                                dst.point = m.point;
                                                dst.coords = m.coordinates;
                                                dst.axis = m.axis;
                                                dst.response_factor = m.response_factor;
                                                dst.enabled = en;
                                            }
                                            state.rebuild_skeleton(true);
                                            *status_toast = Some("已应用 PointMap 测点映射".into());
                                        }
                                    }
                                    Err(e) => *status_toast = Some(format!("导入 PointMap 失败：{e}")),
                                }
                            }
                        }
                        if !state.rows.is_empty() && ui.button("导出 PointMap").clicked() {
                            if let Some(path) = dialogs::save_file("导出测点映射", "point_map.csv", "csv", &[("CSV (*.csv)", "*.csv"), ("Excel (*.xlsx)", "*.xlsx")]) {
                                let (ms, inc) = state.measurements();
                                let res = vna_formats::point_map::from_measurements(&ms, &inc)
                                    .and_then(|rows| vna_formats::point_map::save(&path, &rows));
                                *status_toast = Some(match res {
                                    Ok(()) => format!("已导出 PointMap：{}", path.display()),
                                    Err(e) => format!("导出失败：{e}"),
                                });
                            }
                        }
                        if ui.button("导入 .vnamodal").clicked() {
                            if let Some(path) = dialogs::open_file("打开模态会话", dialogs::MODAL_FILTERS) {
                                runtime.request(Request::LoadModalSession { path });
                            }
                        }
                        if ui.button("导出汇总 CSV").clicked() {
                            if let Some(path) = dialogs::save_file("导出模态汇总", "modal_summary.csv", "csv", dialogs::CSV_FILTERS) {
                                runtime.request(Request::SaveModalResult { path });
                            }
                        }
                    });

                    ui.add_space(6.0);
                    theme::soft_panel_frame(p).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("频段 Hz:");
                            ui.add(egui::DragValue::new(&mut state.settings.minimum_hz).speed(0.5).clamp_range(0.0..=50000.0).prefix("起 "));
                            ui.add(egui::DragValue::new(&mut state.settings.maximum_hz).speed(1.0).clamp_range(0.0..=50000.0).prefix("止 "));
                            ui.label("最大阶次:");
                            let mut order = state.settings.maximum_order as i32;
                            if ui.add(egui::DragValue::new(&mut order).speed(2.0).clamp_range(6..=80)).changed() {
                                state.settings.maximum_order = ((order / 2) * 2).clamp(6, 80) as usize;
                            }
                            ui.label("稳定阶:");
                            ui.add(egui::DragValue::new(&mut state.settings.stable_orders).clamp_range(3..=20));
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            let enabled = !state.rows.is_empty() && !snapshot.busy;
                            ui.add_enabled_ui(enabled, |ui| {
                                if theme::primary_button(ui, "执行联合识别", p).clicked() {
                                    if let Some(req) = state.active_modal_request() {
                                        runtime.request(Request::Modal { request: req });
                                    }
                                }
                                egui::ComboBox::from_id_source("cand_method")
                                    .width(86.0)
                                    .selected_text(match state.candidate_settings.method {
                                        CandidateMethod::Cmif => "CMIF",
                                        CandidateMethod::Prominence => "突出度",
                                        CandidateMethod::Segmented => "分频段极点",
                                        CandidateMethod::Consensus => "共识搜索",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Cmif, "CMIF");
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Prominence, "突出度");
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Segmented, "分频段极点");
                                        ui.selectable_value(&mut state.candidate_settings.method, CandidateMethod::Consensus, "共识搜索");
                                    });
                                if ui.button("候选搜索").clicked() {
                                    let curves: Vec<_> = state
                                        .rows
                                        .iter()
                                        .filter(|r| r.enabled)
                                        .map(|r| CandidateCurve {
                                            label: r.label.clone(),
                                            frequency_hz: r.frequency_hz.clone(),
                                            values: r.values.clone(),
                                        })
                                        .collect();
                                    if !curves.is_empty() {
                                        let mut cs = state.candidate_settings.clone();
                                        cs.minimum_hz = state.settings.minimum_hz;
                                        cs.maximum_hz = state.settings.maximum_hz;
                                        runtime.request(Request::ModalCandidates {
                                            request: CandidateRequest { curves, settings: cs },
                                        });
                                    }
                                }
                            });
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("目标频率 Hz:");
                            ui.add(egui::DragValue::new(&mut state.target_freq_hz).speed(0.5).clamp_range(0.05..=50000.0));
                            ui.add_enabled_ui(!state.rows.is_empty() && !snapshot.busy, |ui| {
                                if ui.button("局部单模态拟合").clicked() {
                                    if let Some(req) = state.active_modal_request() {
                                        runtime.request(Request::ModalLocal {
                                            request: req,
                                            frequency: state.target_freq_hz,
                                        });
                                    }
                                }
                                if ui.button("单频点振型预览").clicked() {
                                    let (ms, inc) = state.measurements();
                                    match Shape::from_frequency(&ms, &inc, state.target_freq_hz, std::iter::empty(), &state.lines) {
                                        Ok((s, _)) => {
                                            state.camera = Camera::fit_animation(&s, state.amplitude);
                                            state.preview_shape = Some(s);
                                            state.visual_tab = ModalVisualTab::Shape3D;
                                            *status_toast = Some(format!("已生成 {:.2} Hz 单频点振型预览", state.target_freq_hz));
                                        }
                                        Err(e) => *status_toast = Some(format!("单频点预览失败：{e}")),
                                    }
                                }
                            });
                        });
                    });

                    ui.add_space(6.0);
                    egui::ScrollArea::vertical().id_source("modal_rows_scroll").max_height(210.0).show(ui, |ui| {
                        if state.rows.is_empty() {
                            ui.label(egui::RichText::new("尚未载入测点 FRF。请先载入工作区复数 FRF，或点击「加载 3D 演示振型」。").color(p.muted_text));
                        } else {
                            egui::Grid::new("modal_rows_grid").striped(true).spacing([6.0, 4.0]).show(ui, |ui| {
                                ui.strong("启");
                                ui.strong("驱");
                                ui.strong("测点");
                                ui.strong("轴");
                                ui.strong("X");
                                ui.strong("Y");
                                ui.strong("Z");
                                ui.strong("单位");
                                ui.end_row();
                                for (i, row) in state.rows.iter_mut().enumerate() {
                                    ui.checkbox(&mut row.enabled, "");
                                    ui.radio_value(&mut state.driving_index, i, "");
                                    ui.add(egui::TextEdit::singleline(&mut row.point).desired_width(48.0));
                                    egui::ComboBox::from_id_source(("modal_ax", i))
                                        .width(42.0)
                                        .selected_text(["X", "Y", "Z"][row.axis.min(2)])
                                        .show_ui(ui, |ui| {
                                            ui.selectable_value(&mut row.axis, 0, "X");
                                            ui.selectable_value(&mut row.axis, 1, "Y");
                                            ui.selectable_value(&mut row.axis, 2, "Z");
                                        });
                                    ui.add(egui::DragValue::new(&mut row.coords[0]).speed(0.1).max_decimals(2));
                                    ui.add(egui::DragValue::new(&mut row.coords[1]).speed(0.1).max_decimals(2));
                                    ui.add(egui::DragValue::new(&mut row.coords[2]).speed(0.1).max_decimals(2));
                                    ui.add(egui::TextEdit::singleline(&mut row.response_unit).desired_width(54.0));
                                    ui.end_row();
                                }
                            });
                        }
                    });
                });

                // Candidate search results (when present)
                if let Some(cands) = &snapshot.modal_candidates {
                    ui.add_space(8.0);
                    theme::card_frame(p).show(ui, |ui| {
                        theme::section_title(ui, "候选模态列表", Some(&format!("{} 个候选 · 点击即局部拟合", cands.candidates.len())), p);
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for c in &cands.candidates {
                                let txt = format!("{:.2} Hz ({:.1})", c.frequency_hz, c.score);
                                if ui.small_button(txt).clicked() {
                                    state.target_freq_hz = c.frequency_hz;
                                    if let Some(req) = state.active_modal_request() {
                                        runtime.request(Request::ModalLocal {
                                            request: req,
                                            frequency: c.frequency_hz,
                                        });
                                    }
                                }
                            }
                        });
                    });
                }

                ui.add_space(8.0);

                // Identified modes table with multi-delete refit
                theme::card_frame(p).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        theme::section_title(ui, "识别模态汇总", Some("点击行看振型 · 勾选可删模态重拟合"), p);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if !state.checked_modes_for_delete.is_empty() {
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
                        });
                    });
                    ui.add_space(4.0);
                    if let Some(res) = &snapshot.modal_result {
                        if res.modes.is_empty() {
                            ui.label(egui::RichText::new("未识别到满足条件的稳定模态").color(p.muted_text));
                        } else {
                            egui::ScrollArea::vertical().id_source("modal_result_scroll").max_height(210.0).show(ui, |ui| {
                                egui::Grid::new("modal_modes_grid").striped(true).spacing([8.0, 4.0]).show(ui, |ui| {
                                    ui.strong("删");
                                    ui.strong("#");
                                    ui.strong("频率(Hz)");
                                    ui.strong("阻尼(%)");
                                    ui.strong("质量(kg)");
                                    ui.strong("误差");
                                    ui.strong("状态");
                                    ui.end_row();
                                    for (idx, m) in res.modes.iter().enumerate() {
                                        let mut del = state.checked_modes_for_delete.contains(&idx);
                                        if ui.checkbox(&mut del, "").changed() {
                                            if del {
                                                state.checked_modes_for_delete.insert(idx);
                                            } else {
                                                state.checked_modes_for_delete.remove(&idx);
                                            }
                                        }
                                        let selected = state.selected_mode == idx;
                                        if ui.selectable_label(selected, format!("M{}", idx + 1)).clicked() {
                                            state.selected_mode = idx;
                                            state.select_mode_shape(snapshot, idx);
                                            state.visual_tab = ModalVisualTab::Shape3D;
                                        }
                                        ui.label(format!("{:.3}", m.frequency_hz));
                                        ui.label(format!("{:.3}%", m.damping_ratio * 100.0));
                                        ui.label(m.mass_kg.map_or("-".into(), |v| format_eng(v)));
                                        ui.label(format!("{:.4}", m.fit_error));
                                        ui.label(egui::RichText::new(&m.status).size(10.5).color(p.muted_text));
                                        ui.end_row();
                                    }
                                });
                            });
                        }
                    } else {
                        ui.label(egui::RichText::new("尚未运行模态识别。").color(p.muted_text));
                    }
                });
            });
        });

        // RIGHT COLUMN: 4-tab Visual Viewport (3D Shape | Stability | AutoMAC | Reconstruction)
        cols[1].vertical(|ui| {
            theme::card_frame(p).show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(&mut state.visual_tab, ModalVisualTab::Shape3D, "3D 振型视口");
                    ui.selectable_value(&mut state.visual_tab, ModalVisualTab::Stability, "稳定图");
                    ui.selectable_value(&mut state.visual_tab, ModalVisualTab::AutoMac, "AutoMAC 热力图");
                    ui.selectable_value(&mut state.visual_tab, ModalVisualTab::Reconstruction, "实测 vs 重构 FRF");
                });
                ui.separator();

                match state.visual_tab {
                    ModalVisualTab::Shape3D => {
                        ui.horizontal_wrapped(|ui| {
                            if ui.button(if state.playing { "暂停动画" } else { "播放动画" }).clicked() {
                                state.playing = !state.playing;
                            }
                            ui.add(egui::Slider::new(&mut state.amplitude, 0.05..=0.8).text("幅值").fixed_decimals(2));
                            ui.add(egui::Slider::new(&mut state.speed, 0.2..=2.5).text("速度").fixed_decimals(1));
                        });
                        ui.horizontal_wrapped(|ui| {
                            let mut deg = state.phase.to_degrees();
                            if ui.add(egui::Slider::new(&mut deg, 0.0..=360.0).text("相位°").fixed_decimals(0)).changed() {
                                state.phase = deg.to_radians();
                                state.playing = false;
                            }
                            ui.checkbox(&mut state.show_undeformed, "原骨架");
                            ui.checkbox(&mut state.show_labels, "测点号");
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new("视角:").color(p.muted_text));
                            if ui.small_button("等轴测").clicked() {
                                state.camera.azimuth = -38.0;
                                state.camera.elevation = 26.0;
                            }
                            if ui.small_button("XY").clicked() {
                                state.camera.azimuth = 0.0;
                                state.camera.elevation = 89.0;
                            }
                            if ui.small_button("XZ").clicked() {
                                state.camera.azimuth = 0.0;
                                state.camera.elevation = 0.0;
                            }
                            if ui.small_button("YZ").clicked() {
                                state.camera.azimuth = -90.0;
                                state.camera.elevation = 0.0;
                            }
                            if ui.small_button("自适应").clicked() {
                                if let Some(s) = &state.preview_shape {
                                    state.camera = Camera::fit_animation(s, state.amplitude);
                                }
                            }
                            ui.separator();
                            if ui.small_button("补齐自动连线").clicked() {
                                state.rebuild_skeleton(true);
                            }
                            if !state.lines.is_empty() && ui.small_button("清连线").clicked() {
                                state.lines.clear();
                                state.rebuild_skeleton(false);
                            }
                            ui.menu_button("+ 手工连线", |ui| {
                                ui.horizontal(|ui| {
                                    ui.add(egui::TextEdit::singleline(&mut state.edge_a).desired_width(50.0).hint_text("P1"));
                                    ui.label("—");
                                    ui.add(egui::TextEdit::singleline(&mut state.edge_b).desired_width(50.0).hint_text("P2"));
                                    if ui.button("添加").clicked() && !state.edge_a.trim().is_empty() && !state.edge_b.trim().is_empty() {
                                        state.lines.push([state.edge_a.trim().into(), state.edge_b.trim().into()]);
                                        state.rebuild_skeleton(false);
                                        ui.close_menu();
                                    }
                                });
                            });
                        });
                        ui.add_space(6.0);
                        let avail = ui.available_height().max(360.0);
                        render_3d_canvas(ui, state, p, avail);
                    }
                    ModalVisualTab::Stability => {
                        let avail = ui.available_height().max(380.0);
                        render_stability_diagram(ui, state, snapshot, runtime, p, avail);
                    }
                    ModalVisualTab::AutoMac => {
                        let avail = ui.available_height().max(380.0);
                        render_automac_heatmap(ui, snapshot, p, avail);
                    }
                    ModalVisualTab::Reconstruction => {
                        let avail = ui.available_height().max(380.0);
                        render_reconstruction_plot(ui, state, snapshot, p, avail);
                    }
                }
            });
        });
    });
}
