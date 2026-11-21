use crate::{runtime::Snapshot, workspace_display};
use serde_json::{json, Value};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
};
use vna_core::{
    analysis::AnalysisResult,
    curves::Direction,
    ground::Quantity,
    traces::TraceKind,
    units::{self, Kind},
    workspace::{BatchDerivation, CurveData, Document, PsdResult, WorkspaceCurve},
    Dataset, Error, Result,
};
use vna_formats::processing_export::{self, mode_name};

pub(crate) struct CalculatedBatch {
    source: Weak<Document>,
    batch: BatchDerivation,
    datasets: Vec<(u64, Weak<Dataset>, Option<Weak<AnalysisResult>>)>,
}

impl CalculatedBatch {
    pub(crate) fn new(snapshot: &Snapshot, batch: BatchDerivation) -> Self {
        let datasets = snapshot
            .datasets
            .iter()
            .map(|entry| {
                (
                    entry.id,
                    Arc::downgrade(&entry.dataset),
                    entry.analysis.as_ref().map(Arc::downgrade),
                )
            })
            .collect();
        Self {
            source: Arc::downgrade(&snapshot.workspace),
            batch,
            datasets,
        }
    }

    pub(crate) fn current(&self, snapshot: &Snapshot) -> Option<&BatchDerivation> {
        let current = self.source.ptr_eq(&Arc::downgrade(&snapshot.workspace))
            && self.datasets.len() == snapshot.datasets.len()
            && self.datasets.iter().zip(&snapshot.datasets).all(
                |((id, dataset, analysis), entry)| {
                    *id == entry.id
                        && dataset.ptr_eq(&Arc::downgrade(&entry.dataset))
                        && match (analysis, &entry.analysis) {
                            (Some(before), Some(after)) => before.ptr_eq(&Arc::downgrade(after)),
                            (None, None) => true,
                            _ => false,
                        }
                },
            );
        current.then_some(&self.batch)
    }
}

pub struct Prepared {
    source: Arc<Document>,
    curves: Vec<WorkspaceCurve>,
    mode: PsdResult,
    template: String,
    metadata: Value,
}

impl Prepared {
    pub(crate) fn build(
        snapshot: &Snapshot,
        mode: PsdResult,
        template: String,
        cancel: &AtomicBool,
    ) -> Result<Option<Self>> {
        let batch = snapshot.fresh_derivation().ok_or_else(stale)?;
        let options = workspace_display::Options {
            mode,
            show_sources: false,
            display: None,
        };
        let Some(plot) = workspace_display::Preview::build(
            &snapshot.workspace,
            &snapshot.derivation_psd,
            &snapshot.datasets,
            snapshot.last_derivation_ids.clone(),
            options,
            cancel,
        ) else {
            return Ok(None);
        };
        let mut curves = Arc::try_unwrap(plot.document)
            .unwrap_or_else(|document| (*document).clone())
            .curves
            .into_iter()
            .filter(|curve| {
                matches!(&curve.data,
                CurveData::Real { y, .. } if y.iter().flatten().take(2).count() == 2)
            })
            .collect::<Vec<_>>();
        if curves.is_empty() {
            return Err(Error::Invalid(
                plot.issue
                    .unwrap_or_else(|| "当前模式没有可导出的换算结果".into()),
            ));
        }
        for curve in &mut curves {
            if let Some(original) = snapshot
                .workspace
                .curves
                .iter()
                .find(|original| original.id == curve.id)
            {
                curve.name.clone_from(&original.name);
            }
        }
        let metadata = metadata(batch, &snapshot.workspace, mode, &template, &curves)?;
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        Ok(Some(Self {
            source: snapshot.workspace.clone(),
            curves,
            mode,
            template,
            metadata,
        }))
    }

    pub fn matches(&self, document: &Arc<Document>, mode: PsdResult, template: &str) -> bool {
        Arc::ptr_eq(&self.source, document) && self.mode == mode && self.template == template
    }

    pub fn names(&self) -> impl ExactSizeIterator<Item = String> + '_ {
        self.curves
            .iter()
            .map(|curve| processing_export::stem(&self.template, &curve.name, mode_name(self.mode)))
    }

    pub(crate) fn write(
        &self,
        directory: &Path,
        cancel: &AtomicBool,
        progress: impl FnMut(usize),
    ) -> Result<usize> {
        processing_export::write(
            directory,
            &self.curves,
            self.mode,
            &self.template,
            &self.metadata,
            || cancel.load(Ordering::Relaxed),
            progress,
        )
    }

    pub(crate) fn for_document(&self, document: &Arc<Document>) -> bool {
        Arc::ptr_eq(&self.source, document)
    }
}

pub(crate) fn stale() -> Error {
    Error::Invalid("结果待更新，完成计算后才能批量导出".into())
}

fn metadata(
    batch: &BatchDerivation,
    document: &Document,
    mode: PsdResult,
    template: &str,
    curves: &[WorkspaceCurve],
) -> Result<Value> {
    let lookup = |id| {
        document
            .curves
            .iter()
            .find(|curve| curve.id == id)
            .ok_or_else(stale)
    };
    let transfer = lookup(batch.transfer)?;
    let transfer_data = transfer.data.as_transfer()?;
    let range = transfer_data
        .x
        .first()
        .copied()
        .zip(transfer_data.x.last().copied());
    let mut lower: Option<f64> = None;
    let mut upper: Option<f64> = None;
    let mut valid = 0;
    let mut discarded = 0;
    let mut targets = Vec::new();
    let mut issues = Vec::new();
    let mut has_validation_grid = true;
    let options = &batch.options;
    let frequency_range = range.map(|(low, high)| {
        (
            low.max(options.frequency_min_hz.unwrap_or(low)),
            high.min(options.frequency_max_hz.unwrap_or(high)),
        )
    });
    for id in &batch.targets {
        let target = lookup(*id)?;
        let unit = if target.trace == TraceKind::Psd {
            units::density_base(&target.unit).unwrap_or_else(|| target.unit.clone())
        } else {
            target.unit.clone()
        };
        let mut low = None;
        let mut high = None;
        let mut count = 0;
        if let (TraceKind::Psd, Some((lo, hi))) = (target.trace, frequency_range) {
            let axis = target.data.axis();
            let positive = axis.partition_point(|&f| f <= 0.);
            low = axis.get(positive).map(|f| f.max(lo));
            high = axis.last().map(|f| f.min(hi));
            count = axis
                .partition_point(|&f| f <= hi)
                .saturating_sub(axis.partition_point(|&f| f < lo || f <= 0.));
            valid += count;
            discarded += axis.len() - count;
        } else {
            has_validation_grid = false;
        }
        if let Some(low) = low {
            lower = Some(lower.map_or(low, |value| value.min(low)));
        }
        if let Some(high) = high {
            upper = Some(upper.map_or(high, |value| value.max(high)));
        }
        if options.direction == Direction::TopToBase
            && transfer_data
                .y
                .iter()
                .any(|value| value.norm() <= options.regularization_floor.max(f64::EPSILON))
        {
            issues.push(warning(
                "regularization",
                "near_zero_transfer",
                "近零传递率将按反推下限进行正则化。",
            ));
        }
        if batch.result == PsdResult::ApproximateTime {
            if !transfer.has_transfer_phase() {
                issues.push(warning(
                    "result_mode",
                    "statistical_time_only",
                    "传递率没有相位，输出为统计近似时域，不代表原始相位。",
                ));
            }
            issues.push(warning(
                "result_mode",
                "out_of_band_zero",
                "传递率有效频段之外默认按零处理。",
            ));
        }
        if matches!(
            units::canonical(&unit).as_str(),
            "" | "1" | "-" | "none" | "无量纲"
        ) {
            issues.push(warning(
                "unit",
                "dimensionless_override",
                "本次按无量纲数据继续，导出元数据会记录此覆盖。",
            ));
        }
        targets.push(json!({
            "name": target.name, "curve_type": "series", "unit": unit,
            "sample_rate_hz": target.provenance.metadata.get("sample_rate_hz"),
            "frequency_min_hz": low, "frequency_max_hz": high, "point_count": count,
        }));
    }
    let control = transfer
        .db_control_points()
        .or_else(|| options.transfer_profile.clone());
    let mut seeds = Vec::new();
    for curve in curves {
        if let Some(seed) = curve.provenance.metadata.get("seed") {
            seeds.push(json!({"label": curve.name, "seed": seed}));
        }
    }
    let statistical = (mode == PsdResult::ApproximateTime && !seeds.is_empty()).then(|| {
        json!({
            "kind": "statistical_approximation", "seed_policy": "rust_psd_synthesis",
            "reproduction_seeds": seeds, "out_of_band": "zero",
        })
    });
    let recipe = json!({
        "transfer": {
            "name": transfer.name, "curve_type": "transfer", "unit": "",
            "sample_rate_hz": null, "frequency_min_hz": range.map(|(low, _)| low),
            "frequency_max_hz": range.map(|(_, high)| high), "point_count": transfer_data.x.len(),
        },
        "targets": targets, "direction": options.direction, "transfer_factor": options.transfer_factor,
        "input_factor": options.input_factor, "frequency_min_hz": options.frequency_min_hz,
        "frequency_max_hz": options.frequency_max_hz, "regularization_floor": options.regularization_floor,
        "quantity": quantity_name(batch),
        "result_mode": mode_name(batch.result), "coherence_correction": batch.coherence_id.is_some(),
        "allow_dimensionless": true, "output_name_template": template, "interpolation": {},
        "curve_edits": {
            "mode": "transfer", "identity": transfer.name,
            "frequency_hz": control.as_ref().map_or(&[][..], |points| points.x.as_slice()),
            "values_db": control.as_ref().map_or(&[][..], |points| points.y.as_slice()),
        },
    });
    Ok(json!({
        "format": "vianalysis_processing_metadata_v1", "recipe": recipe,
        "validation": if has_validation_grid { json!({
            "effective_frequency_min_hz": lower, "effective_frequency_max_hz": upper,
            "valid_points": valid, "discarded_points": discarded, "issues": issues,
        }) } else { json!({}) },
        "statistical_time": statistical,
    }))
}

fn quantity_name(batch: &BatchDerivation) -> &'static str {
    let unit = units::density_base(&batch.output_unit).unwrap_or_else(|| batch.output_unit.clone());
    let quantity = batch.options.output_quantity.as_ref().map_or_else(
        || match units::physical(&unit).kind {
            Kind::Motion(2) => Quantity::Acceleration,
            Kind::Motion(1) => Quantity::Velocity,
            Kind::Motion(0) => Quantity::Displacement,
            Kind::Force => Quantity::Force,
            _ => Quantity::Original,
        },
        |output| output.quantity,
    );
    match quantity {
        Quantity::Acceleration => "Acceleration",
        Quantity::Velocity => "Velocity",
        Quantity::Displacement => "Displacement",
        Quantity::Force => "Force",
        Quantity::Original => "Original",
    }
}

fn warning(field: &str, code: &str, message: &str) -> Value {
    json!({"severity": "warning", "field": field, "code": code, "message": message})
}
