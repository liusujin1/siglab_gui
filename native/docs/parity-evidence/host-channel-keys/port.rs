#![forbid(unsafe_code)]

pub fn host_channel_keys(extension: String) -> Result<String, String> {
    let program = std::env::var_os("VNA_HOST_FILE_WORKFLOW_TEST")
        .ok_or("VNA_HOST_FILE_WORKFLOW_TEST is unset")?;
    let output = std::process::Command::new(program)
        .args([
            "host_channel_keys_update_the_selected_plot_like_qt",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("host_channel_keys_{extension}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui host channel observation".into())
}
