use super::{common_grid, solve, Direction, Evaluation, Model};
use crate::{
    curves::ComplexCurve,
    dsp::{self, Spectrum, Window},
    Error, Result,
};
use num_complex::Complex64;
use std::sync::atomic::{AtomicBool, Ordering};

pub struct TargetPair {
    pub primary: ComplexCurve,
    pub reverse: Option<ComplexCurve>,
}

pub fn time_target_pairs(
    signals: &[Vec<f64>; 3],
    rate: f64,
    block_size: usize,
    periodogram: bool,
    cancel: &AtomicBool,
) -> Result<Option<[TargetPair; 6]>> {
    let count = signals.iter().map(Vec::len).min().unwrap_or(0);
    if count < 8 || block_size < 3 {
        return Ok(None);
    }
    let block = if periodogram { count } else { block_size.min(count) };
    let window = dsp::window(
        block,
        if block == count {
            Window::Boxcar
        } else {
            Window::HannPeriodic
        },
    );
    let energy = window.iter().map(|w| w * w).sum::<f64>();
    let mut fft = Spectrum::new(block)?;
    target_pairs_from_windows(
        rate, block, energy * (count / block) as f64,
        (0..=count - block).step_by(block).map(|start| (start, 1.)), cancel,
        |start| signals.iter().map(|signal| {
            fft.transform(&signal[start..start + block], &window, block != count)
        }).collect(),
    )
}

pub(crate) fn target_pairs_from_windows(
    rate: f64, block: usize, window_energy: f64,
    starts: impl Iterator<Item = (usize, f64)>, cancel: &AtomicBool,
    mut transform: impl FnMut(usize) -> Result<Vec<Vec<Complex64>>>,
) -> Result<Option<[TargetPair; 6]>> {
    let energy = rate * window_energy;
    if !energy.is_finite() || energy <= 0. {
        return Err(Error::Invalid("目标互谱采样率或窗函数无效".into()));
    }
    let mut pairs: [Vec<Complex64>; 6] =
        std::array::from_fn(|_| vec![Complex64::default(); block / 2]);
    for (start, weight) in starts {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消目标互谱计算".into()));
        }
        let bins = transform(start)?;
        let mut pair = 0;
        for row in 0..3 {
            for column in 0..=row {
                for bin in 1..=block / 2 {
                    let side = if bin * 2 == block { 1. } else { 2. };
                    // Python's CSD rows use conj(row) * column, including the axis order.
                    pairs[pair][bin - 1] +=
                        bins[row][bin].conj() * bins[column][bin] * (side * weight / energy);
                }
                pair += 1;
            }
        }
    }
    let frequencies = dsp::frequencies(block, rate);
    let pairs = pairs
        .into_iter()
        .enumerate()
        .map(|(pair, values)| {
            let diagonal = matches!(pair, 0 | 2 | 5);
            let (x, y) = frequencies[1..]
                .iter()
                .copied()
                .zip(values)
                .filter(|(_, value)| {
                    value.re.is_finite() && value.im.is_finite() && (!diagonal || value.re > 0.)
                })
                .unzip();
            ComplexCurve { x, y }
        })
        .collect::<Vec<_>>();
    if pairs.iter().any(|pair| pair.x.len() < 2) {
        return Ok(None);
    }
    Ok(pairs.try_into().ok().map(|pairs: [ComplexCurve; 6]| {
        pairs.map(|primary| TargetPair {
            primary,
            reverse: None,
        })
    }))
}

pub fn evaluate_target_pairs(
    model: &Model,
    diagonals: [&[f64]; 3],
    pairs: &[TargetPair; 6],
    floor: f64,
    cancel: &AtomicBool,
    progress: &mut impl FnMut(usize, usize),
) -> Result<Evaluation> {
    model.validate()?;
    if model.output_names.len() != 3
        || !model.has_complete_phase()
        || !floor.is_finite()
        || floor < 0.
    {
        return Err(Error::Invalid(
            "完整三轴反推需要三路响应和含相位的模型".into(),
        ));
    }
    for pair in pairs {
        pair.primary.validate()?;
        if let Some(reverse) = &pair.reverse {
            reverse.validate()?;
        }
    }
    let transfer = model.transfer()?;
    let grid = diagonals
        .iter()
        .try_fold(transfer.frequencies.clone(), |grid, axis| {
            common_grid(&grid, axis)
        })?;
    solve(
        transfer,
        grid,
        |frequency| {
            Ok(pair_matrix(pairs, frequency)
                .into_iter()
                .map(Vec::from)
                .collect())
        },
        Direction::Inverse,
        floor,
        true,
        cancel,
        progress,
    )
}

pub fn pair_matrix(pairs: &[TargetPair; 6], frequency: f64) -> [[Complex64; 3]; 3] {
    let sample = |curve: &ComplexCurve| {
        if matches!((curve.x.first(), curve.x.last()), (Some(first), Some(last)) if frequency >= *first && frequency <= *last)
        {
            curve.interpolate(frequency)
        } else {
            Complex64::default()
        }
    };
    let mut matrix = [[Complex64::default(); 3]; 3];
    let mut pair = 0;
    for row in 0..3 {
        for column in 0..=row {
            let pair_data = &pairs[pair];
            let mut value = sample(&pair_data.primary);
            if let Some(reverse) = &pair_data.reverse {
                value = value * 0.5 + sample(reverse).conj() * 0.5;
            }
            matrix[row][column] = value;
            matrix[column][row] = value.conj();
            pair += 1;
        }
    }
    matrix
}
