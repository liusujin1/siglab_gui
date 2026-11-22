use serde::{Deserialize, Serialize};

use crate::ground::RealCurve;

pub const PROFILE_KEY: &str = "transfer_coherence_profile";

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Archived,
    Welch,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Profile {
    pub source: Source,
    pub curve: RealCurve,
}

impl Profile {
    pub fn from_samples(source: Source, samples: impl IntoIterator<Item = (f64, f64)>) -> Self {
        let (mut x, mut y): (Vec<_>, Vec<_>) = samples
            .into_iter()
            .filter(|(frequency, value)| {
                frequency.is_finite() && *frequency > 0. && value.is_finite() && *value > 0.
            })
            .map(|(frequency, value)| (frequency, value.min(1.)))
            .unzip();
        // Python uses unity if the selected spectrum has fewer than two usable points.
        if x.len() < 2 {
            x = vec![1., 2.];
            y = vec![1., 1.];
        }
        Self { source, curve: RealCurve { x, y } }
    }
}
