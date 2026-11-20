use super::{common_grid, same_unit, solve, Direction, Evaluation, Model};
use crate::{curves::ComplexCurve, traces::TraceKind, units, workspace::{CurveData, WorkspaceCurve}, Error, Result};
use num_complex::Complex64;
use std::{collections::HashSet, sync::atomic::{AtomicBool, Ordering}};

/// The original channel number can differ from its position in the time arrays.
pub struct Channel<'a> {
    pub number: usize,
    pub name: &'a str,
    pub gain: f64,
}

pub fn evaluate_archived(
    model: &Model, channels: &[Channel<'_>], curves: &[&WorkspaceCurve], direction: Direction,
    floor: f64, cancel: &AtomicBool, progress: &mut impl FnMut(usize, usize),
) -> Result<Evaluation> {
    model.validate()?;
    if !model.has_complete_phase() || direction != Direction::Inverse {
        return Err(Error::Invalid("存档互谱需要带相位的传递矩阵和完整相关矩阵反推".into()));
    }
    if !floor.is_finite() || floor < 0. {
        return Err(Error::Invalid("正则化必须为非负有限数值".into()));
    }
    let expected = &model.output_units;
    let mut unique = HashSet::new();
    if channels.len() != expected.len() || channels.iter().any(|channel| !unique.insert(channel.number)) {
        return Err(Error::Invalid("请选择与模型输出轴顺序对应且互不重复的存档通道".into()));
    }
    if channels.iter().any(|channel| !channel.gain.is_finite()) {
        return Err(Error::Invalid("无法按当前通道系数换算存档互谱".into()));
    }
    let transfer = model.transfer()?;
    let mut grid = transfer.frequencies.clone();
    let size = channels.len();
    let mut sources = Vec::new();
    for row in 0..size {
        let left = &channels[row];
        let fill = || Error::Invalid(format!("存档缺少通道 {} 的实测 PSD", left.name));
        let diagonal = unique_curve(curves.iter().copied().filter(|curve| {
            matches!(curve.trace, TraceKind::Psd | TraceKind::Autospectrum) && response(curve) == Some(left.number)
        }), &[TraceKind::Psd, TraceKind::Autospectrum])?.ok_or_else(fill)?;
        let (unit, scale) = if diagonal.trace == TraceKind::Psd {
            (units::density(&expected[row]), 1.)
        } else {
            (units::squared(&expected[row]), bandwidth(diagonal)?.recip())
        };
        check_unit(diagonal, &unit)?;
        let diagonal = samples(diagonal, scale * left.gain.powi(2), false, true, cancel)?;
        grid = common_grid(&grid, &diagonal.x)?;
        sources.push((row, row, diagonal, None));
        for column in 0..row {
            let right = &channels[column];
            let pair = |from, to| unique_curve(curves.iter().copied().filter(|curve| {
                curve.trace == TraceKind::CrossSpectrum && reference(curve) == Some(from) && response(curve) == Some(to)
            }), &[TraceKind::CrossSpectrum]);
            let direct = pair(right.number, left.number)?;
            let reverse = pair(left.number, right.number)?;
            let mut pair_samples = |curve: &WorkspaceCurve, conjugate| {
                let unit_a = format!("{}*{}", expected[row], expected[column]);
                let unit_b = format!("{}*{}", expected[column], expected[row]);
                let (unit_a, unit_b, scale) = if curve.provenance.metadata.contains_key("vna_reference_number") {
                    (format!("{unit_a}/Hz"), format!("{unit_b}/Hz"), 1.)
                } else {
                    (unit_a, unit_b, bandwidth(curve)?.recip())
                };
                if !same_unit(&curve.unit, &unit_a) && !same_unit(&curve.unit, &unit_b) { check_unit(curve, &unit_a)?; }
                if !matches!(curve.data, CurveData::Complex { .. }) {
                    return Err(Error::Invalid(format!("{} 缺少复数互谱分量", curve.name)));
                }
                let values = samples(curve, scale * left.gain * right.gain, conjugate, false, cancel)?;
                grid = common_grid(&grid, &values.x)?;
                Ok::<_, Error>(values)
            };
            let direct = direct.map(|curve| pair_samples(curve, false)).transpose()?;
            let reverse = reverse.map(|curve| pair_samples(curve, true)).transpose()?;
            match (direct, reverse) {
                (Some(values), reverse) => sources.push((row, column, values, reverse)),
                (None, Some(values)) => sources.push((row, column, values, None)),
                (None, None) => return Err(Error::Invalid(format!("存档缺少 {} 与 {} 的实测互谱", left.name, right.name))),
            }
        }
    }
    let mut result = solve(transfer, grid, |frequency| {
        let mut bin = vec![vec![Complex64::default(); size]; size];
        for (row, column, values, reverse) in &sources {
            let mut value = values.interpolate(frequency);
            // Average independently aligned forward and conjugated reverse bins.
            if let Some(reverse) = reverse {
                value = value * 0.5 + reverse.interpolate(frequency) * 0.5;
            }
            bin[*row][*column] = value;
            bin[*column][*row] = value.conj();
        }
        Ok(bin)
    }, direction, floor, true, cancel, progress)?;
    result.archived_channels = Some(channels.iter().map(|channel| channel.name.to_owned()).collect());
    Ok(result)
}

fn channel_number(curve: &WorkspaceCurve, primary: &str, fallback: &str) -> Option<usize> {
    let metadata = &curve.provenance.metadata;
    metadata.get(primary).or_else(|| metadata.get(fallback))?.as_u64()?.try_into().ok()
}

fn response(curve: &WorkspaceCurve) -> Option<usize> {
    channel_number(curve, "vna_channel_number", "source_response_number")
}

fn reference(curve: &WorkspaceCurve) -> Option<usize> {
    channel_number(curve, "vna_reference_number", "source_reference_number")
}

fn unique_curve<'a>(curves: impl Iterator<Item = &'a WorkspaceCurve>, order: &[TraceKind])
    -> Result<Option<&'a WorkspaceCurve>> {
    let mut matched = None;
    let mut rank = order.len();
    let mut duplicate = false;
    for curve in curves {
        let next = order.iter().position(|trace| *trace == curve.trace).unwrap();
        if next < rank {
            rank = next;
            matched = Some(curve);
            duplicate = false;
        } else if next == rank {
            duplicate = true;
        }
    }
    if duplicate { return Err(Error::Invalid("存档含有重复的实测谱，请保留每个通道或通道对的一组谱".into())); }
    Ok(matched)
}

fn bandwidth(curve: &WorkspaceCurve) -> Result<f64> {
    curve.provenance.metadata.get("archived_power_rbw_hz").and_then(serde_json::Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.)
        .ok_or_else(|| Error::Invalid(format!("{} 缺少有效的存档频率分辨率", curve.name)))
}

fn check_unit(curve: &WorkspaceCurve, expected: &str) -> Result<()> {
    if !same_unit(&curve.unit, expected) {
        return Err(Error::Invalid(format!("{} 的单位为 {}，模型需要 {expected}", curve.name, curve.unit)));
    }
    Ok(())
}

fn samples(curve: &WorkspaceCurve, scale: f64, conjugate: bool, diagonal: bool, cancel: &AtomicBool) -> Result<ComplexCurve> {
    curve.data.validate()?;
    let axis = curve.data.axis();
    let start = axis.partition_point(|&frequency| frequency <= 0.);
    let mut values = Vec::with_capacity(axis.len() - start);
    for index in start..axis.len() {
        if index % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消读取存档互谱".into()));
        }
        let value = match &curve.data {
            CurveData::Real { y, .. } => y[index].map(Complex64::from),
            CurveData::Complex { y, .. } => y[index],
        }.ok_or_else(|| Error::Invalid(format!("{} 在 {:.4} Hz 有缺失值", curve.name, axis[index])))?;
        if diagonal && (value.im != 0. || value.re < 0.) {
            return Err(Error::Invalid(format!("{} 的自谱不是非负实数", curve.name)));
        }
        values.push(if conjugate { value.conj() * scale } else { value * scale });
    }
    let spectrum = ComplexCurve { x: axis[start..].to_vec(), y: values };
    spectrum.validate()?;
    Ok(spectrum)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{coupling::from_transfer_curves, workspace::Provenance};

    #[test]
    fn archived_axes_preserve_quadrature_and_reject_missing_pairs() {
        let make = |trace, unit: &str, number, reference, value: Complex64| WorkspaceCurve {
            id: 0, name: format!("谱 {number}"), trace, unit: unit.into(),
            data: CurveData::complex(ComplexCurve { x: vec![0., 10., 20.], y: vec![value; 3] }),
            provenance: Provenance { metadata: [
                ("vna_channel_number".into(), serde_json::json!(number)),
                ("vna_reference_number".into(), serde_json::json!(reference)),
            ].into(), ..Default::default() }, nonpositive_clipped: false,
        };
        let cancel = AtomicBool::new(false);
        let mut frfs = vec![];
        for row in 0..3 {
            for col in 0..3 {
                frfs.push(make(TraceKind::Frf, "V/V", row + 1, col + 1,
                    Complex64::from(if row == col { 2. } else { 0. })));
            }
        }
        let model = from_transfer_curves("Gain 2".into(), vec!["V".into(); 3], vec!["V".into(); 3],
            &frfs.iter().collect::<Vec<_>>(), crate::curves::Direction::BaseToTop, Default::default(), &cancel, &mut |_, _| {}).unwrap();
        let channels = [Channel { number: 4, name: "Z", gain: 1. }, Channel { number: 1, name: "X", gain: 1. },
            Channel { number: 7, name: "Y", gain: 1. }];
        let mut stored = vec![
            make(TraceKind::Psd, "V^2/Hz", 4, 0, 3.0.into()),
            make(TraceKind::Psd, "V^2/Hz", 1, 0, 2.0.into()),
            make(TraceKind::Psd, "V^2/Hz", 7, 0, 4.0.into()),
            make(TraceKind::CrossSpectrum, "V*V/Hz", 4, 1, Complex64::new(0., 1.)),
            make(TraceKind::CrossSpectrum, "V*V/Hz", 7, 4, Complex64::new(0.5, -0.2)),
            make(TraceKind::CrossSpectrum, "V*V/Hz", 1, 7, Complex64::new(0., 0.5)),
        ];
        let evaluate = |stored: &[WorkspaceCurve]| evaluate_archived(&model, &channels,
            &stored.iter().collect::<Vec<_>>(), Direction::Inverse, 0., &cancel, &mut |_, _| {});
        let actual = evaluate(&stored).unwrap();
        assert_eq!(actual.archived_channels, Some(vec!["Z".into(), "X".into(), "Y".into()]));
        let target = &actual.verification.as_ref().unwrap().target.values[0];
        assert_eq!(target[0][1], Complex64::new(0., 1.));
        assert_eq!(target[1][0], Complex64::new(0., -1.));
        assert_eq!(target[2][0], Complex64::new(0.5, -0.2));
        assert_eq!(target[1][2], Complex64::new(0., 0.5));
        for (inferred, measured) in actual.spectrum.values[0].iter().flatten().zip(target.iter().flatten()) {
            assert!((*inferred - measured * 0.25).norm() < 1e-10);
        }
        stored.pop();
        assert!(evaluate(&stored).unwrap_err().to_string().contains("Y 与 X"));
    }
}
