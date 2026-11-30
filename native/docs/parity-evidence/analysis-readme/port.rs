#![forbid(unsafe_code)]

pub fn readme_panel(width: i64, height: i64) -> Result<String, String> {
    let test = std::env::var_os("VNA_README_TEST").ok_or("VNA_README_TEST is unset")?;
    let output = std::process::Command::new(test)
        .args([
            "analysis_readme_wraps_and_copies_without_squeezing_the_plots",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("readme_panel_{width}x{height}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui readme observation".into())
}
