#![forbid(unsafe_code)]

pub fn archived_transfer(width: i64, height: i64, selection: String) -> Result<String, String> {
    let executable = std::env::var_os("VNA_AXIS_TEST").ok_or("VNA_AXIS_TEST is unset")?;
    let output = std::process::Command::new(executable)
        .args([
            "changing_main_trace_after_clear_replots_only_with_a_selected_channel",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("transfer_{selection}_{width}x{height}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui archived transfer report".into())
}
