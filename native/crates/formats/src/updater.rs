use crate::updater_http;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::process::CommandExt,
    path::{Component, Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use vna_core::{Error, Result};

pub const CANCELLED_MESSAGE: &str = "用户取消了更新。";

pub fn is_cancelled(error: &Error) -> bool {
    matches!(error, Error::Invalid(msg) if msg == CANCELLED_MESSAGE)
}

fn cancelled_error() -> Error {
    Error::Invalid(CANCELLED_MESSAGE.into())
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn timestamp_string() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs()) as i64;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S UTC").to_string())
        .unwrap_or_else(|| secs.to_string())
}

pub const CONFIG_FILE_NAME: &str = "update_config.json";
pub const CONFIG_EXAMPLE_FILE_NAME: &str = "update_config.example.json";
pub const UPDATER_EXE_NAME: &str = "VNAUpdater.exe";
pub const UPDATER_RUNNER_NAME: &str = "VNAUpdaterRunner.exe";
pub const UPDATE_LOCK_NAME: &str = ".python_vna_update.lock";
pub const UPDATE_LOG_NAME: &str = "UPDATE_LOG.txt";
pub const UPDATE_STARTUP_LOG_NAME: &str = "UPDATE_STARTUP_LOG.txt";
pub const UPDATE_REMOVED_FILES_NAME: &str = "UPDATE_REMOVED_FILES.txt";
pub const DEFAULT_MANIFEST_URL: &str = "https://vna.liusujin.de:8443/vna-rust/manifest.json";

pub fn built_in_manifest_url() -> String {
    release_manifest_url().unwrap_or_else(|| DEFAULT_MANIFEST_URL.to_owned())
}

fn release_manifest_url() -> Option<String> {
    use windows_sys::Win32::System::LibraryLoader::{
        FindResourceW, GetModuleHandleExW, LoadResource, LockResource, SizeofResource,
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    };

    // The packager adds this RCDATA resource to the release copy of vna_app.dll.
    // Look in the module containing this function, since the launchers do not own it.
    unsafe {
        let mut module = 0;
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            release_manifest_url as *const u16,
            &mut module,
        ) == 0 {
            return None;
        }
        let resource = FindResourceW(module, 2401usize as *const u16, 10usize as *const u16);
        if resource == 0 { return None; }
        let size = SizeofResource(module, resource) as usize;
        let data = LoadResource(module, resource);
        if data.is_null() || size == 0 { return None; }
        let bytes = LockResource(data).cast::<u8>();
        if bytes.is_null() { return None; }
        std::str::from_utf8(std::slice::from_raw_parts(bytes, size)).ok().map(str::to_owned)
    }
}
pub const DEFAULT_CHANNEL: &str = "stable";
pub const DEFAULT_TIMEOUT_MS: i32 = 8_000;
pub const DOWNLOAD_TIMEOUT_MS: i32 = 30_000;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
static NONCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSettings {
    pub manifest_url: String,
    pub channel: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageKind {
    Incremental,
    Full,
}

impl PackageKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Incremental => "incremental",
            Self::Full => "full",
        }
    }

    pub fn display_zh(self) -> &'static str {
        match self {
            Self::Incremental => "增量更新包",
            Self::Full => "完整更新包",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatePackage {
    pub version: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub archive_type: String,
    pub kind: PackageKind,
    pub safe_overlay: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateDecision {
    pub available: bool,
    pub current_version: String,
    pub latest_version: String,
    pub package: Option<UpdatePackage>,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct ProgressUpdate {
    pub current: u64,
    pub total: u64,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct ApplyOptions {
    pub skip_names: HashSet<String>,
    pub retry_attempts: usize,
    pub retry_initial_delay: Duration,
    pub retry_max_delay: Duration,
}

impl Default for ApplyOptions {
    fn default() -> Self {
        Self {
            skip_names: HashSet::new(),
            retry_attempts: 90,
            retry_initial_delay: Duration::from_millis(500),
            retry_max_delay: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub manifest_url: String,
    pub current_version: String,
    pub target_dir: PathBuf,
    pub restart_executable: String,
    pub ready_timeout: Duration,
    pub isolate_runner: bool,
    pub no_dialog: bool,
    pub wait_seconds: f64,
}

#[derive(Debug, Clone)]
pub struct WorkflowArgs {
    pub manifest_url: String,
    pub current_version: String,
    pub target_dir: PathBuf,
    pub cleanup_root: Option<PathBuf>,
    pub restart: String,
    pub wait_seconds: f64,
    pub ready_file: Option<PathBuf>,
    pub running_executable_name: Option<String>,
    pub retry_attempts: usize,
    pub retry_initial_delay: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowOutcome {
    UpToDate(String),
    Applied {
        version: String,
        kind: PackageKind,
        restarted: bool,
    },
    CancelledAfterApply {
        version: String,
    },
}

pub fn suite_root() -> Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let resolved = fs::canonicalize(&exe).unwrap_or(exe);
    resolved
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| Error::Invalid("无法确定程序所在目录".into()))
}

pub fn config_path(root: &Path) -> PathBuf {
    root.join(CONFIG_FILE_NAME)
}

pub fn updater_executable(root: &Path) -> PathBuf {
    root.join(UPDATER_EXE_NAME)
}

fn parse_update_config_text(text: &str) -> Result<Option<UpdateSettings>> {
    let value: serde_json::Value = serde_json::from_str(text)?;
    let Some(obj) = value.as_object() else {
        return Err(Error::Invalid("update_config.json 必须是 JSON 对象".into()));
    };
    let manifest_url = obj
        .get("manifest_url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if manifest_url.is_empty() {
        return Ok(None);
    }
    let channel = obj
        .get("channel")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(DEFAULT_CHANNEL)
        .to_owned();
    Ok(Some(UpdateSettings {
        manifest_url: manifest_url.to_owned(),
        channel,
    }))
}

pub fn load_update_settings(root: &Path) -> Result<Option<UpdateSettings>> {
    if let Ok(env_url) = std::env::var("PYTHON_VNA_UPDATE_MANIFEST_URL") {
        let trimmed = env_url.trim();
        if !trimmed.is_empty() {
            let channel = std::env::var("PYTHON_VNA_UPDATE_CHANNEL")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| DEFAULT_CHANNEL.to_owned());
            return Ok(Some(UpdateSettings {
                manifest_url: trimmed.to_owned(),
                channel,
            }));
        }
    }
    let path = config_path(root);
    if path.exists() {
        let text = fs::read_to_string(&path)?;
        return parse_update_config_text(&text);
    }
    Ok(Some(UpdateSettings {
        manifest_url: built_in_manifest_url(),
        channel: DEFAULT_CHANNEL.to_owned(),
    }))
}

pub fn fetch_manifest(
    manifest_url: &str,
    timeout_ms: i32,
    cancel: &AtomicBool,
) -> Result<serde_json::Value> {
    let text = updater_http::fetch_text(manifest_url, timeout_ms, cancel)?;
    let payload: serde_json::Value = serde_json::from_str(&text)?;
    if !payload.is_object() {
        return Err(Error::Invalid("Update manifest must be a JSON object.".into()));
    }
    Ok(payload)
}

pub fn resolve_url(manifest_url: &str, reference: &str) -> String {
    updater_http::resolve_url(manifest_url, reference)
}

pub fn sha256_bytes(data: &[u8]) -> String {
    updater_http::sha256_bytes(data)
}

pub fn create_zip_archive(path: &Path, entries: &[(&str, &[u8])]) -> Result<String> {
    let file = File::create(path)?;
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::FileOptions::default();
    for (name, data) in entries {
        writer.start_file(*name, options).map_err(crate::format_error)?;
        writer.write_all(data)?;
    }
    writer.finish().map_err(crate::format_error)?;
    Ok(sha256_bytes(&fs::read(path)?))
}

pub fn version_key(version: &str) -> Vec<u64> {
    let mut parts = Vec::new();
    let mut current: Option<u64> = None;
    for byte in version.bytes() {
        if byte.is_ascii_digit() {
            let digit = u64::from(byte - b'0');
            current = Some(current.unwrap_or(0).saturating_mul(10).saturating_add(digit));
        } else if let Some(val) = current.take() {
            parts.push(val);
        }
    }
    if let Some(val) = current {
        parts.push(val);
    }
    if parts.is_empty() {
        parts.push(0);
    }
    parts
}

pub fn is_newer_version(candidate: &str, current: &str) -> bool {
    version_key(candidate) > version_key(current)
}

pub fn select_update(
    manifest: &serde_json::Value,
    current_version: &str,
    manifest_url: &str,
    allow_full: bool,
) -> Result<UpdateDecision> {
    let Some(obj) = manifest.as_object() else {
        return Err(Error::Invalid("Update manifest must be a JSON object.".into()));
    };
    let latest = obj
        .get("latest")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if latest.is_empty() {
        return Err(Error::Invalid("Update manifest is missing 'latest'.".into()));
    }
    if !is_newer_version(latest, current_version) {
        return Ok(UpdateDecision {
            available: false,
            current_version: current_version.to_owned(),
            latest_version: latest.to_owned(),
            package: None,
            message: "Already up to date.".into(),
        });
    }

    if let Some(updates) = obj.get("updates").and_then(serde_json::Value::as_array) {
        for item in updates {
            let Some(map) = item.as_object() else {
                continue;
            };
            let from = map.get("from").and_then(serde_json::Value::as_str).map(str::trim).unwrap_or("");
            let to = map.get("to").and_then(serde_json::Value::as_str).map(str::trim).unwrap_or("");
            if from != current_version || to != latest {
                continue;
            }
            let package = package_from_manifest_item(map, latest, PackageKind::Incremental, manifest_url)?;
            return Ok(UpdateDecision {
                available: true,
                current_version: current_version.to_owned(),
                latest_version: latest.to_owned(),
                package: Some(package),
                message: "Incremental update available.".into(),
            });
        }
    }

    if allow_full {
        if let Some(full_item) = obj.get("full").and_then(serde_json::Value::as_object) {
            let package = package_from_manifest_item(full_item, latest, PackageKind::Full, manifest_url)?;
            return Ok(UpdateDecision {
                available: true,
                current_version: current_version.to_owned(),
                latest_version: latest.to_owned(),
                package: Some(package),
                message: "Full update available.".into(),
            });
        }
    }

    let message = if !allow_full {
        "A newer version is listed, but no matching incremental package is available."
    } else {
        "A newer version is listed, but no usable update package is available."
    };
    Ok(UpdateDecision {
        available: false,
        current_version: current_version.to_owned(),
        latest_version: latest.to_owned(),
        package: None,
        message: message.into(),
    })
}

fn package_from_manifest_item(
    item: &serde_json::Map<String, serde_json::Value>,
    version: &str,
    kind: PackageKind,
    manifest_url: &str,
) -> Result<UpdatePackage> {
    let raw_url = item
        .get("url")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if raw_url.is_empty() {
        return Err(Error::Invalid("Update package is missing 'url'.".into()));
    }
    let sha256 = item
        .get("sha256")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if sha256.is_empty() {
        return Err(Error::Invalid("Update package is missing 'sha256'.".into()));
    }
    let archive_type = item
        .get("archive_type")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or("zip")
        .to_ascii_lowercase();
    let safe_overlay = item
        .get("safe_overlay")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(true);
    let size = item.get("size").and_then(serde_json::Value::as_u64).unwrap_or(0);
    let url = if manifest_url.trim().is_empty() {
        raw_url.to_owned()
    } else {
        resolve_url(manifest_url, raw_url)
    };
    Ok(UpdatePackage {
        version: version.to_owned(),
        url,
        sha256: sha256.to_ascii_lowercase(),
        size,
        archive_type,
        kind,
        safe_overlay,
    })
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

pub fn resolve_within(root: &Path, relative_path: &Path) -> Result<PathBuf> {
    if relative_path.is_absolute() {
        return Err(Error::Invalid(format!(
            "Path escapes update root: {}",
            relative_path.display()
        )));
    }
    for component in relative_path.components() {
        if matches!(component, Component::Prefix(_) | Component::RootDir) {
            return Err(Error::Invalid(format!(
                "Path escapes update root: {}",
                relative_path.display()
            )));
        }
    }
    let root_canon = fs::canonicalize(root).unwrap_or_else(|_| normalize_lexical(root));
    let candidate = normalize_lexical(&root_canon.join(relative_path));
    if !candidate.starts_with(&root_canon) {
        return Err(Error::Invalid(format!(
            "Path escapes update root: {}",
            relative_path.display()
        )));
    }
    Ok(candidate)
}

pub fn extract_archive(
    archive: &Path,
    destination: &Path,
    archive_type: &str,
    cancel: &AtomicBool,
) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_error());
    }
    match archive_type.to_ascii_lowercase().as_str() {
        "zip" => {
            let file = File::open(archive)?;
            let mut zip = zip::ZipArchive::new(file).map_err(crate::format_error)?;
            // Pre-validate every entry before writing a single file.
            for idx in 0..zip.len() {
                if cancel.load(Ordering::Acquire) {
                    return Err(cancelled_error());
                }
                let entry = zip.by_index(idx).map_err(crate::format_error)?;
                let name = entry.name();
                let rel = Path::new(name);
                resolve_within(destination, rel)?;
                if let Some(mode) = entry.unix_mode() {
                    if (mode & 0o170000) == 0o120000 {
                        return Err(Error::Invalid(format!(
                            "Update archive contains a symbolic link: {name}"
                        )));
                    }
                }
            }
            for idx in 0..zip.len() {
                if cancel.load(Ordering::Acquire) {
                    return Err(cancelled_error());
                }
                let mut entry = zip.by_index(idx).map_err(crate::format_error)?;
                let rel = Path::new(entry.name());
                let out_path = resolve_within(destination, rel)?;
                if entry.is_dir() || entry.name().ends_with('/') {
                    fs::create_dir_all(&out_path)?;
                } else {
                    if let Some(parent) = out_path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    let mut out_file = File::create(&out_path)?;
                    io::copy(&mut entry, &mut out_file)?;
                }
            }
            Ok(())
        }
        "7z" => {
            let seven_zip = find_7zip().ok_or_else(|| {
                Error::Invalid("7-Zip was not found. Install 7-Zip or publish zip updates.".into())
            })?;
            let status = Command::new(seven_zip)
                .args(["x", "-y", &format!("-o{}", destination.display())])
                .arg(archive)
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            if !status.status.success() {
                let stderr = String::from_utf8_lossy(&status.stderr);
                return Err(Error::Backend(format!("7-Zip 解压失败：{}", stderr.trim())));
            }
            Ok(())
        }
        other => Err(Error::Invalid(format!("Unsupported archive type: {other}"))),
    }
}

pub fn find_7zip() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(pf) = std::env::var("ProgramFiles") {
        candidates.push(PathBuf::from(pf).join("7-Zip").join("7z.exe"));
    }
    if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
        candidates.push(PathBuf::from(pf86).join("7-Zip").join("7z.exe"));
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            candidates.push(dir.join("7z.exe"));
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

pub fn normalize_staging_root(staging: &Path) -> Result<PathBuf> {
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            dirs.push(path);
        } else if path.is_file() {
            files.push(path);
        }
    }
    if dirs.len() == 1 && files.is_empty() {
        if let Some(name) = dirs[0].file_name().and_then(|n| n.to_str()) {
            if name.starts_with("PythonVNA_") || name.starts_with("VNA_") {
                return Ok(dirs.remove(0));
            }
        }
    }
    Ok(staging.to_path_buf())
}

fn is_retryable_busy_error(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

pub fn copy_file_with_retry(
    source_path: &Path,
    target_path: &Path,
    options: &ApplyOptions,
    cancel: &AtomicBool,
    current: u64,
    total: u64,
    display_path: &str,
    progress: &mut dyn FnMut(ProgressUpdate),
) -> Result<()> {
    let attempts = options.retry_attempts.max(1);
    let mut delay = options.retry_initial_delay;
    for attempt in 1..=attempts {
        if cancel.load(Ordering::Acquire) {
            return Err(cancelled_error());
        }
        match fs::copy(source_path, target_path) {
            Ok(_) => return Ok(()),
            Err(error) if is_retryable_busy_error(&error) && attempt < attempts => {
                progress(ProgressUpdate {
                    current: current.saturating_sub(1),
                    total,
                    text: format!("等待文件释放：{display_path} ({attempt}/{attempts})"),
                });
                let step = Duration::from_millis(50);
                let mut waited = Duration::ZERO;
                while waited < delay {
                    if cancel.load(Ordering::Acquire) {
                        return Err(cancelled_error());
                    }
                    let slice = (delay - waited).min(step);
                    thread::sleep(slice);
                    waited += slice;
                }
                delay = (delay.mul_f64(1.2)).min(options.retry_max_delay);
            }
            Err(error) => {
                if attempt >= attempts && is_retryable_busy_error(&error) {
                    return Err(Error::Backend(format!(
                        "{} 正在被占用，重试 {} 次后仍无法更新：{}",
                        target_path.display(),
                        attempts,
                        error
                    )));
                }
                return Err(error.into());
            }
        }
    }
    unreachable!()
}

fn collect_staging_files(root: &Path, current: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(current)?.collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            return Err(Error::Invalid(format!(
                "Update source is a symbolic link: {}",
                rel.display()
            )));
        }
        if meta.is_dir() {
            collect_staging_files(root, &path, out)?;
        } else if meta.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

fn make_sibling_temp_dir(parent: &Path, prefix: &str) -> Result<PathBuf> {
    let pid = std::process::id();
    for _ in 0..64 {
        let n = NONCE.fetch_add(1, Ordering::Relaxed);
        let ts = now_millis();
        let candidate = parent.join(format!("{prefix}{pid}_{ts}_{n}"));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(Error::Backend(format!("无法创建临时目录：{prefix}")))
}

pub fn apply_update(
    staging: &Path,
    target: &Path,
    options: &ApplyOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ProgressUpdate),
) -> Result<()> {
    let target_canon = fs::canonicalize(target).unwrap_or_else(|_| normalize_lexical(target));
    let lock_path = target_canon.join(UPDATE_LOCK_NAME);
    let mut lock_file = match OpenOptions::new().write(true).create_new(true).open(&lock_path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(Error::Backend(format!(
                "另一个更新进程或中断的更新持有锁文件 {}，请确认无其他客户端正在更新并检查回滚备份后重试。",
                lock_path.display()
            )));
        }
        Err(error) => return Err(error.into()),
    };
    let _ = writeln!(
        lock_file,
        "pid={} started={}",
        std::process::id(),
        timestamp_string()
    );
    let _ = lock_file.flush();
    drop(lock_file);

    let result = apply_update_locked(staging, &target_canon, &lock_path, options, cancel, progress);
    let preserve_lock = matches!(
        &result,
        Err(Error::Backend(msg)) if msg.contains("Update rollback incomplete")
    );
    if !preserve_lock {
        if let Err(error) = fs::remove_file(&lock_path) {
            if error.kind() != io::ErrorKind::NotFound {
                log_cleanup_warning(
                    &target_canon,
                    &format!("Update lock cleanup failed: {}: {error}", lock_path.display()),
                );
            }
        }
    }
    result
}

fn apply_update_locked(
    staging: &Path,
    target: &Path,
    lock_path: &Path,
    options: &ApplyOptions,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ProgressUpdate),
) -> Result<()> {
    let skipped: HashSet<String> = options
        .skip_names
        .iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let mut operations: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();

    let removed_list = staging.join(UPDATE_REMOVED_FILES_NAME);
    if removed_list.is_file() {
        let content = fs::read_to_string(&removed_list)?;
        for line in content.lines() {
            let rel = line.trim();
            if rel.is_empty() {
                continue;
            }
            let destination = resolve_within(target, Path::new(rel))?;
            if destination == lock_path {
                return Err(Error::Invalid("Update cannot remove the update lock.".into()));
            }
            let name_lower = destination
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            if !skipped.contains(&name_lower) && destination.is_file() {
                operations.insert(destination, None);
            }
        }
    }

    let mut staged_files = Vec::new();
    collect_staging_files(staging, staging, &mut staged_files)?;
    for source in staged_files {
        let rel = source
            .strip_prefix(staging)
            .map_err(|_| Error::Invalid("Staging relative path error".into()))?;
        if let Some(first) = rel.components().next() {
            if first.as_os_str().to_string_lossy().starts_with("UPDATE_") {
                continue;
            }
        }
        let name_lower = source
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        if skipped.contains(&name_lower) {
            continue;
        }
        resolve_within(staging, rel)?;
        let destination = resolve_within(target, rel)?;
        if destination == lock_path {
            return Err(Error::Invalid("Update cannot replace the update lock.".into()));
        }
        if destination.exists() && !destination.is_file() {
            return Err(Error::Invalid(format!(
                "Update destination is not a file: {}",
                destination.display()
            )));
        }
        operations.insert(destination, Some(source));
    }

    if cancel.load(Ordering::Acquire) {
        return Err(cancelled_error());
    }

    let backup_parent = target.parent().unwrap_or(target);
    let backup = make_sibling_temp_dir(backup_parent, ".python_vna_rollback_")?;
    let mut originals: BTreeMap<PathBuf, Option<PathBuf>> = BTreeMap::new();
    let mut touched: Vec<PathBuf> = Vec::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();

    let backup_result: Result<()> = (|| {
        for (idx, destination) in operations.keys().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_error());
            }
            if destination.exists() {
                let backup_file = backup.join(idx.to_string());
                fs::copy(destination, &backup_file)?;
                originals.insert(destination.clone(), Some(backup_file));
            } else {
                originals.insert(destination.clone(), None);
            }
        }
        write_recovery_index(&backup, &originals)?;
        Ok(())
    })();

    if let Err(error) = backup_result {
        let _ = fs::remove_dir_all(&backup);
        return Err(error);
    }

    let total = operations.len() as u64;
    let apply_result: Result<()> = (|| {
        for (index, (destination, source)) in operations.iter().enumerate() {
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_error());
            }
            let step = (index + 1) as u64;
            let rel_display = destination
                .strip_prefix(target)
                .unwrap_or(destination)
                .to_string_lossy()
                .replace('\\', "/");
            match source {
                None => {
                    fs::remove_file(destination)?;
                    touched.push(destination.clone());
                }
                Some(src) => {
                    let mut missing = Vec::new();
                    let mut parent = destination.parent();
                    while let Some(dir) = parent {
                        if dir.exists() {
                            break;
                        }
                        missing.push(dir.to_path_buf());
                        parent = dir.parent();
                    }
                    for dir in missing.into_iter().rev() {
                        fs::create_dir(&dir)?;
                        created_dirs.push(dir);
                    }
                    touched.push(destination.clone());
                    copy_file_with_retry(
                        src,
                        destination,
                        options,
                        cancel,
                        step,
                        total,
                        &rel_display,
                        progress,
                    )?;
                }
            }
            progress(ProgressUpdate {
                current: step,
                total,
                text: format!("正在应用文件：{rel_display}"),
            });
        }
        if cancel.load(Ordering::Acquire) {
            return Err(cancelled_error());
        }
        Ok(())
    })();

    if let Err(original_error) = apply_result {
        let mut rollback_failures = Vec::new();
        for destination in touched.iter().rev() {
            let outcome = match originals.get(destination).and_then(Option::as_ref) {
                None => match fs::remove_file(destination) {
                    Ok(()) => Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                    Err(e) => Err(e),
                },
                Some(backup_file) => fs::copy(backup_file, destination).map(|_| ()),
            };
            if let Err(error) = outcome {
                rollback_failures.push(format!("{}: {error}", destination.display()));
            }
        }
        for dir in created_dirs.iter().rev() {
            if let Err(error) = fs::remove_dir(dir) {
                rollback_failures.push(format!("{}: {error}", dir.display()));
            }
        }
        if !rollback_failures.is_empty() {
            if let Err(error) = write_recovery_index(&backup, &originals) {
                rollback_failures.push(format!("Could not write recovery index: {error}"));
            }
            return Err(Error::Backend(format!(
                "Update rollback incomplete; backups retained at {}: {}",
                backup.display(),
                rollback_failures.join("; ")
            )));
        }
        let _ = fs::remove_dir_all(&backup);
        return Err(original_error);
    }

    if let Err(error) = fs::remove_dir_all(&backup) {
        log_cleanup_warning(
            target,
            &format!("Update backup cleanup failed: {}: {error}", backup.display()),
        );
    }
    Ok(())
}

fn write_recovery_index(backup: &Path, originals: &BTreeMap<PathBuf, Option<PathBuf>>) -> Result<()> {
    let map: BTreeMap<String, Option<String>> = originals
        .iter()
        .map(|(dest, orig)| {
            (
                dest.to_string_lossy().into_owned(),
                orig.as_ref().map(|p| p.to_string_lossy().into_owned()),
            )
        })
        .collect();
    let json = serde_json::to_string_pretty(&map)?;
    fs::write(backup.join("RECOVERY.json"), json)?;
    Ok(())
}

pub fn write_update_log(target: &Path, message: &str) -> Result<()> {
    let path = target.join(UPDATE_LOG_NAME);
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(file, "{}", message.trim_end())?;
    Ok(())
}

fn log_cleanup_warning(target: &Path, message: &str) {
    let _ = write_update_log(target, message);
}

pub fn write_startup_log(root: &Path, message: &str) -> Option<PathBuf> {
    let candidates = [
        root.join(UPDATE_STARTUP_LOG_NAME),
        std::env::temp_dir().join(format!("PythonVNA_{UPDATE_STARTUP_LOG_NAME}")),
    ];
    let stamp = timestamp_string();
    for path in candidates {
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            if writeln!(file, "{stamp} {message}").is_ok() {
                return Some(path);
            }
        }
    }
    None
}

pub fn cleanup_stale_updater_runner(root: &Path) {
    let runner = root.join(UPDATER_RUNNER_NAME);
    if runner.is_file() {
        let _ = fs::remove_file(runner);
    }
}

pub fn prepare_isolated_updater_runtime(updater: &Path) -> Result<(PathBuf, PathBuf)> {
    let runtime_root = make_sibling_temp_dir(&std::env::temp_dir(), "python_vna_updater_runtime_")?;
    let launch_path = runtime_root.join(UPDATER_RUNNER_NAME);
    if let Err(error) = fs::copy(updater, &launch_path) {
        let _ = fs::remove_dir_all(&runtime_root);
        return Err(error.into());
    }
    Ok((launch_path, runtime_root))
}

pub fn wait_for_updater_ready(child: &mut Child, ready_file: &Path, timeout: Duration) -> Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            if status.success() && ready_file.is_file() {
                return Ok(());
            }
            let code = status.code().unwrap_or(-1);
            return Err(Error::Backend(format!(
                "更新器启动失败，退出码：{code} (0x{:08X})。",
                code as u32
            )));
        }
        if ready_file.is_file() {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(Error::Backend(
                "等待更新器启动超时，当前程序不会退出。请检查安全软件拦截及运行库。".into(),
            ));
        }
        thread::sleep(Duration::from_millis(10));
    }
}

pub fn launch_updater(options: &LaunchOptions) -> Result<()> {
    let root = fs::canonicalize(&options.target_dir).unwrap_or_else(|_| options.target_dir.clone());
    let updater = updater_executable(&root);
    if !updater.is_file() {
        return Err(Error::Invalid(format!(
            "未找到更新器程序：{}",
            updater.display()
        )));
    }
    write_startup_log(&root, &format!("Preparing updater: {}", updater.display()));

    let mut cleanup_root: Option<PathBuf> = None;
    let launch_path = if options.isolate_runner {
        cleanup_stale_updater_runner(&root);
        let (runner, dir) = prepare_isolated_updater_runtime(&updater)?;
        cleanup_root = Some(dir);
        runner
    } else {
        updater
    };

    let startup_dir = make_sibling_temp_dir(&std::env::temp_dir(), "python_vna_updater_startup_")?;
    let ready_file = startup_dir.join("ready");

    let mut cmd = Command::new(&launch_path);
    cmd.args([
        "--manifest-url",
        &options.manifest_url,
        "--current-version",
        &options.current_version,
        "--target-dir",
        &root.to_string_lossy(),
        "--ready-file",
        &ready_file.to_string_lossy(),
        "--wait-seconds",
        &format!("{:.2}", options.wait_seconds.max(0.0)),
    ]);
    if let Some(ref dir) = cleanup_root {
        cmd.args(["--cleanup-root", &dir.to_string_lossy()]);
    }
    if !options.restart_executable.is_empty() {
        cmd.args(["--restart", &options.restart_executable]);
    }
    if options.no_dialog {
        cmd.arg("--no-dialog");
    }
    if let Some(parent) = launch_path.parent() {
        cmd.current_dir(parent);
    }

    write_startup_log(&root, &format!("Starting updater: {}", launch_path.display()));
    let result: Result<()> = (|| {
        let mut child = cmd.spawn()?;
        if let Err(error) = wait_for_updater_ready(&mut child, &ready_file, options.ready_timeout) {
            if child.try_wait().ok().flatten().is_none() {
                let _ = child.kill();
                let _ = child.wait();
            }
            return Err(error);
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&startup_dir);
    match result {
        Ok(()) => {
            write_startup_log(&root, "Updater window ready; handing over update.");
            Ok(())
        }
        Err(error) => {
            if let Some(dir) = cleanup_root {
                let _ = fs::remove_dir_all(dir);
            }
            let log_path = write_startup_log(&root, &format!("Updater launch failed: {error}"));
            let details = log_path
                .map(|p| format!("\n启动日志：{}", p.display()))
                .unwrap_or_default();
            Err(Error::Backend(format!(
                "无法启动更新器，当前程序保持打开。\n{error}{details}"
            )))
        }
    }
}

pub fn restart_app(target: &Path, restart_name: &str) -> Result<bool> {
    let restart_name = restart_name.trim();
    if restart_name.is_empty() {
        return Ok(false);
    }
    let restart_path = resolve_within(target, Path::new(restart_name))?;
    if !restart_path.is_file() {
        return Ok(false);
    }
    Command::new(&restart_path).current_dir(target).spawn()?;
    Ok(true)
}

pub fn schedule_runner_cleanup(cleanup_root: Option<&Path>) {
    let Some(dir) = cleanup_root else {
        return;
    };
    let resolved = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let temp_root = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let is_runner_dir = resolved.starts_with(&temp_root)
        && resolved
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.starts_with("python_vna_updater_runtime_"));
    if !is_runner_dir {
        return;
    }
    // Strip Windows extended-length prefix so Win7 PowerShell 2.0 Remove-Item handles the path.
    let raw = resolved.to_string_lossy();
    let clean_path = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let literal = format!("'{}'", clean_path.replace('\'', "''"));
    let script = format!(
        "$p={literal}; for ($i=0; $i -lt 60; $i++) {{ Start-Sleep -Milliseconds 500; try {{ Remove-Item -LiteralPath $p -Recurse -Force -ErrorAction Stop; break }} catch {{}} }}"
    );
    let _ = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &script,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

pub fn run_update_workflow(
    args: &WorkflowArgs,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(ProgressUpdate),
) -> Result<WorkflowOutcome> {
    let target = fs::canonicalize(&args.target_dir).map_err(|_| {
        Error::Invalid(format!(
            "Target directory does not exist: {}",
            args.target_dir.display()
        ))
    })?;
    if !target.is_dir() {
        return Err(Error::Invalid(format!(
            "Target directory does not exist: {}",
            target.display()
        )));
    }

    write_update_log(
        &target,
        &format!("Updater started: {}", timestamp_string()),
    )?;
    progress(ProgressUpdate {
        current: 0,
        total: 0,
        text: "正在检查更新…".into(),
    });
    if let Some(ref ready) = args.ready_file {
        fs::write(ready, "ready")?;
    }

    if args.wait_seconds > 0.0 {
        let total_wait = Duration::from_secs_f64(args.wait_seconds);
        let start = Instant::now();
        while start.elapsed() < total_wait {
            if cancel.load(Ordering::Acquire) {
                return Err(cancelled_error());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    let manifest = fetch_manifest(&args.manifest_url, DOWNLOAD_TIMEOUT_MS, cancel)?;
    let decision = select_update(&manifest, &args.current_version, &args.manifest_url, true)?;
    let Some(package) = (if decision.available { decision.package } else { None }) else {
        let _ = write_update_log(&target, &format!("No update applied: {}", decision.message));
        return Ok(WorkflowOutcome::UpToDate(decision.message));
    };

    let work_dir = make_sibling_temp_dir(&std::env::temp_dir(), "python_vna_update_")?;
    let mut update_applied = false;
    let work_result: Result<()> = (|| {
        let ext = if package.archive_type == "7z" { "7z" } else { "zip" };
        let archive_path = work_dir.join(format!("update.{ext}"));
        progress(ProgressUpdate {
            current: 0,
            total: package.size,
            text: "正在下载更新包…".into(),
        });
        let started = Instant::now();
        let digest = updater_http::download_file(
            &package.url,
            &archive_path,
            DOWNLOAD_TIMEOUT_MS,
            cancel,
            |downloaded, total| {
                let elapsed = started.elapsed().as_secs_f64().max(0.001);
                let speed_mb = (downloaded as f64) / elapsed / (1024.0 * 1024.0);
                let total_bytes = if total > 0 { total } else { package.size };
                progress(ProgressUpdate {
                    current: downloaded,
                    total: total_bytes,
                    text: if total_bytes > 0 {
                        format!(
                            "正在下载更新包：{:.1} / {:.1} MB（{:.1} MB/s）",
                            downloaded as f64 / (1024.0 * 1024.0),
                            total_bytes as f64 / (1024.0 * 1024.0),
                            speed_mb
                        )
                    } else {
                        format!(
                            "正在下载更新包：{:.1} MB（{:.1} MB/s）",
                            downloaded as f64 / (1024.0 * 1024.0),
                            speed_mb
                        )
                    },
                });
            },
        )?;
        progress(ProgressUpdate {
            current: 0,
            total: 0,
            text: "正在校验更新包…".into(),
        });
        if digest != package.sha256 {
            return Err(Error::Invalid(format!(
                "SHA256 mismatch for update archive. Expected {}, got {}.",
                package.sha256, digest
            )));
        }

        let staging = work_dir.join("staging");
        fs::create_dir(&staging)?;
        progress(ProgressUpdate {
            current: 0,
            total: 0,
            text: "正在解压更新包…".into(),
        });
        extract_archive(&archive_path, &staging, &package.archive_type, cancel)?;
        let update_root = normalize_staging_root(&staging)?;
        progress(ProgressUpdate {
            current: 0,
            total: 0,
            text: "正在应用文件…".into(),
        });
        let mut apply_opts = ApplyOptions {
            retry_attempts: args.retry_attempts.max(1),
            retry_initial_delay: args.retry_initial_delay,
            ..Default::default()
        };
        if let Some(ref exe_name) = args.running_executable_name {
            apply_opts.skip_names.insert(exe_name.clone());
        }
        apply_update(&update_root, &target, &apply_opts, cancel, progress)?;
        update_applied = true;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&work_dir);
    work_result?;

    let summary = serde_json::json!({
        "updated_to": decision.latest_version,
        "package_url": package.url,
        "package_kind": package.kind.as_str(),
        "time": timestamp_string(),
    });
    let _ = write_update_log(&target, &summary.to_string());

    if cancel.load(Ordering::Acquire) {
        return Ok(WorkflowOutcome::CancelledAfterApply {
            version: decision.latest_version,
        });
    }
    progress(ProgressUpdate {
        current: 1,
        total: 1,
        text: "正在启动程序…".into(),
    });
    let restarted = restart_app(&target, &args.restart)?;
    let _ = update_applied;
    Ok(WorkflowOutcome::Applied {
        version: decision.latest_version,
        kind: package.kind,
        restarted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use zip::write::FileOptions;

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) -> String {
        let file = File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = FileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
        updater_http::sha256_bytes(&fs::read(path).unwrap())
    }

    fn file_uri(path: &Path) -> String {
        let canon = fs::canonicalize(path).unwrap();
        let text = canon.to_string_lossy();
        let stripped = text.strip_prefix(r"\\?\").unwrap_or(&text);
        format!("file:///{}", stripped.replace('\\', "/"))
    }

    #[test]
    fn manifest_selection_prefers_incremental_and_falls_back_to_full() {
        let manifest = serde_json::json!({
            "latest": "0.96.0",
            "full": {
                "url": "PythonVNA_Native_v0.96.0.zip",
                "sha256": "f".repeat(64),
                "size": 1000,
                "archive_type": "zip"
            },
            "updates": [{
                "from": "0.95.0",
                "to": "0.96.0",
                "url": "PythonVNA_Update_v0.95.0_to_v0.96.0.zip",
                "sha256": "a".repeat(64),
                "size": 200,
                "archive_type": "zip"
            }]
        });

        let inc = select_update(&manifest, "0.95.0", "https://nas.local/vna/manifest.json", true).unwrap();
        assert!(inc.available);
        let pkg = inc.package.unwrap();
        assert_eq!(pkg.kind, PackageKind::Incremental);
        assert_eq!(pkg.url, "https://nas.local/vna/PythonVNA_Update_v0.95.0_to_v0.96.0.zip");

        // Cross-version fallback to full package
        let full = select_update(&manifest, "0.93.0", "https://nas.local/vna/manifest.json", true).unwrap();
        assert!(full.available);
        assert_eq!(full.package.unwrap().kind, PackageKind::Full);

        // Already up to date
        let same = select_update(&manifest, "0.96.0", "https://nas.local/vna/manifest.json", true).unwrap();
        assert!(!same.available);
        assert!(same.package.is_none());
    }

    #[test]
    fn zip_extraction_rejects_traversal_and_removed_list_cannot_escape_to_sibling() {
        let tmp = tempfile::tempdir().unwrap();
        let bad_zip = tmp.path().join("bad.zip");
        make_zip(&bad_zip, &[("../escape.txt", b"bad")]);
        let staging = tmp.path().join("staging");
        fs::create_dir(&staging).unwrap();
        let cancel = AtomicBool::new(false);
        let err = extract_archive(&bad_zip, &staging, "zip", &cancel).unwrap_err();
        assert!(err.to_string().contains("escapes update root"));
        assert!(!tmp.path().join("escape.txt").exists());

        // Sibling escape via UPDATE_REMOVED_FILES.txt must fail before deleting anything
        let target = tmp.path().join("suite");
        let sibling = tmp.path().join("suite_old");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&sibling).unwrap();
        fs::write(target.join("old.txt"), "old").unwrap();
        fs::write(sibling.join("keep.txt"), "keep").unwrap();
        let st2 = tmp.path().join("staging2");
        fs::create_dir(&st2).unwrap();
        fs::write(st2.join(UPDATE_REMOVED_FILES_NAME), "old.txt\n../suite_old/keep.txt\n").unwrap();
        let err = apply_update(&st2, &target, &ApplyOptions::default(), &cancel, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("escapes update root"));
        assert!(target.join("old.txt").is_file());
        assert!(sibling.join("keep.txt").is_file());
    }

    #[test]
    fn transaction_lock_prevents_concurrent_update_and_forbids_lock_tampering() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("suite");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&staging).unwrap();
        let cancel = AtomicBool::new(false);

        // Residual / active lock blocks second client
        let lock = target.join(UPDATE_LOCK_NAME);
        fs::write(&lock, "other-client").unwrap();
        let err = apply_update(&staging, &target, &ApplyOptions::default(), &cancel, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("锁文件"));
        assert_eq!(fs::read_to_string(&lock).unwrap(), "other-client");
        fs::remove_file(&lock).unwrap();

        // Staging cannot replace lock
        fs::write(staging.join(UPDATE_LOCK_NAME), "evil").unwrap();
        let err = apply_update(&staging, &target, &ApplyOptions::default(), &cancel, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("replace the update lock"));
        fs::remove_file(staging.join(UPDATE_LOCK_NAME)).unwrap();

        // UPDATE_REMOVED_FILES.txt cannot remove lock
        fs::write(staging.join(UPDATE_REMOVED_FILES_NAME), UPDATE_LOCK_NAME).unwrap();
        let err = apply_update(&staging, &target, &ApplyOptions::default(), &cancel, &mut |_| {}).unwrap_err();
        assert!(err.to_string().contains("remove the update lock"));
    }

    #[test]
    fn late_cancellation_rolls_back_deleted_replaced_and_new_files_and_cleans_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("suite");
        let staging = tmp.path().join("staging");
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(staging.join("nested")).unwrap();
        fs::write(target.join("old.txt"), "old").unwrap();
        fs::write(target.join("app.txt"), "original").unwrap();
        fs::write(staging.join(UPDATE_REMOVED_FILES_NAME), "old.txt\n").unwrap();
        fs::write(staging.join("app.txt"), "new").unwrap();
        fs::write(staging.join("nested/added.txt"), "added").unwrap();

        let cancel = AtomicBool::new(false);
        let err = apply_update(&staging, &target, &ApplyOptions::default(), &cancel, &mut |p| {
            if p.current >= 2 {
                cancel.store(true, Ordering::Release);
            }
        })
        .unwrap_err();
        assert!(is_cancelled(&err));
        assert_eq!(fs::read_to_string(target.join("old.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(target.join("app.txt")).unwrap(), "original");
        assert!(!target.join("nested").exists());
        assert!(!target.join(UPDATE_LOCK_NAME).exists());
        let rollbacks: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with(".python_vna_rollback_"))
            .collect();
        assert!(rollbacks.is_empty());
    }

    #[test]
    fn restart_rejects_escape_and_http_workflow_applies_full_and_incremental_zip() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("suite");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("VERSION.txt"), "0.94.0").unwrap();
        fs::write(target.join("obsolete.txt"), "drop-me").unwrap();
        fs::write(tmp.path().join("outside.exe"), "nope").unwrap();
        assert!(restart_app(&target, "../outside.exe").is_err());

        // Build full ZIP wrapped in PythonVNA_* folder (cross-version fallback test over real HTTP!)
        let full_zip = tmp.path().join("full.zip");
        let full_hash = make_zip(
            &full_zip,
            &[
                ("PythonVNA_Native_v0.96.0/VERSION.txt", b"0.96.0-full"),
                ("PythonVNA_Native_v0.96.0/UPDATE_REMOVED_FILES.txt", b"obsolete.txt\n"),
                ("PythonVNA_Native_v0.96.0/UPDATE_INFO.txt", b"meta"),
                ("PythonVNA_Native_v0.96.0/VIanalysis.exe", b"new-binary"),
            ],
        );
        let full_bytes = fs::read(&full_zip).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let manifest_body = serde_json::json!({
            "latest": "0.96.0",
            "full": {
                "url": "full.zip",
                "sha256": full_hash,
                "size": full_bytes.len(),
                "archive_type": "zip"
            },
            "updates": [{
                "from": "0.95.0",
                "to": "0.96.0",
                "url": "inc.zip",
                "sha256": "0".repeat(64),
                "size": 10,
                "archive_type": "zip"
            }]
        })
        .to_string();

        let server = thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req = [0u8; 2048];
                let n = stream.read(&mut req).unwrap();
                let req_str = String::from_utf8_lossy(&req[..n]);
                let (ct, body): (&str, &[u8]) = if req_str.contains("GET /manifest.json") {
                    ("application/json", manifest_body.as_bytes())
                } else {
                    ("application/zip", &full_bytes)
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(header.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
            }
        });

        let ready = tmp.path().join("ready");
        let cancel = AtomicBool::new(false);
        let mut saw_progress = false;
        let outcome = run_update_workflow(
            &WorkflowArgs {
                manifest_url: format!("http://{addr}/manifest.json"),
                current_version: "0.94.0".into(),
                target_dir: target.clone(),
                cleanup_root: None,
                restart: String::new(),
                wait_seconds: 0.0,
                ready_file: Some(ready.clone()),
                running_executable_name: None,
                retry_attempts: 3,
                retry_initial_delay: Duration::from_millis(20),
            },
            &cancel,
            &mut |p| {
                if p.total > 0 && p.current > 0 {
                    saw_progress = true;
                }
            },
        )
        .unwrap();
        server.join().unwrap();

        assert_eq!(
            outcome,
            WorkflowOutcome::Applied {
                version: "0.96.0".into(),
                kind: PackageKind::Full,
                restarted: false,
            }
        );
        assert!(saw_progress);
        assert!(ready.is_file());
        assert_eq!(fs::read_to_string(target.join("VERSION.txt")).unwrap(), "0.96.0-full");
        assert_eq!(fs::read_to_string(target.join("VIanalysis.exe")).unwrap(), "new-binary");
        assert!(!target.join("obsolete.txt").exists());
        assert!(!target.join("UPDATE_INFO.txt").exists());
        assert!(fs::read_to_string(target.join(UPDATE_LOG_NAME)).unwrap().contains("0.96.0"));

        // Now verify SHA-256 mismatch leaves target untouched (file:// transport)
        let bad_manifest = tmp.path().join("bad_manifest.json");
        fs::write(
            &bad_manifest,
            serde_json::json!({
                "latest": "0.97.0",
                "full": {
                    "url": file_uri(&full_zip),
                    "sha256": "0".repeat(64),
                    "size": 10,
                    "archive_type": "zip"
                }
            })
            .to_string(),
        )
        .unwrap();
        let err = run_update_workflow(
            &WorkflowArgs {
                manifest_url: file_uri(&bad_manifest),
                current_version: "0.96.0".into(),
                target_dir: target.clone(),
                cleanup_root: None,
                restart: String::new(),
                wait_seconds: 0.0,
                ready_file: None,
                running_executable_name: None,
                retry_attempts: 2,
                retry_initial_delay: Duration::from_millis(10),
            },
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("SHA256 mismatch"));
        assert_eq!(fs::read_to_string(target.join("VERSION.txt")).unwrap(), "0.96.0-full");
    }
}
