#![forbid(unsafe_code)]

pub fn analysis_navigation(step: i64) -> Result<String, String> {
    let program = std::env::var_os("VNA_ANALYSIS_NAVIGATION_TEST")
        .ok_or("VNA_ANALYSIS_NAVIGATION_TEST is unset")?;
    let output = std::process::Command::new(program)
        .args(["analysis_page_navigation_matches_qt", "--nocapture"])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    text.lines()
        .find_map(|line| line.strip_prefix("analysis_navigation="))
        .and_then(|indices| indices.split(',').nth(usize::try_from(step).ok()?))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui navigation observation".into())
}
