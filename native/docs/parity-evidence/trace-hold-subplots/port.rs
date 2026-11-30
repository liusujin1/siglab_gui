#![forbid(unsafe_code)]

pub fn trace_hold(width: i64, height: i64) -> Result<String, String> {
    let program = std::env::var_os("VNA_TRACE_HOLD_TEST").ok_or("VNA_TRACE_HOLD_TEST is unset")?;
    let output = std::process::Command::new(program)
        .args([
            "trace_tab_switch_resets_hold_when_the_destination_uses_subplots",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("trace_hold_{width}x{height}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui hold observation".into())
}
