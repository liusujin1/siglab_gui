use crate::{format_error, session, tables::{self, Cell, Table}};
use std::{collections::{BTreeMap, BTreeSet, VecDeque}, path::Path};
use vna_core::{modal::Measurement, Error, Result};

const HEADERS: [&str; 12] = [
    "point_id", "file_name", "x_ch", "y_ch", "z_ch", "x_scale", "y_scale", "z_scale", "x", "y", "z", "use",
];
const MAX_ROWS: usize = 10_000;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Row {
    pub point: String,
    pub file_name: String,
    pub channels: [usize; 3],
    pub factors: [f64; 3],
    pub coordinates: [f64; 3],
    #[serde(default, skip_serializing_if = "no_blank_coordinates")]
    pub blank_coordinates: [bool; 3],
    pub enabled: bool,
}

pub struct MeasurementRow {
    pub mapping: Row,
    pub indices: [Option<usize>; 3],
}

fn no_blank_coordinates(blank: &[bool; 3]) -> bool {
    *blank == [false; 3]
}

pub fn resolved_coordinates<'a>(rows: impl IntoIterator<Item = &'a Row>) -> BTreeMap<String, [f64; 3]> {
    let mut positions = BTreeMap::<_, [f64; 3]>::new();
    for row in rows.into_iter().filter(|row| row.enabled) {
        let position = positions.entry(row.point.trim().to_uppercase()).or_default();
        for (axis, coordinate) in position.iter_mut().enumerate() {
            if *coordinate == 0. && !row.blank_coordinates[axis] {
                *coordinate = row.coordinates[axis];
            }
        }
    }
    positions
}

pub fn coordinate_conflicts(rows: &[(usize, Row)]) -> Vec<String> {
    let mut first = BTreeMap::<_, [Option<(usize, f64)>; 3]>::new();
    let mut conflicts = Vec::new();
    for (line, row) in rows.iter().filter(|(_, row)| row.enabled) {
        let resolved = first.entry(row.point.trim().to_uppercase()).or_default();
        for (axis, slot) in resolved.iter_mut().enumerate() {
            let value = row.coordinates[axis];
            if row.blank_coordinates[axis] || value == 0. { continue; }
            let (first_line, first_value) = *slot.get_or_insert((*line, value));
            if first_value != value {
                let direction = ["X", "Y", "Z"][axis];
                conflicts.push(format!("{} {direction} 坐标冲突：第 {first_line} 行 {first_value}，第 {line} 行 {value}。采用 {first_value}。", row.point));
            }
        }
    }
    conflicts
}

impl Row {
    pub fn is_geometry_only(&self) -> bool {
        self.file_name.trim().is_empty() || self.channels == [0; 3]
    }

    pub fn order_key(&self) -> [String; 2] {
        order_key(&self.point, &self.file_name)
    }
}

pub fn order_key(point: &str, file: &str) -> [String; 2] {
    [point.trim().to_uppercase(), path_key(file)]
}

pub fn sort_in_point_order<T>(rows: &mut Vec<T>, order: &[[String; 2]], key: impl Fn(&T) -> [String; 2]) {
    let mut positions = BTreeMap::<_, VecDeque<_>>::new();
    for (index, point) in order.iter().enumerate() {
        positions.entry(point).or_default().push_back(index);
    }
    let mut indexed: Vec<_> = std::mem::take(rows).into_iter().map(|row| {
        let index = positions.get_mut(&key(&row)).and_then(VecDeque::pop_front).unwrap_or(usize::MAX);
        (index, row)
    }).collect();
    indexed.sort_by_key(|(index, _)| *index);
    rows.extend(indexed.into_iter().map(|(_, row)| row));
}

pub(crate) fn validate_order(order: &[[String; 2]]) -> Result<()> {
    if order.len() > MAX_ROWS || order.iter().any(|key| key[0].trim().is_empty()) {
        return Err(invalid("模态测点顺序无效"));
    }
    Ok(())
}

pub(crate) fn set_transfer_channels(
    metadata: &mut BTreeMap<String, serde_json::Value>, reference: usize, response: usize,
    reference_unit: &str, response_unit: &str,
) {
    metadata.extend([
        ("source_reference_number".into(), reference.into()),
        ("source_response_number".into(), response.into()),
        ("source_reference_unit".into(), reference_unit.into()),
        ("source_response_unit".into(), response_unit.into()),
    ]);
}

pub(crate) fn validate_geometry(rows: &[Row]) -> Result<()> {
    if rows.len() > MAX_ROWS || rows.iter().any(|row|
        row.point.trim().is_empty() || row.point.contains(['\t', '\r', '\n'])
        || row.coordinates.iter().chain(&row.factors).any(|value| !value.is_finite())
        || row.channels.iter().any(|channel| *channel > u32::MAX as usize)) {
        return Err(invalid("未绑定测点的名称、坐标或通道设置无效"));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

fn is_xlsx(path: &Path) -> bool {
    path.extension().and_then(|extension| extension.to_str()).is_some_and(|value| value.eq_ignore_ascii_case("xlsx"))
}

pub fn load(path: &Path) -> Result<Vec<Row>> {
    Ok(load_numbered(path)?.into_iter().map(|(_, row)| row).collect())
}

pub fn load_numbered(path: &Path) -> Result<Vec<(usize, Row)>> {
    let mut line_numbers = Vec::new();
    let table = if is_xlsx(path) {
        tables::read_workbook_with_preference(path, None, Some("PointMap"))?
    } else {
        let text = tables::read_text(path)?;
        let mut reader = csv::ReaderBuilder::new().flexible(true).trim(csv::Trim::All).from_reader(text.as_bytes());
        let headers = reader.headers().map_err(format_error)?.iter().map(String::from).collect();
        let mut rows = Vec::new();
        for record in reader.records() {
            if rows.len() >= MAX_ROWS { return Err(invalid("测点映射超过 10000 行")); }
            let record = record.map_err(format_error)?;
            line_numbers.push(record.position().map_or(rows.len() + 2, |position| position.line() as usize));
            rows.push(record.iter().map(|value| Cell::Text(value.into())).collect());
        }
        Table { name: "PointMap".into(), headers, rows, metadata: BTreeMap::new() }
    };
    if table.rows.len() > MAX_ROWS { return Err(invalid("测点映射超过 10000 行")); }
    let index = |name: &str| {
        table.headers.iter().rposition(|header| header.trim().eq_ignore_ascii_case(name))
    };
    let point_columns = ["point_id", "point"].map(index);
    if point_columns.iter().all(Option::is_none) {
        return Err(invalid("映射表缺少 point_id 列"));
    }
    let file_columns = ["file_name", "file"].map(index);
    let channel_columns = ["x_ch", "y_ch", "z_ch"].map(index);
    let factor_columns = ["x_scale", "y_scale", "z_scale"].map(index);
    let position_columns = ["x", "y", "z"].map(index);
    let enabled_column = index("use");
    let mut rows = Vec::new();
    for (row_index, cells) in table.rows.iter().enumerate() {
        let line = line_numbers.get(row_index).copied().unwrap_or(row_index + 2);
        let cell = |column: Option<usize>| column.and_then(|column| cells.get(column))
            .map_or_else(String::new, Cell::text).trim().to_owned();
        let first_value = |columns: [Option<usize>; 2]| {
            columns.into_iter().map(cell).find(|value| !value.is_empty()).unwrap_or_default()
        };
        let point = first_value(point_columns);
        if point.is_empty() {
            if cells.iter().all(|cell| cell.text().trim().is_empty()) { continue; }
            return Err(invalid(format!("映射表第 {line} 行缺少 point_id")));
        }
        let number = |column, default, name| {
            let value = cell(column);
            if value.is_empty() { return Ok(default); }
            value.parse::<f64>().ok().filter(|value| value.is_finite())
                .ok_or_else(|| invalid(format!("映射表第 {line} 行 {name} 不是有限数值：{value}")))
        };
        let enabled = !["0", "false", "no", "n", "off"].contains(&cell(enabled_column).to_ascii_lowercase().as_str());
        let mut row = Row { point, file_name: first_value(file_columns), channels: [0; 3], factors: [1.; 3],
            blank_coordinates: [false; 3], coordinates: [0.; 3], enabled };
        for axis in 0..3 {
            let channel = number(channel_columns[axis], (axis + 2) as f64, HEADERS[2 + axis])?;
            if channel.fract() != 0. || !(0. ..=u32::MAX as f64).contains(&channel) {
                return Err(invalid(format!("映射表第 {line} 行 {} 必须为非负整数：{channel}", HEADERS[2 + axis])));
            }
            row.channels[axis] = channel as usize;
            row.factors[axis] = number(factor_columns[axis], 1., HEADERS[5 + axis])?;
            row.blank_coordinates[axis] = cell(position_columns[axis]).is_empty();
            row.coordinates[axis] = number(position_columns[axis], 0., HEADERS[8 + axis])?;
        }
        rows.push((line, row));
    }
    if rows.is_empty() { return Err(invalid("测点映射表中没有有效测点")); }
    Ok(rows)
}

pub fn save(path: &Path, rows: &[Row]) -> Result<()> {
    if rows.is_empty() || rows.len() > MAX_ROWS {
        return Err(invalid("请导出 1 至 10000 条测点映射"));
    }
    if rows.iter().any(|row| row.point.trim().is_empty() ||
        row.factors.iter().chain(&row.coordinates).any(|value| !value.is_finite()) ||
        row.channels.iter().any(|channel| *channel > u32::MAX as usize)) {
        return Err(invalid("测点名称、通道号、坐标或系数无效"));
    }
    let values = |row: &Row| {
        let mut cells = vec![Cell::Text(row.point.clone()), Cell::Text(row.file_name.clone())];
        cells.extend(row.channels.map(|channel| Cell::Number(channel as f64)));
        cells.extend(row.factors.map(Cell::Number));
        cells.extend((0..3).map(|axis| {
            if row.blank_coordinates[axis] { Cell::Empty } else { Cell::Number(row.coordinates[axis]) }
        }));
        cells.push(Cell::Number(f64::from(u8::from(row.enabled))));
        cells
    };
    if is_xlsx(path) {
        return tables::write_workbook(path, &[Table { name: "PointMap".into(),
            headers: HEADERS.map(String::from).to_vec(), rows: rows.iter().map(values).collect(), metadata: BTreeMap::new() }]);
    }
    session::atomic_write(path, |file| {
        let mut writer = csv::Writer::from_writer(file);
        writer.write_record(HEADERS).map_err(format_error)?;
        for row in rows { writer.write_record(values(row).iter().map(Cell::text)).map_err(format_error)?; }
        writer.flush()?;
        Ok(())
    })
}

pub fn channel_number(key: &str) -> Option<usize> {
    key.strip_prefix("ai")?.parse::<usize>().ok()?.checked_add(1)
}

fn path_key(path: &str) -> String {
    path.trim().replace('\\', "/").to_lowercase()
}

fn file_key(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub fn bind(rows: &[Row], measurements: &[Measurement]) -> Result<(Vec<Measurement>, Vec<bool>, Vec<usize>)> {
    let mut by_path: BTreeMap<String, BTreeMap<usize, Vec<usize>>> = BTreeMap::new();
    let mut by_file: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (index, measurement) in measurements.iter().enumerate() {
        let Some(channel) = channel_number(&measurement.response_key) else { continue };
        if measurement.file_name.trim().is_empty() { continue; }
        let path = path_key(&measurement.file_name);
        by_file.entry(file_key(&path).into()).or_default().insert(path.clone());
        by_path.entry(path).or_default().entry(channel).or_default().push(index);
    }
    let mut mapped = Vec::new();
    let mut included = Vec::new();
    let mut sources = Vec::new();
    let mut total_bins = 0usize;
    for row in rows {
        let path = path_key(&row.file_name);
        if path.is_empty() || row.channels == [0; 3] {
            return Err(invalid(format!("测点 {} 缺少源文件或通道号", row.point)));
        }
        let path = if by_path.contains_key(&path) { path.as_str() } else {
            let aliases = by_file.get(file_key(&path)).ok_or_else(|| invalid(format!("找不到源文件 {}", row.file_name)))?;
            if aliases.len() != 1 {
                return Err(invalid(format!("存在多个名为 {} 的源文件，请填写完整路径", row.file_name)));
            }
            aliases.first().unwrap()
        };
        for (axis, channel) in row.channels.into_iter().enumerate().filter(|(_, channel)| *channel != 0) {
            let matches = by_path[path].get(&channel);
            let source = match matches.map(Vec::as_slice) {
                Some([source]) => *source,
                Some(_) => return Err(invalid(format!("{} 通道 {} 匹配多条 FRF", row.file_name, channel))),
                None => return Err(invalid(format!("找不到 {} 通道 {} 的复数 FRF", row.file_name, channel))),
            };
            if !row.factors[axis].is_finite() || row.factors[axis] == 0.
                || mapped.len() >= MAX_ROWS || row.coordinates.iter().any(|value| !value.is_finite()) {
                return Err(invalid(format!("测点 {} 的坐标、系数或总映射数无效", row.point)));
            }
            total_bins = total_bins.checked_add(measurements[source].frequency_hz.len())
                .filter(|bins| *bins <= vna_core::modal::MAX_MODAL_VALUES)
                .ok_or_else(|| invalid("映射后的频点总数超过 1600 万"))?;
            let mut measurement = measurements[source].clone();
            measurement.point = row.point.clone();
            measurement.axis = axis;
            measurement.coordinates = row.coordinates;
            measurement.response_factor = row.factors[axis];
            mapped.push(measurement);
            included.push(row.enabled);
            sources.push(source);
        }
    }
    let mut axes = BTreeMap::<(String, String), (BTreeSet<usize>, BTreeSet<usize>)>::new();
    let reference = |m: &Measurement| (path_key(&m.file_name), m.force_key.clone());
    for (measurement, _) in mapped.iter().zip(&included).filter(|(_, enabled)| **enabled) {
        let (explicit, response) = axes.entry(reference(measurement)).or_default();
        explicit.extend(measurement.force_axis);
        response.insert(measurement.axis);
    }
    for measurement in mapped.iter_mut().filter(|measurement| measurement.force_axis.is_none()) {
        if let Some((explicit, response)) = axes.get(&reference(measurement)) {
            let directions = if explicit.is_empty() { response } else { explicit };
            if directions.len() == 1 {
                measurement.force_axis = directions.first().copied();
            }
        }
    }
    Ok((mapped, included, sources))
}

pub fn from_measurements(measurements: &[Measurement], included: &[bool]) -> Result<Vec<Row>> {
    if measurements.len() != included.len() { return Err(invalid("测点和勾选状态数量不一致")); }
    for measurement in measurements {
        if channel_number(&measurement.response_key)
            .filter(|channel| *channel <= u32::MAX as usize).is_none()
        {
            return Err(invalid(format!("{} 缺少原始通道号", measurement.label)));
        }
        if measurement.file_name.trim().is_empty() || measurement.axis >= 3 {
            return Err(invalid(format!("{} 缺少源文件或方向无效", measurement.label)));
        }
    }
    Ok(measurement_rows(measurements.iter().zip(included.iter().copied()))
        .into_iter().map(|row| row.mapping).collect())
}

pub fn measurement_rows<'a>(
    measurements: impl IntoIterator<Item = (&'a Measurement, bool)>,
) -> Vec<MeasurementRow> {
    let measurements: Vec<_> = measurements.into_iter().collect();
    let mut rows: Vec<MeasurementRow> = Vec::new();
    for (index, &(measurement, enabled)) in measurements.iter().enumerate() {
        let axis = measurement.axis;
        if axis >= 3 { continue; }
        let channel = channel_number(&measurement.response_key).unwrap_or(0);
        let compatible = |row: &MeasurementRow| {
            let Some(previous) = row.indices.iter().flatten().next() else { return false };
            let source = measurements[*previous].0;
            row.indices[axis].is_none()
                && row.mapping.point == measurement.point
                && row.mapping.file_name == measurement.file_name
                && row.mapping.coordinates == measurement.coordinates
                && row.mapping.enabled == enabled
                && source.force_key == measurement.force_key
                && source.force_axis == measurement.force_axis
        };
        let row_index = if !measurement.file_name.is_empty() {
            rows.iter().position(compatible)
        } else {
            None
        };
        let row = match row_index {
            Some(index) => &mut rows[index],
            None => {
                rows.push(MeasurementRow {
                    mapping: Row {
                        point: measurement.point.clone(), file_name: measurement.file_name.clone(),
                        channels: [0; 3], factors: [1.; 3], blank_coordinates: [false; 3], coordinates: measurement.coordinates, enabled,
                    },
                    indices: [None; 3],
                });
                let index = rows.len() - 1;
                &mut rows[index]
            }
        };
        row.mapping.channels[axis] = channel;
        row.mapping.factors[axis] = measurement.response_factor;
        row.indices[axis] = Some(index);
    }
    rows
}

/// Match explicit mapping rows before grouping measurements from older projects.
pub fn measurement_rows_with_mapping(
    measurements: &[(&Measurement, bool)], mappings: &[Row],
) -> Vec<(MeasurementRow, Option<usize>)> {
    let mut candidates = BTreeMap::<_, Vec<usize>>::new();
    for (index, &(measurement, enabled)) in measurements.iter().enumerate() {
        candidates.entry((&measurement.point, path_key(&measurement.file_name), enabled))
            .or_default().push(index);
    }
    let mut assigned = vec![false; measurements.len()];
    let mut rows = Vec::new();
    for (index, mapping) in mappings.iter().enumerate() {
        let mut indices = [None; 3];
        if !mapping.is_geometry_only() {
            let key = (&mapping.point, path_key(&mapping.file_name), mapping.enabled);
            for &candidate in candidates.get(&key).into_iter().flatten() {
                let measurement = measurements[candidate].0;
                let axis = measurement.axis;
                if axis < 3 && !assigned[candidate] && indices[axis].is_none()
                    && mapping.channels[axis] != 0 && measurement.coordinates == mapping.coordinates
                    && channel_number(&measurement.response_key).map_or(true, |ch| ch == mapping.channels[axis])
                {
                    indices[axis] = Some(candidate);
                    assigned[candidate] = true;
                }
            }
        }
        rows.push((MeasurementRow { mapping: mapping.clone(), indices }, Some(index)));
    }
    let remaining: Vec<_> = (0..measurements.len()).filter(|&i| !assigned[i]).collect();
    rows.extend(measurement_rows(remaining.iter().map(|&i| measurements[i])).into_iter()
        .map(|mut row| {
            row.indices = row.indices.map(|index| index.map(|i| remaining[i]));
            (row, None)
        }));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measurement(file_name: &str) -> Measurement {
        Measurement { label: "transfer".into(), file_name: file_name.into(), point: "original".into(),
            axis: 0, coordinates: [0.; 3], frequency_hz: vec![10.], values: vec![Some(1.0.into())],
            force_key: "ai0".into(), response_key: "ai3".into(), response_unit: "m/s^2".into(),
            force_unit: "N".into(), response_factor: 1., force_factor: 2., coherence: vec![],
            force_axis: None, mass_warning: String::new() }
    }

    #[test]
    fn mapping_files_preserve_source_channel_signed_scale_and_unicode() {
        let folder = tempfile::tempdir().unwrap();
        let row = Row { point: "01 测点".into(), file_name: "采集,001.VNA".into(), channels: [0, 4, 0],
            factors: [1., -2.5, 1.], blank_coordinates: [false; 3], coordinates: [0., 2.5, 3.], enabled: false };
        for extension in ["csv", "xlsx"] {
            let path = folder.path().join(format!("测点表.{extension}"));
            save(&path, std::slice::from_ref(&row)).unwrap();
            let imported = load(&path).unwrap();
            assert_eq!(imported, [row.clone()]);
            let measurement = measurement("D:\\tests\\采集,001.vna");
            let (mapped, enabled, sources) = bind(&imported, &[measurement.clone()]).unwrap();
            assert_eq!(sources, [0]);
            assert_eq!(enabled, [false]);
            assert_eq!(mapped[0].point, row.point);
            assert_eq!(mapped[0].axis, 1);
            assert_eq!(mapped[0].response_factor, -2.5);
            assert_eq!(mapped[0].force_factor, measurement.force_factor);
            assert_eq!(mapped[0].values, measurement.values);
            assert_eq!(from_measurements(&mapped, &enabled).unwrap()[0].channels, row.channels);
            assert!(bind(&imported, &[measurement, self::measurement("E:/other/采集,001.vna")]).is_err());
        }
    }

    #[test]
    fn mapping_infers_a_single_response_axis_unless_the_source_direction_is_explicit() {
        let row = |file: &str, channels| Row {
            point: file.into(), file_name: file.into(), channels,
            factors: [1.; 3], blank_coordinates: [false; 3], coordinates: [0.; 3], enabled: true,
        };
        let rows = [row("forced.vna", [0, 4, 0]), row("single.vna", [0, 4, 0]),
            row("multi.vna", [4, 5, 0])];
        let mut forced = measurement("forced.vna");
        forced.force_axis = Some(2);
        let mut other_response = measurement("multi.vna");
        other_response.response_key = "ai4".into();
        let (mapped, _, _) = bind(&rows,
            &[forced, measurement("single.vna"), measurement("multi.vna"), other_response]).unwrap();
        assert_eq!(mapped.iter().map(|m| m.force_axis).collect::<Vec<_>>(), [Some(2), Some(1), None, None]);
    }

    #[test]
    fn mapping_round_trip_keeps_three_axes_on_one_point_row() {
        let mut x = measurement("采集.vna");
        x.point = "P01".into();
        x.response_key = "ai1".into();
        let mut y = x.clone();
        y.axis = 1;
        y.response_key = "ai2".into();
        y.response_factor = -2.5;
        let mut z = x.clone();
        z.axis = 2;
        z.response_key = "ai3".into();
        let measurements = [x, y, z];
        let mappings = from_measurements(&measurements, &[false; 3]).unwrap();
        assert_eq!(mappings.len(), 1);
        assert_eq!(mappings[0].channels, [2, 3, 4]);
        assert_eq!(mappings[0].factors, [1., -2.5, 1.]);
        assert!(!mappings[0].enabled);

        let folder = tempfile::tempdir().unwrap();
        for extension in ["csv", "xlsx"] {
            let path = folder.path().join(format!("测点图.{extension}"));
            save(&path, &mappings).unwrap();
            let loaded = load(&path).unwrap();
            assert_eq!(loaded, mappings);
            let (bound, included, sources) = bind(&loaded, &measurements).unwrap();
            assert_eq!(included, [false; 3]);
            assert_eq!(sources, [0, 1, 2]);
            assert_eq!(from_measurements(&bound, &included).unwrap(), mappings);
        }

        assert_eq!(from_measurements(&measurements, &[false, true, false]).unwrap().len(), 2);
        let mut conflicting = measurements.to_vec();
        conflicting.push(measurements[0].clone());
        assert_eq!(from_measurements(&conflicting, &[true; 4]).unwrap().len(), 2);
    }

    #[test]
    fn mapping_prefers_canonical_columns_and_uses_aliases_for_blank_cells() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("aliases.csv");
        std::fs::write(&path, "point,file,point_id,file_name,use\nold,old.vna,P01,new.vna,off\n\
            P02,fallback.vna,,,yes\n").unwrap();
        let rows = load(&path).unwrap();
        assert_eq!((&*rows[0].point, &*rows[0].file_name, rows[0].enabled), ("P01", "new.vna", false));
        assert_eq!((&*rows[1].point, &*rows[1].file_name, rows[1].enabled), ("P02", "fallback.vna", true));
        assert!(rows.iter().all(|row| row.channels == [2, 3, 4]));
    }

    #[test]
    fn mapping_diagnostics_include_csv_line_and_field() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("invalid.csv");
        std::fs::write(&path, "point_id,x_ch,x\n\nP1,2,3\nP2,-1,0\n").unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("第 4 行 x_ch"), "{error}");
        std::fs::write(&path, "point_id,x_ch,x\nP1,2,abc\n").unwrap();
        let error = load(&path).unwrap_err().to_string();
        assert!(error.contains("第 2 行 x") && error.contains("abc"), "{error}");
    }
}
