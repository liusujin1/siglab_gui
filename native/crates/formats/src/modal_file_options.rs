use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vna_core::{modal::Measurement, Error, Result};

pub type FileOptionsMap = BTreeMap<String, FileOptions>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileOptions {
    pub force_key: Option<String>,
    pub force_unit: Option<String>,
    pub force_factor: f64,
    pub response_unit: Option<String>,
    pub response_factor: f64,
    pub force_axis: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase_reference: Option<String>,
}

impl Default for FileOptions {
    fn default() -> Self {
        Self {
            force_key: None,
            force_unit: None,
            force_factor: 1.,
            response_unit: None,
            response_factor: 1.,
            force_axis: None,
            phase_reference: None,
        }
    }
}

pub fn file_key(path: &str) -> String {
    path.trim().replace('\\', "/").to_lowercase()
}

impl FileOptions {
    pub fn apply(&self, measurement: &mut Measurement) {
        if let Some(unit) = &self.force_unit {
            measurement.force_unit.clone_from(unit);
        }
        if let Some(unit) = &self.response_unit {
            measurement.response_unit.clone_from(unit);
        }
        measurement.force_factor *= self.force_factor;
        measurement.response_factor *= self.response_factor;
        measurement.force_axis = self.force_axis.or(measurement.force_axis);
    }
}

pub(crate) fn validate_file_options(options: &FileOptionsMap) -> Result<()> {
    let valid_factor = |value: f64| (1e-12..=1e12).contains(&value);
    if options.len() > 256 || options.iter().any(|(file, entry)| {
        file.is_empty() || file.len() > 32768
            || entry.force_key.as_ref().is_some_and(|key| key.trim().is_empty() || key.len() > 256)
            || entry.force_unit.as_ref().is_some_and(|unit| !matches!(unit.as_str(), "N" | "kN" | "mN"))
            || entry.response_unit.as_ref().is_some_and(|unit| vna_core::units::motion(unit).is_none())
            || !valid_factor(entry.force_factor) || !valid_factor(entry.response_factor)
            || entry.phase_reference.as_ref().is_some_and(|id| id.trim().is_empty() || id.len() > 128)
            || entry.force_axis.is_some_and(|axis| axis > 2)
    }) {
        return Err(Error::Invalid("模态文件的校准参数或力参考无效".into()));
    }
    Ok(())
}
