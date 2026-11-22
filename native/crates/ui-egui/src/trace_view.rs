use std::{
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
    plot::{DisplaySeries, PlotPanelState, StrokeKind},
    theme::{self, Palette},
    trace_data::{self, File, Tab, COHERENCE, MAGNITUDE, PHASE, POWER, TIME},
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
    active_plot: Option<usize>,
    populated: [bool; 5],
    panels: Vec<PlotPanelState>,
}

impl TabView {
    fn new(tab: Tab) -> Self {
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
            active_plot: None,
            populated: [false; 5],
            panels: (0..TITLES.len())
                .map(|index| {
                    PlotPanelState::new(
                        PANEL_IDS[tab as usize][index],
                        TITLES[index],
                        TRACES[index],
                    )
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
        self.active_plot = None;
    }
}

pub(crate) struct View {
    sources: Vec<Source>,
    selection: Selection<Key>,
    current: Option<Key>,
    pending: Option<mpsc::Receiver<Loaded>>,
    rename: String,
    tab: Tab,
    tabs: Vec<TabView>,
    demean: bool,
    hold: bool,
    width: f32,
}

impl Default for View {
    fn default() -> Self {
        Self {
            sources: Vec::new(),
            selection: Default::default(),
            current: None,
            pending: None,
            rename: String::new(),
            tab: Tab::Ide,
            tabs: Tab::ALL.into_iter().map(TabView::new).collect(),
            demean: false,
            hold: false,
            width: 300.,
        }
    }
}

impl View {
    fn current_index(&self) -> Option<usize> {
        self.sources
            .iter()
            .position(|source| Some(&source.key) == self.current.as_ref())
    }

    fn activate(&mut self, index: usize) {
        let source = &self.sources[index];
        self.current = Some(source.key.clone());
        self.rename = source.name().to_owned();
        self.tab = source.tab;
        let tab = &mut self.tabs[self.tab as usize];
        let available: Vec<_> = source
            .file()
            .channel_names()
            .into_iter()
            .map(str::to_owned)
            .collect();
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

    fn apply_ide_edit(&mut self, current: usize, edit: IdeEdit) {
        let selected = self.selection.selected();
        let has_selected_ide = self
            .sources
            .iter()
            .any(|source| source.tab == Tab::Ide && selected.contains(&source.key));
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
            let names = source
                .file()
                .channel_names()
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>();
            for name in names {
                let previous = source.factor(&name);
                let updated = match &edit {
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
                source.factors.insert(name, updated);
            }
        }
        self.refresh_ide_suffixes(current);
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
        self.pending = Some(receive);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let cancel = AtomicBool::new(false);
            let loaded = paths
                .into_iter()
                .map(|path| {
                    let result = trace_data::load(&path, &cancel);
                    (path, result)
                })
                .collect();
            let _ = send.send(loaded);
            ctx.request_repaint();
        });
    }

    fn finish_load(&mut self, p: Palette, status: &mut Option<String>) {
        let Some(pending) = &self.pending else {
            return;
        };
        match pending.try_recv() {
            Ok(loaded) => {
                self.pending = None;
                self.install(loaded, p, status);
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending = None;
                *status = Some("读取测试数据的后台任务异常退出".into());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    fn install(&mut self, loaded: Loaded, p: Palette, status: &mut Option<String>) {
        let mut count = 0;
        let mut failures = Vec::new();
        let mut last_transfer = None;
        let mut reloaded = Vec::new();
        for (path, imported) in loaded {
            let imported = match imported {
                Ok(value) => value,
                Err(error) => {
                    failures.push(format!("{}: {error}", path.display()));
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
            if last_transfer.is_some() || self.current.is_none() {
                self.selection
                    .replace(vec![self.sources[index].key.clone()]);
            }
            self.activate(index);
            if reloaded.contains(&index) {
                self.tabs[self.tab as usize].clear(self.tab, p);
                self.draw(p, status);
            }
        }
        *status = Some(if failures.is_empty() {
            format!("已读取 {count} 个测试文件")
        } else {
            format!("已读取 {count} 个测试文件；{}", failures.join("；"))
        });
    }

    fn remove(&mut self, all: bool, p: Palette) {
        let current = self.current_index().unwrap_or(0);
        let mut changed = [false; 5];
        self.sources.retain(|source| {
            let remove = all
                || self.selection.selected().contains(&source.key)
                || (self.selection.selected().is_empty()
                    && Some(&source.key) == self.current.as_ref());
            changed[source.tab as usize] |= remove;
            !remove
        });
        for tab in Tab::ALL.into_iter().filter(|tab| changed[*tab as usize]) {
            self.tabs[tab as usize].clear(tab, p);
        }
        self.current = None;
        self.rename.clear();
        self.selection.replace(Vec::new());
        if !self.sources.is_empty() {
            let index = current.min(self.sources.len() - 1);
            self.selection
                .replace(vec![self.sources[index].key.clone()]);
            self.activate(index);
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
        let mut sources: Vec<_> = self
            .sources
            .iter()
            .filter(|source| {
                source.tab == self.tab
                    && if chosen.is_empty() {
                        Some(&source.key) == self.current.as_ref()
                    } else {
                        chosen.contains(&source.key)
                    }
            })
            .collect();
        if sources.is_empty() {
            return Err(vna_core::Error::Invalid(format!(
                "当前页面需要选择 {} 文件",
                self.tab.label()
            )));
        }
        let loop_transfer = sources
            .iter()
            .find(|source| Some(&source.key) == self.current.as_ref())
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
                format!(
                    "{} - {title_source}",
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

    fn data_controls(&mut self, ui: &mut egui::Ui, p: Palette) -> bool {
        let mut redraw = false;
        theme::group_label_above(ui, "1. 数据", p);
        theme::group_box_frame(p).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.add_enabled_ui(self.pending.is_none(), |ui| {
                    if theme::primary_button(ui, "加载文件", p).clicked() {
                        let paths = dialogs::open_files(
                            "加载减振器软件测试数据",
                            &[
                                ("测试数据", "*.txt;*.csv;*.dat;*.mat;*.rpt;*.para;*.sdm"),
                                ("所有文件 (*.*)", "*.*"),
                            ],
                            true,
                        );
                        self.start_load(paths, ui.ctx());
                    }
                    if ui
                        .add_enabled(!self.sources.is_empty(), egui::Button::new("删除"))
                        .clicked()
                    {
                        self.remove(false, p);
                    }
                    if ui
                        .add_enabled(!self.sources.is_empty(), egui::Button::new("清空全部"))
                        .clicked()
                    {
                        self.remove(true, p);
                    }
                });
            });
            let current = self.current_index();
            theme::gray_cell_bar(
                ui,
                current.map_or("未选择文件", |index| self.sources[index].name()),
                p,
            );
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
                if let Some(index) = current.filter(|_| enter || response.lost_focus()) {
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
                egui::ScrollArea::vertical()
                    .id_source("trace-files")
                    .max_height(90.)
                    .min_scrolled_height(58.)
                    .show(ui, |ui| {
                        if self.sources.is_empty() {
                            ui.allocate_space(egui::vec2(ui.available_width(), 55.));
                        }
                        let mut clicked = None;
                        for (index, source) in self.sources.iter().enumerate() {
                            if ui
                                .selectable_label(
                                    self.selection.selected().contains(&source.key),
                                    format!("{} ({})", source.name(), source.tab.label()),
                                )
                                .clicked()
                            {
                                clicked = Some(index);
                            }
                        }
                        if let Some(index) = clicked {
                            let keys = self
                                .sources
                                .iter()
                                .map(|source| source.key.clone())
                                .collect::<Vec<_>>();
                            let modifiers = ui.input(|input| input.modifiers);
                            self.selection
                                .click(&keys, index, modifiers.command, modifiers.shift);
                            self.activate(index);
                            redraw = true;
                        }
                    });
            });
        });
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
            let Some(source) = index.map(|index| &mut self.sources[index]) else {
                ui.add_enabled_ui(false, |ui| ui.label("未选择当前类型的测试文件"));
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
                    ui.label("预设分组");
                    let group = tab.group;
                    egui::ComboBox::from_id_source("trace-hac-group")
                        .selected_text(group)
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
                        ui.label("X 轴");
                        let previous = tab.time_axis;
                        egui::ComboBox::from_id_source("trace-x-axis")
                            .selected_text(if previous {
                                "时间 (s)"
                            } else {
                                "样本序号"
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut tab.time_axis, false, "样本序号");
                                ui.selectable_value(&mut tab.time_axis, true, "时间 (s)");
                            });
                        redraw |= previous != tab.time_axis;
                    })
                });
            }
            ui.horizontal(|ui| {
                ui.label("绘图模式");
                let previous = tab.subplots;
                egui::ComboBox::from_id_source("trace-mode")
                    .selected_text(if previous { "子图" } else { "叠加" })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut tab.subplots, false, "叠加");
                        ui.selectable_value(&mut tab.subplots, true, "子图");
                    });
                redraw |= previous != tab.subplots;
            });
            if tab.subplots {
                self.hold = false;
            }
            ui.horizontal(|ui| {
                ui.label(if is_loop_transfer {
                    "频点范围"
                } else {
                    "样本范围"
                });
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
                            if ui.selectable_label(selected, name).clicked() {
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
                egui::Grid::new("trace-ide-suffixes")
                    .num_columns(4)
                    .show(ui, |ui| {
                        for (index, (category, value)) in IDE_CATEGORIES
                            .into_iter()
                            .zip(&mut tab.suffix_factors)
                            .enumerate()
                        {
                            ui.label(category);
                            ui.add_enabled(
                                tab.suffix_present[index],
                                egui::TextEdit::singleline(value).desired_width(52.),
                            );
                            if index % 2 == 1 {
                                ui.end_row();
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
                egui::Grid::new("trace-ide-eu")
                    .num_columns(3)
                    .striped(true)
                    .show(ui, |ui| {
                        for name in &names {
                            let (mut factor, mut enabled) = source.factor(name);
                            ui.add(egui::Label::new(name).truncate(true));
                            if ui
                                .add(
                                    egui::DragValue::new(&mut factor)
                                        .speed(0.01)
                                        .update_while_editing(false),
                                )
                                .changed()
                            {
                                if factor.is_finite() && factor != 0. {
                                    ide_edits.push(IdeEdit::Factor(name.clone(), factor));
                                } else {
                                    *status = Some("工程系数必须是有限且非零的数值".into());
                                }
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
                self.apply_ide_edit(index, edit);
                redraw = true;
            }
        }
        redraw
    }

    fn actions(&mut self, ui: &mut egui::Ui, p: Palette, status: &mut Option<String>) -> bool {
        theme::group_label_above(ui, "3. 操作", p);
        theme::group_box_frame(p)
            .show(ui, |ui| {
                let tab = &mut self.tabs[self.tab as usize];
                let mut redraw = false;
                ui.columns(2, |columns| {
                    redraw |= columns[0]
                        .add_enabled(!self.sources.is_empty(), egui::Button::new("绘图"))
                        .clicked();
                    let export = export_index(self.tab, tab);
                    if columns[1]
                        .add_enabled(export.is_some(), egui::Button::new("导出当前数据"))
                        .clicked()
                    {
                        if let Some(index) = export {
                            export_plot(
                                &mut tab.panels[index],
                                export_name(self.tab, index),
                                p,
                                status,
                            );
                        }
                    }
                });
                ui.columns(2, |columns| {
                    if theme::success_toggle_button(&mut columns[0], self.demean, "去均值", p)
                        .clicked()
                    {
                        self.demean = !self.demean;
                        redraw |= !self.sources.is_empty();
                    }
                    columns[1].add_enabled_ui(!tab.subplots || self.tab.is_transfer(), |ui| {
                        if theme::success_toggle_button(ui, self.hold, "保持曲线", p).clicked()
                        {
                            self.hold = !self.hold;
                        }
                    });
                });
                redraw
            })
            .inner
    }

    fn plots(&mut self, ui: &mut egui::Ui, p: Palette, status: &mut Option<String>) {
        let previous = self.tab;
        ui.horizontal_wrapped(|ui| {
            for tab in Tab::ALL {
                if theme::tab_button(ui, self.tab == tab, tab.label(), p).clicked() {
                    self.tab = tab;
                }
            }
        });
        if previous != self.tab
            && self.sources.iter().any(|source| {
                source.tab == self.tab && self.selection.selected().contains(&source.key)
            })
        {
            self.draw(p, status);
        }
        let source = self
            .current_index()
            .filter(|&index| self.sources[index].tab == self.tab)
            .map(|index| &self.sources[index]);
        let tab = &mut self.tabs[self.tab as usize];
        ui.label(format!(
            "当前 {} 文件：{}",
            self.tab.label(),
            source.map_or("未选择", Source::name)
        ));
        if let Some(source) = source.filter(|_| !self.tab.is_transfer()) {
            let rate = source.file().sample_rate();
            ui.label(format!(
                "{} | {}–{} | {rate:.3} Hz",
                if tab.subplots { "子图" } else { "叠加" },
                source.range[0].min(source.range[1]),
                source.range[0].max(source.range[1])
            ));
        }
        if let Some(source) = source {
            if let Some(sampling) = source.sdm_sampling() {
                if let Ok(rate) = sampling.effective_rate() {
                    let mode = if source.sampling.is_some() {
                        "手动"
                    } else {
                        "SDM"
                    };
                    let [start, end] = source.frequency;
                    let df = rate / source.file().sample_count() as f64;
                    ui.label(format!(
                        "采样：{:.1} Hz | 更新：{}（{mode}） | 有效：{rate:.4} Hz | Δf：{df:.4} Hz | 频率范围：{start:.4}–{end:.4} Hz",
                        sampling.sample_frequency_hz, sampling.update_rate,
                    ));
                }
            }
        }
        if self.tab.is_transfer() {
            let first = if self.tab == Tab::IdeTrans {
                "时域 / 功率谱"
            } else {
                "激励 / 响应"
            };
            ui.horizontal(|ui| {
                for (index, label) in [first, "传函 / 相位", "相干性"].into_iter().enumerate()
                {
                    if theme::tab_button(ui, tab.section == index, label, p).clicked() {
                        tab.section = index;
                    }
                }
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
        ui.allocate_ui_with_layout(
            egui::vec2(ui.available_width(), ui.spacing().interact_size.y),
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
                render_trace_plot(tab, first, ui, p, top, status);
                let divider_id =
                    ui.make_persistent_id(("trace-plot-divider", self.tab.label(), split));
                let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), HANDLE));
                let handle = ui
                    .interact(rect, divider_id, egui::Sense::drag())
                    .on_hover_cursor(egui::CursorIcon::ResizeVertical);
                if handle.dragged() {
                    let delta = ui.input(|input| input.pointer.delta().y) / space;
                    tab.plot_split[split] = (top / space + delta).clamp(minimum, 1. - minimum);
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
                render_trace_plot(tab, second, ui, p, space - top, status);
            }
            &[(index, _)] => {
                render_trace_plot(tab, index, ui, p, available, status);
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
        let height = ui.available_height().max(300.);
        let width = self.width.min((ui.available_width() - 250.).max(250.));
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(width, height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    ui.set_width(width);
                    let mut redraw = false;
                    egui::ScrollArea::vertical()
                        .id_source("trace-controls")
                        .max_height((height - 96.).max(150.))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            redraw |= self.data_controls(ui, p);
                            redraw |= self.settings_controls(ui, p, status);
                        });
                    redraw |= self.actions(ui, p, status);
                    if redraw {
                        self.draw(p, status);
                    }
                },
            );
            let divider = ui
                .allocate_response(egui::vec2(5., height), egui::Sense::drag())
                .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
            if divider.dragged() {
                self.width = (width + ui.input(|input| input.pointer.delta().x)).clamp(260., 520.);
            }
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), height),
                egui::Layout::top_down(egui::Align::Min),
                |ui| self.plots(ui, p, status),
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

fn render_trace_plot(
    tab: &mut TabView,
    index: usize,
    ui: &mut egui::Ui,
    p: Palette,
    height: f32,
    status: &mut Option<String>,
) {
    let response = tab.panels[index].render_diagnostic_plot(ui, p, height.max(1.), status);
    if response.clicked() || response.secondary_clicked() {
        tab.active_plot = Some(index);
    }
}

fn parse_suffix_factors(drafts: &[String; 4]) -> Result<[Option<f64>; 4], String> {
    let mut factors = [None; 4];
    for (index, draft) in drafts.iter().enumerate() {
        let value = draft.trim();
        if value.is_empty() || value.eq_ignore_ascii_case("mixed") {
            continue;
        }
        factors[index] = Some(
            value
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite() && *value != 0.)
                .ok_or_else(|| {
                    format!("{} 工程系数必须是有限且非零的数值", IDE_CATEGORIES[index])
                })?,
        );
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

fn export_index(kind: Tab, tab: &TabView) -> Option<usize> {
    let fallback = match kind {
        Tab::Ide | Tab::Hac => TIME,
        Tab::Cangfu if !tab.loop_transfer => POWER,
        _ => MAGNITUDE,
    };
    let preferred = match kind {
        Tab::Ide | Tab::Hac => fallback,
        _ => tab.active_plot.unwrap_or(fallback),
    };
    [
        preferred, fallback, TIME, POWER, MAGNITUDE, PHASE, COHERENCE,
    ]
    .into_iter()
    .find(|&index| tab.populated[index])
}

fn export_name(tab: Tab, index: usize) -> &'static str {
    match (tab, index) {
        (Tab::Ide, POWER) => "ide_psd_plot.csv",
        (Tab::Ide, _) => "ide_time_plot.csv",
        (Tab::Hac, _) => "hac_trace_plot.csv",
        (Tab::Cangfu, PHASE) => "cangfu_transfer_phase.csv",
        (Tab::Cangfu, MAGNITUDE) => "cangfu_transfer_magnitude.csv",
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

fn export_plot(panel: &mut PlotPanelState, name: &str, p: Palette, status: &mut Option<String>) {
    let Some(path) = dialogs::save_file(
        "导出当前测试数据图",
        name,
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
        page.remove(false, p);
        assert!(page.sources.is_empty());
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
        page.install(vec![load_text("transfer.csv", transfer)], p, &mut None);
        assert_eq!(page.tab, Tab::HacTrans);
        page.rebuild(p).unwrap();
        let tab = &mut page.tabs[Tab::HacTrans as usize];
        assert_eq!(tab.populated, [true, false, true, true, true]);
        assert_eq!(export_index(Tab::HacTrans, tab), Some(MAGNITUDE));
        tab.active_plot = Some(PHASE);
        assert_eq!(export_index(Tab::HacTrans, tab), Some(PHASE));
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
    fn trace_cangfu_exports_original_sample_indices() {
        let p = Palette::of(false);
        let text = "Graphic_Viewer  LS_X[um] LS_Y[um]\n\
            20240429_142011\nPos( LS_X = 0.132, LS_Y = 0.106)\n2\n4\nLS_X\n[um]\nLS_Y\n[um]\n\
            0\t1.0\t2.0\n1\t1.5\t2.5\n2\t2.0\t3.0\n3\t2.5\t3.5\n";
        let mut page = View::default();
        page.install(vec![load_text("Pos_1.dat", text)], p, &mut None);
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
        page.apply_ide_edit(0, IdeEdit::Factor("X_PROX".into(), -2.5));
        page.apply_ide_edit(0, IdeEdit::Enabled("Y_PROX".into(), false));
        assert_eq!(page.tabs[Tab::Ide as usize].suffix_factors[0], "mixed");
        assert!(parse_suffix_factors(&["2", "", "0", "mixed"].map(str::to_owned)).is_err());
        let suffixes = parse_suffix_factors(&["2.5", "", "4", "mixed"].map(str::to_owned)).unwrap();
        page.apply_ide_edit(0, IdeEdit::Suffixes(suffixes));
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
    }
}
