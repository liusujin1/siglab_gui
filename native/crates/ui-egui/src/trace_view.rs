use std::{
    cell::Cell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{atomic::AtomicBool, mpsc},
};

use vna_core::traces::TraceKind;
use vna_formats::{
    external_import::Imported,
    sdm::{self, Sampling},
};
use vna_ui::runtime::PlotSlot;

use crate::{
    batch_targets::Selection,
    dialogs,
    plot::{AnalysisPlotTarget, DisplaySeries, PlotExportFocus, PlotPanelState, StrokeKind},
    theme::{self, Palette},
    trace_data::{self, File, Tab, COHERENCE, MAGNITUDE, PHASE, POWER, TIME},
    trace_file_list::{self, Layout, ROW_HEIGHT},
    workspace_target_selection::{TargetKey, TargetSelection},
};
use vna_formats::external_import::ide_suffix;

type Key = (String, String);
type Loaded = Vec<(PathBuf, vna_core::Result<Imported>)>;

struct Source {
    path: PathBuf,
    key: Key,
    imported: Imported,
    tab: Tab,
    alias: Option<String>,
    range: [usize; 2],
    frequency: [f64; 2],
    sampling: Option<Sampling>,
    factors: BTreeMap<String, (f64, bool)>,
}

enum IdeEdit {
    Factor(String, f64),
    Enabled(String, bool),
    Suffixes([Option<f64>; 4]),
}

enum SourceAction {
    Delete,
    Clear,
}

const IDE_CATEGORIES: [&str; 4] = ["Prox", "FB", "ACC", "POS"];

impl Source {
    fn new(path: PathBuf, imported: Imported, tab: Tab) -> Self {
        let file = File {
            imported: &imported,
            tab,
        };
        let range = [1, file.sample_count()];
        let frequency = file.frequency_range(file.sample_rate());
        Self {
            key: source_key(&path),
            path,
            imported,
            tab,
            alias: None,
            range,
            frequency,
            sampling: None,
            factors: BTreeMap::new(),
        }
    }

    fn file(&self) -> File<'_> {
        File {
            imported: &self.imported,
            tab: self.tab,
        }
    }

    fn name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.imported.table.name)
    }

    fn factor(&self, name: &str) -> (f64, bool) {
        self.factors
            .get(name)
            .copied()
            .unwrap_or_else(|| (self.file().default_factor(name), true))
    }

    fn sdm_sampling(&self) -> Option<Sampling> {
        self.sampling
            .or_else(|| sdm::automatic_sampling(&self.imported.table))
    }

    fn transfer_context(&self) -> String {
        let format = |value| vna_core::units::format_significant(value, 6);
        let file = self.file();
        let [start, end] = self.frequency.map(format);
        let rate = file.sample_rate();
        if let Some(sampling) = self.sdm_sampling() {
            let effective = sampling.effective_rate().unwrap_or(rate);
            let mode = if self.sampling.is_some() { "手动" } else { "SDM" };
            let df = effective / file.sample_count() as f64;
            return format!("采样：{} Hz | 更新：{}（{mode}） | 有效：{} Hz | Δf：{} Hz | 频率范围：{start}-{end} Hz",
                format(sampling.sample_frequency_hz), format(f64::from(sampling.update_rate)),
                format(effective), format(df));
        }
        let frequencies = file.transfer_frequencies();
        let df = match frequencies {
            [first, second, ..] => second - first,
            _ => 0.,
        };
        format!("采样率：{} Hz | Δf：{} Hz | 频率范围：{start}-{end} Hz", format(rate), format(df))
    }

    fn commit_sampling(&mut self, sampling: Option<Sampling>) -> vna_core::Result<()> {
        let file = self.file();
        let rate = sampling
            .map(Sampling::effective_rate)
            .transpose()?
            .unwrap_or_else(|| file.sample_rate());
        self.frequency = file.frequency_range(rate);
        self.sampling = sampling;
        Ok(())
    }
}

fn source_key(path: &Path) -> Key {
    let resolved = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    let name = if priority(&resolved) < 2 {
        resolved.file_stem()
    } else {
        resolved.file_name()
    };
    (
        resolved
            .parent()
            .unwrap_or(Path::new(""))
            .to_string_lossy()
            .to_lowercase(),
        name.unwrap_or_default().to_string_lossy().to_lowercase(),
    )
}

fn priority(path: &Path) -> u8 {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("txt") => 0,
        Some("mat") => 1,
        _ => 2,
    }
}

fn prefer_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut selected: Vec<PathBuf> = Vec::new();
    let mut indices = BTreeMap::new();
    for path in paths {
        let index = *indices.entry(source_key(&path)).or_insert(selected.len());
        if index == selected.len() {
            selected.push(path);
        } else if priority(&path) <= priority(&selected[index]) {
            selected[index] = path;
        }
    }
    selected
}

const TITLES: [&str; 5] = ["时域", "PSD", "幅频响应", "相频响应", "相干性"];
const INITIAL_TITLES: [[&str; 5]; 5] = [
    ["IDE 时域", "IDE PSD", "", "", ""],
    ["HAC 时域", "", "", "", ""],
    ["Cangfu Trace 时域", "Cangfu Trace PSD", "", "", ""],
    ["IDE Trans 时域", "IDE Trans 功率谱", "IDE Trans 幅频响应", "IDE Trans 相频响应", "IDE Trans 相干性"],
    ["HAC Trans 时域", "", "HAC Trans 幅频响应", "HAC Trans 相频响应", "HAC Trans 相干性"],
];
const TRACES: [TraceKind; 5] = [
    TraceKind::Time,
    TraceKind::Psd,
    TraceKind::Frf,
    TraceKind::Frf,
    TraceKind::Coherence,
];
const PANEL_IDS: [[&str; 5]; 5] = [
    ["ide-time", "ide-psd", "ide-mag", "ide-phase", "ide-coh"],
    ["hac-time", "hac-psd", "hac-mag", "hac-phase", "hac-coh"],
    [
        "cangfu-time",
        "cangfu-psd",
        "cangfu-mag",
        "cangfu-phase",
        "cangfu-coh",
    ],
    ["sdm-time", "sdm-psd", "sdm-mag", "sdm-phase", "sdm-coh"],
    [
        "hac-trans-time",
        "hac-trans-psd",
        "hac-trans-mag",
        "hac-trans-phase",
        "hac-trans-coh",
    ],
];

struct TabView {
    time_axis: bool,
    subplots: bool,
    group: &'static str,
    channels: Selection<String>,
    suffix_factors: [String; 4],
    suffix_present: [bool; 4],
    section: usize,
    plot_split: [f32; 2],
    loop_transfer: bool,
    populated: [bool; 5],
    panels: Vec<PlotPanelState>,
}

impl TabView {
    fn new(tab: Tab, focus: &PlotExportFocus) -> Self {
        Self {
            time_axis: false,
            subplots: false,
            group: "(none)",
            channels: Default::default(),
            suffix_factors: Default::default(),
            suffix_present: [false; 4],
            section: 0,
            plot_split: [0.5; 2],
            loop_transfer: false,
            populated: [false; 5],
            panels: (0..TITLES.len())
                .map(|index| {
                    let mut panel = PlotPanelState::new(
                        PANEL_IDS[tab as usize][index],
                        INITIAL_TITLES[tab as usize][index],
                        TRACES[index],
                    );
                    // Qt enables logarithmic axes when it plots data; empty tabs start linear.
                    panel.log_y = false;
                    panel.share_diagnostic_export_focus(focus);
                    panel
                })
                .collect(),
        }
    }

    fn clear(&mut self, tab: Tab, p: Palette) {
        for (index, panel) in self.panels.iter_mut().enumerate() {
            let (axes, log) = axes(tab, self.time_axis, index);
            let _ = panel.set_diagnostic_series(
                Vec::new(),
                axes,
                TITLES[index].into(),
                log,
                false,
                false,
                p.dark,
            );
        }
        self.populated = [false; 5];
    }
}

pub(crate) struct View {
    sources: Vec<Source>,
    selection: TargetSelection<Key>,
    pending: Option<mpsc::Receiver<(Loaded, Vec<PathBuf>)>>,
    load_failure: Option<(String, String)>,
    rename: String,
    tab: Tab,
    tabs: Vec<TabView>,
    export_focus: PlotExportFocus,
    last_directory: Option<PathBuf>,
    demean: bool,
    hold: bool,
    width: f32,
}

impl Default for View {
    fn default() -> Self {
        let export_focus = PlotExportFocus::default();
        Self {
            sources: Vec::new(),
            selection: Default::default(),
            pending: None,
            load_failure: None,
            rename: String::new(),
            tab: Tab::Ide,
            tabs: Tab::ALL.into_iter().map(|tab| TabView::new(tab, &export_focus)).collect(),
            export_focus,
            last_directory: None,
            demean: false,
            hold: false,
            width: 300.,
        }
    }
}

impl View {
    pub(crate) fn load_failure_details(&self, status: &str) -> Option<&str> {
        self.load_failure.as_ref().and_then(|(summary, details)| {
            (summary == status).then_some(details.as_str())
        })
    }

    fn current_index(&self) -> Option<usize> {
        self.sources
            .iter()
            .position(|source| Some(&source.key) == self.selection.current_id())
    }

    fn source_keys(&self) -> Vec<Key> {
        self.sources.iter().map(|source| source.key.clone()).collect()
    }

    fn set_tab(&mut self, tab: Tab) {
        self.tab = tab;
        if !tab.is_transfer() && self.tabs[tab as usize].subplots {
            self.hold = false;
        }
    }

    fn activate(&mut self, index: usize) {
        let source = &self.sources[index];
        if self.selection.current_id() != Some(&source.key) {
            self.selection.focus_row(source.key.clone());
        }
        self.rename = source.name().to_owned();
        let kind = source.tab;
        let available: Vec<_> = source
            .file()
            .channel_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
        self.set_tab(kind);
        let tab = &mut self.tabs[kind as usize];
        tab.channels.retain(&available);
        if self.tab == Tab::Hac
            && tab.group != "All Channels"
            && vna_formats::hac_group_indices(&available, tab.group).is_empty()
        {
            tab.group = vna_formats::HAC_GROUPS
                .into_iter()
                .find(|label| !vna_formats::hac_group_indices(&available, label).is_empty())
                .unwrap_or("All Channels");
            tab.channels.replace(Vec::new());
        }
        if self.tab == Tab::Ide {
            self.refresh_ide_suffixes(index);
        }
    }

    fn refresh_ide_suffixes(&mut self, index: usize) {
        let source = &self.sources[index];
        let state = &mut self.tabs[Tab::Ide as usize];
        let file = source.file();
        let names = file.channel_names();
        for (index, category) in state.suffix_factors.iter_mut().enumerate() {
            let mut values = names
                .iter()
                .copied()
                .filter(|name| ide_suffix(name) == Some(index))
                .map(|name| source.factor(name).0);
            let first = values.next();
            state.suffix_present[index] = first.is_some();
            *category = first.map_or_else(String::new, |first| {
                if values.all(|value| (value - first).abs() <= 1e-12) {
                    first.to_string()
                } else {
                    "mixed".into()
                }
            });
        }
    }

    fn apply_ide_edit(&mut self, current: usize, edit: IdeEdit) -> Option<String> {
        let selected = self.selection.selected();
        let has_selected_ide = self
            .sources
            .iter()
            .any(|source| source.tab == Tab::Ide && selected.contains(&source.key));
        let mut target_count = 0;
        let mut updated = 0;
        for (_, source) in self
            .sources
            .iter_mut()
            .enumerate()
            .filter(|(index, source)| {
                source.tab == Tab::Ide
                    && if has_selected_ide {
                        selected.contains(&source.key)
                    } else {
                        *index == current
                    }
            })
        {
            target_count += 1;
            let names = source
                .file()
                .channel_names()
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            for name in names {
                let previous = source.factor(&name);
                let factor_and_enabled = match &edit {
                    IdeEdit::Factor(channel, factor) if channel == &name => (*factor, previous.1),
                    IdeEdit::Enabled(channel, enabled) if channel == &name => {
                        (previous.0, *enabled)
                    }
                    IdeEdit::Suffixes(factors) => {
                        let Some(factor) = ide_suffix(&name).and_then(|index| factors[index])
                        else {
                            continue;
                        };
                        (factor, previous.1)
                    }
                    _ => continue,
                };
                source.factors.insert(name, factor_and_enabled);
                updated += 1;
            }
        }
        self.refresh_ide_suffixes(current);
        match edit {
            IdeEdit::Factor(..) if updated > 1 => {
                Some(format!("已批量更新工程系数：{updated} 个文件"))
            }
            IdeEdit::Enabled(..) if updated > 1 => {
                Some(format!("已批量更新通道启用状态：{updated} 个文件"))
            }
            IdeEdit::Suffixes(_) => {
                Some(format!("已按后缀应用工程系数：{updated} 个通道，{target_count} 个文件"))
            }
            _ => None,
        }
    }

    fn start_load(&mut self, paths: Vec<PathBuf>, ctx: &egui::Context) {
        if paths.is_empty() || self.pending.is_some() {
            return;
        }
        let paths = prefer_paths(paths)
            .into_iter()
            .filter(|path| {
                !self
                    .sources
                    .iter()
                    .any(|old| old.key == source_key(path) && priority(&old.path) < priority(path))
            })
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return;
        }
        let (send, receive) = mpsc::channel();
        self.load_failure = None;
        self.pending = Some(receive);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let mut paths = paths.into_iter();
            let mut loaded = Vec::new();
            while let Some(path) = paths.next() {
                let result = trace_data::load(&path, &cancel);
                let failed = result.is_err();
                loaded.push((path, result));
                if failed {
                    break;
                }
            }
            let _ = send.send((loaded, paths.collect()));
            ctx.request_repaint();
        });
    }

    fn finish_load(&mut self, p: Palette, status: &mut Option<String>) {
        let Some(pending) = &self.pending else {
            return;
        };
        match pending.try_recv() {
            Ok((loaded, skipped)) => {
                self.pending = None;
                self.install(loaded, &skipped, p, status);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                *status = Some("读取测试数据的后台任务异常退出".into());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn install(&mut self, loaded: Loaded, skipped: &[PathBuf], p: Palette, status: &mut Option<String>) {
        if let Some(directory) = loaded.last().and_then(|(path, _)| path.parent()) {
            self.last_directory = Some(directory.to_owned());
        }
        let mut count = 0;
        let mut failures = Vec::new();
        let mut last_transfer = None;
        let mut reloaded = Vec::new();
        for (path, imported) in loaded {
            let imported = match imported {
                Ok(value) => value,
                Err(error) => {
                    failures.push(format!(
                        "{}: {error}",
                        path.file_name().unwrap_or(path.as_os_str()).to_string_lossy()
                    ));
                    continue;
                }
            };
            let Some(tab) = Tab::from_import(&imported) else {
                continue;
            };
            let mut source = Source::new(path, imported, tab);
            let index = self
                .sources
                .iter()
                .position(|existing| existing.key == source.key)
                .unwrap_or(self.sources.len());
            if let Some(previous) = self.sources.get_mut(index) {
                source.alias = previous.alias.take();
                *previous = source;
                reloaded.push(index);
            } else {
                self.sources.push(source);
            }
            if tab.is_transfer() {
                last_transfer = Some(index);
            }
            count += 1;
        }
        if let Some(index) = last_transfer
            .or_else(|| self.current_index())
            .or_else(|| (!self.sources.is_empty()).then_some(0))
        {
            if last_transfer.is_some() || self.selection.current_id().is_none() {
                self.selection.click(&self.source_keys(), index, false, false);
            }
            self.activate(index);
            if reloaded.contains(&index) {
                self.tabs[self.tab as usize].clear(self.tab, p);
                self.close_plot_windows();
                self.draw(p, status);
            }
        }
        let summary = if failures.is_empty() {
            self.load_failure = None;
            format!("已读取 {count} 个测试文件")
        } else {
            let summary = format!("读取测试文件 · 成功 {count} · 失败 {}", failures.len());
            let summary = if skipped.is_empty() {
                summary
            } else {
                failures.extend(skipped.iter().map(|path| {
                    let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy();
                    format!("[跳过] {name}: 上一文件加载失败，未读取")
                }));
                format!("{summary} · 跳过 {}", skipped.len())
            };
            self.load_failure = Some((summary.clone(), failures.join("\n")));
            summary
        };
        *status = Some(summary);
    }

    fn remove_selected(&mut self, p: Palette, status: &mut Option<String>) {
        let mut remaining = self.source_keys();
        let count = self.selection.remove_selected(&mut remaining);
        if count != 0 {
            self.sources.retain(|source| remaining.contains(&source.key));
        }
        if let Some(index) = self.current_index() {
            self.activate(index);
            self.draw(p, status);
        } else {
            self.rename.clear();
        }
        *status = Some(format!("已删除测试文件：{count} 个"));
    }

    fn clear_all(&mut self, p: Palette, status: &mut Option<String>) {
        self.sources.clear();
        self.selection = TargetSelection::default();
        self.rename.clear();
        for (kind, tab) in Tab::ALL.into_iter().zip(&mut self.tabs) {
            tab.channels.replace(Vec::new());
            tab.group = "(none)";
            tab.clear(kind, p);
        }
        self.close_plot_windows();
        *status = Some("减振器软件测试数据分析已清空".into());
    }

    fn close_plot_windows(&mut self) {
        for panel in self.tabs.iter_mut().flat_map(|tab| &mut tab.panels) {
            panel.close_detached();
        }
    }

    fn draw(&mut self, p: Palette, status: &mut Option<String>) {
        match self.rebuild(p) {
            Ok(count) => *status = Some(format!("已绘制 {}：{count} 个文件", self.tab.label())),
            Err(error) => *status = Some(error.to_string()),
        }
    }

    fn rebuild(&mut self, p: Palette) -> vna_core::Result<usize> {
        let tab = &mut self.tabs[self.tab as usize];
        let chosen = self.selection.selected();
        let current = self.selection.current_id();
        let mut sources: Vec<_> = self
            .sources
            .iter()
            .filter(|source| {
                source.tab == self.tab
                    && if chosen.is_empty() {
                        Some(&source.key) == current
                    } else {
                        chosen.contains(&source.key)
                    }
            })
            .collect();
        if sources.is_empty() {
            let message = if current.is_none() {
                "未选择测试文件".into()
            } else {
                format!("当前页面需要选择 {} 文件", self.tab.label())
            };
            return Err(vna_core::Error::Invalid(message));
        }
        let loop_transfer = sources
            .iter()
            .find(|source| Some(&source.key) == current)
            .unwrap_or(&sources[0])
            .file()
            .is_loop_transfer();
        sources.retain(|source| source.file().is_loop_transfer() == loop_transfer);
        let title_source = if sources.len() == 1 {
            sources[0].name().to_owned()
        } else {
            format!("{} 个文件", sources.len())
        };
        let mut output: [Vec<DisplaySeries>; 5] = Default::default();
        let mut points = 0_usize;
        for source in &sources {
            let options = trace_data::Options {
                range: source.range,
                frequency: source.frequency,
                time_axis: tab.time_axis,
                demean: self.demean,
                group: tab.group,
                channels: tab.channels.selected(),
                factors: &source.factors,
                sdm_rate: source.sampling.map(Sampling::effective_rate).transpose()?,
            };
            let curves = trace_data::prepare(
                &source.file(),
                source.name(),
                sources.len() > 1 || source.alias.is_some(),
                &options,
            )?;
            for (index, (target, curves)) in output.iter_mut().zip(curves).enumerate() {
                let (_, [log_x, log_y]) = axes(self.tab, tab.time_axis, index);
                for mut curve in curves {
                    trace_data::retain_plot_points(&mut curve, log_x, log_y && !tab.subplots);
                    if curve.x.is_empty() {
                        continue;
                    }
                    points += curve.x.len();
                    if points > vna_formats::project::HELD_POINTS_LIMIT {
                        return Err(vna_core::Error::Invalid(
                            "测试数据绘图达到点数上限，请缩小样本范围".into(),
                        ));
                    }
                    target.push(DisplaySeries {
                        key: String::new(),
                        label: curve.label,
                        x: curve.x,
                        y: curve.y,
                        color: p.accent,
                        palette_slot: None,
                        stroke: StrokeKind::Solid,
                        width: 1.2,
                        is_reference: false,
                    });
                }
            }
        }
        if output.iter().all(Vec::is_empty) {
            return Err(vna_core::Error::Invalid("当前设置没有可绘制的曲线".into()));
        }
        let hold = self.hold && !tab.subplots && tab.loop_transfer == loop_transfer;
        tab.loop_transfer = loop_transfer;
        for (index, series) in output.into_iter().enumerate() {
            let (axes, log) = axes(self.tab, tab.time_axis, index);
            let hold_panel =
                hold && !(self.tab == Tab::Cangfu && index == PHASE && series.is_empty());
            let populated = !series.is_empty() || (hold_panel && tab.populated[index]);
            let title = if self.tab == Tab::Cangfu && index == PHASE && !populated {
                "Cangfu Trace 相频响应 - 未提供相位".to_owned()
            } else {
                let separator = match (self.tab, index) {
                    (Tab::Hac, TIME) => " | ",
                    (Tab::IdeTrans | Tab::HacTrans, MAGNITUDE) => "- ",
                    _ => " - ",
                };
                format!(
                    "{}{separator}{title_source}",
                    plot_title(self.tab, index, tab.group)
                )
            };
            tab.panels[index].set_diagnostic_series(
                series,
                axes,
                title,
                log,
                tab.subplots && !self.tab.is_transfer(),
                hold_panel,
                p.dark,
            )?;
            if populated && !tab.subplots {
                let range = match index {
                    PHASE => Some([-187.2, 187.2]),
                    COHERENCE => Some([-0.02, 1.02]),
                    _ => None,
                };
                if range.is_some() {
                    tab.panels[index].restore_ranges([None, range]);
                }
            }
            tab.populated[index] = populated;
        }
        Ok(sources.len())
    }

    fn data_controls(&mut self, ui: &mut egui::Ui, p: Palette) -> (bool, Option<SourceAction>) {
        let mut redraw = false;
        let mut action = None;
        theme::group_label_above(ui, "1. 数据", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(self.pending.is_none(), |ui| {
                    if theme::primary_button(ui, "加载文件", p).clicked() {
                        let paths = dialogs::open_files_in(
                            "加载减振器软件测试数据",
                            &[
                                ("测试数据", "*.txt;*.csv;*.dat;*.mat;*.rpt;*.para;*.sdm"),
                                ("所有文件 (*.*)", "*.*"),
                            ],
                            true,
                            self.last_directory.as_deref(),
                        );
                        self.start_load(paths, ui.ctx());
                    }
                    if theme::danger_button(ui, "删除", p).clicked() {
                        action = Some(SourceAction::Delete);
                    }
                    if ui.button("清空全部").clicked() {
                        action = Some(SourceAction::Clear);
                    }
                });
            });
            let current = self.current_index();
            theme::gray_cell_bar(
                ui,
                current.map_or("未选择文件", |index| self.sources[index].name()),
                p,
            );
            let idle = self.pending.is_none();
            ui.add_enabled_ui(idle, |ui| {
                ui.horizontal(|ui| {
                    ui.label("重命名");
                    let response = ui.add_enabled(
                        current.is_some(),
                        egui::TextEdit::singleline(&mut self.rename)
                            .id_source("trace-rename")
                            .desired_width(ui.available_width()),
                    );
                    let enter =
                        response.has_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
                    if let Some(index) = current.filter(|_| idle && (enter || response.lost_focus()))
                    {
                        let name = self.rename.trim();
                        if name.is_empty() {
                            self.rename = self.sources[index].name().to_owned();
                        } else if name != self.sources[index].name() {
                            self.sources[index].alias = Some(name.to_owned());
                            redraw = true;
                        }
                    }
                });
                theme::white_list_frame(p).show(ui, |ui| {
                    redraw |= self.file_list(ui);
                });
            });
        });
        (redraw, action)
    }

    fn file_list(&mut self, ui: &mut egui::Ui) -> bool {
        let layout = match self.tab {
            Tab::IdeTrans => Layout::IdeTransfer,
            Tab::HacTrans => Layout::HacTransfer,
            _ => Layout::Trace,
        };
        let height = layout.height(ui.ctx().screen_rect().height());
        if self.sources.is_empty() {
            ui.allocate_space(egui::vec2(ui.available_width(), height));
            return false;
        }
        let focus = ui.make_persistent_id("trace-files-focus");
        let focused = ui.is_enabled() && ui.memory(|memory| memory.has_focus(focus));
        let keys = self.source_keys();
        let previous = self.selection.current_index(&keys);
        let mut list = egui::ScrollArea::vertical()
            .id_source("trace-files")
            .max_height(height)
            .min_scrolled_height(height)
            .auto_shrink([false, false]);
        let visible_count = trace_file_list::visible_rows(height);
        let page = visible_count.saturating_sub(1).max(1);
        let mut redraw = false;
        if focused {
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    focus,
                    egui::EventFilter {
                        vertical_arrows: true,
                        ..Default::default()
                    },
                );
            });
            let list_id = ui.make_persistent_id(egui::Id::new("trace-files"));
            let mut first = egui::scroll_area::State::load(ui.ctx(), list_id)
                .map_or(0, |state| (state.offset.y / ROW_HEIGHT).round() as usize);
            let mut moved = false;
            for (key, modifiers) in trace_list_events(ui) {
                let before = self.selection.current_index(&keys);
                redraw |= self.selection.key(&keys, key, page, modifiers.command, modifiers.shift);
                if let Some(row) = self.selection.current_index(&keys).filter(|row| Some(*row) != before)
                {
                    first = trace_file_list::reveal_row(first, row, visible_count, keys.len());
                    moved = true;
                }
            }
            if moved {
                list = list.vertical_scroll_offset(first as f32 * ROW_HEIGHT);
            }
        }
        let current = self.selection.current_index(&keys);
        list.show_viewport(ui, |ui, viewport| {
            ui.spacing_mut().item_spacing.y = 0.;
            let row_count = self.sources.len();
            let first = (viewport.min.y / ROW_HEIGHT).floor() as usize;
            let end = ((viewport.max.y / ROW_HEIGHT).ceil() as usize).min(row_count);
            ui.set_clip_rect(ui.clip_rect().intersect(viewport.translate(ui.max_rect().min.to_vec2())));
            ui.interact(ui.clip_rect(), focus, egui::Sense::focusable_noninteractive());
            ui.add_space(first as f32 * ROW_HEIGHT);
            ui.skip_ahead_auto_ids(first);
            for index in first..end {
                let source = &self.sources[index];
                let label = format!("{} ({})", source.name(), source.tab.label());
                let selected = self.selection.selected().contains(&source.key);
                let size = egui::vec2(ui.available_width(), ROW_HEIGHT);
                let sense = egui::Sense {
                    focusable: false,
                    ..egui::Sense::click()
                };
                let (rect, response) = ui.allocate_exact_size(size, sense);
                let visuals = ui.style().interact_selectable(&response, selected);
                if selected || response.hovered() {
                    ui.painter().rect(
                        rect,
                        visuals.rounding,
                        visuals.weak_bg_fill,
                        visuals.bg_stroke,
                    );
                } else if index % 2 != 0 {
                    ui.painter().rect_filled(rect, 0.0, ui.visuals().faint_bg_color);
                }
                if index + 1 < row_count {
                    ui.painter().hline(
                        rect.x_range(),
                        rect.bottom(),
                        egui::Stroke::new(0.75, ui.visuals().widgets.noninteractive.bg_stroke.color),
                    );
                }
                if focused && current == Some(index) {
                    ui.painter().rect_stroke(rect.shrink(1.), 0., ui.visuals().selection.stroke);
                }
                let padding = ui.spacing().button_padding.x;
                let mut text = egui::text::LayoutJob::simple(
                    label.clone(),
                    egui::TextStyle::Body.resolve(ui.style()),
                    visuals.text_color(),
                    (rect.width() - 2. * padding).max(0.),
                );
                text.wrap.max_rows = 1;
                text.wrap.break_anywhere = true;
                let text = ui.fonts(|fonts| fonts.layout_job(text));
                ui.painter().galley(
                    rect.left_center() + egui::vec2(padding, -0.5 * text.size().y),
                    text,
                    visuals.text_color(),
                );
                if response.on_hover_text(label).clicked() {
                    ui.memory_mut(|memory| memory.request_focus(focus));
                    let modifiers = ui.input(|input| input.modifiers);
                    redraw |= self.selection.click(&keys, index, modifiers.command, modifiers.shift);
                }
            }
            // Let the last scroll offset align to a full row, even with a partial row at the edge.
            let tail = height - visible_count as f32 * ROW_HEIGHT;
            let content_height = row_count as f32 * ROW_HEIGHT
                + if row_count > visible_count { tail } else { 0. };
            ui.set_min_height(content_height);
        });
        if let Some(index) = self
            .selection
            .current_index(&keys)
            .filter(|index| Some(*index) != previous)
        {
            self.activate(index);
            return true;
        }
        redraw
    }

    fn settings_controls(
        &mut self,
        ui: &mut egui::Ui,
        p: Palette,
        status: &mut Option<String>,
    ) -> bool {
        let kind = self.tab;
        let index = self
            .current_index()
            .filter(|&index| self.sources[index].tab == kind);
        let tab = &mut self.tabs[kind as usize];
        let mut redraw = false;
        let mut ide_edits = Vec::new();
        theme::group_label_above(ui, &format!("2. {} 设置", kind.label()), p);
        theme::group_box_frame(p).show(ui, |ui| {
            let width = ui.available_width();
            ui.set_min_width(width);
            let label_width = 62.;
            let field_width = width - label_width - ui.spacing().item_spacing.x;
            let Some(source) = index.map(|index| &mut self.sources[index]) else {
                ui.add_enabled_ui(false, |ui| {
                    if kind.is_transfer() {
                        ui.horizontal(|ui| {
                            ui.label("频率范围");
                            ui.add(egui::DragValue::new(&mut 0.1).fixed_decimals(4).suffix(" Hz"));
                            ui.label("至");
                            ui.add(egui::DragValue::new(&mut 400.).fixed_decimals(4).suffix(" Hz"));
                        });
                        if kind == Tab::IdeTrans {
                            ui.horizontal(|ui| {
                                ui.label("采样/更新");
                                ui.add(egui::DragValue::new(&mut 1.).fixed_decimals(1).suffix(" Hz"));
                                ui.label("÷");
                                ui.add(egui::DragValue::new(&mut 1));
                                let _ = ui.button("自动");
                            });
                        }
                        return;
                    }
                    ui.horizontal(|ui| {
                        let (title, value) = if kind == Tab::Hac {
                            ("预设分组", "")
                        } else {
                            ("X 轴", if tab.time_axis { "时间 (s)" } else { "样本序号" })
                        };
                        trace_field_label(ui, title, label_width);
                        egui::ComboBox::from_id_source("trace-no-source-axis")
                            .selected_text(value)
                            .width(field_width)
                            .show_ui(ui, |_| {});
                    });
                    ui.horizontal(|ui| plot_mode_combo(ui, &mut tab.subplots, label_width, field_width));
                    ui.horizontal(|ui| {
                        trace_field_label(ui, "样本范围", label_width);
                        edit_range(ui, &mut [1, 1], 1..=1);
                    });
                    ui.label("通道");
                    theme::white_list_frame(p).show(ui, |ui| {
                        ui.allocate_space(egui::vec2(ui.available_width(), 48.));
                    });
                });
                return;
            };
            if kind.is_transfer() {
                let rate = source
                    .sdm_sampling()
                    .and_then(|sampling| sampling.effective_rate().ok())
                    .unwrap_or_else(|| source.file().sample_rate());
                let max = source.file().frequency_range(rate)[1]
                    .max(source.frequency[1])
                    .max(1.);
                ui.horizontal(|ui| {
                    ui.label("频率范围");
                    for (index, value) in source.frequency.iter_mut().enumerate() {
                        if index == 1 {
                            ui.label("至");
                        }
                        redraw |= ui
                            .add(
                                egui::DragValue::new(value)
                                    .clamp_range(0. ..=max)
                                    .fixed_decimals(4)
                                    .suffix(" Hz")
                                    .update_while_editing(false),
                            )
                            .changed();
                    }
                });
                if let Some(before) = source.sdm_sampling() {
                    let mut sampling = before;
                    let mut automatic = false;
                    ui.horizontal(|ui| {
                        ui.label("采样/更新");
                        ui.add(
                            egui::DragValue::new(&mut sampling.sample_frequency_hz)
                                .clamp_range(1e-6..=1e8)
                                .fixed_decimals(1)
                                .suffix(" Hz")
                                .update_while_editing(false),
                        );
                        ui.label("÷");
                        ui.add(
                            egui::DragValue::new(&mut sampling.update_rate)
                                .clamp_range(1..=1_000_000)
                                .update_while_editing(false),
                        );
                        automatic = ui
                            .add_enabled(source.sampling.is_some(), egui::Button::new("自动"))
                            .clicked();
                    });
                    if automatic || before != sampling {
                        match source.commit_sampling((!automatic).then_some(sampling)) {
                            Ok(()) => redraw = true,
                            Err(error) => *status = Some(error.to_string()),
                        }
                    }
                    if let Some(data) = &source.imported.dataset {
                        if let [input, response, ..] = data.channel_names.as_slice() {
                            let origin = match source
                                .imported
                                .table
                                .metadata
                                .get("time_source")
                                .map(String::as_str)
                            {
                                Some("sdm_raw") => "SDM 原始时域",
                                Some("spectrum_ifft") => "频谱反变换",
                                _ => "无",
                            };
                            let count = source.file().sample_count();
                            let text = format!(
                                "{input} → {response} | 时域：{origin} | 点数：{count}/{}",
                                count / 2
                            );
                            ui.add(egui::Label::new(&text).truncate(true))
                                .on_hover_text(text);
                        }
                    }
                }
                return;
            }
            let file = source.file();
            let names = file
                .channel_names()
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let sample_count = file.sample_count();
            let is_loop_transfer = file.is_loop_transfer();
            if kind == Tab::Hac {
                ui.horizontal(|ui| {
                    trace_field_label(ui, "预设分组", label_width);
                    let group = tab.group;
                    egui::ComboBox::from_id_source("trace-hac-group")
                        .selected_text(group)
                        .width(field_width)
                        .show_ui(ui, |ui| {
                            let available = vna_formats::HAC_GROUPS
                                .into_iter()
                                .filter(|label| {
                                    !vna_formats::hac_group_indices(&names, label).is_empty()
                                })
                                .chain(std::iter::once("All Channels"));
                            for label in available {
                                ui.selectable_value(&mut tab.group, label, label);
                            }
                        });
                    if tab.group != group {
                        tab.channels.replace(Vec::new());
                        redraw = true;
                    }
                });
            } else {
                ui.add_enabled_ui(!is_loop_transfer, |ui| {
                    ui.horizontal(|ui| {
                        trace_field_label(ui, "X 轴", label_width);
                        let previous = tab.time_axis;
                        egui::ComboBox::from_id_source("trace-x-axis")
                            .selected_text(if previous {
                                "时间 (s)"
                            } else {
                                "样本序号"
                            })
                            .width(field_width)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut tab.time_axis, false, "样本序号");
                                ui.selectable_value(&mut tab.time_axis, true, "时间 (s)");
                            });
                        redraw |= previous != tab.time_axis;
                    })
                });
            }
            let previous_mode = tab.subplots;
            ui.horizontal(|ui| plot_mode_combo(ui, &mut tab.subplots, label_width, field_width));
            redraw |= previous_mode != tab.subplots;
            if tab.subplots {
                self.hold = false;
            }
            ui.horizontal(|ui| {
                let label = if is_loop_transfer {
                    "频点范围"
                } else {
                    "样本范围"
                };
                trace_field_label(ui, label, label_width);
                redraw |= edit_range(ui, &mut source.range, 1..=sample_count);
            });
            ui.label("通道");
            let names = if kind == Tab::Hac && tab.group != "All Channels" {
                vna_formats::hac_group_indices(&names, tab.group)
                    .into_iter()
                    .map(|index| names[index].clone())
                    .collect()
            } else {
                names
            };
            theme::white_list_frame(p).show(ui, |ui| {
                egui::ScrollArea::vertical()
                    .id_source("trace-channels")
                    .max_height(90.)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let default_count = if kind == Tab::Cangfu && !is_loop_transfer {
                            8
                        } else {
                            names.len()
                        };
                        for (index, name) in names.iter().enumerate() {
                            let selected = if tab.channels.selected().is_empty() {
                                index < default_count
                            } else {
                                tab.channels.selected().contains(name)
                            };
                            let row = ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                                ui.selectable_label(selected, name)
                            }).inner;
                            if row.clicked() {
                                let modifiers = ui.input(|input| input.modifiers);
                                if modifiers.command && tab.channels.selected().is_empty() {
                                    tab.channels.replace(
                                        names.iter().take(default_count).cloned().collect(),
                                    );
                                }
                                tab.channels.click(
                                    &names,
                                    index,
                                    modifiers.command,
                                    modifiers.shift,
                                );
                                redraw = true;
                            }
                        }
                    });
            });
            if kind == Tab::Ide {
                ui.label("按后缀工程系数");
                ui.columns(2, |columns| {
                    for (column, ui) in columns.iter_mut().enumerate() {
                        for index in [column, column + 2] {
                            ui.horizontal(|ui| {
                                trace_field_label(ui, IDE_CATEGORIES[index], 32.);
                                ui.add_enabled(
                                    tab.suffix_present[index],
                                    egui::TextEdit::singleline(&mut tab.suffix_factors[index])
                                        .desired_width((ui.available_width() - 8.).max(1.)),
                                );
                            });
                        }
                    }
                });
                if ui
                    .add_enabled(
                        tab.suffix_present.contains(&true),
                        egui::Button::new("按后缀应用"),
                    )
                    .clicked()
                {
                    match parse_suffix_factors(&tab.suffix_factors) {
                        Ok(factors) => ide_edits.push(IdeEdit::Suffixes(factors)),
                        Err(error) => *status = Some(error),
                    }
                }
                ui.label("工程单位");
                let gap = ui.spacing().item_spacing.x;
                let factor_width = (width * 0.24).clamp(64., 100.);
                let name_width = (width - factor_width - 58. - 2. * gap).max(40.);
                let row_height = ui.spacing().interact_size.y;
                egui::Grid::new("trace-ide-eu")
                    .num_columns(3)
                    .striped(true)
                    .show(ui, |ui| {
                        for name in &names {
                            let (mut factor, mut enabled) = source.factor(name);
                            let invalid = Cell::new(false);
                            trace_field_label(ui, name, name_width);
                            let changed = ui.push_id((&source.key, name), |ui| {
                                ui.add_sized(
                                    [factor_width, row_height],
                                    egui::DragValue::new(&mut factor)
                                        .speed(0.01)
                                        .custom_formatter(|value, _| vna_core::units::format_significant(value, 8))
                                        .custom_parser(|text| {
                                            let value = parse_ide_factor(text);
                                            invalid.set(value.is_none());
                                            value
                                        })
                                        .update_while_editing(false),
                                )
                                .changed()
                            }).inner;
                            if invalid.get() || !factor.is_finite() || factor == 0. {
                                *status = Some("工程系数必须是有限且非零的数值".into());
                            } else if changed {
                                ide_edits.push(IdeEdit::Factor(name.clone(), factor));
                            }
                            if ui.checkbox(&mut enabled, "启用").changed() {
                                ide_edits.push(IdeEdit::Enabled(name.clone(), enabled));
                            }
                            ui.end_row();
                        }
                    });
            }
        });
        if let Some(index) = index {
            for edit in ide_edits {
                if let Some(feedback) = self.apply_ide_edit(index, edit) {
                    *status = Some(feedback);
                }
                redraw = true;
            }
        }
        redraw
    }

    fn actions(&mut self, ui: &mut egui::Ui, p: Palette, status: &mut Option<String>) -> bool {
        let (index, name) = self.export_target();
        theme::group_label_above(ui, "3. 操作", p);
        theme::group_box_frame(p)
            .show(ui, |ui| {
                let tab = &mut self.tabs[self.tab as usize];
                let mut redraw = false;
                let height = ui.spacing().interact_size.y;
                ui.columns(2, |columns| {
                    let size = egui::vec2(columns[0].available_width(), height);
                    redraw |= columns[0].add_sized(size, theme::primary_action("绘图", p)).clicked();
                    if columns[1].add_sized(size, egui::Button::new("导出当前数据")).clicked() {
                        let path = self.last_directory.as_deref().unwrap_or(Path::new("")).join(name);
                        export_plot(&mut tab.panels[index], &path, p, status);
                    }
                });
                ui.columns(2, |columns| {
                    let size = egui::vec2(columns[0].available_width(), height);
                    let demean = if self.demean { "去均值:开" } else { "去均值:关" };
                    if columns[0].add_sized(size, theme::success_toggle(self.demean, demean, p)).clicked() {
                        self.demean = !self.demean;
                        redraw |= !self.sources.is_empty();
                    }
                    let hold = if self.hold { "保持曲线:开" } else { "保持曲线:关" };
                    if theme::centered_button(&mut columns[1], size, !tab.subplots || self.tab.is_transfer(),
                        theme::success_toggle(self.hold, hold, p)).clicked() {
                        self.hold = !self.hold;
                    }
                });
                redraw
            })
            .inner
    }

    fn export_target(&self) -> (usize, &'static str) {
        let tab = &self.tabs[self.tab as usize];
        let active = match self.export_focus.target() {
            Some(AnalysisPlotTarget::Panel(id)) => {
                PANEL_IDS[self.tab as usize].iter().position(|panel| *panel == id)
            }
            _ => None,
        };
        let index = match self.tab {
            Tab::Ide if !tab.populated[TIME] && tab.populated[POWER] => POWER,
            Tab::Ide | Tab::Hac => TIME,
            Tab::IdeTrans | Tab::HacTrans => active.unwrap_or(MAGNITUDE),
            Tab::Cangfu => {
                // Qt reuses two widgets for both the time/PSD and magnitude/phase pairs.
                let transfer = self.current_index()
                    .is_some_and(|index| self.sources[index].file().is_loop_transfer());
                let panels = if tab.loop_transfer { [MAGNITUDE, PHASE] } else { [TIME, POWER] };
                let fallback = usize::from(!transfer);
                let preferred = match active {
                    Some(TIME | MAGNITUDE) => 0,
                    Some(POWER | PHASE) => 1,
                    _ => fallback,
                };
                let side = [preferred, 0, 1].into_iter()
                    .find(|side| tab.populated[panels[*side]])
                    .unwrap_or(fallback);
                let name = match (transfer, side) {
                    (false, _) => "cangfu_trace_plot.csv",
                    (true, 0) => "cangfu_transfer_magnitude.csv",
                    (true, _) => "cangfu_transfer_phase.csv",
                };
                return (panels[side], name);
            }
        };
        (index, export_name(self.tab, index))
    }

    fn plots(&mut self, ui: &mut egui::Ui, p: Palette, status: &mut Option<String>) {
        let previous = self.tab;
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 4.;
            ui.spacing_mut().button_padding.x = 4.;
            let selected = theme::tab_group(ui, self.tab, Tab::ALL.map(|tab| (tab, tab.label())), p);
            if selected != self.tab {
                self.set_tab(selected);
            }
        });
        if previous != self.tab && self.current_index().is_some() {
            self.draw(p, status);
        }
        let source = self
            .current_index()
            .filter(|&index| self.sources[index].tab == self.tab)
            .map(|index| &self.sources[index]);
        let tab = &mut self.tabs[self.tab as usize];
        let transfer = self.tab.is_transfer();
        let (source_label, empty_context) = match self.tab {
            Tab::Ide => ("IDE", "模式 / X 轴 / 范围 / 采样率"),
            Tab::Hac => ("HAC", "预设 / 模式 / 范围 / X 轴"),
            Tab::Cangfu => ("Cangfu", "模式 / X 轴 / 范围 / 采样率"),
            Tab::IdeTrans => ("IDE Trans", "采样频率 / 更新率 / 频率范围"),
            Tab::HacTrans => ("HAC Trans", "采样率 / 频率分辨率 / 频率范围"),
        };
        let source_name = format!("当前 {source_label} 文件：{}", source.map_or("未选择", Source::name));
        let source_context = match source {
            Some(source) if transfer => source.transfer_context(),
            Some(source) => format!("{} | {} | {}–{} | {:.3} Hz",
                if tab.subplots { "子图" } else { "叠加" },
                if tab.time_axis || self.tab == Tab::Hac { "时间" } else { "样本序号" },
                source.range[0].min(source.range[1]), source.range[0].max(source.range[1]),
                source.file().sample_rate()),
            None => empty_context.to_owned(),
        };
        let source_labels = |ui: &mut egui::Ui| {
            ui.spacing_mut().item_spacing.y = 2.;
            ui.add(egui::Label::new(&source_name).truncate(true)).on_hover_text(&source_name);
            ui.add(egui::Label::new(&source_context).truncate(true)).on_hover_text(&source_context);
        };
        if transfer {
            ui.vertical(source_labels);
            let first = if self.tab == Tab::IdeTrans {
                "时域 / 功率谱"
            } else {
                "激励 / 响应"
            };
            ui.horizontal(|ui| {
                tab.section = theme::tab_group(ui, tab.section, [
                    (0, first), (1, "传函 / 相位"), (2, "相干性"),
                ], p);
            });
        }
        let loop_transfer =
            source.map_or(tab.loop_transfer, |source| source.file().is_loop_transfer());
        let plots: &[(usize, &str)] = match (self.tab, loop_transfer, tab.section) {
            (Tab::Hac, _, _) => &[(TIME, "HAC图")],
            (Tab::Cangfu, true, _) => &[(MAGNITUDE, "幅频图"), (PHASE, "相频图")],
            (Tab::IdeTrans | Tab::HacTrans, _, 1) => &[(MAGNITUDE, "幅频图"), (PHASE, "相频图")],
            (Tab::IdeTrans | Tab::HacTrans, _, 2) => &[(COHERENCE, "相干性")],
            (Tab::IdeTrans, _, _) => &[(TIME, "时域图"), (POWER, "功率谱")],
            (Tab::HacTrans, _, _) => &[(TIME, "激励/响应")],
            _ => &[(TIME, "时域图"), (POWER, "PSD图")],
        };
        let text_height = ui.text_style_height(&egui::TextStyle::Body);
        let source_height = if transfer { text_height } else { 2.0 * text_height + 2.0 };
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), source_height.max(ui.spacing().interact_size.y)),
            egui::Layout::right_to_left(egui::Align::Center),
            |ui| {
                for &(index, label) in plots.iter().rev() {
                    if ui
                        .add_enabled(tab.populated[index], egui::Button::new(label))
                        .clicked()
                    {
                        tab.panels[index].open_diagnostic_window(p.dark);
                    }
                }
                if !transfer {
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), source_labels);
                }
            },
        );
        let available = ui.available_height();
        match plots {
            &[(first, _), (second, _)] => {
                const HANDLE: f32 = 5.;
                let space = (available - HANDLE - 2. * ui.spacing().item_spacing.y).max(1.);
                let split = tab.section.min(1);
                let minimum = (90. / space).min(0.5);
                let top = space * tab.plot_split[split].clamp(minimum, 1. - minimum);
                tab.panels[first].render_diagnostic_plot(ui, p, top.max(1.), status);
                let divider_id =
                    ui.make_persistent_id(("trace-plot-divider", self.tab.label(), split));
                let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), HANDLE));
                let handle = ui
                    .interact(rect, divider_id, egui::Sense::drag())
                    .on_hover_cursor(egui::CursorIcon::ResizeVertical);
                let delta = splitter_delta(ui, &handle).y / space;
                if delta != 0. {
                    tab.plot_split[split] = (top / space + delta).clamp(minimum, 1. - minimum);
                    ui.ctx().request_repaint();
                }
                let color = if handle.hovered() || handle.dragged() {
                    p.accent
                } else {
                    p.border
                };
                ui.painter().hline(
                    handle.rect.x_range(),
                    handle.rect.center().y,
                    egui::Stroke::new(1., color),
                );
                tab.panels[second].render_diagnostic_plot(ui, p, (space - top).max(1.), status);
            }
            &[(index, _)] => {
                tab.panels[index].render_diagnostic_plot(ui, p, available.max(1.), status);
            }
            _ => (),
        }
    }

    pub(crate) fn render(&mut self, ui: &mut egui::Ui, p: Palette, status: &mut Option<String>) {
        self.finish_load(p, status);
        if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("正在读取测试数据");
            });
        }
        let height = ui.available_height();
        let width = self.width.min((ui.available_width() - 250.).max(250.));
        ui.horizontal_top(|ui| {
            let spacing = ui.spacing().item_spacing;
            ui.spacing_mut().item_spacing.x = 3.0;
            ui.allocate_ui_with_layout(
                egui::vec2(width, height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing = spacing;
                    ui.set_width(width);
                    let mut settings_feedback = None;
                    let (mut redraw, action) = egui::ScrollArea::vertical()
                        .id_source("trace-controls")
                        .max_height((height - 96.).max(150.))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let (mut redraw, action) = self.data_controls(ui, p);
                            redraw |= ui.add_enabled_ui(self.pending.is_none(), |ui| {
                                self.settings_controls(ui, p, &mut settings_feedback)
                            }).inner;
                            (redraw, action)
                        })
                        .inner;
                    // Commit any pending engineering-unit edit before the sources change.
                    match action {
                        Some(SourceAction::Delete) => self.remove_selected(p, status),
                        Some(SourceAction::Clear) => self.clear_all(p, status),
                        None => {}
                    }
                    redraw &= action.is_none();
                    redraw |= ui.add_enabled_ui(self.pending.is_none(), |ui| {
                        self.actions(ui, p, status)
                    }).inner;
                    if redraw {
                        self.draw(p, status);
                    }
                    if action.is_none() && settings_feedback.is_some() {
                        *status = settings_feedback;
                    }
                },
            );
            let divider = ui
                .allocate_response(egui::vec2(5., height), egui::Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            let delta = splitter_delta(ui, &divider).x;
            if delta != 0. {
                let maximum = (width + ui.available_width() - 250.).clamp(260., 520.);
                self.width = (width + delta).clamp(260., maximum);
                ui.ctx().request_repaint();
            }
            let color = if divider.hovered() || divider.dragged() {
                p.accent
            } else {
                p.border
            };
            ui.painter().vline(
                divider.rect.center().x,
                divider.rect.y_range(),
                egui::Stroke::new(1., color),
            );
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.spacing_mut().item_spacing.y = 5.;
                    self.plots(ui, p, status);
                },
            );
        });
    }

    pub(crate) fn render_detached(
        &mut self,
        ctx: &egui::Context,
        p: Palette,
        status: &mut Option<String>,
    ) {
        for panel in self.tabs.iter_mut().flat_map(|tab| &mut tab.panels) {
            panel.render_detached(ctx, PlotSlot::Upper, p, status);
        }
    }
}

pub(crate) fn splitter_delta(ui: &egui::Ui, handle: &egui::Response) -> egui::Vec2 {
    use egui::{Event, PointerButton, Pos2, Vec2};

    // A press and its first movement can arrive in the same egui frame.
    // Capture from the press coordinate so leaving the narrow handle still resizes it.
    let press = ui.input(|input| {
        input.events.iter().find_map(|event| match event {
            Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } => {
                Some(*pos)
            }
            _ => None,
        })
    });
    let starts_on_handle = press.is_some_and(|pos| {
        handle.enabled() && handle.interact_rect.contains(pos)
            && ui.ctx().layer_id_at(pos) == Some(handle.layer_id)
    });
    let capture = handle.id.with("splitter-capture");
    let mut last = ui.data(|data| data.get_temp::<Pos2>(capture));
    let delta = ui.input(|input| {
        let mut delta = Vec2::ZERO;
        for event in &input.events {
            match *event {
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: true, .. } => {
                    last = (starts_on_handle && press == Some(pos)).then_some(pos);
                }
                Event::PointerMoved(pos) => {
                    if let Some(previous) = last.as_mut() {
                        delta += pos - *previous;
                        *previous = pos;
                    }
                }
                Event::PointerButton { pos, button: PointerButton::Primary, pressed: false, .. } => {
                    if let Some(previous) = last.take() {
                        delta += pos - previous;
                    }
                }
                Event::PointerGone | Event::WindowFocused(false) => last = None,
                _ => {}
            }
        }
        if !input.pointer.primary_down() {
            last = None;
        }
        delta
    });
    ui.data_mut(|data| {
        if let Some(last) = last {
            data.insert_temp(capture, last);
        } else {
            data.remove::<Pos2>(capture);
        }
    });
    if last.is_some() {
        ui.ctx().set_cursor_icon(if handle.rect.width() > handle.rect.height() {
            egui::CursorIcon::ResizeVertical
        } else {
            egui::CursorIcon::ResizeHorizontal
        });
    }
    delta
}

fn trace_list_events(ui: &mut egui::Ui) -> Vec<(TargetKey, egui::Modifiers)> {
    ui.input_mut(|input| {
        let mut actions = Vec::new();
        input.events.retain(|event| {
            let egui::Event::Key { key, pressed: true, modifiers, .. } = event else {
                return true;
            };
            if modifiers.alt {
                return true;
            }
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
            actions.push((action, *modifiers));
            false
        });
        actions
    })
}

fn trace_field_label(ui: &mut egui::Ui, text: &str, width: f32) {
    ui.allocate_ui_with_layout(
        egui::vec2(width, ui.spacing().interact_size.y),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.add(egui::Label::new(text).truncate(true)).on_hover_text(text);
        },
    );
}

fn plot_mode_combo(ui: &mut egui::Ui, subplots: &mut bool, label_width: f32, field_width: f32) {
    trace_field_label(ui, "绘图模式", label_width);
    egui::ComboBox::from_id_source("trace-mode")
        .selected_text(if *subplots { "子图" } else { "叠加" })
        .width(field_width)
        .show_ui(ui, |ui| {
            ui.selectable_value(subplots, false, "叠加");
            ui.selectable_value(subplots, true, "子图");
        });
}

fn parse_ide_factor(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|value| value.is_finite() && *value != 0.)
}

fn parse_suffix_factors(drafts: &[String; 4]) -> Result<[Option<f64>; 4], String> {
    let mut factors = [None; 4];
    for (index, draft) in drafts.iter().enumerate() {
        let value = draft.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("mixed") {
            continue;
        }
        factors[index] = Some(parse_ide_factor(value).ok_or_else(|| {
            format!("{} 工程系数必须是有限且非零的数值", IDE_CATEGORIES[index])
        })?);
    }
    if factors.iter().all(Option::is_none) {
        return Err("没有可应用的后缀工程系数".into());
    }
    Ok(factors)
}

fn edit_range<T: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    range: &mut [T; 2],
    bounds: std::ops::RangeInclusive<T>,
) -> bool {
    let first = ui
        .add(egui::DragValue::new(&mut range[0]).clamp_range(bounds.clone()))
        .changed();
    ui.label("至");
    let last = ui
        .add(egui::DragValue::new(&mut range[1]).clamp_range(bounds))
        .changed();
    first || last
}

fn plot_title(tab: Tab, index: usize, group: &str) -> String {
    match (tab, index) {
        (Tab::Ide, _) => format!("IDE {}", TITLES[index]),
        (Tab::Hac, TIME) => format!("HAC 时域 - {group}"),
        (Tab::Cangfu, MAGNITUDE) => "Cangfu Trace 传递函数幅频响应".into(),
        (Tab::IdeTrans, POWER) => "IDE Trans 功率谱".into(),
        (Tab::HacTrans, TIME) => "HAC Trans 激励 / 响应".into(),
        (Tab::IdeTrans | Tab::HacTrans, MAGNITUDE) => {
            format!("{} 幅频响应（输出 / 输入）", tab.label())
        }
        _ => format!("{} {}", tab.label(), TITLES[index]),
    }
}

fn axes(tab: Tab, time_axis: bool, index: usize) -> ([String; 2], [bool; 2]) {
    let (x, y, log) = match index {
        TIME if tab == Tab::Hac => ("Elapsed Time (s)", "工程值", [false; 2]),
        TIME if tab == Tab::IdeTrans => ("时间 (s)", "幅值 (digits)", [false; 2]),
        TIME if tab == Tab::HacTrans => ("时间 (s)", "幅值", [false; 2]),
        TIME if time_axis => ("时间 (s)", "工程值", [false; 2]),
        TIME => ("样本序号", "工程值", [false; 2]),
        POWER if tab == Tab::IdeTrans => ("频率 (Hz)", "幅值 (dB)", [true, false]),
        POWER => ("频率 (Hz)", "PSD", [true, true]),
        PHASE => ("频率 (Hz)", "相位 (deg)", [true, false]),
        COHERENCE => ("频率 (Hz)", "相干性", [true, false]),
        _ => ("频率 (Hz)", "幅值 (dB)", [true, false]),
    };
    ([x.into(), y.into()], log)
}

fn export_name(tab: Tab, index: usize) -> &'static str {
    match (tab, index) {
        (Tab::Ide, POWER) => "ide_psd_plot.csv",
        (Tab::Ide, _) => "ide_time_plot.csv",
        (Tab::Hac, _) => "hac_trace_plot.csv",
        (Tab::Cangfu, _) => "cangfu_trace_plot.csv",
        (Tab::IdeTrans, TIME) => "ide_trans_time.csv",
        (Tab::IdeTrans, POWER) => "ide_trans_power.csv",
        (Tab::IdeTrans, PHASE) => "ide_trans_phase.csv",
        (Tab::IdeTrans, COHERENCE) => "ide_trans_coherence.csv",
        (Tab::IdeTrans, _) => "ide_trans_magnitude.csv",
        (Tab::HacTrans, TIME) => "hac_trans_time.csv",
        (Tab::HacTrans, PHASE) => "hac_trans_phase.csv",
        (Tab::HacTrans, COHERENCE) => "hac_trans_coherence.csv",
        (Tab::HacTrans, _) => "hac_trans_magnitude.csv",
    }
}

fn export_plot(panel: &mut PlotPanelState, suggestion: &Path, p: Palette, status: &mut Option<String>) {
    let Some(path) = dialogs::save_file_at(
        "导出当前测试数据图",
        suggestion,
        "csv",
        &[("CSV (*.csv)", "*.csv")],
    ) else {
        return;
    };
    *status = Some(
        match vna_formats::session::atomic_write(&path, |file| {
            panel.write_host_frequency_csv(file, p.dark)
        }) {
            Ok(()) => format!("已导出 {}", path.display()),
            Err(error) => format!("导出失败：{error}"),
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn load_text(name: &str, text: &str) -> (PathBuf, vna_core::Result<Imported>) {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("vna-trace-{stamp}-{name}"));
        std::fs::write(&path, text).unwrap();
        let result = trace_data::load(&path, &AtomicBool::new(false));
        std::fs::remove_file(&path).unwrap();
        (path, result)
    }

    #[test]
    fn trace_filters_batches_and_preserves_ide_plot_while_drawing_hac() {
        let p = Palette::of(false);
        let mut ide = String::from("Time\tACC_1\n");
        for index in 0..16 {
            ide.push_str(&format!(
                "{:.3}\t{:.6}\n",
                f64::from(index) / 100.,
                (f64::from(index) / 4.).sin()
            ));
        }
        let hac = "Period(ms),10\ntime,位移1,速度1\nbad_time,1,2\nbad_time2,3,4\n";
        let mut page = View::default();
        page.install(
            vec![load_text("ide.txt", &ide), load_text("hac.csv", hac)],
            &[],
            p,
            &mut None,
        );
        assert_eq!(page.sources.len(), 2);
        assert_eq!(page.tab, Tab::Ide);
        assert_eq!(page.tabs[Tab::Ide as usize].populated, [false; 5]);
        page.rebuild(p).unwrap();
        assert_eq!(
            page.tabs[Tab::Ide as usize].populated,
            [true, true, false, false, false]
        );

        page.selection.replace(
            page.sources
                .iter()
                .map(|source| source.key.clone())
                .collect(),
        );
        page.activate(1);
        page.tabs[Tab::Hac as usize].group = "速度";
        assert_eq!(page.rebuild(p).unwrap(), 1);
        assert_eq!(
            page.tabs[Tab::Hac as usize].populated,
            [true, false, false, false, false]
        );
        let mut exported = Vec::new();
        page.tabs[Tab::Hac as usize].panels[TIME]
            .write_host_frequency_csv(&mut exported, false)
            .unwrap();
        let csv = String::from_utf8(exported).unwrap();
        assert_eq!(
            csv.lines().collect::<Vec<_>>(),
            ["速度1_X,速度1_Y", "0,2", "0.01,4"]
        );

        let ctx = egui::Context::default();
        let frame = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(960., 600.),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| page.render(ui, p, &mut None));
            },
        );
        assert!(!frame.shapes.is_empty());
        page.remove_selected(p, &mut None);
        assert!(page.sources.is_empty());
    }

    #[test]
    fn trace_keyboard_selection_and_delete_preserve_the_visible_plot_lifecycle() {
        let p = Palette::of(false);
        let mut page = View::default();
        let mut status = None;
        let sources = [("first.txt", 1.), ("second.txt", 2.), ("third.txt", 3.)];
        page.install(
            sources
                .into_iter()
                .map(|(name, scale)| {
                    let mut text = String::from("Time\tACC_1\n");
                    for index in 0..64 {
                        text.push_str(&format!(
                            "{:.3}\t{:.3}\n",
                            f64::from(index) / 100.,
                            f64::from(index) * scale,
                        ));
                    }
                    load_text(name, &text)
                })
                .collect(),
            &[],
            p,
            &mut status,
        );
        page.draw(p, &mut status);

        let ctx = egui::Context::default();
        let run = |page: &mut View, status: &mut Option<String>, events| {
            ctx.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(960., 600.),
                    )),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| page.render(ui, p, status));
                },
            )
        };
        let position = |frame: &egui::FullOutput, text: &str| {
            frame.shapes.iter().find_map(|shape| {
                let egui::Shape::Text(label) = &shape.shape else {
                    return None;
                };
                label.galley.text().contains(text).then(|| {
                        label.pos + label.galley.size() / 2.
                })
            }).unwrap_or_else(|| panic!("Missing rendered label {text}"))
        };
        let click = |page: &mut View, status: &mut Option<String>, pos| {
            let button = |pressed| egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            };
            let _ = run(page, status, vec![egui::Event::PointerMoved(pos), button(true)]);
            run(page, status, vec![button(false)])
        };
        let press = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let frame = run(&mut page, &mut status, Vec::new());
        click(&mut page, &mut status, position(&frame, "first.txt ("));
        run(
            &mut page,
            &mut status,
            vec![press(egui::Key::ArrowDown, egui::Modifiers::SHIFT)],
        );
        assert_eq!(page.current_index(), Some(1));
        assert_eq!(page.selection.selected(), &page.source_keys()[..2]);

        let csv = |page: &mut View| {
            let mut bytes = Vec::new();
            page.tabs[Tab::Ide as usize].panels[TIME]
                .write_host_frequency_csv(&mut bytes, false)
                .unwrap();
            String::from_utf8(bytes).unwrap()
        };
        assert_eq!(csv(&mut page).lines().next().unwrap().split(',').count(), 4);
        let (load, pending) = mpsc::channel();
        page.pending = Some(pending);
        let frame = run(&mut page, &mut status, Vec::new());
        click(&mut page, &mut status, position(&frame, "保持曲线:关"));
        run(&mut page, &mut status, vec![press(egui::Key::ArrowDown, egui::Modifiers::NONE)]);
        assert!(!page.hold);
        assert_eq!(page.current_index(), Some(1));
        assert_eq!(page.selection.selected(), &page.source_keys()[..2]);
        assert_eq!(csv(&mut page).lines().next().unwrap().split(',').count(), 4);
        load.send((vec![(
            page.sources[1].path.clone(),
            Err(vna_core::Error::Invalid("坏文件".into())),
        )], Vec::new())).unwrap();
        let frame = run(&mut page, &mut status, Vec::new());
        assert!(page.load_failure_details(status.as_deref().unwrap()).unwrap().contains("坏文件"));
        assert_eq!(csv(&mut page).lines().next().unwrap().split(',').count(), 4);
        let frame = click(&mut page, &mut status, position(&frame, "删除"));
        assert_eq!(status.as_deref(), Some("已删除测试文件：2 个"));
        assert_eq!(page.current_index(), Some(0));
        assert!(page.selection.selected().is_empty());
        let last_plot = csv(&mut page);
        assert_eq!(last_plot.lines().nth(2), Some("2,3"));

        let frame = click(&mut page, &mut status, position(&frame, "删除"));
        assert_eq!(page.sources.len(), 1);
        assert_eq!(status.as_deref(), Some("已删除测试文件：0 个"));
        let frame = click(&mut page, &mut status, position(&frame, "third.txt ("));
        let frame = click(&mut page, &mut status, position(&frame, "删除"));
        assert!(page.sources.is_empty());
        assert_eq!(csv(&mut page), last_plot);
        click(&mut page, &mut status, position(&frame, "清空全部"));
        assert!(page.tabs.iter().all(|tab| tab.populated == [false; 5]));

        for label in ["保持曲线:关", "保持曲线:开", "去均值:关", "去均值:开"] {
            let frame = run(&mut page, &mut status, Vec::new());
            click(&mut page, &mut status, position(&frame, label));
        }
        assert!(!page.hold);
        assert!(!page.demean);
    }

    #[test]
    fn trace_tab_switch_resets_hold_when_the_destination_uses_subplots() {
        let sizes = [(960., 600.), (1366., 768.)];
        for (width, height) in sizes {
            let p = Palette::of(false);
            let mut page = View::default();
            let mut status = None;
            page.install(
                vec![load_text("ide.txt", "Time\tACC_1\n0\t1\n0.01\t2\n")],
                &[],
                p,
                &mut status,
            );
            page.tabs[Tab::Hac as usize].subplots = true;
            page.hold = true;

            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(2.);
            let render = |page: &mut View, status: &mut Option<String>, events| {
                ctx.run(
                    egui::RawInput {
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(width, height),
                        )),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| page.render(ui, p, status));
                    },
                )
            };
            let click = |page: &mut View, status: &mut Option<String>, label| {
                let frame = render(page, status, Vec::new());
                let position = frame.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => {
                        Some(text.pos + text.galley.size() / 2.)
                    }
                    _ => None,
                }).unwrap_or_else(|| panic!("Missing rendered label {label}"));
                for pressed in [true, false] {
                    let _ = render(page, status, vec![
                        egui::Event::PointerMoved(position),
                        egui::Event::PointerButton {
                            pos: position,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ]);
                }
            };
            let before = page.hold;
            click(&mut page, &mut status, "HAC Trace");
            assert_eq!(page.tab, Tab::Hac);
            assert!(!page.hold);
            click(&mut page, &mut status, "保持曲线:关");
            assert!(!page.hold);
            let in_subplots = page.hold;
            click(&mut page, &mut status, "IDE Trace");
            assert_eq!(page.tab, Tab::Ide);
            assert!(!page.hold);
            let back = page.hold;
            click(&mut page, &mut status, "保持曲线:关");
            assert!(page.hold);
            println!("trace_hold_{width}x{height}={before},{in_subplots},{back},{}", page.hold);
        }
    }

    #[test]
    fn trace_long_file_list_pages_by_visible_rows_and_reveals_the_focused_row() {
        let ide = load_text("shape.txt", "Time\tACC_1\n0\t1\n0.01\t2\n").1.unwrap();
        let scenarios = [
            ([960., 600.], Tab::Ide, 1., [2, 4, 6, 4, 2], [0, 2, 4, 4, 2]),
            ([960., 600.], Tab::IdeTrans, 2., [4, 8, 12, 8, 4], [0, 4, 8, 8, 4]),
            ([1366., 768.], Tab::HacTrans, 2., [11, 22, 33, 22, 11], [0, 11, 22, 22, 11]),
        ];
        for (size, tab, dpi, rows, tops) in scenarios {
            let mut page = View {
                sources: (0..36)
                    .map(|index| Source::new(PathBuf::from(format!("file-{index}.txt")), ide.clone(), tab))
                    .collect(),
                tab,
                ..View::default()
            };
            let keys = page.source_keys();
            page.selection.click(&keys, 0, false, false);
            let ctx = egui::Context::default();
            let run = |page: &mut View, events| {
                let mut input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size.into())),
                    events,
                    ..Default::default()
                };
                input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(dpi);
                let mut id = egui::Id::NULL;
                let _ = ctx.run(input, |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        id = ui.make_persistent_id(egui::Id::new("trace-files"));
                        ui.memory_mut(|memory| memory.request_focus(ui.make_persistent_id("trace-files-focus")));
                        page.file_list(ui);
                    });
                });
                egui::scroll_area::State::load(&ctx, id).unwrap().offset.y
            };
            run(&mut page, vec![]);
            let steps = [
                (egui::Key::PageDown, egui::Modifiers::NONE),
                (egui::Key::PageDown, egui::Modifiers::NONE),
                (egui::Key::PageDown, egui::Modifiers::NONE),
                (egui::Key::PageUp, egui::Modifiers::SHIFT),
                (egui::Key::PageUp, egui::Modifiers::COMMAND),
            ];
            for (step, (key, modifiers)) in steps.into_iter().enumerate() {
                let offset = run(&mut page, vec![egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }]);
                assert_eq!(page.current_index(), Some(rows[step]), "{tab:?} step {step}");
                assert_eq!(offset, tops[step] as f32 * ROW_HEIGHT, "{tab:?} step {step}");
                let selected: Vec<_> = keys.iter().enumerate()
                    .filter_map(|(index, id)| page.selection.selected().contains(id).then_some(index))
                    .collect();
                let expected = if step < 3 { vec![rows[step]] } else { (rows[3]..=rows[2]).collect() };
                assert_eq!(selected, expected, "{tab:?} step {step}");
            }
        }
    }

    #[test]
    fn trace_reload_closes_all_detached_plots_only_after_successful_current_file_reload() {
        let p = Palette::of(false);
        let mut page = View::default();
        let ide = |scale| {
            let samples: String = (0..32)
                .map(|index| format!("{:.2}\t{}\n", f64::from(index) / 100., index * scale))
                .collect();
            load_text("ide.txt", &format!("Time\tACC_1\n{samples}"))
        };
        let first = ide(1);
        let path = first.0.clone();
        let hac = load_text(
            "hac.csv",
            "Period(ms),10\ntime,位移1,速度1\n0,1,2\n0.01,3,4\n0.02,5,6\n0.03,7,8\n",
        );
        page.install(vec![first, hac], &[], p, &mut None);
        page.rebuild(p).unwrap();
        page.tabs[Tab::Ide as usize].panels[TIME].open_diagnostic_window(false);
        page.selection.click(&page.source_keys(), 1, false, false);
        page.activate(1);
        page.rebuild(p).unwrap();
        page.tabs[Tab::Hac as usize].panels[TIME].open_diagnostic_window(false);
        page.selection.click(&page.source_keys(), 0, false, false);
        page.activate(0);
        page.hold = true;

        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let windows = |page: &mut View| {
            ctx.run(egui::RawInput::default(), |ctx| page.render_detached(ctx, p, &mut None))
                .viewport_output.keys().filter(|id| **id != egui::ViewportId::ROOT).count()
        };
        let csv = |page: &mut View, tab: Tab| {
            let mut out = Vec::new();
            page.tabs[tab as usize].panels[TIME].write_host_frequency_csv(&mut out, false).unwrap();
            String::from_utf8(out).unwrap()
        };
        let old_ide = csv(&mut page, Tab::Ide);
        let old_hac = csv(&mut page, Tab::Hac);
        assert_eq!(windows(&mut page), 2);
        let mut status = None;
        page.install(vec![(path.clone(), Err(vna_core::Error::Invalid("坏文件".into())))], &[], p, &mut status);
        assert_eq!(windows(&mut page), 2);
        assert_eq!(csv(&mut page, Tab::Ide), old_ide);
        assert_eq!(csv(&mut page, Tab::Hac), old_hac);
        let failure = status.as_deref().unwrap();
        assert_eq!(failure, "读取测试文件 · 成功 0 · 失败 1");
        let details = page.load_failure_details(failure).unwrap();
        let filename = path.file_name().unwrap().to_string_lossy();
        assert!(details.starts_with(&format!("{filename}: ")));
        assert!(details.contains("坏文件"));
        assert!(page.load_failure_details("已绘制").is_none());

        page.install(vec![(path, ide(4).1)], &[], p, &mut None);
        assert!(page.load_failure_details(failure).is_none());
        assert_eq!(windows(&mut page), 0);
        assert!(page.hold);
        assert_eq!(csv(&mut page, Tab::Ide).lines().last(), Some("32,124"));
        assert_eq!(csv(&mut page, Tab::Hac), old_hac);
    }

    #[test]
    fn trace_batch_stops_on_the_first_failed_file() {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root = std::env::temp_dir().join(format!("vna-trace-batch-{stamp}"));
        std::fs::create_dir(&root).unwrap();
        let first = root.join("first.txt");
        let bad = root.join("bad.txt");
        let last = root.join("last.txt");
        for path in [&first, &last] {
            std::fs::write(path, "Time\tACC_1\n0\t1\n0.01\t2\n").unwrap();
        }
        let mut view = View::default();
        view.start_load(vec![first.clone(), bad, last.clone()], &egui::Context::default());
        let (loaded, skipped) = view.pending.take().unwrap()
            .recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        std::fs::remove_file(&first).unwrap();
        std::fs::remove_file(last).unwrap();
        std::fs::remove_dir(root).unwrap();
        let mut status = None;
        view.install(loaded, &skipped, Palette::of(false), &mut status);
        assert_eq!(view.sources.len(), 1);
        assert_eq!(view.sources[0].path, first);
        let status = status.unwrap();
        assert_eq!(status, "读取测试文件 · 成功 1 · 失败 1 · 跳过 1");
        let details = view.load_failure_details(&status).unwrap();
        assert!(details.contains("bad.txt"));
        assert!(details.contains("[跳过] last.txt: 上一文件加载失败，未读取"));
    }

    #[test]
    fn trace_prefers_txt_sidecar_and_keeps_other_files_in_selection_order() {
        let paths = [
            "Record.MAT",
            "Unrelated.csv",
            "record.txt",
            "Record.csv",
            "RECORD.mat",
        ]
        .into_iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(
            prefer_paths(paths),
            ["record.txt", "Unrelated.csv", "Record.csv"].map(PathBuf::from)
        );
    }

    #[test]
    fn trace_transfer_uses_original_phase_and_active_csv() {
        let p = Palette::of(false);
        let transfer = "Excitation signal,Response signal\n\
            Sample frequency:100.000000HZ\n\
            Data:\n\
            Excitation signal,Response signal,Frequency,Magnitude response,Phase response,Coherence\n\
            1,2,0,6,-95,0.8\n\
            2,4,5,6,-90,0.9\n\
            3,6,10,6,270,0.95\n";
        let mut page = View::default();
        page.install(vec![load_text("transfer.csv", transfer)], &[], p, &mut None);
        assert_eq!(page.tab, Tab::HacTrans);
        assert_eq!(page.sources[0].transfer_context(), "采样率：100 Hz | Δf：5 Hz | 频率范围：5-10 Hz");
        page.rebuild(p).unwrap();
        assert_eq!(page.tabs[Tab::HacTrans as usize].populated, [true, false, true, true, true]);
        assert_eq!(page.export_target(), (MAGNITUDE, "hac_trans_magnitude.csv"));
        page.tabs[Tab::HacTrans as usize].panels[PHASE].choose_for_analysis();
        assert_eq!(page.export_target(), (PHASE, "hac_trans_phase.csv"));
        let tab = &mut page.tabs[Tab::HacTrans as usize];
        tab.panels[PHASE].open_diagnostic_window(false);
        let mut exported = Vec::new();
        tab.panels[PHASE]
            .write_host_frequency_csv(&mut exported, false)
            .unwrap();
        let csv = String::from_utf8(exported).unwrap();
        assert_eq!(
            csv.lines().collect::<Vec<_>>(),
            [
                "Response signal / Excitation signal_X,Response signal / Excitation signal_Y",
                "5,-90",
                "10,270",
            ]
        );
    }

    #[test]
    fn trace_export_follows_the_last_clicked_plot_across_sources() {
        let p = Palette::of(false);
        let transfer = "Excitation signal,Response signal\n\
            Sample frequency:100.000000HZ\n\
            Data:\n\
            Excitation signal,Response signal,Frequency,Magnitude response,Phase response,Coherence\n\
            1,2,0,6,-95,0.8\n\
            2,4,5,6,-90,0.9\n\
            3,6,10,6,270,0.95\n";
        let cangfu = "Graphic_Viewer  LS_X[um] LS_Y[um]\n\
            20240429_142011\nPos( LS_X = 0.132, LS_Y = 0.106)\n2\n8\nLS_X\n[um]\nLS_Y\n[um]\n\
            0\t1\t2\n1\t2\t4\n2\t3\t6\n3\t4\t8\n4\t1\t2\n5\t2\t4\n6\t3\t6\n7\t4\t8\n";
        let mut page = View::default();
        let files = vec![load_text("transfer.csv", transfer), load_text("Pos_1.dat", cangfu)];
        let directory = files[1].0.parent().unwrap().to_owned();
        page.install(files, &[], p, &mut None);
        assert_eq!(page.last_directory, Some(directory));
        page.rebuild(p).unwrap();

        let steps = std::env::var("VNA_TRACE_EXPORT_STEPS").unwrap_or_else(|_| "pechectehepodexe".into());
        let mut output = Vec::new();
        let ctx = egui::Context::default();
        ctx.set_embed_viewports(false);
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(920., 620.));
        let pos = rect.center();
        let pointer = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        for step in steps.bytes() {
            match step {
                b'h' | b'c' => {
                    let index = usize::from(step == b'c');
                    page.selection.click(&page.source_keys(), index, false, false);
                    page.activate(index);
                    page.rebuild(p).unwrap();
                }
                b'p' | b't' => {
                    let (tab, index) = if step == b'p' { (Tab::HacTrans, PHASE) } else { (Tab::Cangfu, TIME) };
                    let panel = &mut page.tabs[tab as usize].panels[index];
                    let mut render = |events| {
                        let _ = ctx.run(egui::RawInput { screen_rect: Some(rect), events, ..Default::default() }, |ctx| {
                            egui::CentralPanel::default().show(ctx, |ui| {
                                panel.render_diagnostic_plot(ui, p, ui.available_height(), &mut None);
                            });
                        });
                    };
                    render(vec![]);
                    render(vec![egui::Event::PointerMoved(pos), pointer(true)]);
                    render(vec![pointer(false)]);
                }
                b'o' => page.tabs[Tab::HacTrans as usize].panels[PHASE].open_diagnostic_window(false),
                b'd' => {
                    let spawned = ctx.run(Default::default(), |ctx| page.render_detached(ctx, p, &mut None));
                    let (id, view) = spawned.viewport_output.iter().find(|(id, _)| **id != egui::ViewportId::ROOT).unwrap();
                    let draw = view.viewport_ui_cb.as_ref().unwrap();
                    let render = |events| {
                        let mut input = egui::RawInput { viewport_id: *id, screen_rect: Some(rect), events, ..Default::default() };
                        input.viewports.insert(*id, Default::default());
                        let _ = ctx.run(input, |ctx| draw(ctx));
                    };
                    render(vec![]);
                    render(vec![egui::Event::PointerMoved(pos), pointer(true)]);
                    render(vec![pointer(false)]);
                    assert!(matches!(page.export_focus.target(), Some(AnalysisPlotTarget::Detached(_))));
                }
                b'x' => {
                    page.close_plot_windows();
                    assert!(page.export_focus.target().is_none());
                }
                b'e' => {
                    let (index, name) = page.export_target();
                    let mut out = Vec::new();
                    page.tabs[page.tab as usize].panels[index].write_host_frequency_csv(&mut out, false).unwrap();
                    let mut csv = csv::Reader::from_reader(out.as_slice());
                    let header = csv.headers().unwrap().iter().collect::<Vec<_>>().join("|");
                    let rows: Vec<_> = csv.records().map(|record| record.unwrap()).collect();
                    let points = rows.iter().map(|row| {
                        row.iter().map(|value| format!("{:.8}", value.parse::<f64>().unwrap()))
                            .collect::<Vec<_>>().join(",")
                    }).collect::<Vec<_>>().join("/");
                    output.push(format!("{name}#{header}#{}#{points}", rows.len()));
                }
                _ => panic!("unknown export replay step"),
            }
        }
        if std::env::var_os("VNA_TRACE_EXPORT_STEPS").is_some() {
            println!("TRACE_EXPORT:{}", output.join(";"));
        } else {
            let names: Vec<_> = output.iter().map(|record| record.split('#').next().unwrap()).collect();
            assert_eq!(names, [
                "hac_trans_phase.csv", "hac_trans_phase.csv", "cangfu_trace_plot.csv",
                "hac_trans_magnitude.csv", "hac_trans_magnitude.csv", "hac_trans_magnitude.csv",
            ]);
        }
    }

    #[test]
    fn trace_cangfu_exports_original_sample_indices() {
        let p = Palette::of(false);
        let text = "Graphic_Viewer  LS_X[um] LS_Y[um]\n\
            20240429_142011\nPos( LS_X = 0.132, LS_Y = 0.106)\n2\n4\nLS_X\n[um]\nLS_Y\n[um]\n\
            0\t1.0\t2.0\n1\t1.5\t2.5\n2\t2.0\t3.0\n3\t2.5\t3.5\n";
        let mut page = View::default();
        page.install(vec![load_text("Pos_1.dat", text)], &[], p, &mut None);
        assert_eq!(page.tab, Tab::Cangfu);
        page.sources[0].range = [3, 1];
        page.rebuild(p).unwrap();
        let mut exported = Vec::new();
        page.tabs[Tab::Cangfu as usize].panels[TIME]
            .write_host_frequency_csv(&mut exported, false)
            .unwrap();
        let csv = String::from_utf8(exported).unwrap();
        assert_eq!(
            csv.lines().skip(1).collect::<Vec<_>>(),
            ["0,1,0,2", "1,1.5,1,2.5", "2,2,2,3"]
        );
    }

    #[test]
    fn trace_ide_calibration_applies_to_selected_files_and_preserves_other_channels() {
        let p = Palette::of(false);
        let ide = "Sample frequency: 100\nUndersample: 1\nSignal num: 3\nBuffer length: 4\n\
            X_PROX;Y_PROX;Z_ACC\n7.5 3.75 1\n15 7.5 2\n22.5 11.25 3\n30 15 4\n";
        let mut page = View::default();
        page.install(
            vec![
                load_text("first.txt", ide),
                load_text("second.txt", ide),
                load_text("third.txt", ide),
            ],
            &[],
            p,
            &mut None,
        );
        assert_eq!(page.sources.len(), 3);
        let keys = page
            .sources
            .iter()
            .map(|source| source.key.clone())
            .collect::<Vec<_>>();
        page.selection.replace(keys[..2].to_vec());
        page.activate(0);
        assert_eq!(page.tabs[Tab::Ide as usize].suffix_factors[0], "3.75");
        assert_eq!(
            page.apply_ide_edit(0, IdeEdit::Factor("X_PROX".into(), -2.5)).as_deref(),
            Some("已批量更新工程系数：2 个文件"),
        );
        assert_eq!(
            page.apply_ide_edit(0, IdeEdit::Enabled("Y_PROX".into(), false)).as_deref(),
            Some("已批量更新通道启用状态：2 个文件"),
        );
        assert_eq!(page.apply_ide_edit(0, IdeEdit::Factor("missing".into(), 10.)), None);
        assert_eq!(page.tabs[Tab::Ide as usize].suffix_factors[0], "mixed");
        for value in ["", "0", "-0", "invalid", "NaN", "Infinity"] {
            assert_eq!(parse_ide_factor(value), None, "{value}");
        }
        assert_eq!(parse_ide_factor(" -2.5e-8 "), Some(-2.5e-8));
        assert!(parse_suffix_factors(&["2", "", "0", "mixed"].map(str::to_owned)).is_err());
        let suffixes = parse_suffix_factors(&["2.5", "", "4", "mixed"].map(str::to_owned)).unwrap();
        assert_eq!(
            page.apply_ide_edit(0, IdeEdit::Suffixes(suffixes)).as_deref(),
            Some("已按后缀应用工程系数：6 个通道，2 个文件"),
        );
        for source in &page.sources[..2] {
            assert_eq!(source.factor("X_PROX"), (2.5, true));
            assert_eq!(source.factor("Y_PROX"), (2.5, false));
            assert_eq!(source.factor("Z_ACC"), (4., true));
        }
        assert_eq!(page.sources[2].factor("X_PROX"), (3.75, true));
        assert_eq!(page.sources[2].factor("Y_PROX"), (3.75, true));
        page.rebuild(p).unwrap();
        let mut exported = Vec::new();
        page.tabs[Tab::Ide as usize].panels[TIME]
            .write_host_frequency_csv(&mut exported, false)
            .unwrap();
        let csv = String::from_utf8(exported).unwrap();
        assert!(!csv.contains("Y_PROX"));
        assert_eq!(csv.lines().nth(1), Some("1,3,1,0.25,1,3,1,0.25"));
    }

    #[test]
    fn trace_ide_editor_reports_invalid_text_and_restores_the_factor() {
        let p = Palette::of(false);
        let ide = "Sample frequency: 100\nUndersample: 1\nSignal num: 1\nBuffer length: 4\n\
            InpZ1Prox\n7.5\n15\n22.5\n30\n";
        let mut page = View::default();
        page.install(vec![load_text("input.txt", ide)], &[], p, &mut None);
        let mut status = None;
        let ctx = egui::Context::default();
        let paint = |page: &mut View, status: &mut Option<String>, events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(960., 600.))),
                events,
                ..Default::default()
            };
            ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.allocate_ui_with_layout(egui::vec2(300., 540.), egui::Layout::top_down(egui::Align::Min), |ui| {
                        page.settings_controls(ui, p, status);
                    });
                });
            })
        };
        paint(&mut page, &mut status, vec![]);
        let frame = paint(&mut page, &mut status, vec![]);
        let names = frame.shapes.iter().filter(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "InpZ1Prox")
        }).count();
        assert_eq!(names, 2, "both the list and engineering-unit row show the full channel name");
        let headings = ["X 轴", "绘图模式", "样本范围"].map(|name| frame.shapes.iter().find_map(|shape| {
            match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == name => Some(text.pos.x),
                _ => None,
            }
        }).unwrap());
        assert!(headings.iter().all(|left| (left - headings[0]).abs() < 1.));
        let pos = frame.shapes.iter().filter_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == "3.75" => {
                Some(text.pos + text.galley.size() / 2.)
            }
            _ => None,
        }).max_by(|a, b| a.y.total_cmp(&b.y)).expect("engineering factor field");
        let button = |pressed| egui::Event::PointerButton {
            pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
        };
        paint(&mut page, &mut status, vec![egui::Event::PointerMoved(pos), button(true)]);
        paint(&mut page, &mut status, vec![button(false)]);
        paint(&mut page, &mut status, vec![egui::Event::Text("invalid".into())]);
        paint(&mut page, &mut status, vec![egui::Event::Key {
            key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        paint(&mut page, &mut status, vec![]);
        assert_eq!(status.as_deref(), Some("工程系数必须是有限且非零的数值"));
        assert_eq!(page.sources[0].factor("InpZ1Prox"), (3.75, true));
    }

    #[test]
    fn trace_sdm_sampling_reset_restores_native_frequency_span() {
        use vna_formats::{external_import::Kind, tables::Table};
        let table = Table {
            name: "source.sdm".into(),
            headers: Vec::new(),
            rows: vec![vec![]; 64],
            metadata: BTreeMap::from([
                ("import_kind".into(), "ide_sdm".into()),
                ("sample_rate".into(), "16".into()),
            ]),
        };
        let imported = Imported {
            kind: Kind::Time,
            source: "source.sdm".into(),
            table,
            warnings: Vec::new(),
            dataset: None,
            curves: Vec::new(),
            options: None,
        };
        let mut source = Source::new("source.sdm".into(), imported, Tab::IdeTrans);
        assert_eq!(source.frequency, [0.25, 7.75]);
        assert!(source.sampling.is_none());
        source.frequency = [2., 4.];
        let changed = Sampling {
            sample_frequency_hz: 128.,
            update_rate: 2,
        };
        source.commit_sampling(Some(changed)).unwrap();
        assert_eq!(source.frequency, [1., 31.]);
        assert_eq!(source.sdm_sampling(), Some(changed));
        let invalid = Sampling {
            update_rate: 0,
            ..changed
        };
        assert!(source.commit_sampling(Some(invalid)).is_err());
        assert_eq!(source.sdm_sampling(), Some(changed));
        source.commit_sampling(None).unwrap();
        assert_eq!(source.frequency, [0.25, 7.75]);
        assert_eq!(
            source.sdm_sampling().unwrap().effective_rate().unwrap(),
            16.
        );
    }

    #[test]
    fn trace_tab_arrows_keep_focus_inside_the_current_tab_row() {
        use egui::{Event, Key, Modifiers, PointerButton, Pos2, RawInput, Rect};

        let ctx = egui::Context::default();
        let mut page = View::default();
        let p = Palette::of(false);
        let draw = |page: &mut View, events| {
            ctx.run(RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960., 600.))),
                events,
                ..Default::default()
            }, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| page.plots(ui, p, &mut None));
            }).shapes
        };
        let click = |page: &mut View, text| {
            let shapes = draw(page, Vec::new());
            let pos = crate::plot::tests::shape_label(&shapes, text).unwrap();
            let button = |pressed| Event::PointerButton {
                pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            draw(page, vec![Event::PointerMoved(pos), button(true)]);
            draw(page, vec![button(false)]);
            draw(page, Vec::new());
        };
        let arrow = |page: &mut View, key| {
            draw(page, vec![Event::Key {
                key, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE,
            }]);
            draw(page, Vec::new());
        };
        click(&mut page, "IDE Trace");
        for (key, expected) in [
            (Key::ArrowLeft, Tab::Ide),
            (Key::ArrowRight, Tab::Hac),
            (Key::ArrowRight, Tab::Cangfu),
            (Key::ArrowRight, Tab::IdeTrans),
            (Key::ArrowRight, Tab::HacTrans),
            (Key::ArrowRight, Tab::HacTrans),
        ] {
            arrow(&mut page, key);
            assert_eq!(page.tab, expected);
        }
        click(&mut page, "激励 / 响应");
        for (key, expected) in [
            (Key::ArrowRight, 1), (Key::ArrowRight, 2), (Key::ArrowRight, 2), (Key::ArrowLeft, 1),
        ] {
            arrow(&mut page, key);
            assert_eq!(page.tab, Tab::HacTrans);
            assert_eq!(page.tabs[Tab::HacTrans as usize].section, expected);
        }
    }

    #[test]
    fn trace_subtabs_keep_every_chart_visible_at_both_reference_sizes() {
        let record = crate::app::tests::plot_bounds_id();
        let samples = std::env::var_os("VNA_TRACE_PARITY_FIXTURES").map(PathBuf::from);
        for (width, height) in [(960., 600.), (1366., 768.)] {
            for scale in [1., 2.] {
                let ctx = egui::Context::default();
                let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height));
                let mut app = crate::app::tests::trace_layout_app(&ctx);
                let mut view = View::default();
                for tab in Tab::ALL {
                    view.set_tab(tab);
                    if let Some(directory) = &samples {
                        let name = ["trace.txt", "HacTrace.csv", "Pos_1.dat", "Xt_ol.sdm", "HacTransfer.csv"]
                            [tab as usize];
                        let path = directory.join(name);
                        let loaded = trace_data::load(&path, &AtomicBool::new(false));
                        assert!(loaded.is_ok(), "{path:?}: {:?}", loaded.err());
                        view.install(vec![(path, loaded)], &[], Palette::of(false), &mut None);
                        let index = view.sources.iter().position(|source| source.tab == tab)
                            .unwrap_or_else(|| panic!("expected {tab:?} from {name}"));
                        view.selection.click(&view.source_keys(), index, false, false);
                        view.activate(index);
                        view.rebuild(Palette::of(false)).unwrap();
                    }
                    for section in 0..if tab.is_transfer() { 3 } else { 1 } {
                        view.tabs[tab as usize].section = section;
                        let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
                        input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap()
                            .native_pixels_per_point = Some(scale);
                        let mut shapes = Vec::new();
                        for _ in 0..3 {
                            shapes = ctx.run(input.clone(), |ctx| {
                                ctx.data_mut(|data| data.insert_temp(record, Vec::<(egui::Rect, egui::Rect)>::new()));
                                crate::app::tests::render_trace_layout(&mut app, ctx, &mut view);
                            }).shapes;
                        }
                        let bounds = ctx.data(|data| data.get_temp::<Vec<(egui::Rect, egui::Rect)>>(record).unwrap());
                        let count = match (tab, section) {
                            (Tab::Hac, _) | (Tab::HacTrans, 0) | (Tab::HacTrans | Tab::IdeTrans, 2) => 1,
                            _ => 2,
                        };
                        assert_eq!(bounds.len(), count, "{tab:?} {section}, {width}x{height} @{scale}");
                        let expected_titles = match (tab, section) {
                            (Tab::Ide | Tab::Cangfu | Tab::IdeTrans, 0) => &[TIME, POWER][..],
                            (Tab::Hac | Tab::HacTrans, 0) => &[TIME][..],
                            (_, 1) => &[MAGNITUDE, PHASE][..],
                            _ => &[COHERENCE][..],
                        };
                        let panels = &view.tabs[tab as usize].panels;
                        for &index in expected_titles {
                            let panel = &panels[index];
                            let title = panel.labels.title.as_deref().unwrap_or(INITIAL_TITLES[tab as usize][index]);
                            let title_shape = shapes.iter().find_map(|shape| match &shape.shape {
                                egui::Shape::Text(text) if text.galley.text() == title => Some(text),
                                _ => None,
                            }).unwrap_or_else(|| panic!(
                                "{tab:?} {section}, {width}x{height} @{scale}: missing title {title}"
                            ));
                            assert_eq!(title_shape.galley.job.sections[0].format.font_id.size, 15.);
                            let report = panel.smoke_report(&[]);
                            if samples.is_some() {
                                assert!(!report["series_points"].as_array().unwrap().is_empty(), "{title}");
                                let expected = match (tab, index) {
                                    (Tab::Hac, TIME) => Some("HAC 时域 - 位移 | HacTrace.csv"),
                                    (Tab::IdeTrans, MAGNITUDE) => Some("IDE Trans 幅频响应（输出 / 输入）- Xt_ol.sdm"),
                                    (Tab::HacTrans, MAGNITUDE) => Some("HAC Trans 幅频响应（输出 / 输入）- HacTransfer.csv"),
                                    _ => None,
                                };
                                if let Some(expected) = expected {
                                    assert_eq!(title, expected);
                                }
                            } else {
                                assert_eq!(panel.log_axes(), [false; 2]);
                            }
                            let rect = report["data_rect"].as_array().unwrap();
                            let coordinate = |index: usize| rect[index].as_f64().unwrap();
                            let mut ticks = [Vec::new(), Vec::new()];
                            for shape in &shapes {
                                let egui::Shape::Text(text) = &shape.shape else { continue; };
                                let value = text.galley.text();
                                if value.trim_end_matches(['k', 'M']).parse::<f64>().is_err() { continue; }
                                let x = f64::from(text.pos.x + text.galley.size().x / 2.);
                                let y = f64::from(text.pos.y + text.galley.size().y / 2.);
                                if (coordinate(0)..=coordinate(2)).contains(&x)
                                    && (coordinate(3)..coordinate(3) + 18.).contains(&y)
                                {
                                    ticks[0].push(value);
                                } else if (coordinate(0) - 75.0..coordinate(0)).contains(&x)
                                    && (coordinate(1)..=coordinate(3)).contains(&y)
                                {
                                    ticks[1].push(value);
                                }
                            }
                            if samples.is_some() && index == PHASE && width == 960. {
                                for expected in ["-150", "-100", "-50", "0", "50", "100", "150"] {
                                    assert!(ticks[1].contains(&expected), "{tab:?} @{scale} missing phase tick {expected}: {ticks:?}");
                                }
                            }
                            println!("{width}x{height} @{scale} {tab:?}/{section} {title}: {:.1}x{:.1}, points={} ticks={ticks:?}",
                                coordinate(2) - coordinate(0), coordinate(3) - coordinate(1), report["series_points"]);
                        }
                        for (chart, clip) in bounds {
                            assert!(chart.height() > 50. && chart.width() > 75.);
                            assert!(screen.intersect(clip).expand(2.).contains_rect(chart),
                                "{tab:?} {section}, {width}x{height} @{scale}: {chart:?} clipped by {clip:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn trace_transfer_splitter_changes_only_the_current_pair_at_high_dpi() {
        use egui::{Event, Id, Modifiers, PointerButton, Pos2, RawInput, Rect, ViewportId};

        let ctx = egui::Context::default();
        let mut page = View {
            tab: Tab::IdeTrans,
            ..View::default()
        };
        let draw = |page: &mut View, events| {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(960., 600.))),
                events,
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(2.);
            let mut handle = Id::NULL;
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    handle = ui.make_persistent_id((
                        "trace-plot-divider",
                        Tab::IdeTrans.label(),
                        0_usize,
                    ));
                    page.plots(ui, Palette::of(false), &mut None);
                });
            });
            ctx.read_response(handle).map(|response| response.rect)
        };
        let before = draw(&mut page, vec![]).unwrap();
        assert!(before.bottom() < 600.);
        let pos = before.center();
        draw(
            &mut page,
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::NONE,
                },
            ],
        );
        let target = pos + egui::vec2(0., 55.);
        draw(&mut page, vec![Event::PointerMoved(target)]);
        let after = draw(
            &mut page,
            vec![Event::PointerButton {
                pos: target,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            }],
        )
        .unwrap();
        assert!(after.center().y > before.center().y + 30.);
        assert_eq!(page.tabs[Tab::IdeTrans as usize].plot_split[1], 0.5);

        let start = after.center();
        let end = start - egui::vec2(0., 48.);
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        draw(
            &mut page,
            vec![
                Event::PointerMoved(start),
                button(start, true),
                Event::PointerMoved(end),
                button(end, false),
            ],
        );
        let after_quick_drag = draw(&mut page, vec![]).unwrap();
        assert!((after_quick_drag.center().y - end.y).abs() <= 1.);

        let start = after_quick_drag.center();
        let middle = start + egui::vec2(0., 28.);
        let end = start + egui::vec2(0., 48.);
        draw(
            &mut page,
            vec![Event::PointerMoved(start), button(start, true), Event::PointerMoved(middle)],
        );
        draw(
            &mut page,
            vec![Event::PointerMoved(end), button(end, false)],
        );
        let after_mixed_frames = draw(&mut page, vec![]).unwrap();
        assert!((after_mixed_frames.center().y - end.y).abs() <= 1.);

        draw(
            &mut page,
            vec![
                Event::PointerMoved(start),
                button(start, true),
                Event::PointerMoved(end),
                button(end, false),
            ],
        );
        assert_eq!(draw(&mut page, vec![]).unwrap(), after_mixed_frames);
        assert_eq!(page.tabs[Tab::IdeTrans as usize].plot_split[1], 0.5);
    }
}
