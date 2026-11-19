use serde::{Deserialize, Serialize};
use std::{io::Read, path::{Path, PathBuf}};
use vna_core::{Error, Result, SessionConfig};
use vna_formats::project::Display;

pub const BACKENDS: [&str; 5] = ["simulated", "ni", "usb", "replay", "netdaq"];
const FORMAT: &str = "pythonvna-native-acquisition-default";
const MAX_BYTES: u64 = 512 * 1024;

#[derive(Clone, Serialize, Deserialize)]
pub struct Settings {
    pub backend: String,
    pub device: String,
    pub session: SessionConfig,
    pub display: Display,
}

#[derive(Serialize, Deserialize)]
struct Document {
    format: String,
    version: u32,
    settings: Settings,
}

pub fn directory() -> Result<PathBuf> {
    let directory = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Error::Invalid("找不到当前用户的 LocalAppData 目录".into()))?;
    Ok(directory.join("PythonVNA").join("NativePreview").join("AcquisitionDefaults"))
}

fn path(directory: &Path, backend: &str) -> Result<PathBuf> {
    if !BACKENDS.contains(&backend) { return Err(Error::Invalid("默认配置的采集后端无效".into())); }
    Ok(directory.join(format!("{backend}.json")))
}

fn validate(settings: &Settings) -> Result<()> {
    if settings.session.ai_channels.is_empty() || settings.session.ai_channels.len() > 4
        || settings.session.ai_channels.iter().enumerate().any(|(index, channel)| channel.name != format!("ai{index}"))
        || settings.device.len() > 4096 || settings.device.contains('\0')
        || !BACKENDS.contains(&settings.backend.as_str())
    {
        return Err(Error::Invalid("默认配置的通道或设备设置与采集界面不匹配".into()));
    }
    settings.display.validate()?;
    if settings.display.overlays.slots.iter().any(|slot| !slot.is_empty()) {
        return Err(Error::Invalid("默认配置只保存图形设置".into()));
    }
    settings.session.validate()
}

pub fn save(directory: &Path, mut settings: Settings) -> Result<()> {
    settings.session.notes.clear();
    settings.display.overlays.clear();
    for view in &mut settings.display.views {
        view.annotations.clear();
        view.markers = [None, None];
        view.cursor = None;
    }
    if settings.backend == "replay" { settings.device.clear(); }
    validate(&settings)?;
    let file = path(directory, &settings.backend)?;
    let data = serde_json::to_vec_pretty(&Document { format: FORMAT.into(), version: 1, settings })?;
    if data.len() as u64 > MAX_BYTES { return Err(Error::Invalid("默认配置超过 512 KiB".into())); }
    std::fs::create_dir_all(directory)?;
    vna_formats::session::atomic_write(&file, |file| {
        use std::io::Write;
        file.write_all(&data)?;
        Ok(())
    })
}

pub fn load(directory: &Path, backend: Option<&str>) -> Result<Option<Settings>> {
    let file_path = match backend {
        Some(backend) => path(directory, backend)?,
        None => {
            let mut newest = None;
            for backend in BACKENDS {
                let file_path = path(directory, backend)?;
                let metadata = match file_path.metadata() {
                    Ok(metadata) => metadata,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(error) => return Err(error.into()),
                };
                let modified = metadata.modified()?;
                if newest.as_ref().map_or(true, |(time, _)| modified > *time) {
                    newest = Some((modified, file_path));
                }
            }
            let Some((_, file_path)) = newest else { return Ok(None); };
            file_path
        }
    };
    let file = match std::fs::File::open(&file_path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES { return Err(Error::Invalid("默认配置超过 512 KiB".into())); }
    let document: Document = serde_json::from_slice(&bytes)?;
    if document.format != FORMAT || document.version != 1
        || path(directory, &document.settings.backend)? != file_path {
        return Err(Error::Invalid("默认配置版本或所属后端不匹配".into()));
    }
    validate(&document.settings)?;
    Ok(Some(document.settings))
}

pub fn import_legacy(source: &Path, backend: String, device: String) -> Result<(Settings, Vec<String>)> {
    let legacy = vna_formats::legacy_vna::read_acquisition_settings(source)?;
    let mut display = Display {
        single_plot: legacy.display.single,
        visible_channels: legacy.session.ai_channels.iter().filter(|channel| channel.enabled)
            .map(|channel| channel.name.clone()).collect(),
        ..Display::default()
    };
    for (slot, panel) in legacy.display.panels.into_iter().enumerate() {
        let Some(panel) = panel else { continue; };
        if slot == 0 { display.top = panel.trace; } else { display.bottom = panel.trace; }
        let view = &mut display.views[slot];
        view.x_unit = panel.x_unit;
        view.xy_channel = panel.xy_channel;
        view.xy_x_mode = panel.xy_x_mode.unwrap_or(vna_core::traces::ValueMode::Real);
        view.fft_channel_plane = panel.trace == vna_core::traces::TraceKind::Fft && panel.xy_x_mode.is_some();
        view.log_axes = if view.fft_channel_plane || vna_core::traces::is_xy_plane(panel.trace, panel.value_mode.unwrap_or_default()) { [false; 2] }
            else { panel.log_axes };
        let convert = |ranges| crate::plot_interactions::map_axis_ranges(ranges, view.log_axes, crate::plot_interactions::to_axis);
        [view.x, view.y] = convert([panel.x, panel.y]).unwrap_or_default();
        view.history = panel.history.map(convert);
        view.channel_selection = panel.channels;
        view.value_mode = panel.value_mode;
        view.integration_index = Some(panel.integration_index);
        view.legacy_window_correction = panel.window_correction;
        view.legacy_display_units = panel.original_display_units;
    }
    let settings = Settings { backend, device, session: legacy.session, display };
    validate(&settings)?;
    Ok((settings, legacy.notices))
}
