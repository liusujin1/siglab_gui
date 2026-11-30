use crate::{foundation_channels::parse_channels, plot::{AnalysisPlotMode, PlotPanelState}, theme::Palette};
use std::sync::{Arc, Weak};
use vna_core::{analysis::AnalysisResult, traces::TraceKind, vc, workspace::Document, Dataset};
use vna_ui::{
    foundation::{self, Report, Selection, Source, SourceKey},
    runtime::{PlotSlot, Request, Runtime, Snapshot},
};

const PLOTS: [(PlotSlot, &'static str, &'static str, TraceKind); 3] = [
    (
        PlotSlot::Upper,
        "foundation-vibration",
        "Ground vibration",
        TraceKind::ThirdOctave,
    ),
    (
        PlotSlot::Lower,
        "foundation-stiffness",
        "Dynamic stiffness",
        TraceKind::DynamicStiffness,
    ),
    (
        PlotSlot::Third,
        "foundation-coherence",
        "Coherence",
        TraceKind::Coherence,
    ),
];

struct Channels {
    text: String,
    committed: String,
}

impl Channels {
    fn set(&mut self, value: String) {
        self.text.clone_from(&value);
        self.committed = value;
    }

    fn edit(&mut self, ui: &mut egui::Ui, id: &'static str, width: f32) -> egui::Response {
        let response = ui.add_sized(
            [width, ui.spacing().interact_size.y],
            egui::TextEdit::singleline(&mut self.text)
                .id(egui::Id::new(id))
                .desired_width(width),
        );
        if response.lost_focus() {
            self.committed.clone_from(&self.text);
        }
        response
    }

    fn keys(&self, source: Option<&Source>) -> Vec<usize> {
        let Some(source) = source else {
            return Vec::new();
        };
        parse_channels(&self.committed)
            .into_iter()
            .map(|number| source_index(&source.key, number))
            .filter(|index| source.channels.contains_key(index))
            .collect()
    }
}

pub struct State {
    vibration: Option<SourceKey>,
    stiffness: Option<SourceKey>,
    vibration_channels: Channels,
    automatic_channels: String,
    responses: Channels,
    restored_reference: Option<usize>,
    levels: [bool; 6],
    plots: [PlotPanelState; 3],
    requested: Option<Selection>,
    source_versions: [Option<SourceVersion>; 2],
    presented: Option<(Option<Weak<Report>>, [bool; 6], [bool; 2])>,
    requested_at_revision: Option<u64>,
    redraw_pending: bool,
    suppress_redraw: bool,
}

impl Default for State {
    fn default() -> Self {
        let channels = |value: &str| Channels {
            text: value.into(),
            committed: value.into(),
        };
        Self {
            vibration: None,
            stiffness: None,
            vibration_channels: channels("2,3,4"),
            automatic_channels: "2,3,4".into(),
            responses: channels("4"),
            restored_reference: None,
            levels: [false, true, true, false, false, false],
            plots: PLOTS.map(|(_, id, title, trace)| PlotPanelState::new(id, title, trace)),
            requested: None,
            source_versions: [None, None],
            presented: None,
            requested_at_revision: None,
            redraw_pending: false,
            suppress_redraw: false,
        }
    }
}

impl State {
    pub fn restore(&mut self, report: Option<&Report>) {
        *self = Self::default();
        if let Some(report) = report {
            let selection = &report.selection;
            self.vibration.clone_from(&selection.vibration_source);
            self.stiffness.clone_from(&selection.stiffness_source);
            if let Some(source) = &self.vibration {
                self.vibration_channels
                    .set(format_indices(source, &selection.vibration_channels));
            }
            if let Some(source) = &self.stiffness {
                self.responses
                    .set(format_indices(source, &selection.response_channels));
                self.restored_reference = Some(selection.reference_channel);
            }
            self.requested = Some(selection.clone());
        }
    }

    fn default_vibration_channels(&mut self, source: &Source) {
        let current = self.vibration_channels.text.trim().replace(' ', "");
        if !current.is_empty() && current != self.automatic_channels {
            return;
        }
        let start = usize::from(
            !source.time_only
                && source.channels.len() > 1
                && matches!(source.key, SourceKey::Dataset(_)),
        );
        let keys = source
            .channels
            .keys()
            .copied()
            .skip(start)
            .take(3)
            .collect::<Vec<_>>();
        if !keys.is_empty() {
            let default = format_indices(&source.key, &keys);
            self.automatic_channels.clone_from(&default);
            self.vibration_channels.set(default);
        }
    }

    fn select_defaults(&mut self, vibration: &[Source], stiffness: &[Source]) {
        if select_source(vibration, &mut self.vibration, false) {
            if let Some(source) = selected_source(vibration, &self.vibration) {
                self.default_vibration_channels(source);
            }
        }
        if select_source(stiffness, &mut self.stiffness, true) {
            self.restored_reference = None;
        }
    }

    fn selection(&self, vibration: Option<&Source>, stiffness: Option<&Source>) -> Selection {
        let vibration_channels = self.vibration_channels.keys(vibration);
        let reference = stiffness.and_then(|source| {
            self.restored_reference
                .filter(|index| source.references.contains_key(index))
                .or_else(|| source.references.keys().next().copied())
        });
        let response_channels = self
            .responses
            .keys(stiffness)
            .into_iter()
            .filter(|index| Some(*index) != reference)
            .collect::<Vec<_>>();
        Selection {
            vibration_source: vibration
                .filter(|_| !vibration_channels.is_empty())
                .map(|source| source.key.clone()),
            stiffness_source: stiffness
                .filter(|_| reference.is_some() && !response_channels.is_empty())
                .map(|source| source.key.clone()),
            reference_channel: reference
                .filter(|_| !response_channels.is_empty())
                .unwrap_or_default(),
            vibration_channels,
            response_channels,
        }
    }

    pub fn request_redraw(&mut self) {
        self.redraw_pending = true;
        self.suppress_redraw = false;
    }

    pub(crate) fn request_background_redraw(&mut self) {
        if !self.suppress_redraw {
            self.redraw_pending = true;
        }
    }

    pub fn clear_plots(&mut self) {
        self.redraw_pending = false;
        self.suppress_redraw = true;
        for plot in &mut self.plots {
            plot.clear_curves();
        }
    }

    pub(crate) fn share_analysis_interaction(&mut self, mode: &AnalysisPlotMode) {
        for plot in &mut self.plots {
            plot.share_analysis_interaction(mode);
        }
    }

    pub(crate) fn close_plot_windows(&mut self) {
        for plot in &mut self.plots {
            plot.close_detached();
        }
    }

    fn update_plots(
        &mut self,
        report: Option<&Arc<Report>>,
        sources: [bool; 2],
        p: Palette,
        hold: bool,
        toast: &mut Option<String>,
    ) {
        let key = (report.map(Arc::downgrade), self.levels, sources);
        if !self.redraw_pending && self
            .presented
            .as_ref()
            .is_some_and(|(previous, levels, previous_sources)| {
                *levels == self.levels
                    && *previous_sources == sources
                    && match (previous, &key.0) {
                        (Some(previous), Some(current)) => previous.ptr_eq(current),
                        (None, None) => true,
                        _ => false,
                    }
            })
        {
            return;
        }
        self.presented = Some(key);
        self.redraw_pending = false;
        let levels = self
            .levels
            .iter()
            .zip(vc::LEVELS)
            .filter_map(|(&enabled, level)| enabled.then_some(level))
            .collect::<Vec<_>>();
        for ((_, _, _, trace), plot) in PLOTS.into_iter().zip(&mut self.plots) {
            let has_source = sources[usize::from(trace != TraceKind::ThirdOctave)];
            if !has_source {
                plot.clear_curves();
                continue;
            }
            let curves = report.map_or(&[][..], |report| report.curves(trace));
            let references = foundation::reference_curves(trace, curves, &levels);
            if let Err(error) = plot.install_foundation_series(curves, references, p.dark, hold) {
                *toast = Some(error.to_string());
            }
        }
    }

    fn request_update(
        &mut self, snapshot: &Snapshot, runtime: &Runtime, selection: &Selection, background: bool,
    ) -> bool {
        let sources = [&selection.vibration_source, &selection.stiffness_source];
        let current = sources.map(|source| SourceVersion::read(snapshot, source.as_ref()));
        let sources_changed = self
            .source_versions
            .iter()
            .zip(&current)
            .any(|(before, after)| {
                before
                    .as_ref()
                    .zip(after.as_ref())
                    .is_some_and(|(before, after)| !before.matches(after))
            });
        let submit = (self.requested.as_ref() != Some(selection) || sources_changed)
            && sources.into_iter().any(Option::is_some);
        if submit {
            let request = if background { Request::BackgroundFoundation } else { Request::Foundation };
            runtime.request(request(selection.clone()));
        }
        self.requested = Some(selection.clone());
        self.source_versions = current;
        submit
    }

    fn sync_plots(
        &mut self, snapshot: &Snapshot, runtime: &Runtime, p: Palette,
        hold: bool, toast: &mut Option<String>, selection: &Selection, sources: [bool; 2],
        background: bool,
    ) {
        if snapshot.busy || self.requested_at_revision == Some(snapshot.revision) {
            return;
        }
        let finished = self.requested_at_revision.take().is_some();
        if self.suppress_redraw {
            return;
        }
        if self.request_update(snapshot, runtime, selection, background) {
            self.requested_at_revision = Some(snapshot.revision);
            return;
        }
        let active = selection.vibration_source.is_some() || selection.stiffness_source.is_some();
        let report = snapshot.foundation_report.as_ref().filter(|report| &report.selection == selection && active);
        if finished && report.is_none() && snapshot.error.is_some() {
            self.redraw_pending = false;
            return;
        }
        if !active || report.is_some() {
            self.update_plots(report, sources, p, hold, toast);
        }
    }

    pub fn sync_background(
        &mut self, snapshot: &Snapshot, runtime: &Runtime, p: Palette, hold: bool,
        toast: &mut Option<String>,
    ) {
        if !(self.redraw_pending || self.requested_at_revision.is_some()) || snapshot.busy {
            return;
        }
        let vibration = foundation::sources(snapshot, true);
        let stiffness = foundation::sources(snapshot, false);
        self.select_defaults(&vibration, &stiffness);
        let vibration = selected_source(&vibration, &self.vibration);
        let stiffness = selected_source(&stiffness, &self.stiffness);
        self.sync_plots(snapshot, runtime, p, hold, toast, &self.selection(vibration, stiffness),
            [vibration.is_some(), stiffness.is_some()], true);
    }

    pub fn render_detached(&mut self, ctx: &egui::Context, p: Palette, toast: &mut Option<String>) {
        for ((slot, _, _, _), plot) in PLOTS.into_iter().zip(&mut self.plots) {
            plot.render_detached(ctx, slot, p, toast);
        }
    }

    pub(crate) fn export_active_plot(
        &mut self, target: crate::plot::AnalysisPlotTarget, dark: bool, status: &mut Option<String>,
    ) -> bool {
        use crate::plot::AnalysisPlotTarget::{Detached, Panel};
        for ((slot, _, _, _), plot) in PLOTS.into_iter().zip(&mut self.plots) {
            match target {
                Panel(id) if id == plot.id => {
                    plot.export_analysis_csv(&Snapshot::default(), slot, &[], dark, status);
                    return true;
                }
                Detached(viewport) if plot.export_detached_analysis(viewport, slot, dark, status) => return true,
                _ => {}
            }
        }
        false
    }
}

enum SourceVersion {
    Dataset(Weak<Dataset>, Option<Weak<AnalysisResult>>),
    Archive(Weak<Document>),
}

impl SourceVersion {
    fn read(snapshot: &Snapshot, source: Option<&SourceKey>) -> Option<Self> {
        match source? {
            SourceKey::Dataset(id) => {
                let entry = snapshot.datasets.iter().find(|entry| entry.id == *id)?;
                Some(Self::Dataset(
                    Arc::downgrade(&entry.dataset),
                    entry.analysis.as_ref().map(Arc::downgrade),
                ))
            }
            SourceKey::Archive(_) => Some(Self::Archive(Arc::downgrade(&snapshot.workspace))),
        }
    }

    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Dataset(left, left_analysis), Self::Dataset(right, right_analysis)) => {
                left.ptr_eq(right)
                    && match (left_analysis, right_analysis) {
                        (Some(left), Some(right)) => left.ptr_eq(right),
                        (None, None) => true,
                        _ => false,
                    }
            }
            (Self::Archive(left), Self::Archive(right)) => left.ptr_eq(right),
            _ => false,
        }
    }
}

fn source_index(source: &SourceKey, number: usize) -> usize {
    match source {
        SourceKey::Dataset(_) => number - 1,
        SourceKey::Archive(_) => number,
    }
}

fn format_indices(source: &SourceKey, indices: &[usize]) -> String {
    indices
        .iter()
        .map(|&index| match source {
            SourceKey::Dataset(_) => (index + 1).to_string(),
            SourceKey::Archive(_) => index.to_string(),
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn selected_source<'a>(sources: &'a [Source], key: &Option<SourceKey>) -> Option<&'a Source> {
    sources.iter().find(|source| Some(&source.key) == key.as_ref())
}

fn select_source(sources: &[Source], key: &mut Option<SourceKey>, prefer_last: bool) -> bool {
    if selected_source(sources, key).is_some() {
        return false;
    }
    let preferred = if prefer_last { sources.last() } else { sources.first() }
        .map(|source| source.key.clone());
    let changed = *key != preferred;
    *key = preferred;
    changed
}

fn choose_source(
    ui: &mut egui::Ui, id: &str, sources: &[Source], key: &mut Option<SourceKey>,
    width: f32,
) -> bool {
    let before = key.clone();
    let display = |source: &Source| match source.key {
        SourceKey::Dataset(id) => format!(
            "{} [id:{id}]",
            source.label.split("  ·  ").next().unwrap_or(&source.label)
        ),
        SourceKey::Archive(_) => source
            .label
            .split("  ·  ")
            .next()
            .unwrap_or(&source.label)
            .into(),
    };
    let name = sources
        .iter()
        .find(|source| Some(&source.key) == key.as_ref())
        .map_or("(none)".into(), display);
    let mut label = egui::text::LayoutJob::simple(
        name.clone(),
        egui::TextStyle::Button.resolve(ui.style()),
        ui.visuals().text_color(),
        width - 28.,
    );
    label.wrap.max_rows = 1;
    label.wrap.break_anywhere = true;
    ui.add_enabled_ui(!sources.is_empty(), |ui| {
        egui::ComboBox::from_id_source(id)
            .selected_text(label)
            .width(width)
            .show_ui(ui, |ui| {
                for source in sources {
                    ui.selectable_value(key, Some(source.key.clone()), display(source))
                        .on_hover_text(&source.label);
                }
            })
            .response
            .on_hover_text(name);
    });
    before != *key
}

pub fn render(
    ui: &mut egui::Ui,
    state: &mut State,
    snapshot: &Snapshot,
    runtime: &Runtime,
    p: Palette,
    hold: bool,
    toast: &mut Option<String>,
) {
    let vibration = foundation::sources(snapshot, true);
    let stiffness = foundation::sources(snapshot, false);
    state.select_defaults(&vibration, &stiffness);
    let previous_sources = [state.vibration.clone(), state.stiffness.clone()];
    let previous_channels = [state.vibration_channels.committed.clone(), state.responses.committed.clone()];
    let width = ui.available_width();
    let channel_width = if width >= 660. { 84. } else { 62. };
    let combo_width = (width - 2. * 64. - channel_width - 34.).clamp(90., 260.);
    let label_width = ((width - combo_width - channel_width - 34.) * 0.5).max(62.);
    ui.add_enabled_ui(!snapshot.busy, |ui| {
        egui::Grid::new("foundation-files")
            .min_col_width(0.)
            .spacing([6., 4.])
            .show(ui, |ui| {
                let row_height = ui.spacing().interact_size.y;
                ui.add_sized([label_width, row_height], egui::Label::new("振动文件"));
                if choose_source(
                    ui,
                    "foundation-vibration-file",
                    &vibration,
                    &mut state.vibration,
                    combo_width,
                ) {
                    if let Some(source) = vibration
                        .iter()
                        .find(|source| Some(&source.key) == state.vibration.as_ref())
                    {
                        state.default_vibration_channels(source);
                    }
                }
                ui.add_sized([label_width, row_height], egui::Label::new("振动通道"));
                state
                    .vibration_channels
                    .edit(ui, "foundation-vibration-channels", channel_width)
                    .on_hover_text("振动响应通道，使用逗号或分号分隔");
                ui.end_row();

                ui.add_sized([label_width, row_height], egui::Label::new("动刚度文件"));
                if choose_source(
                    ui,
                    "foundation-stiffness-file",
                    &stiffness,
                    &mut state.stiffness,
                    combo_width,
                ) {
                    state.restored_reference = None;
                }
                ui.add_sized([label_width, row_height], egui::Label::new("响应通道"));
                state
                    .responses
                    .edit(ui, "foundation-response-channels", if width >= 660. { 64. } else { 50. })
                    .on_hover_text("默认以通道 1 为参考；多个响应通道可用逗号或分号分隔");
                ui.end_row();
            });
    });
    let previous_levels = state.levels;
    ui.horizontal_wrapped(|ui| {
        ui.label("VC参考线");
        for (enabled, level) in state.levels.iter_mut().zip(vc::LEVELS) {
            ui.checkbox(enabled, level.name());
        }
    });
    if previous_levels != state.levels
        || previous_channels != [state.vibration_channels.committed.as_str(), state.responses.committed.as_str()]
        || previous_sources.each_ref() != [&state.vibration, &state.stiffness]
    {
        state.request_redraw();
    }

    let vibration = vibration
        .iter()
        .find(|source| Some(&source.key) == state.vibration.as_ref());
    let stiffness = stiffness
        .iter()
        .find(|source| Some(&source.key) == state.stiffness.as_ref());
    let selection = state.selection(vibration, stiffness);
    state.sync_plots(snapshot, runtime, p, hold, toast, &selection,
        [vibration.is_some(), stiffness.is_some()], false);
    let active = selection.vibration_source.is_some() || selection.stiffness_source.is_some();
    let report = snapshot.foundation_report.as_ref().filter(|_| active);
    if let Some(report) = report {
        if selection != report.selection {
            ui.colored_label(p.warning, "显示上一次计算结果");
        }
    }
    ui.scope(|ui| {
        let spacing = 4.;
        ui.spacing_mut().item_spacing.y = spacing;
        let empty = Snapshot::default();
        let mut plot_height = None;
        for ((slot, _, _, _), plot) in PLOTS.into_iter().zip(&mut state.plots) {
            let row_start = ui.next_widget_position().y;
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let ready = plot.foundation_has_data();
                    if ui.button("导出数据").clicked() {
                        plot.choose_for_analysis();
                        plot.export_analysis_csv(&empty, slot, &[], p.dark, toast);
                    }
                    if ui.button("图窗").clicked() {
                        if ready {
                            plot.open_workspace_window(p.dark);
                        } else {
                            plot.choose_for_analysis();
                            *toast = Some("Current plot is empty".into());
                        }
                    }
                });
            });
            let height = *plot_height.get_or_insert_with(|| {
                let row_height = ui.next_widget_position().y - row_start;
                let count = PLOTS.len() as f32;
                ((ui.available_height() - (count - 1.0) * (row_height + spacing)) / count).max(70.0)
            });
            plot.render_workspace_plot(ui, p, height, toast, false);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        path::Path,
        time::{Duration, Instant},
    };

    #[test]
    fn restored_foundation_selection_preserves_archive_keys_and_reference() {
        let selection = Selection {
            vibration_source: Some(SourceKey::Archive("vibration".into())),
            stiffness_source: Some(SourceKey::Dataset(5)),
            vibration_channels: vec![5, 2],
            response_channels: vec![1, 4],
            reference_channel: 3,
        };
        let report = Report {
            selection: selection.clone(),
            vibration: vec![],
            stiffness: vec![],
            coherence: vec![],
            warnings: vec![],
        };
        let source = |key, channels: &[usize]| Source {
            key,
            label: String::new(),
            channels: channels
                .iter()
                .map(|&index| (index, index.to_string()))
                .collect(),
            references: channels
                .iter()
                .map(|&index| (index, index.to_string()))
                .collect(),
            time_only: false,
        };
        let vibration = source(selection.vibration_source.clone().unwrap(), &[2, 5]);
        let stiffness = source(selection.stiffness_source.clone().unwrap(), &[0, 1, 3, 4]);
        let mut state = State::default();
        state.restore(Some(&report));
        assert_eq!(state.vibration_channels.text, "5,2");
        assert_eq!(state.responses.text, "2,5");
        assert_eq!(
            state.selection(Some(&vibration), Some(&stiffness)),
            selection
        );
    }

    #[test]
    fn sample_foundation_edits_recalculate_and_each_plot_exports_or_detaches() {
        let bridge = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/format-bridge/Release/vna_formats.dll");
        if std::env::var_os("VNA_FORMATS_DLL").is_none() && bridge.is_file() {
            std::env::set_var("VNA_FORMATS_DLL", bridge);
        }
        let runtime = Runtime::start_three_plot_analysis();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../dsa/vna/sample.vna");
        runtime.request(Request::Load { path: source });
        let wait = |matches: &dyn Fn(&Snapshot) -> bool| {
            let limit = Instant::now() + Duration::from_secs(10);
            loop {
                let view = runtime.snapshot();
                if !view.busy && matches(&view) {
                    return view;
                }
                assert!(Instant::now() < limit, "{} {:?}", view.status, view.error);
                std::thread::sleep(Duration::from_millis(8));
            }
        };
        let loaded = wait(&|view| !view.datasets.is_empty());
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        crate::theme::install_cjk_fonts(&ctx);
        crate::theme::apply_theme(&ctx, false);
        let p = Palette::of(false);
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(754., 468.));
        let paint = |state: &mut State, view: &Snapshot, hold, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(screen),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        egui::ScrollArea::vertical()
                            .show(ui, |ui| render(ui, state, view, &runtime, p, hold, &mut None));
                    });
                    state.render_detached(ctx, p, &mut None);
                },
            )
        };
        let mut state = State::default();
        paint(&mut state, &loaded, false, vec![]);
        let ready = wait(&|view| view.foundation_report.is_some());
        let report = ready.foundation_report.as_ref().unwrap();
        assert_eq!(report.selection.vibration_channels, [1, 2, 3]);
        assert_eq!(report.selection.response_channels, [3]);
        assert_eq!(report.selection.reference_channel, 0);
        assert_eq!(
            [
                report.vibration.len(),
                report.stiffness.len(),
                report.coherence.len()
            ],
            [3, 1, 1]
        );
        let output = paint(&mut state, &ready, false, vec![]);
        let positions = |output: &egui::FullOutput, label| {
            output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.job.text == label => {
                        let pos = text.pos + text.galley.size() / 2.;
                        (screen.contains(pos) && shape.clip_rect.contains(pos)).then_some(pos)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(positions(&output, "图窗").len(), 3);
        assert_eq!(positions(&output, "导出数据").len(), 3);
        for title in ["Ground vibration", "Dynamic stiffness", "Coherence"] {
            assert!(!positions(&output, title).is_empty(), "{title}");
        }
        for extra in ["加入工作区", "计算", "导入数据", "动刚度参考线", "插值"] {
            assert!(positions(&output, extra).is_empty(), "{extra}");
        }
        assert_eq!(
            state.plots.each_ref().map(PlotPanelState::log_axes),
            [[true, true], [true, true], [true, false]]
        );
        assert_eq!(state.plots[2].ranges()[1], Some([0., 1.]));
        for (i, (header, first_values)) in [
            (
                "X_x,X_y,Y_x,Y_y,Z_x,Z_y",
                &[
                    25.,
                    0.34231064431511327,
                    25.,
                    96.308537405036489,
                    25.,
                    96.00836537842892,
                ][..],
            ),
            ("Z_x,Z_y", &[25., 24638.844818059144][..]),
            ("Z_x,Z_y", &[25., 0.99999797344207764][..]),
        ]
        .into_iter()
        .enumerate()
        {
            let mut csv = Vec::new();
            state.plots[i]
                .write_csv(&ready, PLOTS[i].0, &[], false, &mut csv)
                .unwrap();
            assert!(csv.starts_with(b"\xEF\xBB\xBF"));
            let csv = std::str::from_utf8(&csv).unwrap();
            assert_eq!(csv.lines().nth(3), Some(header));
            let first = csv
                .lines()
                .nth(4)
                .unwrap()
                .split(',')
                .map(|value| value.parse::<f64>().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(first.len(), first_values.len());
            for (value, expected) in first.into_iter().zip(first_values) {
                assert!(
                    (value - expected).abs() <= 1e-10 + expected.abs() * 1e-6,
                    "plot {i}: {value} != {expected}"
                );
            }
            let (count, end_frequency, expected_sums): (_, _, &[f64]) = match i {
                0 => (20, 4000., &[16.94078062183279, 558.2671459983516, 370.3152558081989]),
                1 => (200, 5000., &[151940618057.01724]),
                _ => (200, 5000., &[200.00004410743713]),
            };
            let rows = csv.lines().skip(4)
                .map(|line| line.split(',').map(|value| value.parse::<f64>().unwrap()).collect::<Vec<_>>())
                .collect::<Vec<_>>();
            assert_eq!(rows.len(), count, "plot {i}");
            for (channel, expected_sum) in expected_sums.iter().copied().enumerate() {
                assert_eq!(rows.last().unwrap()[2 * channel], end_frequency, "plot {i}");
                let sum = rows.iter().map(|row| row[2 * channel + 1]).sum::<f64>();
                assert!((sum - expected_sum).abs() <= 1e-10 + expected_sum.abs() * 1e-6,
                    "plot {i}, channel {channel}: {sum} != {expected_sum}");
            }
        }
        let open = positions(&output, "图窗")[1];
        let pointer = |pressed| egui::Event::PointerButton {
            pos: open,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        paint(
            &mut state,
            &ready,
            false,
            vec![egui::Event::PointerMoved(open), pointer(true)],
        );
        let detached = paint(&mut state, &ready, false, vec![pointer(false)]);
        assert!(detached
            .viewport_output
            .values()
            .any(|view| { view.builder.title.as_deref() == Some("Dynamic stiffness") }));
        let detached_on_other_page = ctx.run(egui::RawInput::default(), |ctx| {
            state.render_detached(ctx, p, &mut None);
        });
        assert_eq!(detached_on_other_page.viewport_output.len(), 2);

        ctx.memory_mut(|memory| {
            memory.request_focus(egui::Id::new("foundation-vibration-channels"))
        });
        state.vibration_channels.text = "4;2,4".into();
        paint(&mut state, &ready, false, vec![]);
        assert_eq!(state.vibration_channels.committed, "2,3,4");
        let enter = egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        paint(&mut state, &ready, false, vec![enter]);
        let changed = wait(&|view| {
            view.foundation_report
                .as_ref()
                .is_some_and(|report| report.selection.vibration_channels == [3, 1])
        });
        assert_eq!(
            changed.foundation_report.as_ref().unwrap().vibration.len(),
            2
        );
        let csv_header = |state: &mut State, i: usize| {
            let mut csv = Vec::new();
            state.plots[i].write_csv(&Snapshot::default(), PLOTS[i].0, &[], false, &mut csv).unwrap();
            String::from_utf8(csv).unwrap().lines().nth(3).unwrap().to_owned()
        };
        paint(&mut state, &changed, true, vec![]);
        assert_eq!(csv_header(&mut state, 0), "X_x,X_y,Y_x,Y_y,Z_x,Z_y,Z_2_x,Z_2_y,X_2_x,X_2_y");
        assert_eq!(csv_header(&mut state, 1), "Z_x,Z_y,Z_2_x,Z_2_y");
        assert_eq!(csv_header(&mut state, 2), "Z_x,Z_y,Z_2_x,Z_2_y");

        state.request_redraw();
        state.sync_background(&changed, &runtime, p, true, &mut None);
        let held = csv_header(&mut state, 0);
        assert!(held.ends_with("Z_3_x,Z_3_y,X_3_x,X_3_y"));
        paint(&mut state, &changed, false, vec![]);
        assert_eq!(csv_header(&mut state, 0), held);

        state.request_redraw();
        paint(&mut state, &changed, false, vec![]);
        assert_eq!(csv_header(&mut state, 0), "Z_x,Z_y,X_x,X_y");

        state.clear_plots();
        let cleared = paint(&mut state, &changed, true, vec![]);
        assert!(state.plots.iter().all(|plot| !plot.foundation_has_data()));
        assert_eq!(cleared.viewport_output.len(), 2);
        state.request_redraw();
        paint(&mut state, &changed, true, vec![]);
        assert_eq!(csv_header(&mut state, 0), "Z_x,Z_y,X_x,X_y");

        state.responses.set("2".into());
        paint(&mut state, &changed, true, vec![]);
        assert!(state.requested_at_revision.is_some());
        state.clear_plots();
        let latest = wait(&|view| {
            view.foundation_report.as_ref().is_some_and(|report| report.selection.response_channels == [1])
        });
        state.request_background_redraw();
        paint(&mut state, &latest, true, vec![]);
        assert!(state.plots.iter().all(|plot| !plot.foundation_has_data()));
        state.request_redraw();
        let fresh = paint(&mut state, &latest, true, vec![]);
        assert_eq!(csv_header(&mut state, 0), "Z_x,Z_y,X_x,X_y");

        let vc = positions(&fresh, "VC A")[0];
        let event = |pressed| egui::Event::PointerButton {
            pos: vc,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        paint(&mut state, &latest, true, vec![egui::Event::PointerMoved(vc), event(true)]);
        paint(&mut state, &latest, true, vec![event(false)]);
        assert!(state.levels[0]);
        assert_eq!(csv_header(&mut state, 0), "Z_x,Z_y,X_x,X_y,Z_2_x,Z_2_y,X_2_x,X_2_y");
    }
}
