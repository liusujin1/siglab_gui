#![forbid(unsafe_code)]

pub fn diagnostic_phase(width: i64, height: i64) -> Result<String, String> {
    let program =
        std::env::var_os("VNA_TRACE_PHASE_TEST").ok_or("VNA_TRACE_PHASE_TEST is unset")?;
    let output = std::process::Command::new(program)
        .args([
            "diagnostic_window_autoscales_constant_phase_from_full_resolution_data",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("diagnostic_phase_{width}x{height}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui diagnostic phase observation".into())
}
