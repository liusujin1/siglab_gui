# Native portable analysis projects, 0.8.0

The active objective remains offline migration through stage D. This checkpoint
does not complete stages C/D, physical acquisition qualification or production
updating. Source remains this C-drive `codex/rust-native-migration` worktree,
with Python 3.2.41 (`2259c28`) as its functional baseline.

## Connected behavior

- The VIanalysis File menu opens and saves compressed `.vnaproject` documents.
  Projects embed all cached raw datasets, each dataset's processing options and
  editable condition notes, original import tables and metadata, the curve
  workspace, log selections, the coupling model and the selected dataset.
- Main plot types, value mode, visible channels, light/dark theme, manual ranges,
  cursor/tracking and annotations restore after the new data has been published.
  A project replacement refreshes dataset labels even when numeric IDs repeat.
- The imported table and active/cache entries reconnect to the same raw dataset
  Arc. The raw dataset field is not serialized again inside import metadata.
  Original table cells are retained for table export. Analysis results are
  recomputed from original data and the saved settings, without recalibrating
  previously calibrated arrays.
- Reading a project never reopens its original source paths. Those paths remain
  provenance and can describe files that have moved or been removed.
  For a continuous recording, the project embeds the currently loaded analysis
  interval; other intervals/full-record exports still require the original
  recording directory. A project is not a full-recording backup.
- Saves use the existing atomic file replacement helper. Reads/decompression and
  writes check cancellation; malformed archives, unsupported versions, excessive
  expanded size, bad channel identities, plot ranges and dangling selections
  are rejected. No archive files are extracted onto source paths.
- Project restoration stages every dataset and log plot before replacing the
  current runtime/workspace. If a later dataset cannot be processed, no earlier
  dataset from that failed project is published.
- The native log form now uses one line with path ellipsis; channel/sample counts
  remain visible instead of wrapping below the window.
- Restoring/toggling dark mode invalidates all child controls. A window property
  keeps colors available during reentrant child painting triggered by
  SetWindowText, so a mutable App borrow cannot cause a light-background fallback.

## Evidence

- Rust 1.77.2, locked dependencies, explicit `x86_64-pc-windows-msvc` target:
  100 tests passed (49 core, 26 formats, 2 DAQ, 11 UI, 12 integration/process).
- Integration tests remove original time and log files, then recover both
  datasets, independent processing, notes, raw table exports, complex phase and
  gaps, log ranges/demeaning, timestamps and plot settings from one project.
  They check shared raw pointers, exact recomputed analysis results and retention
  of all prior state when processing the second embedded dataset fails.
- Format tests cover cancellation preserving an existing project and cleaning
  temporary files, invalid active identities, plot bounds and curve references.
- 231 existing Python/NumPy/SciPy comparisons passed: 6 FFT/MAT, 12 offline,
  15 MIMO, 13 workspace, 15 recording, 14 modal identification, 7 candidate/local,
  6 modal sessions, 9 table/Excel/IDE, 13 HAC/Cangfu/SDM, 73 logs and 48 units.
  Deterministic comparisons retain rtol=1e-6 and atol=1e-10.
- Final package verification:
  `native/target/preview-verification/470236a0cb154fa38f7c7c6e7711bc25`.
  Both products passed 960x600 and 1366x768 smoke checks. A separately encoded
  project restores two embedded datasets, the second selection, PSD/time plots,
  dB mode and exactly the second visible channel in the shipped executable.
- Desktop inspection resumed after the user's continue instruction. The log
  form, note editing, File/Save Project dialog, saved note content and dataset
  switching were observed. The final release executable visibly restored dark
  theme, a 100-1000 Hz / -100 to -20 plot range, a 400 Hz cursor and an annotation.
  Light/dark child colors were rechecked after the final rebuild.
- The current development desktop reports 192 DPI. These checks do not replace
  the remaining monitor/resolution/high-DPI acceptance matrix. Smoke first paint
  was 95-159 ms after Rust entry, not process-launch-to-ready timing or share P95.
- All 7 payload hashes and 97 source hashes match the final preview manifest;
  the 7z integrity check passed. Directory: 21,953,354 bytes including the
  development checker. ZIP: 9,428,968 bytes; 7z: 3,371,077 bytes. Each archive
  fits one LAN file below 49,000,000 bytes.

## Boundaries and next scope

Projects currently target this native schema, not Python's complete historical
engineering project format. Modal editor drafts/caches are still saved separately
with `.vnamodal`; workspace undo history and unsaved modal drafts are not folded
into `.vnaproject`. Coupling model and derived workspace curves are retained,
while an in-progress evaluation is not persisted.

Continue the uncompleted rows in offline-development.md: trigger/arm/timeouts,
first hit and smart-hit rejection, excitation/overlay workflows, remaining
historical MAT/format metadata, VC references, per-curve editing and GIF export,
plus native controls/page parity. TCP, real NI/USB, 100 start/stops, 13-hour
recording, current-build Win7/shared-drive timing and updater rollback remain
separate acceptance work. This preview is not published to the Python update
service and does not replace the Python installation.
