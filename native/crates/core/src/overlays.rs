use crate::{ground::RealCurve, traces::{TraceKind, ValueMode}, Error, Result};
use serde::{Deserialize, Serialize};

const MAX_CAPTURES: usize = 6;
const MAX_POINTS: usize = 8_000_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Capture {
    pub trace: TraceKind,
    pub mode: ValueMode,
    #[serde(default = "no_integration")]
    pub integration_index: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xy_axis: Option<(String, ValueMode)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_unit: Option<String>,
    pub name: String,
    pub color: usize,
    pub x: Vec<f64>,
    pub y: Vec<Option<f64>>,
}
fn no_integration() -> usize { 1 }
impl Capture {
    pub fn from_display(trace: TraceKind, display: &crate::traces::PowerDisplay, name: String,
        color: usize, mut x: Vec<f64>, values: &[f64], xy_axis: Option<(String, ValueMode)>) -> Result<Self> {
        if x.len() != values.len() {
            return Err(Error::Invalid("Invalid overlay curve".into()));
        }
        let planar = crate::traces::is_xy_plane(trace, display.mode) || xy_axis.is_some();
        let y: Vec<_> = x.iter_mut().zip(values).map(|(coordinate, &value)| {
            let valid = value.is_finite() && (!planar || coordinate.is_finite());
            if planar && !valid { *coordinate = 0.; }
            valid.then_some(value)
        }).collect();
        let capture = Self { trace, mode: display.mode, integration_index: display.integration_index, xy_axis,
            physical_unit: None, name, color, x, y };
        capture.validate()?;
        if capture.y.iter().all(Option::is_none) {
            return Err(Error::Invalid("没有可叠加的有效曲线".into()));
        }
        Ok(capture)
    }

    pub fn curve(&self) -> RealCurve {
        let mut x = self.x.clone();
        if crate::traces::is_xy_plane(self.trace, self.mode) || self.xy_axis.is_some() {
            for (real, imag) in x.iter_mut().zip(&self.y) {
                if imag.is_none() { *real = f64::NAN; }
            }
        }
        RealCurve { x, y: self.y.iter().map(|v| v.unwrap_or(f64::NAN)).collect() }
    }
    pub fn validate(&self) -> Result<()> {
        if !(1..=5).contains(&self.integration_index) || self.name.is_empty() || self.name.len() > 4096 || self.x.is_empty()
            || self.x.len() != self.y.len() || self.x.len() > 2_097_152 || self.color > 1024
            || self.x.iter().any(|v| !v.is_finite())
            || self.physical_unit.as_ref().is_some_and(|unit| unit.len() > 1024)
            || self.xy_axis.as_ref().is_some_and(|(channel, mode)| {
                !matches!(self.trace, TraceKind::Xy | TraceKind::Fft) || channel.is_empty() || channel.len() > 2048
                    || !matches!(mode, ValueMode::Real | ValueMode::Mag | ValueMode::Imag)
            })
            || (self.xy_axis.is_none() && !crate::traces::is_xy_plane(self.trace, self.mode)
                && self.x.windows(2).any(|v| v[1] <= v[0]))
            || self.y.iter().flatten().any(|v| !v.is_finite()) {
            return Err(Error::Invalid("Invalid overlay curve".into()));
        }
        Ok(())
    }
}

/// Snapshots are display values, never inputs to calibration or averaging.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Store {
    pub enabled: bool,
    pub slots: [Vec<Capture>; 2],
}
impl Store {
    pub fn validate(&self) -> Result<()> {
        validate_slots(self.slots.iter().map(Vec::as_slice))
    }

    pub fn validate_slot(captures: &[Capture]) -> Result<()> {
        validate_slots([captures])
    }

    pub fn capture(&mut self, slot: usize, trace: TraceKind, mode: ValueMode,
        name: String, color: usize, curve: &RealCurve) -> Result<()> {
        self.capture_display(slot, trace, &crate::traces::PowerDisplay { mode, ..Default::default() }, name, color, curve)
    }
    pub fn capture_display(&mut self, slot: usize, trace: TraceKind, display: &crate::traces::PowerDisplay,
        name: String, color: usize, curve: &RealCurve) -> Result<()> {
        self.capture_in_view(slot, trace, display, name, color, curve, None)
    }

    pub fn capture_in_view(&mut self, slot: usize, trace: TraceKind, display: &crate::traces::PowerDisplay,
        name: String, color: usize, curve: &RealCurve, xy_axis: Option<(String, ValueMode)>) -> Result<()> {
        if slot >= 2 || curve.y.iter().all(|v| !v.is_finite()) {
            return Err(Error::Invalid("没有可叠加的有效曲线".into()));
        }
        let capture = Capture::from_display(trace, display, name, color, curve.x.clone(), &curve.y, xy_axis)?;
        let replaced = if self.slots[slot].len() == MAX_CAPTURES {
            self.slots[slot].last().map_or(0, |v| v.x.len())
        } else { 0 };
        let total: usize = self.slots.iter().flatten().map(|v| v.x.len()).sum();
        if total - replaced + capture.x.len() > MAX_POINTS {
            return Err(Error::Invalid("叠加曲线超过 800 万点，请先清除旧曲线".into()));
        }
        self.slots[slot].insert(0, capture);
        self.slots[slot].truncate(MAX_CAPTURES);
        self.enabled = true;
        Ok(())
    }
    pub fn visible(&self, slot: usize, trace: TraceKind, mode: ValueMode) -> Vec<&Capture> {
        self.visible_display(slot, trace, &crate::traces::PowerDisplay { mode, ..Default::default() })
    }
    pub fn visible_display(&self, slot: usize, trace: TraceKind, display: &crate::traces::PowerDisplay) -> Vec<&Capture> {
        if !self.enabled { return vec![]; }
        self.slots.get(slot).into_iter().flatten()
            .filter(|v| v.trace == trace && v.mode == display.mode && v.integration_index == display.integration_index).collect()
    }
    pub fn clear(&mut self) { self.slots = Default::default(); }
}

fn validate_slots<'a>(slots: impl IntoIterator<Item = &'a [Capture]>) -> Result<()> {
    let mut points = 0;
    for slot in slots {
        points += slot.iter().map(|capture| capture.x.len()).sum::<usize>();
        if slot.len() > MAX_CAPTURES || points > MAX_POINTS {
            return Err(Error::Invalid("Overlay storage limit exceeded".into()));
        }
        for capture in slot { capture.validate()?; }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn channel_xy_snapshot_keeps_loop_order_and_gaps() {
        let curve = RealCurve { x: vec![0., 1., 0., f64::NAN, -1.], y: vec![1., 0., -1., 2., 0.] };
        let mut store = Store::default();
        store.capture_in_view(0, TraceKind::Xy, &Default::default(), "loop".into(), 0,
            &curve, Some(("ai0".into(), ValueMode::Real))).unwrap();
        let restored: Store = serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        restored.validate().unwrap();
        let capture = &restored.slots[0][0];
        let samples = capture.curve();
        assert_eq!(capture.xy_axis, Some(("ai0".into(), ValueMode::Real)));
        assert_eq!(samples.x[..3], [0., 1., 0.]);
        assert!(samples.x[3].is_nan() && samples.y[3].is_nan());
        assert_eq!(samples.x[4], -1.);
    }
    #[test]
    fn nyquist_snapshot_round_trips_turns_and_gaps() {
        let source = RealCurve { x: vec![1., 3., f64::NAN, -1.], y: vec![0., 1., f64::NAN, 2.] };
        let mut store = Store::default();
        store.capture(0, TraceKind::Frf, ValueMode::Nyquist, "FRF".into(), 0, &source).unwrap();
        let saved: Store = serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        saved.validate().unwrap();
        let restored = saved.visible(0, TraceKind::Frf, ValueMode::Nyquist)[0].curve();
        assert_eq!([restored.x[0], restored.x[1], restored.x[3]], [1., 3., -1.]);
        assert!(restored.x[2].is_nan() && restored.y[2].is_nan());
    }
    #[test]
    fn snapshots_keep_peaks_gaps_and_context_across_new_measurements() {
        let mut source = RealCurve { x: vec![0., 1., 2., 3.], y: vec![0., 100., f64::NAN, 2.] };
        let mut store = Store::default();
        store.capture(0, TraceKind::Psd, ValueMode::Db, "ai1 [V]".into(), 1, &source).unwrap();
        source.y[1] = 0.;
        assert!(store.visible(0, TraceKind::Time, ValueMode::Db).is_empty());
        assert!(store.visible(0, TraceKind::Psd, ValueMode::Linear).is_empty());
        assert!(store.visible(1, TraceKind::Psd, ValueMode::Db).is_empty());
        let restored: Store = serde_json::from_str(&serde_json::to_string(&store).unwrap()).unwrap();
        restored.validate().unwrap();
        let curve = restored.visible(0, TraceKind::Psd, ValueMode::Db)[0].curve();
        assert_eq!(curve.y[1], 100.);
        assert!(curve.y[2].is_nan());
        store.enabled = false;
        assert!(store.visible(0, TraceKind::Psd, ValueMode::Db).is_empty());
        assert_eq!(store.slots[0].len(), 1);
    }
    #[test]
    fn bounded_history_and_failed_capture_preserve_existing_data() {
        let mut store = Store::default();
        let curve = RealCurve { x: vec![0., 1.], y: vec![2., 3.] };
        for index in 0..8 {
            store.capture(0, TraceKind::Time, ValueMode::Raw, index.to_string(), 0, &curve).unwrap();
        }
        assert_eq!(store.slots[0].len(), 6);
        assert_eq!(store.slots[0][0].name, "7");
        assert_eq!(store.slots[0][5].name, "2");
        let invalid = RealCurve { x: vec![1., 0.], y: curve.y.clone() };
        assert!(store.capture(0, TraceKind::Time, ValueMode::Raw, "bad".into(), 0, &invalid).is_err());
        assert!(store.capture(2, TraceKind::Time, ValueMode::Raw, "bad".into(), 0, &curve).is_err());
        assert_eq!(store.slots[0][0].name, "7");
        store.clear();
        assert!(store.slots.iter().all(Vec::is_empty));
    }
}
