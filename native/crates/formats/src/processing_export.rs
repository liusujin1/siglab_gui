use std::{
    fs::{self, File},
    io::{BufWriter, ErrorKind, Write},
    path::{Path, PathBuf},
};
use vna_core::{
    workspace::{CurveData, PsdResult, WorkspaceCurve},
    Error, Result,
};

#[path = "processing_export_names.rs"]
mod names;
pub use names::{header, stem};

pub fn mode_name(mode: PsdResult) -> &'static str {
    match mode {
        PsdResult::Psd => "PSD",
        PsdResult::Cumulative => "CumPSD",
        PsdResult::Foundation => "地基振动",
        PsdResult::ApproximateTime => "近似时域",
    }
}

fn mode_key(mode: PsdResult) -> &'static str {
    match mode {
        PsdResult::Psd => "psd",
        PsdResult::Cumulative => "cumulative",
        PsdResult::Foundation => "foundation",
        PsdResult::ApproximateTime => "time",
    }
}

pub fn write(
    directory: &Path,
    curves: &[WorkspaceCurve],
    mode: PsdResult,
    template: &str,
    metadata: &serde_json::Value,
    cancelled: impl Fn() -> bool,
    mut progress: impl FnMut(usize),
) -> Result<usize> {
    let mut files = Vec::new();
    let result = (|| {
        let check_cancel = || {
            if cancelled() {
                return Err(Error::Invalid("已取消批量导出".into()));
            }
            Ok(())
        };
        let mut exported = 0;
        for curve in curves {
            check_cancel()?;
            let CurveData::Real { x, y } = &curve.data else {
                continue;
            };
            if y.iter().flatten().take(2).count() < 2 {
                continue;
            }
            let stem = stem(template, &curve.name, mode_name(mode));
            let (mut csv, json) = reserve(directory, &stem, &mut files)?;
            let header = names::header(&curve.name);
            csv.write_all(b"\xEF\xBB\xBF# python_vna_plot_export=1\n")?;
            writeln!(csv, "# plot_kind={}", mode_key(mode))?;
            writeln!(csv, "{header}_x,{header}_y")?;
            for (index, (&x, y)) in x.iter().zip(y).enumerate() {
                if index % 4096 == 0 {
                    check_cancel()?;
                }
                if let Some(y) = y {
                    writeln!(
                        csv,
                        "{},{}",
                        vna_core::units::format_significant(x, 17),
                        vna_core::units::format_significant(*y, 17)
                    )?;
                }
            }
            csv.flush()?;
            csv.get_ref().sync_all()?;
            let mut json = BufWriter::new(json);
            let mut record = metadata.clone();
            record["exported_curves"] = serde_json::json!([curve.name]);
            serde_json::to_writer_pretty(&mut json, &record)?;
            json.flush()?;
            json.get_ref().sync_all()?;
            exported += 1;
            progress(exported);
        }
        check_cancel()?;
        Ok(exported)
    })();
    if result.is_err() {
        for path in files {
            let _ = fs::remove_file(path);
        }
    }
    result
}

fn reserve(
    directory: &Path,
    stem: &str,
    files: &mut Vec<PathBuf>,
) -> Result<(BufWriter<File>, File)> {
    for index in 1..=10_000 {
        let name = if index == 1 {
            stem.into()
        } else {
            format!("{stem}#{index}")
        };
        let csv_path = directory.join(format!("{name}.csv"));
        let json_path = directory.join(format!("{name}.json"));
        if json_path.try_exists()? {
            continue;
        }
        let csv = match File::options().write(true).create_new(true).open(&csv_path) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        files.push(csv_path.clone());
        match File::options()
            .write(true)
            .create_new(true)
            .open(&json_path)
        {
            Ok(json) => {
                files.push(json_path);
                return Ok((BufWriter::new(csv), json));
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                drop(csv);
                fs::remove_file(csv_path)?;
                files.pop();
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::Invalid("无法为批量导出分配文件名".into()))
}

#[cfg(test)]
#[test]
fn cancellation_removes_only_the_new_file_pairs() {
    use std::cell::Cell;
    let directory = tempfile::tempdir().unwrap();
    let existing = directory.path().join("response_psd.csv");
    fs::write(&existing, "keep").unwrap();
    let curve = WorkspaceCurve {
        id: 1,
        name: "Response".into(),
        unit: "V^2/Hz".into(),
        trace: vna_core::traces::TraceKind::Psd,
        data: CurveData::Real {
            x: vec![1., 2.],
            y: vec![Some(3.), Some(4.)],
        },
        provenance: Default::default(),
        nonpositive_clipped: false,
    };
    let cancelled = Cell::new(false);
    let result = write(
        directory.path(),
        &[curve.clone(), curve],
        PsdResult::Psd,
        "{name}_{mode}",
        &serde_json::json!({}),
        || cancelled.get(),
        |_| cancelled.set(true),
    );
    assert!(result.is_err());
    assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(existing).unwrap(), "keep");
}
