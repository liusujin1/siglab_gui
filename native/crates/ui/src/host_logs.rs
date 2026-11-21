use std::{
    collections::HashSet,
    path::Path,
    sync::{atomic::AtomicBool, Arc},
};
use vna_core::{
    logs::{self, Options},
    workspace::{CurveData, Document, WorkspaceCurve},
    Error, Result,
};

pub type Selection = (String, Options);

pub struct Curve {
    pub data: Arc<WorkspaceCurve>,
    pub selection: Arc<Selection>,
}

pub struct Plot {
    pub curves: Vec<Curve>,
    pub files: Vec<String>,
}

impl Plot {
    pub fn build(
        document: &Document,
        selections: Vec<Selection>,
        files: Vec<String>,
        held: Option<&Self>,
        cancel: &AtomicBool,
    ) -> Result<Self> {
        const MAX_POINTS: usize = 8_000_000;
        let mut curves = Vec::new();
        if let Some(held) = held {
            curves.extend(held.curves.iter().filter(|curve| {
                document.log_sources.contains_key(&curve.selection.0)
            }).map(|curve| Curve {
                data: Arc::clone(&curve.data),
                selection: Arc::clone(&curve.selection),
            }));
        }
        let mut names: HashSet<_> = curves.iter().map(|curve| curve.data.name.clone()).collect();
        let multiple = files.len() > 1;
        let mut points = curves.iter().map(|curve| curve.data.data.axis().len()).sum::<usize>();
        for (source, mut options) in selections {
            let definition = document.log_sources.get(&source)
                .ok_or_else(|| Error::Invalid("日志数据源不存在".into()))?;
            options.normalize_range(definition.rows);
            let samples = options.end.unwrap_or(definition.rows).saturating_sub(options.start) + 1;
            points = points.saturating_add(samples.saturating_mul(options.channels.len()));
            if points > MAX_POINTS {
                return Err(Error::Invalid("日志绘图超过 800 万点，请缩小样本范围或关闭保持曲线".into()));
            }
            let file_name = Path::new(&definition.file_name).file_name()
                .and_then(|name| name.to_str()).unwrap_or(&definition.file_name);
            let selection = Arc::new((source, options));
            let input = document.curves.iter().filter(|curve| curve.provenance.metadata.get("log_source")
                .and_then(serde_json::Value::as_str) == Some(selection.0.as_str()));
            for mut curve in logs::select_from(definition, input, &selection.1, cancel)? {
                if !definition.sample_axis {
                    if let CurveData::Real { x, .. } = &mut curve.data {
                        for (offset, value) in x.iter_mut().enumerate() {
                            *value = (selection.1.start + offset) as f64;
                        }
                    }
                }
                let label = if multiple { format!("{file_name} | {}", curve.name) } else { curve.name };
                curve.name = unique_name(label, &mut names);
                curves.push(Curve { data: Arc::new(curve), selection: Arc::clone(&selection) });
            }
        }
        Ok(Self { curves, files })
    }
}

fn unique_name(label: String, names: &mut HashSet<String>) -> String {
    if names.insert(label.clone()) {
        return label;
    }
    for index in 2.. {
        let candidate = format!("{label} ({index})");
        if names.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}
