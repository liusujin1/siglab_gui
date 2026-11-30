use std::{path::Path, sync::atomic::AtomicBool};
use vna_core::{dsp, traces::TraceKind, workspace::CurveData, Error, Result};
use vna_formats::external_import::{self, Imported};

use super::trace_plot_rules;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tab {
    Ide,
    Hac,
    Cangfu,
    IdeTrans,
    HacTrans,
}

impl Tab {
    pub const ALL: [Self; 5] = [
        Self::Ide,
        Self::Hac,
        Self::Cangfu,
        Self::IdeTrans,
        Self::HacTrans,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ide => "IDE Trace",
            Self::Hac => "HAC Trace",
            Self::Cangfu => "Cangfu Trace",
            Self::IdeTrans => "IDE Trans",
            Self::HacTrans => "HAC Trans",
        }
    }

    pub fn is_transfer(self) -> bool {
        matches!(self, Self::IdeTrans | Self::HacTrans)
    }

    pub fn from_import(imported: &Imported) -> Option<Self> {
        match imported
            .table
            .metadata
            .get("import_kind")
            .map(String::as_str)
        {
            Some("ide_trace") => Some(Self::Ide),
            Some("hac_trace") => Some(Self::Hac),
            Some("cangfu_trace") => Some(Self::Cangfu),
            Some("ide_sdm") => Some(Self::IdeTrans),
            Some("hac_transfer") => Some(Self::HacTrans),
            _ => None,
        }
    }
}

pub(crate) struct File<'a> {
    pub imported: &'a Imported,
    pub tab: Tab,
}

impl File<'_> {
    fn has_time_column(&self) -> bool {
        self.imported
            .table
            .headers
            .first()
            .is_some_and(|name| name == "time_s")
    }

    pub fn is_loop_transfer(&self) -> bool {
        self.imported
            .table
            .metadata
            .get("cangfu_source")
            .is_some_and(|kind| kind == "mat_loop_tf")
    }

    pub fn channel_names(&self) -> Vec<&str> {
        let table = &self.imported.table;
        if self.is_loop_transfer() {
            return self
                .imported
                .curves
                .iter()
                .filter(|curve| curve.trace == TraceKind::Frf)
                .map(|curve| curve.name.as_str())
                .collect();
        }
        let skip = usize::from(self.has_time_column());
        table
            .headers
            .iter()
            .skip(skip)
            .map(String::as_str)
            .collect()
    }

    pub fn sample_rate(&self) -> f64 {
        self.imported
            .table
            .metadata
            .get("sample_rate")
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|rate| rate.is_finite() && *rate > 0.)
            .or_else(|| {
                self.imported
                    .dataset
                    .as_ref()
                    .map(|dataset| dataset.sample_rate)
            })
            .unwrap_or(1.)
    }

    pub fn sample_count(&self) -> usize {
        self.imported.table.rows.len().max(1)
    }

    pub fn default_factor(&self, name: &str) -> f64 {
        if self.tab == Tab::Ide
            && !self.imported.table.metadata.contains_key("trace_generic")
            && vna_formats::external_import::ide_suffix(name) == Some(0)
        {
            3.75
        } else {
            1.
        }
    }

    pub fn frequency_range(&self, rate: f64) -> [f64; 2] {
        if self.tab == Tab::IdeTrans {
            let last = (self.sample_count() / 2).saturating_sub(1);
            if last == 0 {
                return [0.; 2];
            }
            let df = rate / self.sample_count() as f64;
            return [df, last as f64 * df];
        }
        let range = self.transfer_frequencies();
        [
            range
                .iter()
                .copied()
                .find(|frequency| *frequency > 0.)
                .unwrap_or(0.),
            range.last().copied().unwrap_or(0.),
        ]
    }

    pub fn transfer_frequencies(&self) -> &[f64] {
        self.imported.curves.iter().find(|curve| curve.trace == TraceKind::Frf)
            .map(|curve| curve.data.axis()).unwrap_or_default()
    }
}

pub(crate) fn load(path: &Path, cancel: &AtomicBool) -> Result<Imported> {
    let mut imported = external_import::load(path, &Default::default(), cancel)?;
    if Tab::from_import(&imported).is_none() {
        let is_legacy_text = path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|suffix| {
                suffix.eq_ignore_ascii_case("txt") || suffix.eq_ignore_ascii_case("dat")
            });
        if !is_legacy_text || imported.table.metadata.contains_key("import_kind") {
            return Err(Error::Invalid(
                "未识别为 IDE、HAC 或 Cangfu 测试数据".into(),
            ));
        }
        let table = &mut imported.table;
        if let Some(axis) = external_import::inferred_axis(table) {
            table.headers.remove(axis);
            table.headers.insert(0, "time_s".into());
            for row in &mut table.rows {
                let time = row.remove(axis);
                row.insert(0, time);
            }
        }
        table
            .metadata
            .insert("import_kind".into(), "ide_trace".into());
        table.metadata.insert("trace_generic".into(), "1".into());
    }
    Ok(imported)
}

pub(crate) const TIME: usize = 0;
pub(crate) const POWER: usize = 1;
pub(crate) const MAGNITUDE: usize = 2;
pub(crate) const PHASE: usize = 3;
pub(crate) const COHERENCE: usize = 4;

pub(crate) struct Curve {
    pub label: String,
    pub x: Vec<f64>,
    pub y: Vec<f64>,
}

pub(crate) fn retain_plot_points(curve: &mut Curve, positive_x: bool, positive_y: bool) {
    let mut kept = 0;
    for index in 0..curve.x.len().min(curve.y.len()) {
        let (x, y) = (curve.x[index], curve.y[index]);
        if x.is_finite() && y.is_finite() && (!positive_x || x > 0.) && (!positive_y || y > 0.) {
            curve.x[kept] = x;
            curve.y[kept] = y;
            kept += 1;
        }
    }
    curve.x.truncate(kept);
    curve.y.truncate(kept);
}

pub(crate) struct Options<'a> {
    pub range: [usize; 2],
    pub frequency: [f64; 2],
    pub time_axis: bool,
    pub demean: bool,
    pub group: &'a str,
    pub channels: &'a [String],
    pub factors: &'a std::collections::BTreeMap<String, (f64, bool)>,
    pub sdm_rate: Option<f64>,
}

fn selected_channels(file: &File<'_>, options: &Options<'_>) -> Vec<usize> {
    let names = file.channel_names();
    let matches: Vec<_> = names
        .iter()
        .enumerate()
        .filter(|(_, name)| options.channels.iter().any(|selected| selected == *name))
        .map(|(index, _)| index)
        .collect();
    if !matches.is_empty() || (file.tab != Tab::Hac && !options.channels.is_empty()) {
        return matches;
    }
    match file.tab {
        Tab::Hac if options.group != "All Channels" => vna_formats::hac_group_indices(
            &names
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>(),
            options.group,
        ),
        Tab::Cangfu if !file.is_loop_transfer() => (0..names.len().min(8)).collect(),
        _ => (0..names.len()).collect(),
    }
}

fn span(range: [usize; 2], len: usize) -> std::ops::Range<usize> {
    range[0]
        .min(range[1])
        .clamp(1, len.max(1))
        .saturating_sub(1)..range[0].max(range[1]).min(len)
}

pub(crate) fn prepare(
    file: &File<'_>,
    label: &str,
    prefix: bool,
    options: &Options<'_>,
) -> Result<[Vec<Curve>; 5]> {
    let mut output: [Vec<Curve>; 5] = Default::default();
    let label = |name: &str| {
        if prefix {
            format!("{label} | {name}")
        } else {
            name.to_owned()
        }
    };
    let table = &file.imported.table;
    let loop_transfer = file.is_loop_transfer();
    let columns: Vec<_> = if file.tab.is_transfer() {
        file.imported
            .dataset
            .iter()
            .flat_map(|dataset| dataset.channel_names.iter().zip(&dataset.values))
            .map(|(name, values)| (name.as_str(), values.clone()))
            .collect()
    } else if loop_transfer {
        Vec::new()
    } else {
        let names = file.channel_names();
        let offset = table.headers.len().saturating_sub(names.len());
        let range = span(options.range, table.rows.len());
        selected_channels(file, options)
            .into_iter()
            .map(|channel| {
                let values = table.rows[range.clone()]
                    .iter()
                    .map(|row| row[channel + offset].number().unwrap_or(f64::NAN))
                    .collect();
                (names[channel], values)
            })
            .collect()
    };
    let rate = options.sdm_rate.unwrap_or_else(|| file.sample_rate());
    let start = if file.tab.is_transfer() {
        0
    } else {
        span(options.range, table.rows.len()).start
    };
    let sample_index = table
        .metadata
        .get("sample_index")
        .and_then(|encoded| serde_json::from_str::<Vec<f64>>(encoded).ok());
    for (name, mut values) in columns {
        if file.tab == Tab::Ide {
            let (factor, enabled) = options
                .factors
                .get(name)
                .copied()
                .unwrap_or((file.default_factor(name), true));
            if !enabled {
                continue;
            }
            let factor = if factor.is_finite() && factor != 0. {
                factor
            } else {
                1.
            };
            values.iter_mut().for_each(|value| *value /= factor);
        }
        if options.demean {
            let (sum, count) = values
                .iter()
                .filter(|value| value.is_finite())
                .fold((0., 0_usize), |(sum, count), value| {
                    (sum + value, count + 1)
                });
            if count > 0 {
                values
                    .iter_mut()
                    .for_each(|value| *value -= sum / count as f64);
            }
        }
        let x = if file.has_time_column()
            && !file.tab.is_transfer()
            && (file.tab == Tab::Hac || options.time_axis)
        {
            let origin = if file.tab == Tab::Hac {
                table
                    .rows
                    .first()
                    .and_then(|row| row[0].number())
                    .unwrap_or(0.)
            } else {
                0.
            };
            table
                .rows
                .iter()
                .skip(start)
                .take(values.len())
                .map(|row| row[0].number().map_or(f64::NAN, |x| x - origin))
                .collect()
        } else if options.time_axis || file.tab.is_transfer() {
            (start..start + values.len())
                .map(|index| index as f64 / rate)
                .collect()
        } else {
            (start..start + values.len())
                .map(|index| {
                    sample_index
                        .as_ref()
                        .and_then(|samples| samples.get(index))
                        .copied()
                        .unwrap_or((index + 1) as f64)
                })
                .collect()
        };
        if matches!(file.tab, Tab::Ide | Tab::Cangfu) {
            let finite: Vec<_> = values
                .iter()
                .copied()
                .filter(|value| value.is_finite())
                .collect();
            if finite.len() >= 4 {
                let (frequency, power) =
                    dsp::periodogram(&finite, rate.max(1.), dsp::Window::HannSymmetric, false)?;
                let (x, y) = trace_plot_rules::psd_bins(frequency, power);
                output[POWER].push(Curve {
                    label: label(name),
                    x,
                    y,
                });
            }
        }
        output[TIME].push(Curve {
            label: label(name),
            x,
            y: values,
        });
    }
    if file.tab.is_transfer() || loop_transfer {
        let sdm_step = (file.tab == Tab::IdeTrans).then(|| rate / file.sample_count() as f64);
        let hac_columns = ["magnitude response", "phase response"].map(|name| {
            table
                .headers
                .iter()
                .position(|header| header.eq_ignore_ascii_case(name))
        });
        let selected = selected_channels(file, options);
        let loop_names = file.channel_names();
        let main_label = file
            .imported
            .curves
            .iter()
            .find(|curve| curve.trace == TraceKind::Frf)
            .map(|curve| curve.name.as_str())
            .unwrap_or("响应 / 激励");
        for curve in &file.imported.curves {
            let curve_name = curve.name.as_str();
            let axis = curve.data.axis();
            let frequency = |index: usize| sdm_step.map_or(axis[index], |step| index as f64 * step);
            let range = if loop_transfer {
                span(options.range, axis.len())
            } else {
                0..axis.len()
            };
            let limited = |x: f64| trace_plot_rules::frequency_in_range(x, options.frequency);
            match (curve.trace, &curve.data) {
                (TraceKind::Frf, CurveData::Complex { y, .. }) => {
                    if loop_transfer
                        && !selected
                            .iter()
                            .any(|&index| loop_names[index] == curve_name)
                    {
                        continue;
                    }
                    for (plot, transform) in [(MAGNITUDE, false), (PHASE, true)] {
                        let (x, y) = range
                            .clone()
                            .filter_map(|index| {
                                let x = frequency(index);
                                if !loop_transfer && !limited(x) {
                                    return None;
                                }
                                let value = if file.tab == Tab::HacTrans {
                                    table
                                        .rows
                                        .get(index)?
                                        .get(hac_columns[usize::from(transform)]?)?
                                        .number()?
                                } else {
                                    let value = y[index]?;
                                    if transform {
                                        value.arg().to_degrees()
                                    } else {
                                        let minimum = if loop_transfer { 1e-300 } else { 1e-30 };
                                        20. * value.norm().max(minimum).log10()
                                    }
                                };
                                value.is_finite().then_some((x, value))
                            })
                            .unzip();
                        output[plot].push(Curve {
                            label: label(curve_name),
                            x,
                            y,
                        });
                    }
                }
                (TraceKind::Autospectrum | TraceKind::Coherence, CurveData::Real { y, .. })
                    if !loop_transfer =>
                {
                    let is_power = curve.trace == TraceKind::Autospectrum;
                    let (x, y) = range
                        .filter_map(|index| {
                            let x = frequency(index);
                            if !limited(x) {
                                return None;
                            }
                            let y = y[index]?;
                            let y = if is_power {
                                10. * y.abs().max(1e-30).log10()
                            } else {
                                y.clamp(0., 1.)
                            };
                            Some((x, y))
                        })
                        .unzip();
                    let name = if is_power {
                        curve_name.trim_end_matches(" 功率谱")
                    } else {
                        main_label
                    };
                    output[if is_power { POWER } else { COHERENCE }].push(Curve {
                        label: label(name),
                        x,
                        y,
                    });
                }
                _ => {}
            }
        }
    }
    let points = output
        .iter()
        .flatten()
        .map(|curve| curve.x.len())
        .sum::<usize>();
    if points > 8_000_000 {
        return Err(Error::Invalid(
            "测试数据图超过 800 万点，请缩小选择范围".into(),
        ));
    }
    Ok(output)
}
