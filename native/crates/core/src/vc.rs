use crate::{ground::{self, Quantity, RealCurve}, workspace::PsdResult, Error, Result};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Level { A, B, C, D, E, F }
pub const LEVELS: [Level; 6] = [Level::A, Level::B, Level::C, Level::D, Level::E, Level::F];

pub(crate) fn velocity_from_density(frequencies: &[f64], acceleration_psd: &[f64]) -> RealCurve {
    let mut result = RealCurve { x: Vec::new(), y: Vec::new() };
    let Some((&first, &last)) = frequencies.first().zip(frequencies.last()) else { return result };
    let bands = ground::third_octave_bands(first, last);
    for (&frequency, &density) in frequencies.iter().zip(acceleration_psd) {
        if frequency <= 0. || density <= 0. || !density.is_finite() {
            continue;
        }
        let nearest = bands.centers.iter().enumerate().min_by(|(_, a), (_, b)| {
            (*a - frequency).abs().total_cmp(&(*b - frequency).abs())
        });
        if let Some((index, _)) = nearest {
            let width = bands.upper[index] - bands.lower[index];
            let velocity = (density * width / (2. * PI * frequency).powi(2)).sqrt() * 1e6;
            if velocity.is_finite() && velocity > 0. {
                result.x.push(frequency);
                result.y.push(velocity);
            }
        }
    }
    result
}

impl Level {
    pub fn from_name(name: &str) -> Option<Self> {
        LEVELS.into_iter().find(|level| level.name() == name)
    }

    pub fn name(self) -> &'static str {
        match self { Self::A => "VC A", Self::B => "VC B", Self::C => "VC C",
            Self::D => "VC D", Self::E => "VC E", Self::F => "VC F" }
    }
    pub fn velocity(self) -> RealCurve {
        let start = if matches!(self, Self::A | Self::B) { 4. } else { 1. };
        let level = match self { Self::A => 50., Self::B => 25., Self::C => 12.5,
            Self::D => 6.25, Self::E => 3.125, Self::F => 1.5625 };
        let x: Vec<_> = ground::third_octave_bands(start, 1125.).centers.into_iter()
            .filter(|v| *v >= start * 0.999 && *v <= 1000. * 1.001).collect();
        let y = x.iter().map(|f| if start == 4. && *f < 8. { level * 8. / f } else { level }).collect();
        RealCurve { x, y }
    }
    pub fn band_edges(self) -> (Vec<f64>, Vec<f64>) {
        let source = self.velocity();
        let bands = ground::third_octave_bands(source.x[0], *source.x.last().unwrap());
        let nearest = |f: &f64| bands.centers.iter().enumerate()
            .min_by(|a, b| (a.1 - f).abs().total_cmp(&(b.1 - f).abs())).unwrap().0;
        (source.x.iter().map(|f| bands.lower[nearest(f)]).collect(),
            source.x.iter().map(|f| bands.upper[nearest(f)]).collect())
    }
    pub fn acceleration_psd(self) -> RealCurve {
        let source = self.velocity();
        let (lower, upper) = self.band_edges();
        let y = source.x.iter().zip(&source.y).enumerate()
            .map(|(i, (f, velocity))| (velocity / 1e6).powi(2) / (upper[i] - lower[i])
                * (2. * PI * f).powi(2)).collect();
        RealCurve { x: source.x, y }
    }

    pub(crate) fn frequency_cells(self, frequencies: &[f64]) -> Vec<[f64; 2]> {
        let centers = self.velocity().x;
        let (lower, upper) = self.band_edges();
        let mut last = vec![None::<usize>; centers.len()];
        let mut cells = Vec::<[f64; 2]>::with_capacity(frequencies.len());
        let mut bounds = Vec::with_capacity(frequencies.len());
        for (index, &frequency) in frequencies.iter().enumerate() {
            // A frequency in overlapping bands uses the nearest center. In a gap, use the
            // nearest center across all bands, then keep its actual edges.
            let band = (0..centers.len()).min_by(|&a, &b| {
                let rank = |band| !(lower[band]..=upper[band]).contains(&frequency);
                rank(a).cmp(&rank(b)).then_with(|| {
                    (centers[a] - frequency).abs().total_cmp(&(centers[b] - frequency).abs())
                })
            }).unwrap_or_default();
            let edges = [lower[band], upper[band]];
            let mut cell = edges;
            if let Some(previous) = last[band].replace(index) {
                let boundary = 0.5 * (frequencies[previous] + frequency);
                cells[previous][1] = edges[1].min(boundary);
                cell[0] = edges[0].max(boundary);
            }
            cells.push(cell);
            bounds.push(edges);
        }
        for (cell, edges) in cells.iter_mut().zip(bounds) {
            if cell[0] >= cell[1] {
                *cell = edges;
            }
        }
        cells
    }

    pub fn workspace_reference(
        self, mode: PsdResult, quantity: Quantity, highpass_hz: Option<f64>,
    ) -> Option<RealCurve> {
        let velocity = self.velocity();
        match mode {
            PsdResult::Foundation => return Some(velocity),
            PsdResult::ApproximateTime => return None,
            _ => {}
        }
        let (&low, &high) = velocity.x.first().zip(velocity.x.last())?;
        // The displayed reference includes the entire highest band.
        let bands = ground::third_octave_bands(low * 0.8, high * 1.25);
        let acceleration: Vec<_> = velocity.x.iter().zip(&velocity.y).map(|(&f, &v)| {
            let (band, _) = bands.centers.iter().enumerate().min_by(|a, b| {
                (a.1 - f).abs().total_cmp(&(b.1 - f).abs())
            })?;
            let bandwidth = (bands.upper[band] - bands.lower[band]).max(1e-20);
            Some((v / 1e6).powi(2) / bandwidth * (2. * PI * f).powi(2))
        }).collect::<Option<_>>()?;
        let psd = ground::convert_psd(&velocity.x, &acceleration, quantity, highpass_hz);
        let result = if mode == PsdResult::Cumulative { ground::cumulative(&psd.x, &psd.y) } else { psd };
        (result.x.len() >= 2).then_some(result)
    }
    /// Preserve third-octave variance on a transfer grid, including band edges.
    pub fn acceleration_on_grid(self, grid: &[f64]) -> Result<RealCurve> {
        if grid.len() > 2_097_152 { return Err(Error::Invalid("VC transfer grid too large".into())); }
        let source = self.velocity();
        let (lower, upper) = self.band_edges();
        let mut sorted: Vec<_> = grid.iter().copied().filter(|f| f.is_finite() && *f > 0.).collect();
        sorted.sort_by(f64::total_cmp);
        sorted.dedup();
        let mut points = vec![];
        for (i, (&center, &velocity)) in source.x.iter().zip(&source.y).enumerate() {
            let (low, high) = (lower[i], upper[i]);
            let start = sorted.partition_point(|f| *f <= low);
            let end = sorted.partition_point(|f| *f < high);
            let mut band = vec![low, center, high];
            band.extend_from_slice(&sorted[start..end]);
            band.extend((0..9).map(|j| 10f64.powf(low.log10() + (high.log10() - low.log10()) * j as f64 / 8.)));
            band.sort_by(f64::total_cmp);
            band.dedup();
            let density = (velocity / 1e6).powi(2) / (high - low);
            points.extend(band.into_iter().map(|f| (f, density * (2. * PI * f).powi(2))));
        }
        // A rounded boundary may occur in two bands. Keep the earlier band's
        // density deterministically rather than relying on an unstable sort.
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        points.dedup_by(|a, b| a.0 == b.0);
        Ok(RealCurve { x: points.iter().map(|v| v.0).collect(), y: points.iter().map(|v| v.1).collect() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn baseline_curves_keep_low_frequency_slope_and_band_variance() {
        let a = Level::A.velocity();
        assert_eq!(a.x[0], 4.);
        assert_eq!(a.y[0], 100.);
        assert!(a.x.iter().zip(&a.y).all(|(f, v)| *v == if *f < 8. { 400. / f } else { 50. }));
        for level in LEVELS {
            let velocity = level.velocity();
            let psd = level.acceleration_psd();
            let (lower, upper) = level.band_edges();
            psd.validate().unwrap();
            for i in 0..psd.x.len() {
                let rms = (psd.y[i] / (2. * PI * psd.x[i]).powi(2) * (upper[i] - lower[i])).sqrt() * 1e6;
                assert!((rms - velocity.y[i]).abs() < 1e-10);
            }
        }
    }
}
