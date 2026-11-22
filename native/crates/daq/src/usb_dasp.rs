use serde_json::{json, Value};
use std::{io::Write, path::Path};
use vna_core::{protocol::UsbProbe, Error, Result};

use super::{hex, unhex, validate_profile, QUALIFIED_DESCRIPTOR, QUALIFIED_FIRMWARE};

const VOLTS_PER_COUNT: f64 = 20. / 16_777_216.;

fn declared_modes(config: &[u8]) -> Option<[(&'static str, &'static str); 2]> {
    match config {
        [0] => Some([("dc", "00"), ("bias", "01")]),
        [1] => Some([("bias", "01"), ("dc", "00")]),
        _ => None,
    }
}

pub fn build(source: &Path, probe: &UsbProbe) -> Result<Value> {
    if probe.descriptor_hex != QUALIFIED_DESCRIPTOR
        || probe.firmware_hex != QUALIFIED_FIRMWARE
        || probe.channels.len() != 4
    {
        return Err(Error::Invalid(
            "需要 USB2404V10 / 固件 2.0 的四通道只读探测报告".into(),
        ));
    }
    let invalid_channel =
        |wire| Error::Invalid(format!("USB 通道 {} 当前配置与设备描述不一致", wire + 1));
    let mut channels = Vec::new();
    for wire in 0..4 {
        let channel = probe
            .channels
            .get(&wire)
            .ok_or_else(|| invalid_channel(wire))?;
        let config = unhex(&channel.current_configuration_hex)?;
        if channel.channel_type != 0 || channel.config_bytes != 1 || config.len() != 1 {
            return Err(invalid_channel(wire));
        }
        let option = |coupling: &str, code: &str| {
            json!({
                "full_scale_v": 10., "coupling": coupling, "configuration_hex": code,
                "volts_per_count": VOLTS_PER_COUNT, "zero_count": 0.,
            })
        };
        let mut entry = json!({ "wire_number": wire, "channel_type": channel.channel_type });
        if let Some(modes) = declared_modes(&config) {
            entry["input_mode"] = if modes[0].0 == "bias" {
                json!("iepe")
            } else {
                json!("voltage_single_ended_dc")
            };
            entry["options"] = json!(modes.map(|(coupling, code)| option(coupling, code)));
            entry["mode_control"] = json!("usb2404_coupling");
            entry["iepe_supply"] = json!("device_fixed");
            entry["iepe_current_ma"] = Value::Null;
        } else {
            entry["input_mode"] = json!("device_fixed_unknown");
            entry["options"] = json!([option("dc", &hex(&config))]);
        }
        channels.push(entry);
    }
    let vendor_parameters =
        vna_formats::dasp::usb_parameter_snapshot(source, VOLTS_PER_COUNT, channels.len())?;
    Ok(json!({
        "schema_version": 1, "verified": false, "qualification": "dasp_parameters",
        "transport": "usb", "model": "USB2404V10",
        "descriptor_hex": probe.descriptor_hex, "firmware_hex": probe.firmware_hex,
        "stream_format": "raw32", "divisor_offset": 0, "max_sample_rate": 64000.,
        "init_ad_payload_hex": "00000001010f00000000000000",
        "channels": channels, "vendor_parameters": vendor_parameters,
        "evidence": "DASP nominal voltage conversion and USB readback. DC/IEPE only for qualified modes; independent calibration unverified.",
    }))
}

pub fn save(profile: &Value, path: &Path) -> Result<()> {
    let source = profile["vendor_parameters"]["path"]
        .as_str()
        .ok_or_else(|| Error::Invalid("缺少 DASP 配置源文件".into()))?;
    if !path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("json"))
        || path
            .canonicalize()
            .is_ok_and(|resolved| resolved == Path::new(source))
    {
        return Err(Error::Invalid(
            "兼容配置须保存为独立 JSON，不能覆盖 DASP 原参数".into(),
        ));
    }
    let bytes = serde_json::to_vec_pretty(profile)?;
    validate_profile(&bytes)?;
    vna_formats::session::atomic_write(path, |file| {
        file.write_all(&bytes)?;
        Ok(())
    })
}
