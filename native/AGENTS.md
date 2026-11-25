# Native migration rules

- Source of truth is this workspace in the main repository, baseline Python 3.2.41.
- Preserve Python product behavior and publishing scripts during preview development.
- Use Rust 1.77.2 and locked dependencies. Run Cargo from `native/` so its target config applies.
- Keep raw volts, actual sampling rate, ordered channel identities and provenance intact.
- Engineering conversion must produce a distinct type. Do not apply it twice.
- Display decimation must never feed algorithms, averaging or storage.
- Device APIs belong to the isolated acquisition host, never the UI thread.
- Never substitute Python processes for an unimplemented Rust feature.
- A simulated test, driver export probe, or development PC run does not prove hardware/Win7 compatibility.
- Keep migration status and feature matrix honest. Do not enable production updates before acceptance.
- Run `cargo +1.77.2 test --locked --workspace` and the preview smoke checks after relevant edits.
- Upgrade tools/dependencies only with new Win7 target-machine verification.
