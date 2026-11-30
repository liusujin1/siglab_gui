#![forbid(unsafe_code)]

pub fn main_trace_after_clear(width: i64, height: i64) -> Result<String, String> {
    let program = std::env::var_os("VNA_MAIN_TRACE_TEST").ok_or("VNA_MAIN_TRACE_TEST is unset")?;
    let output = std::process::Command::new(program)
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
    let prefix = format!("main_trace_after_clear_{width}x{height}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui main trace observation".into())
}
