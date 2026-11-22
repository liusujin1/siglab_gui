use super::{CurveData, Provenance, WorkspaceCurve};
use crate::{curves, traces::TraceKind, units, Error, Result};

#[derive(Debug, Clone, Copy)]
pub enum Operation {
    Stitch {
        split_hz: f64,
        blend_width_hz: Option<f64>,
    },
    Add,
    Subtract,
}

impl Operation {
    pub fn calculate(
        self,
        left: &WorkspaceCurve,
        right: &WorkspaceCurve,
        name: &str,
    ) -> Result<WorkspaceCurve> {
        if left.trace != TraceKind::Psd
            || right.trace != TraceKind::Psd
            || units::density_base(&left.unit) != units::density_base(&right.unit)
            || units::density_base(&left.unit).is_none()
        {
            return Err(Error::Invalid("请选择物理单位相同的两条 PSD 曲线".into()));
        }
        let a = left.data.as_real()?;
        let b = right.data.as_real()?;
        let (data, clipped, default_name, description) = match self {
            Self::Stitch {
                split_hz,
                blend_width_hz,
            } => {
                let data = curves::stitch(&a, &b, split_hz, blend_width_hz)?;
                let split = units::format_significant(split_hz, 6);
                (
                    data,
                    false,
                    format!("{}|{}@{split}Hz", left.name, right.name),
                    "拼合结果PSD",
                )
            }
            Self::Add | Self::Subtract => {
                let subtract = matches!(self, Self::Subtract);
                let result = curves::add_power(&a, &b, subtract)?;
                let (sign, description) = if subtract {
                    ("-", "相减结果PSD")
                } else {
                    ("+", "相加结果PSD")
                };
                (
                    result.curve,
                    result.nonpositive_clipped,
                    format!("{} {sign} {}", left.name, right.name),
                    description,
                )
            }
        };
        let mut source_files = left.provenance.source_files.clone();
        source_files.extend_from_slice(&right.provenance.source_files);
        source_files.sort();
        source_files.dedup();
        let parent_ids = [left.id, right.id]
            .into_iter()
            .filter(|id| *id != 0)
            .collect();
        Ok(WorkspaceCurve {
            id: 0,
            name: if name.trim().is_empty() {
                default_name
            } else {
                name.trim().to_owned()
            },
            trace: TraceKind::Psd,
            unit: left.unit.clone(),
            data: CurveData::real(data),
            provenance: Provenance {
                description: description.into(),
                source_files,
                parent_ids,
                ..Default::default()
            },
            nonpositive_clipped: clipped,
        })
    }
}
