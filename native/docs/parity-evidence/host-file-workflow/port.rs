//! The Rust port of `reference.py`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

#![forbid(unsafe_code)]

/// Port of `host_file_workflow` (`reference.py:11`).
pub fn host_file_workflow(case: i64) -> Result<String, String> {
    let program = std::env::var_os("VNA_HOST_FILE_WORKFLOW_TEST")
        .ok_or("VNA_HOST_FILE_WORKFLOW_TEST is unset")?;
    let output = std::process::Command::new(program)
        .args(["host_file_workflow_matches_qt", "--nocapture"])
        .env("VNA_HOST_FILE_WORKFLOW_CASE", case.to_string())
        .output()
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8(output.stdout).map_err(|error| error.to_string())?;
    if !output.status.success() {
        return Err(text);
    }
    let prefix = format!("host_file_workflow_{case}=");
    text.lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::to_owned)
        .ok_or_else(|| "Missing egui host page observation".into())
}
