use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use num_complex::Complex64;
use vna_core::{
    modal::Measurement,
    traces::TraceKind,
    units::{physical, Kind},
    workspace::{CurveData, WorkspaceCurve},
};

#[path = "modal_file_rules.rs"]
mod file_rules;

#[derive(Clone, Debug)]
pub enum FilesToLoad {
    Paths(Vec<PathBuf>),
    Folder(PathBuf),
}

impl FilesToLoad {
    pub(crate) fn paths(self) -> vna_core::Result<Vec<PathBuf>> {
        let paths = match self {
            Self::Paths(paths) => paths,
            Self::Folder(directory) => {
                let mut paths = Vec::new();
                for entry in std::fs::read_dir(directory)? {
                    let path = entry?.path();
                    if modal_extension(&path).is_some() && path.is_file() {
                        paths.push(path);
                    }
                }
                paths.sort_by(|left, right| {
                    modal_extension(left)
                        .cmp(&modal_extension(right))
                        .then_with(|| left.cmp(right))
                });
                paths
            }
        };
        if paths.is_empty() || paths.iter().any(|path| modal_extension(path).is_none()) {
            return Err(vna_core::Error::Invalid(
                "请选择包含 VNA 或 MAT 的模态文件或文件夹".into(),
            ));
        }
        Ok(paths)
    }
}

fn modal_extension(path: &Path) -> Option<u8> {
    let value = path.extension()?.to_str()?;
    if value.eq_ignore_ascii_case("vna") {
        Some(0)
    } else if value.eq_ignore_ascii_case("mat") {
        Some(1)
    } else {
        None
    }
}

pub fn file_curves<'a>(
    snapshot: &'a crate::runtime::Snapshot,
    entry: &'a crate::runtime::DatasetEntry,
) -> impl Iterator<Item = &'a WorkspaceCurve> + Clone {
    snapshot
        .workspace
        .curves
        .iter()
        .filter(move |curve| entry.source_curve_ids.contains(&curve.id))
}

pub fn is_modal_file(
    snapshot: &crate::runtime::Snapshot,
    entry: &crate::runtime::DatasetEntry,
) -> bool {
    file_curves(snapshot, entry).any(|curve| {
        file_rules::supports_modal(
            curve.data.axis().len() as i64,
            curve.trace == TraceKind::Frf || curve.has_transfer_phase(),
            curve.trace == TraceKind::Autospectrum,
        )
    })
}

pub(crate) fn new_modal_paths(
    paths: Vec<PathBuf>,
    snapshot: &crate::runtime::Snapshot,
) -> Vec<PathBuf> {
    let identity = |path: &Path| {
        let full = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        vna_formats::modal::file_key(&full.to_string_lossy())
    };
    let mut names: std::collections::BTreeSet<_> = snapshot
        .datasets
        .iter()
        .filter(|entry| is_modal_file(snapshot, entry))
        .map(|entry| identity(&entry.source))
        .collect();
    paths
        .into_iter()
        .filter(|path| names.insert(identity(path)))
        .collect()
}

pub fn file_measurements(
    snapshot: &crate::runtime::Snapshot,
    entry: &crate::runtime::DatasetEntry,
) -> Vec<Measurement> {
    let mut measurements = measurements_from_curves(file_curves(snapshot, entry));
    for measurement in &mut measurements {
        measurement.file_name = entry.source.to_string_lossy().into_owned();
    }
    measurements
}

pub fn file_force_choices(
    snapshot: &crate::runtime::Snapshot,
    entry: &crate::runtime::DatasetEntry,
) -> BTreeMap<String, String> {
    file_transfer_endpoints(snapshot, entry)
        .map(|(force, _, unit)| (force, unit.to_owned()))
        .collect()
}

pub fn file_transfer_endpoints<'a>(
    snapshot: &'a crate::runtime::Snapshot,
    entry: &'a crate::runtime::DatasetEntry,
) -> impl Iterator<Item = (String, usize, &'a str)> {
    file_curves(snapshot, entry)
        .filter(|curve| curve.has_transfer_phase())
        .filter_map(|curve| {
            let reference = pair_number(curve, "source_reference_number", "vna_reference_number")?;
            let response = pair_number(curve, "source_response_number", "vna_channel_number")?;
            Some((format!("ai{}", reference - 1), usize::try_from(response).ok()?, force_unit(curve)))
        })
}

fn force_unit(curve: &WorkspaceCurve) -> &str {
    ["source_reference_unit", "vna_reference_unit"]
        .into_iter()
        .filter_map(|key| curve.provenance.metadata.get(key)?.as_str())
        .map(str::trim)
        .find(|unit| !unit.is_empty())
        .unwrap_or_else(|| transfer_units(&curve.unit).1.trim())
}

pub fn file_autospectrum(
    snapshot: &crate::runtime::Snapshot,
    entry: &crate::runtime::DatasetEntry,
    channel: usize,
) -> Option<vna_formats::modal::Autospectrum> {
    let file_name = entry.source.to_string_lossy().into_owned();
    if let Some((frequency_hz, values)) = entry.recorded_vna.as_ref()
        .and_then(|archive| archive.modal_autospectrum(channel)) {
        return Some(vna_formats::modal::Autospectrum { file_name, channel, frequency_hz, values });
    }
    let spectra = file_curves(snapshot, entry).filter(|curve| curve.trace == TraceKind::Autospectrum);
    let number = |curve: &WorkspaceCurve| pair_number(curve, "source_response_number", "vna_channel_number");
    let curve = spectra.clone().find(|curve| number(curve) == Some(channel as u64))
        .or_else(|| spectra.clone().nth(channel.checked_sub(1)?).filter(|curve| number(curve).is_none()))?;
    let scale = curve.provenance.metadata.get("source_autospectrum_scale")
        .and_then(serde_json::Value::as_f64).unwrap_or(1.);
    if scale == 0. { return None; }
    let values: Vec<_> = match &curve.data {
        CurveData::Real { y, .. } => y.iter()
            .map(|value| value.map(|value| Complex64::new(value / scale, 0.))).collect(),
        CurveData::Complex { y, .. } => y.iter().map(|value| value.map(|value| value / scale)).collect(),
    };
    Some(vna_formats::modal::Autospectrum {
        file_name, channel, frequency_hz: curve.data.axis().to_vec(), values,
    })
}

pub fn file_preview_transfer(
    snapshot: &crate::runtime::Snapshot,
    entry: &crate::runtime::DatasetEntry,
    channel: usize,
    bound: Option<&Measurement>,
    configured_force: Option<&str>,
) -> Option<Measurement> {
    let curves = file_curves(snapshot, entry);
    let number = |key: &str| vna_formats::point_map::channel_number(key).map(|number| number as u64);
    let force = configured_force.or_else(|| bound.map(|measurement| measurement.force_key.as_str())).and_then(number);
    let transfers = curves.clone().filter(|curve| curve.has_transfer_phase() && force.map_or(true, |number| {
        pair_number(curve, "source_reference_number", "vna_reference_number") == Some(number)
    }));
    let response = |curve: &WorkspaceCurve| pair_number(curve, "source_response_number", "vna_channel_number");
    let curve = transfers.clone().find(|curve| response(curve) == Some(channel as u64))
        .or_else(|| transfers.clone().nth(channel.checked_sub(2)?).filter(|curve| response(curve).is_none()))?;
    let reference = pair_number(curve, "source_reference_number", "vna_reference_number");
    let recorded = entry.recorded_vna.as_ref().and_then(|archive| {
        let reference = usize::try_from(reference?).ok()?;
        archive.modal_transfer(reference, channel)
    }).filter(|(frequency, _)| frequency == curve.data.axis());
    let matching_bound = bound.filter(|measurement| {
        reference == number(&measurement.force_key)
            && response(curve) == number(&measurement.response_key)
            && measurement.label == curve.name
            && measurement.frequency_hz == curve.data.axis()
    });
    if recorded.is_none() && matching_bound.is_some() {
        return None;
    }
    let mut preview = matching_bound.cloned().or_else(|| {
        measurements_from_curves(curves.filter(|other| !other.has_transfer_phase() || other.id == curve.id))
            .into_iter().next()
    })?;
    if let Some((_, values)) = recorded {
        // Single-frequency preview applies only the point-map coefficient to the stored FRF.
        preview.values = values;
    }
    Some(preview)
}

pub fn file_autospectra<'a>(
    snapshot: &'a crate::runtime::Snapshot,
    entry: &'a crate::runtime::DatasetEntry,
) -> impl Iterator<Item = vna_formats::modal::Autospectrum> + 'a {
    let channels: std::collections::BTreeSet<_> = file_curves(snapshot, entry)
        .filter(|curve| curve.trace == TraceKind::Autospectrum)
        .filter_map(|curve| pair_number(curve, "source_response_number", "vna_channel_number"))
        .filter_map(|number| usize::try_from(number).ok()).collect();
    channels.into_iter().filter_map(move |channel| file_autospectrum(snapshot, entry, channel))
}

fn transfer_units(unit: &str) -> (&str, &str) {
    fn trim_unit(value: &str) -> &str {
        value.trim().trim_matches(['(', ')'])
    }
    if physical(unit).kind != Kind::Other {
        return (unit, "");
    }
    unit.match_indices('/')
        .find_map(|(index, _)| {
            let response = trim_unit(&unit[..index]);
            let reference = trim_unit(&unit[index + 1..]);
            let response_kind = physical(response).kind;
            let reference_kind = physical(reference).kind;
            (reference_kind == Kind::Force
                || (matches!(response_kind, Kind::Motion(_))
                    && matches!(reference_kind, Kind::Motion(_)))
                || (!response.is_empty()
                    && !reference.is_empty()
                    && !response.contains('/')
                    && !reference.contains('/')))
            .then_some((response, reference))
        })
        .unwrap_or((unit, ""))
}

fn pair_number(curve: &WorkspaceCurve, field: &str, legacy: &str) -> Option<u64> {
    let metadata = &curve.provenance.metadata;
    metadata
        .get(field)
        .or_else(|| metadata.get(legacy))?
        .as_u64()
        .filter(|&number| number > 0)
}

fn measured_pair(curve: &WorkspaceCurve) -> Option<(&str, u64, u64)> {
    let [file] = curve.provenance.source_files.as_slice() else {
        return None;
    };
    Some((
        file,
        pair_number(curve, "source_reference_number", "vna_reference_number")?,
        pair_number(curve, "source_response_number", "vna_channel_number")?,
    ))
}

pub fn workspace_measurements(curves: &[WorkspaceCurve]) -> Vec<Measurement> {
    measurements_from_curves(curves.iter())
}

fn measurements_from_curves<'a>(
    curves: impl Iterator<Item = &'a WorkspaceCurve> + Clone,
) -> Vec<Measurement> {
    let mut coherence_by_source = BTreeMap::new();
    for curve in curves
        .clone()
        .filter(|curve| curve.trace == TraceKind::Coherence)
    {
        if let Some(identity) = measured_pair(curve) {
            coherence_by_source
                .entry(identity)
                .and_modify(|entry| *entry = None)
                .or_insert(Some(curve));
        }
    }
    curves
        .filter(|curve| curve.has_transfer_phase())
        .enumerate()
        .filter_map(|(index, curve)| {
            let CurveData::Complex { x, y } = &curve.data else {
                return None;
            };
            let (response_unit, _) = transfer_units(&curve.unit);
            let source_unit = |field: &str| {
                curve
                    .provenance
                    .metadata
                    .get(field)
                    .and_then(serde_json::Value::as_str)
                    .filter(|value| !value.is_empty())
            };
            let source_key = |field: &str, legacy: &str| {
                pair_number(curve, field, legacy)
                    .and_then(|value| value.checked_sub(1))
                    .map(|index| format!("ai{index}"))
            };
            let file_name = match curve.provenance.source_files.as_slice() {
                [file] => file.clone(),
                _ => String::new(),
            };
            let coherence = measured_pair(curve)
                .and_then(|identity| coherence_by_source.get(&identity).copied().flatten())
                .and_then(|curve| match &curve.data {
                    CurveData::Real {
                        x: frequencies,
                        y: coherence,
                    } if frequencies == x && coherence.len() == y.len() => Some(
                        coherence
                            .iter()
                            .copied()
                            .map(|value| {
                                value
                                    .filter(|v| (-1e-12..=1. + 1e-12).contains(v))
                                    .map(|v| v.clamp(0., 1.))
                            })
                            .collect(),
                    ),
                    _ => None,
                })
                .unwrap_or_default();
            Some(Measurement {
                label: curve.name.clone(),
                file_name,
                force_key: source_key("source_reference_number", "vna_reference_number")
                    .unwrap_or_else(|| format!("workspace:{}:reference", curve.id)),
                response_key: source_key("source_response_number", "vna_channel_number")
                    .unwrap_or_else(|| format!("workspace:{}", curve.id)),
                point: format!("P{}", curve.id),
                axis: 0,
                coordinates: [index as f64, 0., 0.],
                frequency_hz: x.clone(),
                values: y.clone(),
                response_unit: source_unit("source_response_unit")
                    .or_else(|| source_unit("vna_response_unit"))
                    .unwrap_or(response_unit)
                    .into(),
                force_unit: force_unit(curve).into(),
                response_factor: 1.,
                force_factor: 1.,
                coherence,
                force_axis: None,
                mass_warning: source_unit("native_modal_amplitude_warning")
                    .unwrap_or_default()
                    .into(),
            })
        })
        .collect()
}

#[cfg(test)]
#[test]
fn transfer_unit_parsing_preserves_slashes_in_motion_units() {
    assert_eq!(transfer_units("m/s^2/m/s^2"), ("m/s^2", "m/s^2"));
    assert_eq!(transfer_units("(mm/s)/N"), ("mm/s", "N"));
    assert_eq!(transfer_units("m/s^2"), ("m/s^2", ""));
    assert_eq!(transfer_units("V/V"), ("V", "V"));
}

#[cfg(test)]
#[test]
fn modal_folder_only_collects_top_level_measurements_in_extension_order() {
    let directory = tempfile::tempdir().unwrap();
    for name in ["b.vna", "a.VNA", "z.mat", "note.txt"] {
        std::fs::write(directory.path().join(name), []).unwrap();
    }
    let nested = directory.path().join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("not_in_folder.vna"), []).unwrap();
    let files = FilesToLoad::Folder(directory.path().into())
        .paths()
        .unwrap();
    assert_eq!(
        files,
        ["a.VNA", "b.vna", "z.mat"].map(|name| directory.path().join(name))
    );
    assert!(FilesToLoad::Paths(vec![directory.path().join("note.txt")])
        .paths()
        .is_err());
}

#[cfg(test)]
#[test]
fn modal_folder_loads_vna_and_mat_through_the_shared_dataset_store() {
    use crate::runtime::{Request, Runtime};
    use std::time::{Duration, Instant};

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let bridge = root.join("../../target/format-bridge/Release/vna_formats.dll");
    if std::env::var_os("VNA_FORMATS_DLL").is_none() && bridge.is_file() {
        std::env::set_var("VNA_FORMATS_DLL", bridge);
    }
    let sample = root.join("../../../dsa/vna/sample.vna");
    let directory = tempfile::tempdir().unwrap();
    for name in ["测量 A.vna", "测量 B.mat", "忽略.txt"] {
        std::fs::copy(&sample, directory.path().join(name)).unwrap();
    }
    let open_folder = || {
        let runtime = Runtime::start_three_plot_analysis();
        runtime.request(Request::LoadModalFiles {
            files: FilesToLoad::Folder(directory.path().into()),
        });
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let snapshot = runtime.snapshot();
            assert!(snapshot.error.is_none(), "{:?}", snapshot.error);
            if !snapshot.busy && snapshot.load_report.as_ref().is_some_and(|report| report.finished) {
                break snapshot;
            }
            assert!(Instant::now() < deadline, "{}", snapshot.status);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let snapshot = open_folder();
    assert_eq!(snapshot.datasets.len(), 2, "{}", snapshot.status);
    for (entry, name) in snapshot.datasets.iter().zip(["测量 A.vna", "测量 B.mat"]) {
        assert_eq!(entry.source.file_name().unwrap(), name);
        assert!(is_modal_file(&snapshot, entry));
        assert!(file_measurements(&snapshot, entry).len() >= 3);
    }

    let bad = directory.path().join("测量 Z.vna");
    std::fs::write(&bad, b"broken").unwrap();
    let stopped = open_folder();
    assert_eq!(stopped.datasets.len(), 1);
    let report = stopped.load_report.as_ref().unwrap();
    assert!(report.stopped_on_error);
    assert_eq!(report.outcomes.len(), 2);
    assert_eq!(report.outcomes[1].path, bad);
    assert!(report.outcomes[1].result.is_err());
    assert_eq!(report.skipped, [directory.path().join("测量 B.mat")]);
}
