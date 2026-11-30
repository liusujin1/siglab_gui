#![forbid(unsafe_code)]

pub fn time_pair(width: i64, height: i64) -> Result<String, String> {
    let executable = std::env::var_os("VNA_AXIS_TEST").ok_or("VNA_AXIS_TEST is unset")?;
    let output = std::process::Command::new(executable)
        .args([
            "main_time_pair_transfer_matches_reference_at_both_sizes",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("time_pair_{width}x{height}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui time-pair transfer report".into())
}
