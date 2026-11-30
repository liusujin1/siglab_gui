use crate::{
    external_import::{Imported, Kind, Options},
    tables::{read_text, Cell, Table},
};
use num_complex::Complex64;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
};
use vna_core::{
    traces::TraceKind,
    workspace::{CurveData, Provenance, WorkspaceCurve},
    Error, Result,
};

const WINDOW_CORRECTION: f64 = 0.9376;
const LEGACY_GRAVITY: f64 = 9.8;
const RESPONSE_FACTOR: f64 = 10.;

fn invalid(message: &str) -> Error {
    Error::Invalid(format!("地面振动 ASCII：{message}"))
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(invalid("已取消导入"));
    }
    Ok(())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signal {
    Power,
    Transfer,
    Coherence,
}

impl Signal {
    fn key(self) -> &'static str {
        match self {
            Self::Power => "power",
            Self::Transfer => "transfer",
            Self::Coherence => "coherence",
        }
    }
}

type Pair = (usize, usize);

pub fn parse(path: &Path, text: &str, cancel: &AtomicBool) -> Result<Option<Table>> {
    static PAIRS: OnceLock<regex::Regex> = OnceLock::new();
    let pairs =
        PAIRS.get_or_init(|| regex::Regex::new(r"(?i)\b([HC])(\d+)\s*,\s*(\d+)\b").unwrap());
    let header: Vec<_> = text.lines().take(32).collect();
    let heading = header.join("\n").to_ascii_lowercase();
    let Some(frequency_line) = header.iter().position(|line| {
        let mut fields = line.split('\t').map(str::trim);
        fields
            .next()
            .is_some_and(|value| value.eq_ignore_ascii_case("frequency"))
            && fields.any(|value| value.eq_ignore_ascii_case("mag"))
    }) else {
        return Ok(None);
    };
    if !heading.contains("data written for") || !heading.contains("channel names") {
        return Ok(None);
    }
    let units_line = header
        .iter()
        .position(|line| line.trim().eq_ignore_ascii_case("units:"))
        .ok_or_else(|| invalid("缺少 Units: 表头"))?;
    let pair_line = header[..frequency_line]
        .iter()
        .rev()
        .find(|line| pairs.is_match(line));
    let mut pair_ids: Vec<Pair> = vec![];
    let mut signal = Signal::Power;
    if let Some(line) = pair_line {
        for capture in pairs.captures_iter(line) {
            let kind = if capture[1].eq_ignore_ascii_case("H") {
                Signal::Transfer
            } else {
                Signal::Coherence
            };
            if signal != Signal::Power && signal != kind {
                return Err(invalid("同一个文件混有 H 和 C 通道"));
            }
            signal = kind;
            let channel = |index: usize| {
                capture[index]
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| invalid("通道编号无效"))
            };
            pair_ids.push((channel(2)?, channel(3)?));
        }
    }
    let fields: Vec<_> = header[frequency_line]
        .trim_end()
        .split('\t')
        .map(str::trim)
        .collect();
    let stride = if signal == Signal::Transfer { 2 } else { 1 };
    let mode_matches = |index: usize| {
        fields.get(index).is_some_and(|field: &&str| {
            field.eq_ignore_ascii_case("mag")
                && (stride == 1
                    || fields
                        .get(index + 1)
                        .is_some_and(|p| p.eq_ignore_ascii_case("phase")))
        })
    };
    let width = fields.len();
    if width < 2
        || width > 513
        || (width - 1) % stride != 0
        || !(1..width).step_by(stride).all(mode_matches)
    {
        return Err(invalid("频率、幅值或相位列不完整"));
    }
    let count = (width - 1) / stride;
    if signal != Signal::Power
        && (pair_ids.len() != count || pair_ids.iter().collect::<BTreeSet<_>>().len() != count)
    {
        return Err(invalid("频谱列与通道对不一致或通道对重复"));
    }
    let names: Vec<_> = header
        .iter()
        .find_map(|line| {
            let mut fields = line.split('\t').map(str::trim);
            fields
                .next()
                .filter(|value| value.eq_ignore_ascii_case("channel names"))?;
            Some(fields.collect())
        })
        .unwrap_or_default();
    let locations: Vec<_> = header[..frequency_line]
        .iter()
        .rev()
        .find_map(|line| {
            let fields: Vec<_> = line
                .split('\t')
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .collect();
            let start = fields.first()?.to_ascii_lowercase();
            (fields.len() >= count
                && !["channel", "ref chan", "data written"]
                    .iter()
                    .any(|prefix| start.starts_with(prefix)))
            .then_some(fields)
        })
        .unwrap_or_default();
    let units: Vec<_> = header[units_line + 1..]
        .iter()
        .take(3)
        .find_map(|line| {
            let mut fields = line.split('\t').map(str::trim);
            fields
                .next()
                .filter(|value| value.eq_ignore_ascii_case("hz"))?;
            Some(fields.collect())
        })
        .unwrap_or_default();
    let labels: Vec<_> = (0..count)
        .map(|index| {
            let fallback = format!("Ch {}", index + 1);
            let name = names
                .get(index)
                .copied()
                .filter(|name| !name.is_empty())
                .unwrap_or(&fallback);
            if signal == Signal::Power {
                if let Some(location) = locations.get(index) {
                    return format!("{name} ({location})");
                }
            }
            name.to_owned()
        })
        .collect();
    let mut headers = vec!["frequency_hz".into()];
    for label in &labels {
        if signal == Signal::Transfer {
            headers.push(format!("{label} Mag"));
            headers.push(format!("{label} Phase"));
        } else {
            headers.push(label.clone());
        }
    }
    let mut rows = vec![];
    let mut previous = None;
    for (index, line) in text.lines().skip(units_line + 1).enumerate() {
        if index % 4096 == 0 {
            check_cancel(cancel)?;
        }
        let mut tokens: Box<dyn Iterator<Item = &str>> = if line.contains('\t') {
            Box::new(line.split('\t').map(str::trim))
        } else {
            Box::new(line.split_whitespace())
        };
        let number = |field: &str| field.parse::<f64>().ok().filter(|value| value.is_finite());
        let Some(frequency) = tokens.next().and_then(number) else {
            continue;
        };
        if frequency < 0. || previous.is_some_and(|value| frequency <= value) {
            return Err(invalid("频率应为非负且严格递增"));
        }
        let mut row = vec![Cell::Number(frequency)];
        for token in tokens {
            if row.len() == width {
                if token.is_empty() {
                    continue;
                }
                return Err(invalid("数据列数超过表头"));
            }
            row.push(number(token).map_or(Cell::Empty, Cell::Number));
        }
        row.resize(width, Cell::Empty);
        if (rows.len() + 1) * width > 8_000_000 {
            return Err(invalid("数据量超过上限"));
        }
        previous = Some(frequency);
        rows.push(row);
    }
    if rows.len() < 2 {
        return Err(invalid("需要至少两个有效频率点"));
    }
    Ok(Some(Table {
        name: file_name(path),
        headers,
        rows,
        metadata: BTreeMap::from([
            ("floor_ascii_kind".into(), signal.key().into()),
            (
                "floor_ascii_pairs".into(),
                serde_json::to_string(&pair_ids)?,
            ),
            ("floor_ascii_labels".into(), serde_json::to_string(&labels)?),
            ("floor_ascii_units".into(), serde_json::to_string(&units)?),
        ]),
    }))
}

fn curve(
    path: &Path,
    group: &Path,
    name: String,
    trace: TraceKind,
    unit: &str,
    data: CurveData,
) -> WorkspaceCurve {
    WorkspaceCurve {
        id: 0,
        name,
        trace,
        unit: unit.into(),
        data,
        nonpositive_clipped: false,
        provenance: Provenance {
            description: "地面振动 ASCII 存档".into(),
            source_files: vec![path.to_string_lossy().into_owned()],
            metadata: BTreeMap::from([(
                "floor_ascii_group".into(),
                json!(group.to_string_lossy()),
            )]),
            ..Default::default()
        },
    }
}

fn frequency(table: &Table) -> Vec<f64> {
    table
        .rows
        .iter()
        .filter_map(|row| row[0].number())
        .collect()
}

fn companion(
    path: &Path,
    signal: Signal,
    cancel: &AtomicBool,
) -> Result<Option<(std::path::PathBuf, Table)>> {
    let name = file_name(path);
    let mut chars = name.chars();
    let (from, to, expected) = if signal == Signal::Transfer {
        ('H', 'C', Signal::Coherence)
    } else {
        ('C', 'H', Signal::Transfer)
    };
    let Some(first) = chars.next().filter(|ch| ch.eq_ignore_ascii_case(&from)) else {
        return Ok(None);
    };
    let prefix = if first.is_ascii_lowercase() {
        to.to_ascii_lowercase()
    } else {
        to
    };
    let candidate = path.with_file_name(format!("{prefix}{}", chars.as_str()));
    match read_text(&candidate) {
        Ok(text) => {
            let table = parse(&candidate, &text, cancel)?;
            Ok(table
                .filter(|table| table.metadata["floor_ascii_kind"] == expected.key())
                .map(|table| (candidate, table)))
        }
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn on_grid(source: &[f64], values: &[Option<f64>], target: f64) -> Option<f64> {
    match source.binary_search_by(|index| index.total_cmp(&target)) {
        Ok(index) => values[index],
        Err(index) if index > 0 && index < source.len() => {
            let fraction = (target - source[index - 1]) / (source[index] - source[index - 1]);
            Some(values[index - 1]? * (1. - fraction) + values[index]? * fraction)
        }
        _ => None,
    }
}

pub fn import(
    path: &Path,
    table: Table,
    options: &Options,
    cancel: &AtomicBool,
) -> Result<Imported> {
    let signal = match table.metadata.get("floor_ascii_kind").map(String::as_str) {
        Some("power") => Signal::Power,
        Some("transfer") => Signal::Transfer,
        Some("coherence") => Signal::Coherence,
        _ => return Err(invalid("无法识别曲线类型")),
    };
    let kind = if signal == Signal::Power {
        Kind::Psd
    } else {
        Kind::Frf
    };
    if options.kind != Kind::Auto && options.kind != kind {
        return Err(invalid("请选择自动识别或匹配的频域类型"));
    }
    let mut curves = vec![];
    let mut warnings = vec![];
    if signal == Signal::Power {
        let x = frequency(&table);
        let names: Vec<String> = serde_json::from_str(&table.metadata["floor_ascii_labels"])?;
        let units: Vec<String> = serde_json::from_str(&table.metadata["floor_ascii_units"])?;
        for (index, name) in names.into_iter().enumerate() {
            check_cancel(cancel)?;
            let gravity = units.get(index).map(|unit| unit.to_ascii_lowercase());
            let scale = match gravity.as_deref() {
                Some("g" | "g rms" | "grms") => LEGACY_GRAVITY,
                _ => 1.,
            };
            let y = table
                .rows
                .iter()
                .map(|row| {
                    let power = (row[index + 1].number()? * scale).powi(2) / WINDOW_CORRECTION;
                    power.is_finite().then_some(power)
                })
                .collect();
            let mut result = curve(
                path,
                path,
                name,
                TraceKind::Psd,
                "(m/s^2)^2/Hz",
                CurveData::Real { x: x.clone(), y },
            );
            result
                .provenance
                .metadata
                .insert("source_response_number".into(), json!(index + 1));
            curves.push(result);
        }
    } else {
        let sibling = match companion(path, signal, cancel) {
            Ok(sibling) => sibling,
            Err(error) => {
                check_cancel(cancel)?;
                warnings.push(format!("未读取配套 H/C 文件：{error}"));
                None
            }
        };
        let current = Some((path, &table));
        let paired = sibling
            .as_ref()
            .map(|(path, table)| (path.as_path(), table));
        let (transfer, coherence) = if signal == Signal::Transfer {
            (current, paired)
        } else {
            (paired, current)
        };
        let group = transfer.map_or(path, |(path, _)| path);
        let transfer_grid = transfer.map(|(_, table)| frequency(table));
        let mut transfer_labels = BTreeMap::new();
        for (is_transfer, (file, raw)) in transfer
            .into_iter()
            .map(|v| (true, v))
            .chain(coherence.into_iter().map(|v| (false, v)))
        {
            let x = frequency(raw);
            let pairs: Vec<Pair> = serde_json::from_str(&raw.metadata["floor_ascii_pairs"])?;
            let names: Vec<String> = serde_json::from_str(&raw.metadata["floor_ascii_labels"])?;
            for (index, pair) in pairs.into_iter().enumerate() {
                check_cancel(cancel)?;
                let (reference, response) = pair;
                let (reference_label, response_label) = names[index]
                    .split_once(':')
                    .map(|(a, b)| (a.trim().to_owned(), b.trim().to_owned()))
                    .unwrap_or_else(|| (format!("I{reference}"), names[index].clone()));
                let (trace, unit, data) = if is_transfer {
                    let y = raw
                        .rows
                        .iter()
                        .map(|row| {
                            let magnitude = row[index * 2 + 1].number()?;
                            let phase = row[index * 2 + 2].number()?;
                            (magnitude >= 0.)
                                .then(|| Complex64::from_polar(magnitude, phase.to_radians()))
                        })
                        .collect();
                    transfer_labels.insert(pair, (reference_label.clone(), response_label.clone()));
                    (
                        TraceKind::Frf,
                        "g/N",
                        CurveData::Complex { x: x.clone(), y },
                    )
                } else {
                    let y: Vec<_> = raw.rows.iter().map(|row| row[index + 1].number()).collect();
                    let (axis, values) = if let Some(axis) = transfer_grid
                        .as_ref()
                        .filter(|_| transfer_labels.contains_key(&pair))
                    {
                        let values = axis.iter().map(|&f| on_grid(&x, &y, f)).collect();
                        (axis.clone(), values)
                    } else {
                        (x.clone(), y)
                    };
                    (
                        TraceKind::Coherence,
                        "1",
                        CurveData::Real { x: axis, y: values },
                    )
                };
                let (reference_label, response_label) = transfer_labels
                    .get(&pair)
                    .cloned()
                    .unwrap_or((reference_label, response_label));
                let name = format!("{reference_label} → {response_label}");
                let mut result = curve(file, group, name, trace, unit, data);
                result.provenance.metadata.extend([
                    ("source_reference_number".into(), json!(reference)),
                    ("source_response_number".into(), json!(response)),
                    ("floor_ascii_reference_label".into(), json!(reference_label)),
                    ("floor_ascii_response_label".into(), json!(response_label)),
                    (
                        "floor_ascii_stiffness_factor".into(),
                        json!(RESPONSE_FACTOR),
                    ),
                ]);
                curves.push(result);
            }
        }
    }
    for curve in &curves {
        curve.data.validate()?;
    }
    Ok(Imported {
        kind,
        source: path.to_string_lossy().into_owned(),
        table,
        dataset: None,
        curves,
        warnings,
        options: Some(options.clone()),
    })
}
