use crate::mimo_display::MimoDisplay;
use crate::runtime::DatasetEntry;
#[path = "workspace_time.rs"]
mod workspace_time;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
};
use vna_core::{
    ground::{Quantity, RealCurve},
    traces::TraceKind,
    units,
    workspace::{CurveData, DerivationPsdBasis, Document, PsdResult, WorkspaceCurve},
    workspace_source,
    Result,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub mode: PsdResult,
    pub show_sources: bool,
    pub display: Option<MimoDisplay>,
}

impl Options {
    pub fn with_display(mode: PsdResult, show_sources: bool, display: MimoDisplay) -> Self {
        let force = display.quantity == Quantity::Force;
        let show_sources = show_sources && (!force || mode == PsdResult::Foundation);
        let convert = match mode {
            PsdResult::Psd | PsdResult::Cumulative =>
                matches!(display.quantity, Quantity::Acceleration | Quantity::Velocity | Quantity::Displacement),
            PsdResult::ApproximateTime => !force && display.quantity != Quantity::Original,
            PsdResult::Foundation => force && show_sources,
        };
        Self { mode, show_sources, display: convert.then_some(display) }
    }

    fn plot_variant(self, curve: &WorkspaceCurve, basis: Option<&DerivationPsdBasis>) -> Result<Option<WorkspaceCurve>> {
        if self.mode == PsdResult::ApproximateTime {
            let mut variant = self.mode.plot_variant(curve, basis)?;
            if let (Some(display), Some(curve)) = (self.display, &mut variant) {
                convert_time_display(curve, display)?;
            }
            return Ok(variant);
        }
        if let Some(display) = self.display.filter(|display| display.quantity != Quantity::Force) {
            let psd = if curve.trace == TraceKind::Psd {
                Some((&curve.data, curve.unit.as_str()))
            } else {
                basis.map(|psd| (&psd.data, psd.unit.as_str()))
            };
            if let Some((CurveData::Real { x, y }, unit)) = psd {
                if let Some(unit) = units::density_base(unit).filter(|unit| units::motion(unit).is_some()) {
                    let display = display.for_axis(&unit);
                    let (x, y): (Vec<_>, Vec<_>) = x.iter().copied().zip(y)
                        .filter_map(|(f, p)| Some((f, display.sample(f, (*p)?)?))).unzip();
                    if x.len() < 2 {
                        return Ok(None);
                    }
                    let converted = WorkspaceCurve {
                        id: curve.id, name: curve.name.clone(), trace: TraceKind::Psd,
                        unit: display.unit(), data: CurveData::real(RealCurve { x, y }),
                        provenance: Default::default(), nonpositive_clipped: curve.nonpositive_clipped,
                    };
                    return if self.mode == PsdResult::Psd {
                        Ok(Some(converted))
                    } else {
                        self.mode.plot_variant(&converted, None)
                    };
                }
            }
        }
        self.mode.plot_variant(curve, basis)
    }
}

fn convert_time_display(curve: &mut WorkspaceCurve, display: MimoDisplay) -> Result<()> {
    if display.quantity == Quantity::Force
        || !matches!(units::physical(&curve.unit).kind, units::Kind::Motion(_))
        || curve.unit == display.quantity.time_unit()
    {
        return Ok(());
    }
    let axis = display.for_axis(&curve.unit);
    let mut data = curve.data.as_real()?;
    let rate = vna_core::resample::uniform_rate(&data.x)?;
    let rate = curve.provenance.metadata.get("sample_rate_hz").and_then(serde_json::Value::as_f64)
        .filter(|declared| (*declared - rate).abs() <= rate * 1e-6).unwrap_or(rate);
    data.y = axis.time(&data.y, rate)?;
    curve.unit = axis.time_unit().to_owned();
    curve.data = CurveData::real(data);
    Ok(())
}

pub struct Preview {
    source: Weak<Document>,
    requested: Vec<u64>,
    options: Options,
    pub document: Arc<Document>,
    pub visible: Vec<u64>,
    pub sources: Vec<u64>,
    pub issue: Option<String>,
}

impl Preview {
    pub fn matches(&self, source: &Arc<Document>, ids: &[u64], options: Options) -> bool {
        self.source.ptr_eq(&Arc::downgrade(source))
            && self.requested == ids
            && self.options == options
    }

    pub(crate) fn build(
        source: &Arc<Document>,
        bases: &BTreeMap<u64, DerivationPsdBasis>,
        datasets: &[DatasetEntry],
        requested: Vec<u64>,
        options: Options,
        cancel: &AtomicBool,
    ) -> Option<Self> {
        let mut document = Document { next_id: source.next_id, ..Default::default() };
        let mut visible = Vec::new();
        let mut sources = Vec::new();
        let mut issue = None;
        let mut points = 0usize;
        for id in &requested {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let Some(curve) = source.curves.iter().find(|curve| curve.id == *id) else {
                continue;
            };
            let basis = bases.get(id);
            let variant = (|| {
                if options.mode == PsdResult::ApproximateTime {
                    if let Some(input) = derivation_input(source, curve) {
                        if let Some(measured) = workspace_time::result(curve, input, basis, source, datasets)? {
                            return options.plot_variant(&measured, None);
                        }
                    }
                }
                options.plot_variant(curve, basis)
            })();
            match variant {
                Ok(Some(curve)) => {
                    points = points.saturating_add(curve.data.axis().len());
                    if points > 16_000_000 {
                        issue = Some("换算预览超过 1600 万点容量限制".into());
                        document.curves.clear();
                        visible.clear();
                        break;
                    }
                    visible.push(*id);
                    document.curves.push(curve);
                }
                Ok(None) => {}
                Err(error) => {
                    issue.get_or_insert_with(|| format!("{}：{error}", curve.name));
                }
            }
        }
        if options.show_sources {
            let mut seen_sources = BTreeSet::new();
            let mut names: BTreeSet<_> = document.curves.iter().map(|curve| curve.name.clone()).collect();
            for id in &visible {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let Some(result) = source.curves.iter().find(|curve| curve.id == *id) else { continue };
                let Some(input) = derivation_input(source, result) else { continue };
                let derivation = &result.provenance.metadata["derivation"];
                if options.display.is_some_and(|display| display.quantity == Quantity::Force)
                    && derivation["direction"].as_str() != Some("top_to_base")
                {
                    continue;
                }
                let gain = derivation["input_factor"].as_f64().unwrap_or(1.);
                let band = ["frequency_min_hz", "frequency_max_hz"].map(|key| derivation[key].as_f64());
                let overlay = (|| {
                    if options.mode == PsdResult::ApproximateTime {
                        if let Some((mut time, rate, unit)) = workspace_time::measured_input(input, source, datasets)? {
                            if !seen_sources.insert((input.id, gain.to_bits(), 0, time.x.len())) {
                                return Ok(None);
                            }
                            time.y.iter_mut().for_each(|value| *value *= gain);
                            let mut measured = overlay_curve(input, TraceKind::Time, &unit, gain, CurveData::real(time));
                            measured.provenance.metadata.remove("synthetic");
                            measured.provenance.metadata.insert("sample_rate_hz".into(), rate.into());
                            return options.plot_variant(&measured, None);
                        }
                    }
                    let span = workspace_source::span(input.data.axis(), input.trace, band);
                    if span.len() < 2 || !seen_sources.insert((input.id, gain.to_bits(), span.start, span.end)) {
                        return Ok(None);
                    }
                    source_overlay(input, span, gain, options)
                })();
                match overlay {
                    Ok(Some(mut curve)) => {
                        points = points.saturating_add(curve.data.axis().len());
                        let Some(next_id) = document.next_id.checked_add(1).filter(|_| points <= 16_000_000) else {
                            issue.get_or_insert_with(|| "待换算数据超过绘图容量限制".into());
                            break;
                        };
                        curve.id = document.next_id;
                        document.next_id = next_id;
                        let mut duplicate = 1;
                        let name = curve.name.clone();
                        let (stem, suffix) = name.strip_suffix(" | PSD合成")
                            .map_or((name.as_str(), ""), |stem| (stem, " | PSD合成"));
                        while !names.insert(curve.name.clone()) {
                            duplicate += 1;
                            curve.name = format!("{stem}#{duplicate}{suffix}");
                        }
                        sources.push(curve.id);
                        document.curves.push(curve);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        issue.get_or_insert_with(|| format!("{}：{error}", input.name));
                    }
                }
            }
        }
        (!cancel.load(Ordering::Relaxed)).then(|| Self {
            source: Arc::downgrade(source),
            requested,
            options,
            document: Arc::new(document),
            visible,
            sources,
            issue,
        })
    }
}

fn derivation_input<'a>(source: &'a Document, result: &WorkspaceCurve) -> Option<&'a WorkspaceCurve> {
    result.provenance.metadata.get("derivation")?;
    let id = result.provenance.parent_ids.first()?;
    source.curves.iter().find(|curve| curve.id == *id)
}

pub(crate) fn measured_derivation_input(
    document: &Document,
    input: &WorkspaceCurve,
    datasets: &[DatasetEntry],
) -> Result<Option<(RealCurve, f64)>> {
    Ok(workspace_time::measured_input(input, document, datasets)?.map(|(time, rate, _)| (time, rate)))
}

fn source_overlay(
    input: &WorkspaceCurve, span: Range<usize>, gain: f64, options: Options,
) -> Result<Option<WorkspaceCurve>> {
    if input.trace != TraceKind::Psd && !(input.trace == TraceKind::Time && options.mode == PsdResult::ApproximateTime) {
        return Ok(None);
    }
    let Some(data) = workspace_source::project(&input.data, input.trace, span, gain) else {
        return Err(vna_core::Error::Invalid("待换算曲线需要实数数据".into()));
    };
    options.plot_variant(&overlay_curve(input, input.trace, &input.unit, gain, data), None)
}

fn overlay_curve(input: &WorkspaceCurve, trace: TraceKind, unit: &str, gain: f64, data: CurveData) -> WorkspaceCurve {
    let mut curve = WorkspaceCurve {
        id: input.id,
        name: workspace_source::label(&input.name, gain),
        trace,
        unit: unit.into(),
        data,
        provenance: Default::default(),
        nonpositive_clipped: input.nonpositive_clipped,
    };
    for key in ["sample_rate_hz", "synthetic"] {
        if let Some(value) = input.provenance.metadata.get(key) {
            curve.provenance.metadata.insert(key.into(), value.clone());
        }
    }
    curve
}
