#![forbid(unsafe_code)]

pub fn host_log_data_tip(case: i64) -> Result<String, String> {
    readout("host_log_data_tip", case)
}

pub fn host_log_cursor(case: i64) -> Result<String, String> {
    readout("host_log_cursor", case)
}

fn readout(function: &str, case: i64) -> Result<String, String> {
    let program =
        std::env::var_os("VNA_HOST_LOG_TIP_TEST").ok_or("VNA_HOST_LOG_TIP_TEST is unset")?;
    let key = format!("{function}_{case}");
    let output = std::process::Command::new(program)
        .args(["host_log_readouts_match_qt", "--nocapture"])
        .env("VNA_HOST_LOG_TIP_CASE", &key)
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("{key}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui log readout".into())
}
