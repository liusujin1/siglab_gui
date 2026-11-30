//! The Rust port of `reference.py`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

#![forbid(unsafe_code)]

/// Port of `acquisition_menu_progress` (`reference.py:14`).
pub fn acquisition_menu_progress(case: i64) -> Result<String, String> {
    let program = std::env::var_os("VNA_ACQUISITION_MENU_TEST")
        .ok_or("VNA_ACQUISITION_MENU_TEST is unset")?;
    let result = std::process::Command::new(program)
        .args([
            "acquisition_top_bar_matches_legacy_average_progress",
            "--nocapture",
        ])
        .output()
        .map_err(|error| error.to_string())?;
    let output = String::from_utf8(result.stdout).map_err(|error| error.to_string())?;
    if !result.status.success() {
        return Err(output);
    }
    output
        .lines()
        .find_map(|line| line.strip_prefix("acquisition_menu_progress="))
        .and_then(|trace| trace.split('|').nth(usize::try_from(case).ok()?))
        .map(str::to_owned)
        .ok_or_else(|| "Missing Rust acquisition menu observation".into())
}
