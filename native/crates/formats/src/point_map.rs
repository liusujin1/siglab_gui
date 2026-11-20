use crate::{format_error, session, tables::{self, Cell, Table}};
use std::{collections::{BTreeMap, BTreeSet}, path::Path};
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
    pub enabled: bool,
}

impl Row {
    pub fn is_geometry_only(&self) -> bool {
        self.file_name.trim().is_empty() || self.channels == [0; 3]
    }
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
    if rows.len() > MAX_ROWS || rows.iter().any(|row| !row.is_geometry_only()
        || row.point.trim().is_empty() || row.point.contains(['\t', '\r', '\n'])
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
            rows.push(record.iter().map(|value| Cell::Text(value.into())).collect());
        }
        Table { name: "PointMap".into(), headers, rows, metadata: BTreeMap::new() }
    };
    if table.rows.len() > MAX_ROWS { return Err(invalid("测点映射超过 10000 行")); }
    let index = |names: &[&str]| {
        table.headers.iter().position(|header| names.iter().any(|name| header.trim().eq_ignore_ascii_case(name)))
    };
    let point_column = index(&["point_id", "point"]).ok_or_else(|| invalid("映射表缺少 point_id 列"))?;
    let file_column = index(&["file_name", "file"]);
    let channel_columns = [index(&["x_ch"]), index(&["y_ch"]), index(&["z_ch"])];
    let factor_columns = [index(&["x_scale"]), index(&["y_scale"]), index(&["z_scale"])];
    let position_columns = [index(&["x"]), index(&["y"]), index(&["z"])];
    let enabled_column = index(&["use"]);
    let mut rows = Vec::new();
    for (row_index, cells) in table.rows.iter().enumerate() {
        let cell = |column: Option<usize>| column.and_then(|column| cells.get(column))
            .map_or_else(String::new, Cell::text).trim().to_owned();
        let point = cell(Some(point_column));
        if point.is_empty() { continue; }
        let number = |column, default, name| {
            let value = cell(column);
            if value.is_empty() { return Ok(default); }
            value.parse::<f64>().ok().filter(|value| value.is_finite())
                .ok_or_else(|| invalid(format!("映射表第 {} 行 {name} 无效", row_index + 2)))
        };
        let enabled = !["0", "false", "no", "n", "off"].contains(&cell(enabled_column).to_ascii_lowercase().as_str());
        let mut row = Row { point, file_name: cell(file_column), channels: [0; 3], factors: [1.; 3],
            coordinates: [0.; 3], enabled };
        for axis in 0..3 {
            let channel = number(channel_columns[axis], (axis + 2) as f64, HEADERS[2 + axis])?;
            if channel.fract() != 0. || !(0. ..=u32::MAX as f64).contains(&channel) {
                return Err(invalid(format!("映射表第 {} 行通道号必须为非负整数", row_index + 2)));
            }
            row.channels[axis] = channel as usize;
            row.factors[axis] = number(factor_columns[axis], 1., HEADERS[5 + axis])?;
            row.coordinates[axis] = number(position_columns[axis], 0., HEADERS[8 + axis])?;
        }
        rows.push(row);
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
        cells.extend(row.coordinates.map(Cell::Number));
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

fn channel_number(key: &str) -> Option<usize> {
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
                .filter(|bins| *bins <= 8_000_000).ok_or_else(|| invalid("映射后的频点总数超过 800 万"))?;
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
    measurements.iter().zip(included).map(|(measurement, enabled)| {
        let channel = channel_number(&measurement.response_key)
            .filter(|channel| *channel <= u32::MAX as usize)
            .ok_or_else(|| invalid(format!("{} 缺少原始通道号", measurement.label)))?;
        if measurement.file_name.trim().is_empty() || measurement.axis >= 3 {
            return Err(invalid(format!("{} 缺少源文件或方向无效", measurement.label)));
        }
        let mut channels = [0; 3];
        channels[measurement.axis] = channel;
        let mut factors = [1.; 3];
        factors[measurement.axis] = measurement.response_factor;
        Ok(Row { point: measurement.point.clone(), file_name: measurement.file_name.clone(), channels,
            factors, coordinates: measurement.coordinates, enabled: *enabled })
    }).collect()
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
            factors: [1., -2.5, 1.], coordinates: [0., 2.5, 3.], enabled: false };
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
            factors: [1.; 3], coordinates: [0.; 3], enabled: true,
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
}
