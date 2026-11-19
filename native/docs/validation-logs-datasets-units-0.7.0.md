# Native log, dataset and unit checkpoint 0.7.0

The active objective is still offline migration through stage D. This checkpoint
does not complete C/D or production/hardware acceptance. Source remains the
C-drive `codex/rust-native-migration` worktree with Python 3.2.41 (`2259c28`)
as baseline. No production Python package/feed or device configuration is changed.

## Connected behavior

- Sensor/SN, legacy 34/55-column and mixed timestamp/space/Tab logs import as
  log curves with sample-index/time provenance. Known groups and legacy display
  names match the baseline, including valve, motor temperature and custom groups.
- The native log form selects file, group, channels, inclusive one-based sample
  interval and demeaning, then sends a cancellable plot request. Original
  workspace curves remain untouched; failed requests preserve the previous plot.
- Single-row and missing-only log channels preserve their actual samples/gaps.
  Time strings are centralized in workspace log sources rather than copied
  into every channel. Workspaces and portable single-curve exports restore them.
  A source identity includes values, units and time/header information, so
  reimporting a changed file cannot accidentally operate on an old copy.
- VIanalysis has an in-memory dataset selector and a close-current command.
  Each dataset retains raw arrays, source path, processing options/results and
  attached measured FRFs. Switching does not reopen/recompute the file.
  Removing the active dataset selects a remaining one or clears the data view.
- Imported time arrays and the current/cache dataset use the same Arc instead
  of cloning all numeric samples. The runtime tests verify pointer sharing.
  The current cache is limited to 64 entries/16 million channel samples;
  larger workflows require closing entries. Lazy cache eviction and persistent
  engineering projects are not implemented yet.
- Known motion and force units normalize to SI before cross/transfer analysis.
  Target conversion uses the source derivative order; velocity/displacement
  are not integrated as if they were acceleration. Modal and general motion
  parsing share the same g/Gs/metric definitions. Force prefixes are case-aware.
- Opening/resetting defaults to Original Quantity: calibrated time/PSD and
  display units are retained. Explicit acceleration, velocity or displacement
  selection applies the requested derivative/integral. The original calibration
  unit and normalized spectral source unit are stored separately.
- Third-octave motion and stiffness use physical source dimensions. Force
  channels do not generate a false vibration velocity spectrum. Workspace
  correlation, impulse, stiffness and squared/density unit labels now describe
  their actual computation; plotted curves display their units.

The numerical pipeline still retains the legacy acceleration-input assumption
when a user explicitly requests velocity/displacement from an unknown unit.
This policy, remaining historical calibration profiles, and the special floor
response conversion are not yet accepted as a complete unit migration.

## Evidence

- The final source passed 96 Rust tests using Rust 1.77.2 and the explicitly
  selected x86_64-pc-windows-msvc target: 49 core, 24 formats, 2 DAQ, 11 UI,
  and 10 runtime/process integration tests.
- Runtime integration verifies log range/demean without mutating raw curves,
  failed plot preservation, workspace/source restoration, portable timestamp
  export, changed-file identity, shared raw arrays, independent processing,
  switching after a source file is removed, and closing cached datasets.
- 73 baseline comparisons cover sensor/SN/legacy groups, display labels,
  sample ranges, demeaning, one-row data, timestamp strings, missing values
  and Excel restoration.
- Unit comparisons use analytic motion and NumPy/SciPy time/PSD/cross/FRF/
  stiffness checks in multiple metric and g/Gs units, retaining complex phase.
  All 48 cases pass, including Original Quantity and separate force checks.
- An intermediate change caused displacement imports to be differentiated by
  default. The existing table/IDE reference check exposed this regression.
  Original Quantity corrects it without changing the reference expectations.
- The final shipped 0.7.0 checker passed 231 reference cases: 6 FFT/MAT,
  12 offline processing, 15 MIMO, 13 workspace, 15 recording, 14 modal
  identification, 7 candidates/local, 6 modal sessions, 9 table/Excel/IDE,
  13 HAC/Cangfu/SDM, 73 sensor logs and 48 physical-unit cases.

## Build/visual boundaries

The current one-click builder tests the same explicit target used for the
release build, avoiding overwriting the user's open default debug executable.
`-SkipWindowSmoke` is recorded as `window_smoke_tested=false` in the package
manifest. It skips the separate release-window smoke loop, not Rust process
integration or file/DLL/PE verification.

The final verification directory is
`native/target/preview-verification/81b5572ab257409d8d4d00fb38ddd752`.
All 7 payload file hashes and 94 native source hashes match preview-build.json.
The 7z archive passes its integrity test. Footprint, including the development
checker: 3,304,435-byte 7z, 9,055,241-byte ZIP and 21,064,210-byte directory.
Both archives fit one LAN file below 49,000,000 bytes.

The user stopped Computer Use with Escape during the new log/dataset UI check.
No subsequent desktop-input automation has been performed. Those new controls
and Original Quantity labels still require visible-window and high-DPI QA.
The final 0.6.0 Chinese context menu/annotations/persistent cursor toggle were
observed successfully before this work.

## Next scope

Continue the uncompleted rows in offline-development.md, particularly Cangfu
MAT/index/loop-transfer and historical VNA/MAT metadata, remaining frequency
formats, VC references, per-curve edits and complete analysis/session persistence.
Offline trigger/arm/first-hit/smart-hit/excitation/overlay workflows, GIF export
and the remaining UI/layout requirements also remain. Actual Win7/target-share,
NI/USB hardware, 100 start/stops, 13-hour capture and production updating/rollback
are separate acceptance; no completion claim follows from this preview.
