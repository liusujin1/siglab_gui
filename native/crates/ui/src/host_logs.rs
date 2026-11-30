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
use vna_formats::project::{HostLogCurve, HostLogPlot, LogSelection, HOST_LOG_POINTS_LIMIT};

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
            if points > HOST_LOG_POINTS_LIMIT {
                return Err(Error::Invalid("日志绘图超过 800 万点，请缩小样本范围或关闭保持曲线".into()));
            }
            let file_name = Path::new(&definition.file_name).file_name()
                .and_then(|name| name.to_str()).unwrap_or(&definition.file_name);
            let selection = Arc::new((source, options));
            for mut curve in selected_curves(document, definition, &selection, cancel)? {
                let label = if multiple { format!("{file_name} | {}", curve.name) } else { curve.name };
                curve.name = unique_name(label, &mut names);
                curves.push(Curve { data: Arc::new(curve), selection: Arc::clone(&selection) });
            }
        }
        Ok(Self { curves, files })
    }

    pub(crate) fn project(&self) -> HostLogPlot {
        let curves = self.curves.iter().filter_map(|curve| {
            let channel = curve.data.provenance.metadata.get("log_channel")?.as_u64()?;
            let (source, options) = curve.selection.as_ref();
            Some(HostLogCurve {
                selection: LogSelection {
                    source: source.clone(),
                    options: Options { channels: vec![channel as usize], ..options.clone() },
                },
                label: curve.data.name.clone(),
            })
        }).collect();
        HostLogPlot { files: self.files.clone(), curves }
    }

    pub(crate) fn restore(document: &Document, view: HostLogPlot, cancel: &AtomicBool) -> Result<Self> {
        let mut curves = Vec::with_capacity(view.curves.len());
        let mut points = 0usize;
        for curve in view.curves {
            let selection = Arc::new((curve.selection.source, curve.selection.options));
            let definition = document.log_sources.get(&selection.0)
                .ok_or_else(|| Error::Invalid("工程日志源不存在".into()))?;
            let samples = selection.1.end.unwrap_or(definition.rows).saturating_sub(selection.1.start) + 1;
            points = points.saturating_add(samples);
            if points > HOST_LOG_POINTS_LIMIT {
                return Err(Error::Invalid("专题日志超过绘图点数上限，请缩小样本范围".into()));
            }
            if let Some(mut data) = selected_curves(document, definition, &selection, cancel)?.pop() {
                data.name = curve.label;
                curves.push(Curve { data: Arc::new(data), selection });
            }
        }
        Ok(Self { curves, files: view.files })
    }

    pub(crate) fn refresh(
        plot: Option<Arc<Self>>, document: &Document, ids: &[u64], cancel: &AtomicBool,
    ) -> Result<Option<Arc<Self>>> {
        let Some(plot) = plot else { return Ok(None); };
        if !plot.curves.iter().any(|curve| ids.contains(&curve.data.id)) { return Ok(Some(plot)); }
        let mut view = plot.project();
        let fresh_sources: std::collections::HashMap<_, _> = ids.iter().filter_map(|id| {
            let previous = plot.curves.iter().find(|curve| curve.data.id == *id)?;
            let fresh = document.curves.iter().find(|curve| curve.id == *id)?;
            Some((previous.selection.0.as_str(), fresh.provenance.metadata.get("log_source")?.as_str()?))
        }).collect();
        for curve in &mut view.curves {
            if let Some(&source) = fresh_sources.get(curve.selection.source.as_str()) {
                curve.selection.source = source.to_owned();
            }
        }
        Self::restore(document, view, cancel).map(Arc::new).map(Some)
    }
}

fn selected_curves(
    document: &Document, definition: &logs::Source, selection: &Selection, cancel: &AtomicBool,
) -> Result<Vec<WorkspaceCurve>> {
    let input = document.curves.iter().filter(|curve| curve.provenance.metadata.get("log_source")
        .and_then(serde_json::Value::as_str) == Some(selection.0.as_str()));
    let mut curves = logs::select_from(definition, input, &selection.1, cancel)?;
    curves.retain_mut(|curve| {
        let CurveData::Real { x, y } = &mut curve.data else { return false; };
        if y.iter().all(Option::is_none) { return false; }
        if !definition.sample_axis {
            for (offset, value) in x.iter_mut().enumerate() {
                *value = (selection.1.start + offset) as f64;
            }
        }
        true
    });
    Ok(curves)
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
