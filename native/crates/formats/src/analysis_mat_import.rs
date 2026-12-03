use crate::{mat::MatValue, tables::{Cell, Table, TEXT_TABLE_CELL_LIMIT}};
use std::{collections::BTreeMap, path::Path, sync::atomic::{AtomicBool, Ordering}};
use vna_core::{Error, Result};

pub(super) fn frequency_table(path: &Path, values: &BTreeMap<String, MatValue>, cancel: &AtomicBool) -> Result<Table> {
    let mut columns = Vec::new();
    for (name, value) in values {
        let MatValue::Numeric { dims, real, imaginary } = value else { continue; };
        let [rows, cols] = dims.as_slice() else { continue; };
        if *rows < 2 || *cols < 2 { continue; }
        let number = |index| number(real, imaginary, index);
        let first_col = (0..*rows).map(number).collect::<Vec<_>>();
        if frequency_axis(&first_col) {
            check_limit(&columns, cols - 1, *rows, cancel)?;
            for column in 1..*cols {
                let y = (column * rows..(column + 1) * rows).map(number).collect();
                columns.push((format!("{name}_{column}"), first_col.clone(), y));
            }
        } else {
            let first_row = (0..*cols).map(|column| number(column * rows)).collect::<Vec<_>>();
            if frequency_axis(&first_row) {
                check_limit(&columns, rows - 1, *cols, cancel)?;
                for row in 1..*rows {
                    let y = (0..*cols).map(|column| number(column * rows + row)).collect();
                    columns.push((format!("{name}_{row}"), first_row.clone(), y));
                }
            }
        }
    }
    if columns.is_empty() {
        for (name, value) in values {
            if !frequency_name(name) { continue; }
            let axis = value.numbers();
            if !frequency_axis(axis) { continue; }
            for (name, value) in values {
                let MatValue::Numeric { dims, real, imaginary } = value else { continue; };
                if real.len() == axis.len() && frequency_name(name) { continue; }
                let number = |index| number(real, imaginary, index);
                if real.len() == axis.len() {
                    check_limit(&columns, 1, axis.len(), cancel)?;
                    columns.push((name.clone(), axis.to_vec(), (0..real.len()).map(number).collect()));
                } else if let [rows, cols] = dims.as_slice() {
                    if *rows == axis.len() {
                        check_limit(&columns, *cols, axis.len(), cancel)?;
                        for column in 0..*cols {
                            let y = (column * rows..(column + 1) * rows).map(number).collect();
                            columns.push((format!("{name}_{}", column + 1), axis.to_vec(), y));
                        }
                    } else if *cols == axis.len() {
                        check_limit(&columns, *rows, axis.len(), cancel)?;
                        for row in 0..*rows {
                            let y = (0..*cols).map(|column| number(column * rows + row)).collect();
                            columns.push((format!("{name}_{}", row + 1), axis.to_vec(), y));
                        }
                    }
                }
            }
            if !columns.is_empty() { break; }
        }
    }
    columns.retain(|(_, _, y)| y.iter().filter(|value| value.is_finite()).take(2).count() == 2);
    let row_count = columns.iter().map(|(_, x, _)| x.len()).max()
        .ok_or_else(|| Error::Invalid("MAT 文件没有可用的 PSD 或传递率频率表".into()))?;
    let mut rows = Vec::with_capacity(row_count);
    let cell = |values: &[f64], index: usize| values.get(index).copied().filter(|value| value.is_finite())
        .map_or(Cell::Empty, Cell::Number);
    for row in 0..row_count {
        if row % 1024 == 0 { check_cancel(cancel)?; }
        rows.push(columns.iter().flat_map(|(_, x, y)| [cell(x, row), cell(y, row)]).collect());
    }
    let headers = columns.iter().flat_map(|(name, _, _)| [format!("{name}_x"), format!("{name}_y")]).collect();
    Ok(Table { name: path.file_name().unwrap_or_default().to_string_lossy().into_owned(), headers, rows,
        metadata: BTreeMap::from([("source".into(), "mat_frequency_table".into())]) })
}

fn number(real: &[f64], imaginary: &[f64], index: usize) -> f64 {
    imaginary.get(index).map_or(real[index], |imag| real[index].hypot(*imag))
}

fn frequency_axis(values: &[f64]) -> bool {
    values.iter().filter(|&&value| value > 0.).take(2).count() == 2
        && values.iter().all(|value| value.is_finite() && *value >= 0.)
        && values.windows(2).all(|pair| pair[0] < pair[1])
}

fn frequency_name(name: &str) -> bool {
    matches!(name.to_ascii_lowercase().as_str(), "f" | "freq" | "freq_hz" | "frequency" | "frequency_hz" | "frequencies" | "hz")
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("已取消 MAT 频率表导入".into()));
    }
    Ok(())
}

fn check_limit(columns: &[(String, Vec<f64>, Vec<f64>)], new_columns: usize, new_rows: usize,
    cancel: &AtomicBool) -> Result<()> {
    check_cancel(cancel)?;
    let width = columns.len().saturating_add(new_columns);
    let rows = columns.iter().map(|(_, x, _)| x.len()).fold(new_rows, usize::max);
    if width > 256 || rows.saturating_mul(width * 2) > TEXT_TABLE_CELL_LIMIT {
        return Err(Error::Invalid("MAT 频率表超过 256 条曲线或 800 万单元格".into()));
    }
    Ok(())
}
