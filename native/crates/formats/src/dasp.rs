//! Read DASP sensor parameters without interpreting undocumented electrical settings.
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet}, fs::File, io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf}, sync::atomic::{AtomicBool, Ordering},
};
use vna_core::{ChannelConfig, Error, Result, SessionConfig};

const MAX_FILE: u64 = 2 * 1024 * 1024;
type Fields = BTreeMap<String, String>;

#[derive(Debug, Default)]
struct Parameters {
    defaults: Fields,
    sections: Vec<(String, Fields)>,
}

fn read_parameters(path: &Path) -> Result<Parameters> {
    parse_parameter_bytes(&read_parameter_bytes(path)?)
}

fn read_parameter_bytes(path: &Path) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(Error::Invalid("DASP 参数文件超过 2 MiB".into()));
    }
    Ok(bytes)
}

fn parse_parameter_bytes(bytes: &[u8]) -> Result<Parameters> {
    let decoded = if let Ok(text) = std::str::from_utf8(bytes) {
        std::borrow::Cow::Borrowed(text.trim_start_matches('\u{feff}'))
    } else {
        encoding_rs::GB18030.decode_without_bom_handling_and_without_replacement(bytes)
            .ok_or_else(|| Error::Invalid("DASP 参数文件编码无法识别".into()))?
    };
    if decoded.contains('\0') {
        return Err(Error::Invalid("DASP 参数文件包含无效字符".into()));
    }
    parse(&decoded)
}

fn parse(text: &str) -> Result<Parameters> {
    let mut result = Parameters::default();
    let mut section: Option<usize> = None;
    let mut previous: Option<(String, usize)> = None;
    for (lineno, original) in text.lines().enumerate() {
        let line = original.trim();
        if line.is_empty() || line.starts_with(['#', ';']) { continue; }
        let invalid = || Error::Invalid(format!("DASP 参数文件第 {} 行格式无效", lineno + 1));
        let indent = original.len() - original.trim_start().len();
        if let Some((key, _)) = previous.as_ref().filter(|(_, old)| indent > *old) {
            if let Some(index) = section {
                let fields: &mut Fields = if index == usize::MAX { &mut result.defaults } else { &mut result.sections[index].1 };
                let text = fields.get_mut(key).ok_or_else(invalid)?;
                text.push('\n');
                text.push_str(line);
                continue;
            }
        }
        if let Some(name) = line.strip_prefix('[').and_then(|line| line.split_once(']')).map(|(name, _)| name.trim()) {
            if name.is_empty() || name.len() > 512 { return Err(invalid()); }
            section = Some(if name == "DEFAULT" { usize::MAX } else {
                if result.sections.len() >= 1024 { return Err(invalid()); }
                result.sections.iter().position(|(previous, _)| previous == name).unwrap_or_else(|| {
                    result.sections.push((name.into(), Fields::new()));
                    result.sections.len() - 1
                })
            });
            previous = None;
            continue;
        }
        let index = section.ok_or_else(invalid)?;
        let (key, value) = line.split_once(['=', ':']).ok_or_else(invalid)?;
        let key = key.trim().to_ascii_lowercase();
        if key.is_empty() { return Err(invalid()); }
        let fields = if index == usize::MAX { &mut result.defaults } else { &mut result.sections[index].1 };
        fields.insert(key.clone(), value.trim().to_owned());
        previous = Some((key, indent));
    }
    Ok(result)
}

#[derive(Clone, Debug, Serialize)]
pub struct Channel {
    pub index: usize,
    pub label: String,
    pub enabled: bool,
    pub unit: String,
    pub eu_per_volt: f64,
    pub source_sensitivity: f64,
    pub gain: f64,
    pub external_gain: f64,
    pub voltage_unit: &'static str,
    pub transducer: String,
}

#[derive(Debug, Serialize)]
pub struct Import {
    pub channels: Vec<Channel>,
    pub rejected: Vec<String>,
}

pub fn load_channels(path: &Path) -> Result<Import> {
    let parameters = read_parameters(path)?;
    let is_par = path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("par"));
    import_channels(&parameters, is_par)
}

fn import_channels(parameters: &Parameters, is_par: bool) -> Result<Import> {
    let mut import = Import { channels: Vec::new(), rejected: Vec::new() };
    let mut seen = BTreeSet::new();
    for (section, fields) in &parameters.sections {
        let lower = section.to_ascii_lowercase();
        let index = if let Some(number) = lower.strip_prefix("channel ") {
            if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) { continue; }
            number.parse::<usize>().ok()
        } else if lower == "setup" && is_par {
            get(fields, &parameters.defaults, "channel no", "1").parse::<usize>()
                .ok().and_then(|number| number.checked_sub(1))
        } else { continue; };
        let candidate = index.filter(|&index| index < 64).ok_or("通道号超出范围")
            .and_then(|index| read_channel(index, fields, &parameters.defaults))
            .and_then(|channel| if seen.insert(channel.index) { Ok(channel) } else { Err("重复的源通道号") });
        match candidate {
            Ok(channel) => import.channels.push(channel),
            Err(reason) => import.rejected.push(format!("{section}：{reason}")),
        }
    }
    if import.channels.is_empty() {
        let message = if import.rejected.is_empty() { "没有找到可导入的 [Channel n] 或 .par [Setup]".into() }
            else { import.rejected.join("\r\n") };
        return Err(Error::Invalid(message));
    }
    Ok(import)
}

pub fn usb_parameter_snapshot(path: &Path, volts_per_count: f64, channel_count: usize) -> Result<serde_json::Value> {
    use sha2::{Digest, Sha256};
    let path = path.canonicalize()?;
    let extension = path.extension().and_then(|part| part.to_str()).unwrap_or_default();
    let is_par = extension.eq_ignore_ascii_case("par");
    if !is_par && !extension.eq_ignore_ascii_case("ini") {
        return Err(Error::Invalid("请选择 DASP Channel.ini 或 CH n.par 参数文件".into()));
    }
    let bytes = read_parameter_bytes(&path)?;
    let parameters = parse_parameter_bytes(&bytes)?;
    if !parameters.sections.iter().any(|(name, _)| {
        let lower = name.to_ascii_lowercase();
        (is_par && lower == "setup") || lower.strip_prefix("channel ").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|digit| digit.is_ascii_digit())
        })
    }) {
        return Err(Error::Invalid("文件中没有 DASP 通道参数".into()));
    }
    if is_par {
        let setup = parameters.sections.iter().find(|(section, _)| section.eq_ignore_ascii_case("setup"))
            .ok_or_else(|| Error::Invalid("DASP 参数缺少 [Setup]".into()))?;
        let scale = VoltageScale::from_setup(&setup.1, &parameters.defaults)?;
        if (scale.volts_per_count - volts_per_count).abs() > volts_per_count * 1e-12 || scale.zero_count != 0. {
            return Err(Error::Invalid("DASP 参数中的 ADC 换算与当前设备声明不一致".into()));
        }
    }
    let (sensors, errors) = match import_channels(&parameters, is_par) {
        Ok(import) => (import.channels.into_iter().filter(|channel| channel.index < channel_count).collect(), import.rejected),
        Err(error) => (Vec::new(), vec![error.to_string()]),
    };
    let sections: BTreeMap<_, _> = parameters.sections.into_iter().map(|(name, fields)| {
        let mut values = parameters.defaults.clone();
        values.extend(fields);
        (name, values)
    }).collect();
    let imported = chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now());
    Ok(serde_json::json!({
        "format": "dasp_parameter_snapshot", "path": path,
        "sha256": format!("{:x}", Sha256::digest(&bytes)), "imported_utc": imported.to_rfc3339(),
        "electrical_calibration_verified": false, "conversion_basis": "dasp_declared_nominal_voltage",
        "sections": sections, "sensor_defaults": sensors, "sensor_import_errors": errors,
    }))
}

fn get<'a>(fields: &'a Fields, defaults: &'a Fields, key: &str, fallback: &'a str) -> &'a str {
    fields.get(key).or_else(|| defaults.get(key)).map_or(fallback, String::as_str)
}

const ADC_MIN: i32 = -8_388_608;
const ADC_MAX: i32 = 8_388_607;
const ADC_CODES: u32 = 16_777_216;
const REPLAY_WARNING: &str = "DASP 声明采样率，时钟未验证；原始电压未减零漂或应用传感器标定";

#[derive(Serialize)]
struct VoltageScale {
    adc_bits: u32,
    adc_min: i32,
    adc_max: i32,
    adc_code_count: u32,
    voltage_min_v: f64,
    voltage_max_v: f64,
    volts_per_count: f64,
    zero_count: f64,
    count_encoding: &'static str,
    basis: &'static str,
    electrical_calibration_verified: bool,
}

impl VoltageScale {
    fn from_setup(fields: &Fields, defaults: &Fields) -> Result<Self> {
        let value = |key, fallback| get(fields, defaults, key, fallback);
        let number = |key| value(key, "").parse::<f64>().ok().filter(|value| value.is_finite());
        let invalid = || Error::Invalid("DASP 回放需要声明完整的有符号 24 位 int32 电压数据".into());
        let factor = match value("voltage unit", "mV").to_ascii_lowercase().as_str() {
            "mv" => 0.001,
            "v" => 1.0,
            _ => return Err(invalid()),
        };
        if number("range from") != Some(f64::from(ADC_MIN)) || number("range to") != Some(f64::from(ADC_MAX))
            || value("ad bit", "").parse::<u32>() != Ok(24)
            || value("buffer data type", "2").parse::<u32>() != Ok(2) {
            return Err(invalid());
        }
        let minimum = number("voltage from").ok_or_else(invalid)?;
        let maximum = number("voltage to").ok_or_else(invalid)?;
        let voltage_min_v = minimum * factor;
        let voltage_max_v = maximum * factor;
        let volts_per_count = (maximum - minimum) * factor / f64::from(ADC_CODES);
        let zero_count = f64::from(ADC_MIN) - voltage_min_v / volts_per_count;
        if volts_per_count <= 0. || !volts_per_count.is_finite() || !zero_count.is_finite()
            || !voltage_min_v.is_finite() || !voltage_max_v.is_finite() {
            return Err(Error::Invalid("DASP 的电压量化步长或零点无效".into()));
        }
        Ok(Self {
            adc_bits: 24, adc_min: ADC_MIN, adc_max: ADC_MAX, adc_code_count: ADC_CODES,
            voltage_min_v, voltage_max_v, volts_per_count, zero_count,
            count_encoding: "signed_twos_complement", basis: "dasp_declared_quantization",
            electrical_calibration_verified: false,
        })
    }
}

struct RawChannel {
    config: ChannelConfig,
    parameters: PathBuf,
    samples: PathBuf,
    file: File,
    scale: VoltageScale,
}

pub(crate) struct Recording {
    pub sample_rate: f64,
    pub total_samples: u64,
    channels: Vec<RawChannel>,
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension().is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

pub(crate) fn is_raw_file(path: &Path) -> bool {
    has_extension(path, "par") || has_extension(path, "sts")
}

pub fn is_recording_parameter(path: &Path) -> bool {
    has_extension(path, "par") && path.file_stem().and_then(|name| name.to_str())
        .is_some_and(|name| name.get(..3).is_some_and(|prefix| prefix.eq_ignore_ascii_case("ch ")))
}

impl Recording {
    pub fn open(path: &Path, cancel: &AtomicBool) -> Result<Self> {
        let paths = if path.is_dir() {
            let mut paths = Vec::new();
            for item in std::fs::read_dir(path)? {
                check_cancelled(cancel)?;
                let path = item?.path();
                if is_recording_parameter(&path) {
                    paths.push(path);
                    if paths.len() > 64 {
                        return Err(Error::Invalid("DASP 记录最多支持 64 个通道".into()));
                    }
                }
            }
            paths.sort();
            paths
        } else {
            vec![if has_extension(path, "sts") { path.with_extension("par") } else { path.to_owned() }]
        };
        if paths.is_empty() {
            return Err(Error::Invalid("DASP 记录目录内没有 CH n.par".into()));
        }
        let mut channels = Vec::new();
        let mut channel_numbers = BTreeSet::new();
        let mut sample_rate = 0.;
        let mut total_samples = 0;
        for parameters in paths {
            check_cancelled(cancel)?;
            let parsed = read_parameters(&parameters)?;
            let fields = parsed.sections.iter().find(|(name, _)| name.eq_ignore_ascii_case("setup"))
                .map(|(_, fields)| fields).ok_or_else(|| Error::Invalid(format!(
                    "DASP 文件缺少 [Setup]：{}", parameters.display())))?;
            let value = |key, fallback| get(fields, &parsed.defaults, key, fallback);
            let number = value("channel no", "1").parse::<usize>().ok().filter(|n| (1..=64).contains(n))
                .ok_or_else(|| Error::Invalid("DASP 通道号必须在 1 至 64 之间".into()))?;
            if !channel_numbers.insert(number) {
                return Err(Error::Invalid(format!("DASP 记录重复声明通道 {number}")));
            }
            let rate = value("sample rate", value("fsamp", "")).parse::<f64>().ok()
                .filter(|&rate| rate.is_finite() && rate > 0. && rate <= 1e7)
                .ok_or_else(|| Error::Invalid("DASP 声明的采样率无效".into()))?;
            let scale = VoltageScale::from_setup(fields, &parsed.defaults)?;
            let samples = parameters.with_extension("sts");
            let file = File::open(&samples).map_err(|error| Error::Invalid(
                format!("无法打开 DASP 原始记录 {}：{error}", samples.display())))?;
            let size = file.metadata()?.len();
            if size == 0 || size % 4 != 0 {
                return Err(Error::Invalid(format!("DASP 原始记录为空或截断：{}", samples.display())));
            }
            if channels.is_empty() {
                sample_rate = rate;
                total_samples = size / 4;
            } else if sample_rate != rate || total_samples != size / 4 {
                return Err(Error::Invalid("DASP 多通道记录的声明采样率或样本数不一致".into()));
            }
            let name = format!("ai{}", number - 1);
            let label = value("name", "").split_whitespace().collect::<Vec<_>>().join(" ");
            let config = ChannelConfig {
                physical_name: format!("Replay/{name}"), name,
                label: if label.is_empty() { format!("CH {number}") } else { label },
                ..Default::default()
            };
            channels.push(RawChannel { config, file, scale, parameters: parameters.canonicalize()?,
                samples: samples.canonicalize()? });
        }
        Ok(Self { sample_rate, total_samples, channels })
    }

    pub fn channel_configs(&self) -> Vec<ChannelConfig> {
        self.channels.iter().map(|channel| channel.config.clone()).collect()
    }

    pub fn is_source_file(&self, path: &Path) -> bool {
        self.channels.iter().any(|channel| channel.parameters == path || channel.samples == path)
    }

    pub fn provenance(&self) -> BTreeMap<String, serde_json::Value> {
        use serde_json::json;
        let conversions: BTreeMap<_, _> = self.channels.iter()
            .map(|channel| (&channel.config.name, &channel.scale)).collect();
        let labels: BTreeMap<_, _> = self.channels.iter()
            .map(|channel| (&channel.config.name, &channel.config.label)).collect();
        [
            ("sample_rate_basis".into(), json!("file_declared_unverified")),
            ("dasp_conversion".into(), json!(conversions)),
            ("dasp_channel_labels".into(), json!(labels)),
            ("replay_warning".into(), json!(REPLAY_WARNING)),
        ].into()
    }

    pub fn read(&mut self, start: u64, count: usize, cancel: &AtomicBool) -> Result<Vec<Vec<f64>>> {
        let mut buffer = vec![0; count.min(8192) * 4];
        let mut rows = Vec::with_capacity(self.channels.len());
        for channel in &mut self.channels {
            check_cancelled(cancel)?;
            channel.file.seek(SeekFrom::Start(start * 4))?;
            let mut values = Vec::with_capacity(count);
            while values.len() < count {
                check_cancelled(cancel)?;
                let bytes = ((count - values.len()) * 4).min(buffer.len());
                channel.file.read_exact(&mut buffer[..bytes])?;
                for sample in buffer[..bytes].chunks_exact(4) {
                    let code = i32::from_le_bytes(sample.try_into().unwrap());
                    if !(ADC_MIN..=ADC_MAX).contains(&code) {
                        return Err(Error::Invalid(format!("DASP {} 在样本 {} 超出声明的 ADC 码范围",
                            channel.config.name, start + values.len() as u64)));
                    }
                    values.push((f64::from(code) - channel.scale.zero_count) * channel.scale.volts_per_count);
                }
            }
            rows.push(values);
        }
        Ok(rows)
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::Invalid("已取消 DASP 记录读取".into()));
    }
    Ok(())
}

fn read_channel(index: usize, fields: &Fields, defaults: &Fields) -> std::result::Result<Channel, &'static str> {
    let value = |key, fallback| get(fields, defaults, key, fallback);
    let number = |key| value(key, "1").parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.);
    let source_sensitivity = number("sensitivity").ok_or("灵敏度必须是正的有限数")?;
    let gain = number("gain").ok_or("Gain 必须是正的有限数")?;
    let external_gain = number("external gain").ok_or("External gain 必须是正的有限数")?;
    let (voltage_unit, volts) = match value("voltage unit", "mV").to_ascii_lowercase().as_str() {
        "mv" => ("mV", 0.001), "v" => ("V", 1.), "uv" => ("uV", 1e-6), _ => return Err("电压单位无效"),
    };
    if number("inner gain") != Some(1.) { return Err("Inner gain 的含义未确认"); }
    let denominator = source_sensitivity * volts * gain * external_gain;
    let eu_per_volt = 1. / denominator;
    if !denominator.is_finite() || !eu_per_volt.is_finite() || eu_per_volt <= 0. {
        return Err("灵敏度与增益乘积超出有效范围");
    }
    let unit = value("unit", "V").trim();
    if unit.is_empty() || unit.len() > 128 || unit.chars().any(char::is_control) {
        return Err("工程单位无效");
    }
    if !value("sensitivity physical unit", unit).trim().eq_ignore_ascii_case(unit) {
        return Err("灵敏度物理单位与测量单位不一致");
    }
    for (key, reason) in [
        ("calibration enable", "已启用额外标定曲线"),
        ("bvirtualchannel", "虚拟通道不能映射到物理输入"),
        ("polarity", "极性参数未确认"),
    ] {
        if value(key, "0") != "0" { return Err(reason); }
    }
    let enabled = match value("used", "1") { "1" => true, "0" => false, _ => return Err("通道启用状态无效") };
    let fallback = format!("CH {}", index + 1);
    let label = match value("label", "").trim() {
        "" => value("name", &fallback).trim(),
        label => label,
    };
    let label = if label.is_empty() { &fallback } else { label };
    if label.len() > 1024 || label.chars().any(char::is_control) { return Err("传感器标签无效"); }
    let transducer = value("transducer", "").split_whitespace().collect::<Vec<_>>().join(" ");
    Ok(Channel { index, label: label.into(), enabled, unit: unit.into(), eu_per_volt,
        source_sensitivity, gain, external_gain, voltage_unit, transducer })
}

pub fn channel_index(name: &str) -> Option<usize> {
    let suffix = name.strip_prefix("ai")?;
    if suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) { return None; }
    suffix.parse().ok()
}

/// Apply a preview selection atomically. Targets index the existing session,
/// not the driver or a device channel list.
pub fn apply(session: &SessionConfig, import: &Import, selection: &[(usize, usize)]) -> Result<SessionConfig> {
    let mut result = session.clone();
    let mut sources = BTreeSet::new();
    let mut targets = BTreeSet::new();
    for &(source, target) in selection {
        if !sources.insert(source) || !targets.insert(target) {
            return Err(Error::Invalid("同一个源或目标通道不能重复映射".into()));
        }
        let source = import.channels.get(source).ok_or_else(|| Error::Invalid("DASP 源通道不存在".into()))?;
        let target = result.ai_channels.get_mut(target).filter(|channel| channel_index(&channel.name).is_some())
            .ok_or_else(|| Error::Invalid("DASP 目标通道不存在".into()))?;
        target.label.clone_from(&source.label);
        target.enabled = source.enabled;
        target.engineering_unit.clone_from(&source.unit);
        target.sensitivity = source.eu_per_volt;
        target.per_eu_mode = "/Volt".into();
    }
    result.validate()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_gbk_sensor_scaling_and_applies_only_selected_channel_fields() {
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("Channel.ini");
        let text = "[DEFAULT]\nGain = 2\nExternal gain = 5\n\
            [Channel 2]\nLabel = 力传感器\nSensitivity = 10\nVoltage Unit = mV\nUnit = N\n\
            [Channel 3]\nInner gain = 2\n";
        let (bytes, _, had_errors) = encoding_rs::GBK.encode(text);
        assert!(!had_errors);
        std::fs::write(&source, bytes.as_ref()).unwrap();
        let imported = load_channels(&source).unwrap();
        assert_eq!(imported.channels.len(), 1);
        assert_eq!(imported.channels[0].index, 2);
        assert_eq!(imported.rejected.len(), 1);

        let original = SessionConfig::default();
        let mapped = apply(&original, &imported, &[(0, 1)]).unwrap();
        let mut expected = original.clone();
        let target = &mut expected.ai_channels[1];
        target.label = "力传感器".into();
        target.engineering_unit = "N".into();
        target.sensitivity = 10.;
        assert_eq!(mapped, expected);
        assert!(apply(&original, &imported, &[(0, 0), (0, 1)]).is_err());
    }
}
