use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

use vna_core::{traces::TraceKind, workspace::CurveData};
use vna_formats::external_import::{Imported, Kind};
use vna_ui::runtime::Snapshot;

use crate::{
    batch_targets::Selection,
    host_frequency_columns::{pair_label, paired_columns},
    plot::{DisplaySeries, PlotPanelState, StrokeKind},
    theme::{self, Palette},
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FileId {
    Table(u64),
    Dataset(u64),
}

pub(crate) struct File<'a> {
    pub id: FileId,
    pub name: String,
    pub path: &'a Path,
    pub log_key: Option<&'a str>,
    imported: &'a Arc<Imported>,
    columns: Columns,
}

enum Columns {
    Explicit(Vec<(usize, usize)>),
    Adjacent,
    Signal,
    Computed,
}

impl<'a> File<'a> {
    fn new(id: FileId, path: &'a Path, imported: &'a Arc<Imported>) -> Option<Self> {
        let table = &imported.table;
        let paired_table = table.metadata.contains_key("host_paired_table");
        if imported.kind == Kind::Log && !paired_table {
            return None;
        }
        let log_key = imported
            .curves
            .first()
            .and_then(|curve| curve.provenance.metadata.get("log_source")?.as_str());
        let import_kind = table.metadata.get("import_kind").map(String::as_str);
        let explicit = paired_columns(&table.headers);
        let columns = match import_kind {
            Some("ivh_transfer") => Columns::Computed,
            Some("ivsa_signal") => Columns::Signal,
            _ if !explicit.is_empty() => Columns::Explicit(explicit),
            None if table.headers.len() >= 2
                && !vna_formats::tables::is_workbook(path)
                && !table.metadata.contains_key("plot_kind")
                && !table.metadata.contains_key("native_curve")
                && imported
                    .options
                    .as_ref()
                    .map_or(true, |options| options.kind == Kind::Auto) =>
            {
                Columns::Adjacent
            }
            _ if !imported.curves.is_empty() => Columns::Computed,
            _ => return None,
        };
        let name = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        Some(Self {
            id,
            name,
            path,
            log_key,
            imported,
            columns,
        })
    }

    fn series(&self) -> Vec<Series> {
        let table = &self.imported.table;
        match &self.columns {
            Columns::Explicit(columns) => columns
                .iter()
                .map(|&(x, y)| {
                    let x_label = &table.headers[x];
                    let label = &x_label[..x_label.len() - 2];
                    Series::columns(label.into(), x, y, x_label.clone(), format!("{label}_Y"))
                })
                .collect(),
            Columns::Adjacent => (0..table.headers.len() / 2)
                .filter_map(|index| {
                    let (x, y) = (index * 2, index * 2 + 1);
                    if ![x, y].into_iter().all(|column| {
                        table
                            .rows
                            .iter()
                            .any(|row| row.get(column).and_then(|cell| cell.number()).is_some())
                    }) {
                        return None;
                    }
                    let (left, right) = (&table.headers[x], &table.headers[y]);
                    Some(Series::columns(
                        pair_label(left, right, index),
                        x,
                        y,
                        left.clone(),
                        right.clone(),
                    ))
                })
                .collect(),
            Columns::Signal => table
                .headers
                .iter()
                .enumerate()
                .skip(1)
                .map(|(index, name)| {
                    Series::columns(name.clone(), 0, index, "样本序号".into(), name.clone())
                })
                .collect(),
            Columns::Computed => self
                .imported
                .curves
                .iter()
                .enumerate()
                .map(|(index, curve)| {
                    let y_label = match &curve.data {
                        CurveData::Complex { .. } => "幅值 (dB)",
                        _ if curve.unit.is_empty() => "幅值",
                        _ => &curve.unit,
                    };
                    Series {
                        label: curve.name.clone(),
                        data: SeriesData::Computed(index),
                        axes: ["频率 (Hz)".into(), y_label.into()],
                    }
                })
                .collect(),
        }
    }

    fn points(&self, series: &Series) -> (Vec<f64>, Vec<f64>) {
        let finite = |x: f64, y: f64| (x > 0. && x.is_finite() && y.is_finite()).then_some((x, y));
        match series.data {
            SeriesData::Columns(x, y) => self
                .imported
                .table
                .rows
                .iter()
                .filter_map(|row| finite(row.get(x)?.number()?, row.get(y)?.number()?))
                .unzip(),
            SeriesData::Computed(index) => {
                let data = &self.imported.curves[index].data;
                data.axis()
                    .iter()
                    .copied()
                    .enumerate()
                    .filter_map(|(index, x)| {
                        let y = match data {
                            CurveData::Real { y, .. } => y[index],
                            CurveData::Complex { y, .. } => {
                                y[index].map(|y| 20. * y.norm().max(1e-300).log10())
                            }
                        }?;
                        finite(x, y)
                    })
                    .unzip()
            }
        }
    }
}

struct Series {
    label: String,
    data: SeriesData,
    axes: [String; 2],
}

enum SeriesData {
    Columns(usize, usize),
    Computed(usize),
}

impl Series {
    fn columns(label: String, x: usize, y: usize, x_label: String, y_label: String) -> Self {
        Self {
            label,
            data: SeriesData::Columns(x, y),
            axes: [x_label, y_label],
        }
    }
}

pub(crate) fn files(snapshot: &Snapshot) -> Vec<File<'_>> {
    snapshot
        .tables
        .iter()
        .filter_map(|entry| File::new(FileId::Table(entry.id), &entry.source, &entry.imported.0))
        .chain(snapshot.datasets.iter().filter_map(|entry| {
            File::new(
                FileId::Dataset(entry.id),
                &entry.source,
                entry.imported.as_ref()?,
            )
        }))
        .collect()
}

pub(crate) struct View {
    pub active: Option<FileId>,
    closed: BTreeMap<FileId, std::sync::Weak<Imported>>,
    pub pending: bool,
    pub replace: bool,
    pub panel: PlotPanelState,
    preferred: Vec<String>,
    available: Vec<String>,
    channels: Selection<String>,
    sources: Vec<FileId>,
}

impl Default for View {
    fn default() -> Self {
        Self {
            active: None,
            closed: BTreeMap::new(),
            pending: false,
            replace: false,
            panel: PlotPanelState::new("host-frequency", "频率响应", TraceKind::Frf),
            preferred: Vec::new(),
            available: Vec::new(),
            channels: Selection::default(),
            sources: Vec::new(),
        }
    }
}

impl View {
    pub fn sync(&mut self, files: &[File<'_>]) {
        self.closed.retain(|id, old| {
            files
                .iter()
                .any(|file| file.id == *id && old.ptr_eq(&Arc::downgrade(file.imported)))
        });
    }

    pub fn is_open(&self, id: FileId) -> bool {
        !self.closed.contains_key(&id)
    }

    pub fn close(&mut self, files: &[File<'_>], ids: &[FileId]) {
        self.closed.extend(
            files
                .iter()
                .filter(|file| ids.contains(&file.id))
                .map(|file| (file.id, Arc::downgrade(file.imported))),
        );
        if self.active.is_some_and(|id| self.closed.contains_key(&id)) {
            self.activate(None);
        }
        if self.sources.iter().any(|id| self.closed.contains_key(id)) {
            self.clear_plot();
        }
    }

    pub fn activate(&mut self, file: Option<&File<'_>>) {
        let active = file.map(|file| file.id);
        let available = file.map_or_else(Vec::new, |file| {
            file.series()
                .into_iter()
                .map(|series| series.label)
                .collect()
        });
        if self.active == active && self.available == available {
            return;
        }
        self.active = active;
        self.available = available;
        self.channels.replace(if self.preferred.is_empty() {
            self.available.clone()
        } else {
            self.available
                .iter()
                .filter(|label| self.preferred.contains(label))
                .cloned()
                .collect()
        });
    }

    pub fn render_channels(&mut self, ui: &mut egui::Ui) {
        for (index, label) in self.available.iter().enumerate() {
            if ui
                .selectable_label(self.channels.selected().contains(label), label)
                .clicked()
            {
                let modifiers = ui.input(|input| input.modifiers);
                self.channels
                    .click(&self.available, index, modifiers.command, modifiers.shift);
                self.preferred = self.channels.selected().to_vec();
                self.pending = true;
            }
        }
    }

    pub fn clear_plot(&mut self) {
        self.panel = PlotPanelState::new("host-frequency", "频率响应", TraceKind::Frf);
        self.sources.clear();
    }

    pub fn clear(&mut self) {
        self.activate(None);
        self.preferred.clear();
        self.pending = false;
        self.replace = false;
        self.clear_plot();
    }

    pub fn plot(
        &mut self,
        files: &[File<'_>],
        selected_ids: &[FileId],
        names: &[String],
        hold: bool,
        subplots: bool,
        p: Palette,
    ) -> vna_core::Result<()> {
        let selected: Vec<_> = selected_ids
            .iter()
            .filter_map(|id| {
                files
                    .iter()
                    .find(|file| file.id == *id && self.is_open(*id))
            })
            .collect();
        if names.is_empty() {
            return Ok(());
        }
        let mut incoming = Vec::new();
        let mut axes = None;
        let mut points: usize = 0;
        let held = hold && !subplots && !self.replace;
        for file in &selected {
            let series = file.series();
            let labels: Vec<_> = series.iter().map(|series| series.label.clone()).collect();
            let use_labels = if self.active == Some(file.id) {
                self.channels.selected()
            } else {
                &self.preferred
            };
            let preferred = if self.active == Some(file.id) && use_labels.is_empty() {
                &self.preferred
            } else {
                use_labels
            };
            for index in crate::host_log_selection::matching_channels(&labels, preferred) {
                let (x, y) = file.points(&series[index]);
                axes.get_or_insert_with(|| series[index].axes.clone());
                if x.is_empty() {
                    continue;
                }
                points = points.saturating_add(x.len());
                if points > 8_000_000 {
                    return Err(vna_core::Error::Invalid("频响绘图超过 800 万点".into()));
                }
                let label = if names.len() > 1 {
                    format!("{} | {}", file.name, labels[index])
                } else {
                    labels[index].clone()
                };
                incoming.push(DisplaySeries {
                    key: String::new(),
                    label,
                    x,
                    y,
                    color: theme::trace_color(incoming.len(), p.dark),
                    stroke: StrokeKind::Solid,
                    width: 1.2,
                    is_reference: false,
                });
            }
        }
        let axes = axes.unwrap_or_else(|| ["频率 (Hz)".into(), "幅值".into()]);
        let source = match names {
            [name] => name.clone(),
            names => format!("{} 个文件", names.len()),
        };
        self.panel.set_host_frequency_series(
            incoming,
            axes,
            format!("频率响应 - {source}"),
            subplots,
            held,
            p.dark,
        )?;
        if !held {
            self.sources.clear();
        }
        let mut seen: BTreeSet<_> = self.sources.iter().copied().collect();
        self.sources.extend(
            selected
                .into_iter()
                .filter_map(|file| seen.insert(file.id).then_some(file.id)),
        );
        self.replace = false;
        self.pending = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::AtomicBool,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn historical_host_modes_use_estimated_transfer_or_sample_index() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::env::temp_dir();
        let path = folder.join(format!("IVHF_host-{stamp}.dat"));
        let mut transfer = String::from("Update: 1\nSamples: 32\nA_in A_out\n");
        for sample in 0..64 {
            let signal = ((sample * sample % 23) as f64 - 11.) / 11.;
            transfer.push_str(&format!("{signal} {}\n", signal * 2.));
        }
        std::fs::write(&path, transfer).unwrap();
        let options = vna_formats::external_import::Options {
            host_analysis: true,
            ..Default::default()
        };
        let cancel = AtomicBool::new(false);
        let imported = vna_formats::external_import::load(&path, &options, &cancel);
        std::fs::remove_file(&path).unwrap();
        let imported = Arc::new(imported.unwrap());
        let file = File::new(FileId::Dataset(1), &path, &imported).unwrap();
        let curves = file.series();
        assert_eq!(curves.len(), 1);
        assert_eq!(curves[0].label, "A");
        assert_eq!(curves[0].axes, ["频率 (Hz)", "幅值 (dB)"]);
        let (x, y) = file.points(&curves[0]);
        assert_eq!(x.len(), 16);
        assert_eq!(x[0], 156.25);
        assert!(y
            .iter()
            .all(|value| (value - 20. * 2_f64.log10()).abs() < 1e-9));

        let path = folder.join(format!("host_sine_{stamp}.dat"));
        std::fs::write(&path, "Sine Test\nA_X A_Y\n0 2\n7 4\n5 6\n").unwrap();
        let imported = vna_formats::external_import::load(&path, &options, &cancel);
        std::fs::remove_file(&path).unwrap();
        let imported = Arc::new(imported.unwrap());
        let file = File::new(FileId::Table(2), &path, &imported).unwrap();
        let curves = file.series();
        assert_eq!(curves.len(), 2);
        assert_eq!(curves[1].axes, ["样本序号", "A_Y"]);
        assert_eq!(
            file.points(&curves[1]),
            (vec![1., 2., 3.], vec![2., 4., 6.])
        );
    }
}
