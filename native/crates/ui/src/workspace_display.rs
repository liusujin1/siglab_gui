use crate::mimo_display::{MimoDisplay, TimePsd};
use crate::runtime::{DatasetEntry, Snapshot};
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
use vna_formats::workspace::CurveReference;

const MAX_PREVIEW_POINTS: usize = 16_000_000;

impl Snapshot {
    pub fn recipe_curve_reference(&self, curve: &WorkspaceCurve, include_measured: bool) -> Result<CurveReference> {
        let mut curve = curve.clone();
        if include_measured {
            workspace_time::embed_recipe_input(&mut curve, &self.workspace, &self.datasets)?;
        }
        Ok(CurveReference::from_embedded_curve(curve))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Options {
    pub mode: PsdResult,
    pub show_sources: bool,
    pub display: Option<MimoDisplay>,
}

pub(crate) fn apply_power_display(curve: WorkspaceCurve, display: MimoDisplay) -> Result<Option<WorkspaceCurve>> {
    let options = Options::with_display(PsdResult::Psd, false, display);
    if options.display.is_none() {
        return Ok(Some(curve));
    }
    let mut shown = options.plot_variant(&curve, None)?;
    if let Some(shown) = &mut shown {
        shown.provenance = curve.provenance;
    }
    Ok(shown)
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
        let vc_time = curve.vc_level().filter(|_| self.mode == PsdResult::ApproximateTime
            && (curve.trace != TraceKind::Time
                || curve.provenance.metadata.get("synthetic").and_then(serde_json::Value::as_bool) == Some(true)));
        if let Some(display) = self.display.filter(|display| {
            display.quantity != Quantity::Force && (vc_time.is_some() || self.mode != PsdResult::ApproximateTime)
        }) {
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
                    let mut converted = WorkspaceCurve {
                        id: curve.id, name: curve.name.clone(), trace: TraceKind::Psd,
                        unit: display.unit(), data: CurveData::real(RealCurve { x, y }),
                        provenance: Default::default(), nonpositive_clipped: curve.nonpositive_clipped,
                    };
                    if let Some(level) = vc_time {
                        converted.provenance.metadata.insert("vc_derived_from".into(), level.name().into());
                    }
                    return if self.mode == PsdResult::Psd {
                        Ok(Some(converted))
                    } else {
                        self.mode.plot_variant(&converted, None)
                    };
                }
            }
        }
        let mut variant = self.mode.plot_variant(curve, basis)?;
        if self.mode == PsdResult::ApproximateTime {
            if let (Some(display), Some(curve)) = (self.display, &mut variant) {
                convert_time_display(curve, display)?;
            }
        }
        Ok(variant)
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

fn time_plot_psd(
    variant: &WorkspaceCurve, source: &WorkspaceCurve, basis: Option<&DerivationPsdBasis>, options: Options,
) -> Option<TimePsd> {
    if variant.trace != TraceKind::Time || variant.provenance.metadata.get("synthetic")?.as_bool() != Some(true) {
        return None;
    }
    let (data, unit) = if source.trace == TraceKind::Psd {
        (&source.data, &source.unit)
    } else {
        let basis = basis?;
        (&basis.data, &basis.unit)
    };
    let CurveData::Real { x, y } = data else { return None };
    let unit = units::density_base(unit)?;
    let conversion = options.display.map(|display| display.for_axis(&unit));
    let (x, y): (Vec<_>, Vec<_>) = x.iter().copied().zip(y).filter_map(|(f, value)| {
        let mut power = (*value)?;
        if let Some(axis) = &conversion {
            power = axis.sample(f, power)?;
        }
        (f > 0. && power > 0. && power.is_finite()).then_some((f, power))
    }).unzip();
    (x.len() >= 2).then_some(TimePsd { spectrum: RealCurve { x, y }, vc_level: source.vc_level() })
}

pub struct Preview {
    source: Weak<Document>,
    requested: Vec<u64>,
    options: Options,
    pub document: Arc<Document>,
    pub visible: Vec<u64>,
    pub sources: Vec<u64>,
    pub time_psd: Arc<BTreeMap<u64, TimePsd>>,
    pub issue: Option<String>,
}

pub struct VisiblePsd {
    pub name: String,
    pub unit: String,
    pub samples: RealCurve,
}

impl Preview {
    pub(crate) fn from_visible_psd(curves: Vec<VisiblePsd>, cancel: &AtomicBool) -> Option<Self> {
        use vna_core::resample::visible_psd_time;

        let mut document = Document::default();
        let mut visible = Vec::new();
        let mut time_psd = BTreeMap::new();
        let mut points = 0;
        for input in curves {
            if cancel.load(Ordering::Relaxed) { return None; }
            let spectrum = visible_psd_time::positive_points(&input.samples.x, &input.samples.y);
            let Some(curve) = visible_psd_time::synthesize(&spectrum, &input.name) else { continue; };
            points += spectrum.x.len() + curve.x.len();
            if points > MAX_PREVIEW_POINTS { return None; }
            let id = document.next_id;
            document.next_id += 1;
            visible.push(id);
            time_psd.insert(id, TimePsd { spectrum, vc_level: None });
            document.curves.push(WorkspaceCurve {
                id,
                name: format!("{} | PSD合成", input.name),
                trace: TraceKind::Time,
                unit: units::density_base(&input.unit).unwrap_or_default(),
                data: CurveData::real(curve),
                provenance: Default::default(),
                nonpositive_clipped: false,
            });
        }
        if visible.is_empty() || cancel.load(Ordering::Relaxed) { return None; }
        Some(Self {
            source: Weak::new(),
            requested: Vec::new(),
            options: Options { mode: PsdResult::ApproximateTime, show_sources: false, display: None },
            document: Arc::new(document),
            visible,
            sources: Vec::new(),
            time_psd: Arc::new(time_psd),
            issue: None,
        })
    }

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
        apply_result_profiles: bool,
    ) -> Option<Self> {
        let mut document = Document { next_id: source.next_id, ..Default::default() };
        let mut visible = Vec::new();
        let mut sources = Vec::new();
        let mut time_psd = BTreeMap::new();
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
                let mut variant = options.plot_variant(curve, basis)?;
                if apply_result_profiles && options.mode == PsdResult::Psd {
                    if let (Some(displayed), Some(control)) = (&mut variant, curve.result_psd_control_points()) {
                        let Some(edited) = vna_core::curves::preview_power_profile(&displayed.data.as_real()?, &control) else {
                            return Ok(None);
                        };
                        displayed.data = CurveData::real(edited);
                    }
                }
                Ok(variant)
            })();
            match variant {
                Ok(Some(variant)) => {
                    let psd = time_plot_psd(&variant, curve, basis, options);
                    points = points.saturating_add(variant.data.axis().len())
                        .saturating_add(psd.as_ref().map_or(0, |psd| psd.spectrum.x.len()));
                    if points > MAX_PREVIEW_POINTS {
                        issue = Some("换算预览超过 1600 万点容量限制".into());
                        document.curves.clear();
                        visible.clear();
                        time_psd.clear();
                        break;
                    }
                    if let Some(psd) = psd {
                        time_psd.insert(*id, psd);
                    }
                    visible.push(*id);
                    document.curves.push(variant);
                }
                Ok(None) => {}
                Err(error) => {
                    issue.get_or_insert_with(|| format!("{}：{error}", curve.name));
                }
            }
        }
        if options.show_sources {
            let mut seen_sources = BTreeSet::new();
            let mut seen_vc_sources = BTreeSet::new();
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
                            return Ok(options.plot_variant(&measured, None)?.map(|curve| (curve, None)));
                        }
                    }
                    if let Some(level) = input.vc_reference_level()
                        .filter(|_| input.db_control_points().is_none())
                    {
                        let Some(transfer) = result.provenance.parent_ids.get(1)
                            .and_then(|id| source.curves.iter().find(|curve| curve.id == *id)) else {
                            return Ok(None);
                        };
                        if !seen_vc_sources.insert((input.id, gain.to_bits(), transfer.id, band.map(|f| f.map(f64::to_bits)))) {
                            return Ok(None);
                        }
                        if options.mode == PsdResult::Foundation {
                            let mut velocity = level.velocity();
                            let span = workspace_source::span(&velocity.x, TraceKind::Psd, band);
                            velocity.x = velocity.x[span.clone()].to_vec();
                            velocity.y = velocity.y[span].iter().map(|value| *value * gain).collect();
                            return Ok((velocity.x.len() >= 2).then(|| (
                                overlay_curve(input, TraceKind::ThirdOctave, "um/s", gain, CurveData::real(velocity)),
                                None,
                            )));
                        }
                        let mut input = input.clone();
                        input.data = CurveData::real(level.acceleration_on_grid(transfer.data.axis())?);
                        let span = workspace_source::span(input.data.axis(), TraceKind::Psd, band);
                        return source_overlay(&input, span, gain, options);
                    }
                    let span = workspace_source::span(input.data.axis(), input.trace, band);
                    if span.len() < 2 || !seen_sources.insert((input.id, gain.to_bits(), span.start, span.end)) {
                        return Ok(None);
                    }
                    source_overlay(input, span, gain, options)
                })();
                match overlay {
                    Ok(Some((mut curve, psd))) => {
                        points = points.saturating_add(curve.data.axis().len())
                            .saturating_add(psd.as_ref().map_or(0, |psd| psd.spectrum.x.len()));
                        let Some(next_id) = document.next_id.checked_add(1).filter(|_| points <= 16_000_000) else {
                            issue.get_or_insert_with(|| "待换算数据超过绘图容量限制".into());
                            break;
                        };
                        curve.id = document.next_id;
                        document.next_id = next_id;
                        if let Some(psd) = psd {
                            time_psd.insert(curve.id, psd);
                        }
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
            time_psd: Arc::new(time_psd),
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
) -> Result<Option<(WorkspaceCurve, Option<TimePsd>)>> {
    if input.trace != TraceKind::Psd && !(input.trace == TraceKind::Time && options.mode == PsdResult::ApproximateTime) {
        return Ok(None);
    }
    if span.len() < 2 {
        return Ok(None);
    }
    let Some(data) = workspace_source::project(&input.data, input.trace, span, gain) else {
        return Err(vna_core::Error::Invalid("待换算曲线需要实数数据".into()));
    };
    let source = overlay_curve(input, input.trace, &input.unit, gain, data);
    Ok(options.plot_variant(&source, None)?.map(|variant| {
        let psd = time_plot_psd(&variant, &source, None, options);
        (variant, psd)
    }))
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
    for key in ["sample_rate_hz", "synthetic", "vc_reference", "vc_derived_from"] {
        if let Some(value) = input.provenance.metadata.get(key) {
            curve.provenance.metadata.insert(key.into(), value.clone());
        }
    }
    curve
}
