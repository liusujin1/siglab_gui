pub mod dsp;
pub mod model;
pub mod protocol;
pub mod trigger;
pub mod impact;
pub mod filter;
pub mod analysis;
pub mod time_pair;
pub mod traces;
pub mod ground;
pub mod mimo;
pub mod coupling;
pub mod modal;
pub mod curves;
pub mod transfer_coherence;
pub mod resample;
mod numpy_pcg64;
mod numpy_ziggurat;
pub mod workspace;
pub mod workspace_source;
pub mod logs;
pub mod units;
pub mod overlays;
pub mod vc;
pub mod excitation;
pub mod quality;
pub mod dc_stream;
pub mod dc_baselines;
#[cfg(windows)]
pub mod library;

pub use model::*;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Backend(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
pub const BASELINE_VERSION: &str = "3.2.41";
pub const NATIVE_VERSION: &str = env!("VNA_NATIVE_VERSION");
