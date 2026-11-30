use super::{display_settings, legacy_display_settings, matrix_at, object_rows, scalar, text_at, LegacyDisplay};
use crate::mat::{MatReader, MatValue};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
use vna_core::{ChannelConfig, Error, Result, SessionConfig};

pub struct LegacyAcquisition {
    pub session: SessionConfig,
    pub display: LegacyDisplay,
    pub notices: Vec<String>,
}

pub fn read_acquisition_settings(path: &Path) -> Result<LegacyAcquisition> {
    let reader = MatReader::open(path)?;
    let fields = reader.read_all()?;
    parse(&fields, super::matlab_view_limits(path))
}

pub fn read_configuration_only(path: &Path) -> Result<Option<LegacyAcquisition>> {
    let fields = MatReader::open(path)?.read_all()?;
    let Some(slm) = fields.get("SLm").filter(|value| value.fields().is_some()) else { return Ok(None); };
    let has_measurement = [("scmeas", &["tdmeas", "fft", "aspec", "acor"][..]),
        ("xcmeas", &["xfer", "coh", "cspec", "ccor", "imp"][..])].into_iter().any(|(key, names)| {
        object_rows(slm.field(key)).into_iter().flatten().any(|row| {
            names.iter().any(|name| row.get(*name).is_some_and(|value| !value.numbers().is_empty()))
        })
    });
    if has_measurement || (!fields.contains_key("PythonVNAConfiguration_json")
        && !(fields.get("key").is_some_and(|key| key.text() == "DSPt vna_2 file") && fields.contains_key("hdlg1_s1")))
    {
        return Ok(None);
    }
    let settings = if let Some(value) = fields.get("PythonVNAConfiguration_json") {
        let document: Value = serde_json::from_str(value.text())?;
        let version = document["version"].as_u64();
        if !matches!(version, Some(1 | 2)) {
            return Err(Error::Invalid("VNA 纯配置版本不受支持".into()));
        }
        let session: SessionConfig = serde_json::from_value(document["session"].clone())?;
        session.validate()?;
        let names: Vec<_> = session.ai_channels.iter().map(|channel| channel.name.clone()).collect();
        let slots: Vec<_> = (0..names.len()).collect();
        let mut display = display_settings(&fields, &slots, &names, false);
        if version == Some(1) {
            restore_configuration_channel_ids(&mut display, legacy_display_settings(&fields, &slots, &names, false), &session);
        }
        LegacyAcquisition { session, display, notices: Vec::new() }
    } else {
        let mut settings = parse(&fields, super::matlab_view_limits(path))?;
        settings.session.title = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        settings.session.notes = fields.get("Cmprssd_Notes").map_or("", MatValue::text).to_owned();
        settings
    };
    Ok(Some(settings))
}

fn restore_configuration_channel_ids(display: &mut LegacyDisplay, legacy: LegacyDisplay, session: &SessionConfig) {
    let resolve_label = |label: &str| {
        let mut candidates = session.ai_channels.iter().filter(|channel| channel.enabled && channel.display_name() == label);
        let channel = candidates.next()?;
        candidates.next().is_none().then(|| channel.name.clone())
    };
    for (panel, legacy) in display.panels.iter_mut().zip(legacy.panels) {
        let Some(panel) = panel else { continue; };
        if let Some(selection) = &mut panel.channels {
            // The VNA channel mask keeps physical slots even when labels are duplicated.
            *selection = legacy.as_ref().and_then(|panel| panel.channels.clone())
                .unwrap_or_else(|| selection.iter().filter_map(|label| resolve_label(label)).collect());
        }
        if let Some(label) = &panel.reference {
            panel.reference = resolve_label(label).or_else(|| legacy.as_ref()?.reference.clone());
        }
        if let Some(label) = &panel.xy_channel {
            panel.xy_channel = resolve_label(label).or_else(|| legacy.as_ref()?.xy_channel.clone());
        }
    }
}

pub(crate) fn parse(fields: &BTreeMap<String, MatValue>, matlab_limits: bool) -> Result<LegacyAcquisition> {
    parse_settings(fields, matlab_limits, false)
}

pub(crate) fn parse_measurement(fields: &BTreeMap<String, MatValue>, matlab_limits: bool) -> Result<LegacyAcquisition> {
    parse_settings(fields, matlab_limits, true)
}

fn parse_settings(fields: &BTreeMap<String, MatValue>, matlab_limits: bool, archived_measurement: bool) -> Result<LegacyAcquisition> {
    let slm = fields.get("SLm").filter(|value| value.fields().is_some())
        .ok_or_else(|| Error::Invalid("旧版 VNA 缺少 SLm 配置".into()))?;
    let numbers = |key| fields.get(key).map_or(&[][..], MatValue::numbers);
    let extension = |key| fields.get(key).and_then(|value| serde_json::from_str::<Value>(value.text()).ok())
        .filter(|value| value["version"] == 1).unwrap_or_default();
    let sample = numbers("hdlg1_s1");
    let average = numbers("vdlg2_s1");
    let trigger = numbers("hdlg2_s1");
    let excitation = numbers("exdlg2_s1");
    let native = extension("PythonVNAAcquisition_json");
    let dc = extension("PythonVNADcRemoval_json");
    let stored = object_rows(slm.field("scmeas"));
    let dialog = fields.get("vdlg1_s1");
    let chan_stat = fields.get("ChanStat");
    let count = scalar(fields.get("num_io")).filter(|value| value.fract() == 0.0)
        .map_or(stored.len(), |value| value as usize);
    if count == 0 || count > 64 {
        return Err(Error::Invalid("旧版 VNA 输入通道数无效".into()));
    }
    let mut session = SessionConfig::default();
    let config = &mut session.acquisition;
    let clock = scalar(fields.get("SystemClk"));
    let declared = scalar(fields.get("SampleRate")).filter(|rate| *rate > 0.0);
    let exact = (native["writer"] == "rust-native" || matches!(native["backend"].as_str(), Some("netdaq" | "replay")))
        .then(|| native["sample_rate"].as_f64()).flatten().filter(|rate| *rate > 0.0);
    let dialog_rate = clock.zip(at(sample, 0)).and_then(|(clock, index)| {
        let decimation: &[f64] = if (clock - 51200.0).abs() <= 1.0 {
            &[1., 2., 4., 10., 20., 40., 100., 200., 400., 1000., 2000.]
        } else if (clock - 128000.0).abs() <= 1.0 {
            &[1., 2.5, 5., 10., 25., 50., 100., 250., 500., 1000., 2500., 5000., 10000.]
        } else { return None; };
        let index = (index.round() as usize).saturating_sub(1).min(decimation.len() - 1);
        Some((clock / decimation[index]).max(1000.0))
    });
    config.sample_rate = exact.or(declared).or(dialog_rate)
        .ok_or_else(|| Error::Invalid("旧版 VNA 缺少有效采样率".into()))?;
    config.bandwidth_hz = exact.and_then(|_| native["bandwidth_hz"].as_f64())
        .filter(|value| *value > 0.0 && *value <= config.sample_rate / 2.0)
        .unwrap_or_else(|| dialog_rate.unwrap_or(config.sample_rate) / 2.56)
        .min(config.sample_rate / 2.0);
    config.frame_size = at(sample, 2).filter(|value| *value > 0.0).map_or_else(|| {
        let size = slm.field("tdxvec").map_or(0, |value| value.numbers().len());
        if size >= 2 { size } else { config.frame_size }
    }, |value| value.round() as usize);
    config.anti_alias_filters_enabled = at(sample, 4).map_or(true, |value| value.round() != 0.0);

    let mut live_channels = Vec::new();
    for index in 0..count {
        let enabled = matrix_at(dialog, index, 1).or_else(|| matrix_at(chan_stat, index, 1))
            .map_or_else(|| stored.get(index).is_some_and(Option::is_some), |value| value != 0.0);
        if index >= 4 {
            if enabled && !archived_measurement {
                return Err(Error::Invalid(format!("旧版 VNA 启用了第 {} 个输入，采集界面支持四通道", index + 1)));
            }
            continue;
        }
        let entry = |field| stored.get(index).copied().flatten().and_then(|row| row.get(field));
        let key = format!("ai{index}");
        let precise = if exact.is_some() { &native["channel_settings"][&key] } else { &Value::Null };
        let packed = text_at(fields.get("vdlg1_s2"), index).unwrap_or("");
        let mut parts = packed.split('~').map(str::trim);
        let label = parts.next().filter(|part| !part.is_empty())
            .or_else(|| text_at(fields.get("ChanLabel"), index)).or_else(|| text_at(entry("label"), 0));
        let unit = parts.next().filter(|part| !part.is_empty())
            .or_else(|| text_at(fields.get("EULabel"), index)).or_else(|| text_at(entry("eu_string"), 0));
        let coupling = match matrix_at(dialog, index, 2).map(|value| value.round() as i32) {
            Some(1) => "dc", Some(2) => "bias", _ => "ac",
        };
        let gain = |value: &f64| *value > 0.0 || *value == -1.0;
        let range = precise["full_scale_v"].as_f64().filter(gain).or_else(|| match matrix_at(dialog, index, 0) {
            Some(value) if value == 11.0 => Some(-1.0),
            Some(value) if (1.0..=10.0).contains(&value) && value.fract() == 0.0 => Some(10.0 * 0.5_f64.powi(value as i32 - 1)),
            _ => None,
        }).or_else(|| matrix_at(chan_stat, index, 4).filter(gain))
            .or_else(|| scalar(entry("fs_val")).filter(gain)).unwrap_or(10.0);
        let sensitivity = precise["sensitivity"].as_f64().or_else(|| matrix_at(dialog, index, 6))
            .or_else(|| matrix_at(chan_stat, index, 2)).or_else(|| scalar(entry("euscale_fac"))).unwrap_or(1.0);
        let mode = match matrix_at(dialog, index, 4).map(|value| value.round() as i32) {
            Some(1) => "/Volt", Some(2) => "/mV", Some(3) => "/uV", Some(4) => "/kV",
            Some(_) => "off", None if !enabled && matrix_at(chan_stat, index, 1).is_some() => "off", None => "/Volt",
        };
        let setting = &dc["channels"][&key];
        let mut channel = ChannelConfig {
            name: key.clone(), physical_name: key, enabled, label: label.unwrap_or("").into(),
            engineering_unit: unit.unwrap_or("V").into(), sensitivity, coupling: coupling.into(),
            full_scale: range, min_value: -if range > 0.0 { range } else { 10.0 },
            max_value: if range > 0.0 { range } else { 10.0 },
            offset: matrix_at(dialog, index, 5).unwrap_or(0.0),
            db_reference: matrix_at(dialog, index, 3).or_else(|| scalar(entry("db_ref")))
                .filter(|value| *value > 0.0).unwrap_or(1.0),
            per_eu_mode: mode.into(),
            iepe_enabled: precise["iepe_enabled"].as_bool().unwrap_or(coupling == "bias"),
            iepe_current_ma: precise["iepe_current_ma"].as_f64().filter(|value| *value >= 0.0).unwrap_or(2.1),
            ..Default::default()
        };
        if let Some(cutoff) = setting["cutoff_hz"].as_f64().or_else(|| precise["dc_removal_cutoff_hz"].as_f64())
            .filter(|value| *value > 0.0 && *value < config.sample_rate / 2.0)
        {
            let enabled = setting["enabled"].as_bool().or_else(|| precise["dc_removal_enabled"].as_bool());
            channel.dc_removal_enabled = enabled.unwrap_or(false);
            channel.dc_removal_configured = setting["configured"].as_bool()
                .or_else(|| precise["dc_removal_configured"].as_bool()).unwrap_or(enabled.is_some());
            channel.dc_removal_cutoff_hz = cutoff;
        }
        live_channels.push(channel);
    }
    for channel in session.ai_channels.iter().skip(live_channels.len()) {
        live_channels.push(ChannelConfig { enabled: false, ..channel.clone() });
    }
    let state = slm.field("xcstate");
    let chosen = scalar(state.and_then(|value| value.field("refc"))).unwrap_or(1.0) as usize;
    let index = chosen.checked_sub(1).filter(|&index| live_channels.get(index).is_some_and(|channel| channel.enabled))
        .or_else(|| live_channels.iter().position(|channel| channel.enabled))
        .ok_or_else(|| Error::Invalid("旧版 VNA 没有启用输入通道".into()))?;
    live_channels[index].is_reference = true;
    config.reference_channel.clone_from(&live_channels[index].name);
    let response = object_rows(state.and_then(|value| value.field("resp")));
    config.response_channels = response.first().copied().flatten().and_then(|row| row.get("r"))
        .map_or(&[][..], MatValue::numbers).iter().filter_map(|&value| {
            let index = (value as usize).checked_sub(1)?;
            live_channels.get(index).filter(|channel| channel.enabled).map(|channel| channel.name.clone())
        }).collect();
    config.response_channels.sort();
    config.response_channels.dedup();

    config.averaging.count = at(average, 1).filter(|value| *value > 0.0)
        .or_else(|| scalar(slm.field("navg"))).unwrap_or(1.0).round().max(1.0) as usize;
    config.averaging.mode = match at(average, 0).unwrap_or(1.0).round() as i32 {
        2 | 4 => "exponential", 3 => "peak", _ => "linear",
    }.into();
    config.averaging.peak_hold = config.averaging.mode == "peak";
    config.averaging.exponential_alpha = (1.0 - at(average, 2).unwrap_or(0.637)).clamp(0.0, 1.0);
    let window = at(average, 4).or_else(|| scalar(slm.field("winsel"))).unwrap_or(1.0).round() as i32;
    config.processing_window = match window {
        1..=14 => vna_core::dsp::ACQUISITION_WINDOWS[window as usize - 1].name,
        15..=19 => "boxcar",
        _ => return Err(Error::Invalid(format!("旧版 VNA 的窗函数档位 {window} 无效"))),
    }.into();
    config.zero_padding = at(average, 7).or_else(|| scalar(slm.field("zpad")))
        .is_some_and(|value| value.round() != 0.0);
    let dialog_overlap = match at(average, 5).unwrap_or(1.0).round() as i32 {
        2 => 50,
        3 => 100,
        _ => 0,
    };
    config.overlap_percent = native["overlap_percent"].as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value <= 100)
        .unwrap_or(dialog_overlap);
    let modal = &mut config.modal;
    modal.force_window_enabled = (17..=19).contains(&window);
    modal.exponential_window_enabled = (15..=19).contains(&window);
    let reject = at(average, 6).unwrap_or(1.0).round() as i32;
    modal.reject_double_hit = matches!(reject, 3 | 4);
    modal.reject_overload = matches!(reject, 0 | 2 | 4);
    modal.enabled = modal.force_window_enabled || modal.exponential_window_enabled || modal.reject_double_hit || modal.reject_overload;
    let modal_fields = slm.field("modal");
    let fraction = |name, default| scalar(modal_fields.and_then(|value| value.field(name))).map_or(default, |value| value / 100.0);
    modal.force_window_fraction = fraction("forcewin", 0.2);
    modal.exponential_decay_fraction = fraction("expdecay", if matches!(window, 16 | 18) {0.01} else {0.1});
    modal.double_hit_threshold = fraction("dblpcnt", 0.5);
    modal.double_hit_delay_fraction = fraction("dbldelay", 0.2);
    let hit = modal_fields.and_then(|value| value.field("py_hit_selection_json"))
        .and_then(|value| serde_json::from_str::<Value>(value.text()).ok()).filter(|value| value["version"] == 1);
    if let Some(saved) = hit.as_ref().and_then(|value| value["settings"].as_object()) {
        let mut fields = serde_json::to_value(&*modal)?;
        for (key, value) in saved.iter().filter(|(key, _)| key.starts_with("smart_hit_")) {
            if let Some(field) = fields.get_mut(key) { *field = value.clone(); }
        }
        *modal = serde_json::from_value(fields)?;
    }

    let mut notices = Vec::new();
    if config.zero_padding {
        notices.push("已恢复旧版相关补零，频谱计算使用前半帧，原始采样完整保留".into());
    }
    let mode = at(trigger, 6).unwrap_or(1.0).round() as usize;
    config.trigger.pretrigger_samples = at(trigger, 2).unwrap_or(0.0).round() as i64;
    config.trigger.slope = if at(trigger, 4) == Some(1.0) { "falling" } else { "rising" }.into();
    if (2..=5).contains(&mode) {
        let source = (at(trigger, 0).unwrap_or(1.0).round() as usize).checked_sub(1)
            .and_then(|index| live_channels.get(index)).filter(|channel| channel.enabled);
        let tier = at(trigger, 3).unwrap_or(9.0).round() as i32;
        let percent = if (1..=17).contains(&tier) { f64::from(9 - tier).abs() * 100.0 * 2_f64.sqrt() / 16.0 } else { 0.0 };
        if let Some(source) = source {
            let scale = if source.full_scale > 0.0 { source.full_scale } else { 10.0 };
            let threshold = hit.as_ref().and_then(|value| value["trigger"]["level_v"].as_f64())
                .filter(|value| *value > 0.0 && *value <= 10.0).unwrap_or(scale * percent / 100.0);
            if threshold > 0.0 {
                config.trigger.enabled = true;
                config.trigger.mode = ["Every Frame", "First Frame", "Manual Arm", "1st-Manual Arm"][mode - 2].into();
                config.trigger.source.clone_from(&source.name);
                config.trigger.level = threshold;
                config.trigger.level_percent = (threshold <= scale && source.full_scale > 0.0).then_some(threshold / scale * 100.0);
                notices.push("旧版触发阈值已映射为双极性软件触发".into());
            } else { notices.push("旧触发阈值为零，已保留自由运行".into()); }
        } else { notices.push("旧版外部/AO 或未启用通道触发，已保留自由运行".into()); }
    }
    config.excitation.amplitude = at(excitation, 0).unwrap_or(config.excitation.amplitude);
    config.excitation.offset = at(excitation, 1).unwrap_or(config.excitation.offset);
    config.excitation.mode = if at(excitation, 2).unwrap_or(1.0).round() == 1.0 { "chirp" } else { "random" }.into();
    if at(excitation, 3).is_some_and(|value| value.round() != 0.0) {
        notices.push("旧版 AO 激励已保持关闭，请核对参数后另行启用".into());
    }
    if count > 4 { notices.push("仅迁移前四个输入槽位".into()); }
    let names: Vec<_> = live_channels.iter().map(|channel| channel.name.clone()).collect();
    let display = display_settings(fields, &(0..names.len()).collect::<Vec<_>>(), &names, matlab_limits);
    session.ai_channels = live_channels;
    session.validate()?;
    Ok(LegacyAcquisition { session, display, notices })
}

fn at(values: &[f64], index: usize) -> Option<f64> {
    values.get(index).copied().filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::legacy_vna::{numeric, structure};

    #[test]
    fn version_one_display_recovers_duplicate_labels_from_physical_slots() {
        let mut session = SessionConfig::default();
        session.ai_channels[1].label = "response".into();
        session.ai_channels[2].label = "response".into();
        let mut display: LegacyDisplay = serde_json::from_value(serde_json::json!({
            "single": true,
            "panels": [{
                "trace": "xy", "log_axes": [false, false], "xy_channel": "ai2",
                "xy_x_mode": "real", "channels": ["ai1"], "reference": "ai0",
                "integration_index": 1
            }, null]
        })).unwrap();
        let fields = super::super::measurement_variables(&session, None, None, Some(&display), None).unwrap();
        let names: Vec<_> = session.ai_channels.iter().map(|channel| channel.name.clone()).collect();
        let legacy = legacy_display_settings(&fields, &[0, 1, 2, 3], &names, false);
        let saved = display.panels[0].as_mut().unwrap();
        saved.channels = Some(vec!["response".into()]);
        saved.xy_channel = Some("response".into());
        saved.reference = Some(session.ai_channels[0].display_name().into());
        restore_configuration_channel_ids(&mut display, legacy, &session);
        let restored = display.panels[0].as_ref().unwrap();
        assert_eq!(restored.channels.as_deref(), Some(&["ai1".into()][..]));
        assert_eq!(restored.xy_channel.as_deref(), Some("ai2"));
        assert_eq!(restored.reference.as_deref(), Some("ai0"));
    }

    fn settings_only() -> BTreeMap<String, MatValue> {
        [
            ("SLm".into(), structure(1, 1, vec![BTreeMap::new()])),
            ("num_io".into(), numeric(vec![2., 0.])),
            ("SystemClk".into(), numeric(vec![51200.])),
            ("hdlg1_s1".into(), numeric(vec![5., 0., 1024.])),
            ("vdlg1_s1".into(), MatValue::Numeric {
                dims: vec![2, 7], imaginary: vec![],
                real: vec![2., 3., 1., 0., 1., 2., 1., 1., 2., 1., 0.1, 0., 0.25, 100.],
            }),
            ("vdlg1_s2".into(), MatValue::TextRows(vec!["传感器~/m/s^2~".into(), "备用~V~".into()])),
            ("vdlg2_s1".into(), numeric(vec![3., 12., 0.75, 1., 2., 2.])),
        ].into()
    }

    #[test]
    fn settings_without_time_data_keep_disabled_slots_and_channel_calibration() {
        let mut fields = settings_only();
        fields.insert("hdlg2_s1".into(), numeric(vec![1., 0., -10., 9., 0., 0., 1.]));
        let data = parse(&fields, false).unwrap();
        let config = data.session.acquisition;
        assert_eq!(config.sample_rate, 2560.0);
        assert_eq!(config.bandwidth_hz, 1000.0);
        assert_eq!(config.frame_size, 1024);
        assert_eq!(config.averaging.count, 12);
        assert_eq!(config.averaging.mode, "peak");
        assert_eq!(config.overlap_percent, 50);
        assert!(!config.trigger.enabled);
        assert_eq!(config.trigger.pretrigger_samples, -10);
        let channels = data.session.ai_channels;
        assert!(channels[0].enabled && channels.iter().skip(1).all(|channel| !channel.enabled));
        assert_eq!(channels[0].label, "传感器");
        assert_eq!(channels[0].engineering_unit, "/m/s^2");
        assert_eq!(channels[0].eu_per_volt(), 250.0);
        assert_eq!(channels[0].offset, 0.1);
        assert_eq!(channels[1].label, "备用");
        assert_eq!(channels[1].full_scale, 2.5);
        assert_eq!(channels[1].coupling, "bias");
    }

    #[test]
    fn settings_reject_active_channels_outside_the_native_controls() {
        let mut fields = settings_only();
        fields.insert("num_io".into(), numeric(vec![5., 0.]));
        fields.insert("vdlg1_s1".into(), MatValue::Numeric {
            dims: vec![5, 2], imaginary: vec![], real: vec![1.; 10],
        });
        assert!(matches!(parse(&fields, false), Err(Error::Invalid(message)) if message.contains("第 5 个输入")));
        let archived = parse_measurement(&fields, false).unwrap();
        assert_eq!(archived.session.ai_channels.len(), 4);
        assert!(archived.session.ai_channels.iter().all(|channel| channel.enabled));
        assert_eq!(archived.session.acquisition.bandwidth_hz, 1000.);
    }

    #[test]
    fn restores_all_legacy_fft_window_slots_and_uses_dialog_padding_flag() {
        for (index, window) in vna_core::dsp::ACQUISITION_WINDOWS.iter().enumerate() {
            let mut fields = settings_only();
            fields.insert("SLm".into(), structure(1, 1, vec![
                [("zpad".into(), numeric(vec![1.]))].into(),
            ]));
            fields.insert("vdlg2_s1".into(), numeric(vec![
                1., 3., 0.75, 1., (index + 1) as f64, 1., 1., 0.,
            ]));
            let settings = parse(&fields, false).unwrap();
            assert_eq!(settings.session.acquisition.processing_window, window.name);
            assert!(!settings.session.acquisition.zero_padding);
        }
    }
}
