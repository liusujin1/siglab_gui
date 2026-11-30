#![forbid(unsafe_code)]

pub fn empty_main_vertical_ticks(width: i64, height: i64) -> Result<String, String> {
    let executable = std::env::var_os("VNA_AXIS_TEST").ok_or("VNA_AXIS_TEST is unset")?;
    let output = std::process::Command::new(executable)
        .args([
            "reference_page_layouts_keep_plots_visible_at_both_sizes",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("empty_main_y_ticks_{width}x{height}@2=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui vertical axis labels".into())
}
