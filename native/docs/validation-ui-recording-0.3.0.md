# Native 0.3.0 checkpoint

The active goal is still the offline migration through stage D. This checkpoint
does not claim completion of C/D, hardware qualification or production rollout.
Source is the current C-drive codex/rust-native-migration worktree. The separate
D-drive foundation preview and production Python source were not overwritten.

## Connected workflows

- Fixed compile errors in the unfinished workspace window and toolbar types.
- Connected selected workspace curves to actual upper/lower GDI drawing.
  Complex phase, PSD density semantics and missing sample gaps are retained.
- Replaced the fixed four display checkboxes with an all-channel selection list,
  select-all and clear; selecting a channel beyond four does not alter raw data.
- Added a native MIMO form for input/output order, block, overlap,
  regularization, forward/full inverse/independent inverse and model files.
  Runtime publishes model/results/workspace changes only after successful work.
- Model files retain the complex transfer and measured input/output matrices,
  channel names, units and source processing options. Complete complex PSD
  matrices can be exported independently of the plotted diagonal curves.
- Added native recording interval selection and cancellable full CSV export.
  Binary sample seeks avoid reading the prefix. Text, ZIP and gzip streams
  preserve channel order, absolute sample offset and explicit Unix timestamps.
- Read/export failures keep prior state or existing output files. Segment count,
  missing/truncated data, declared text time gaps and ZIP CRC errors are checked.
- Recording values remain raw volts; session calibration is restored separately
  and applied once during analysis. Nonzero range time origins survive CSV
  import/reexport; irregular time samples are rejected for spectral analysis.

## Development evidence

- 55 Rust tests passed in the final 0.3.0 build with locked dependencies.
- 15 existing MIMO and 13 workspace Python reference cases passed.
- 15 range/export checks against files produced by the actual Python writer
  passed (binary, plain DAT and compressed ZIP).
- Rust tests also cover gzip, corrupt ZIP preserving an existing export,
  seeking beyond one million samples, cross-segment/backward seek, calibration
  and nonzero time axes, 3x3 runtime model/save/open/forward workflows.
- Visible 960x600 test with six-channel synthetic data: MIMO generated nine
  transfer curves; a selected workspace curve plotted at the expected gain;
  the sixth imported channel could be selected and plotted independently.
  Both dialogs fit. A tight plot title/legend gap was found and adjusted.
- Final release package passed 61 development reference checks: 6 FFT/MAT,
  12 offline processing, 15 MIMO, 13 workspace and 15 recording checks.
- Shipped EXEs passed average/load/exit smoke tests at 960x600 and 1366x768;
  first paint after Rust entry was 138–175 ms (not total/shared-drive startup).
- PE checks passed for x64, Windows 6.1 headers and bundled/system imports.
- Final package: 2,055,493-byte 7z, 4,814,628-byte ZIP, 11,446,264-byte directory.
  These figures include the development checker and third-party notices.
- The final release recording form was visually checked at 960x600 and its
  default range load returned normally. Edited-range arithmetic is covered by
  the reader/core tests; the UI automation helper did not reliably target
  keyboard input in owned dialogs, so typed range entry is not claimed here.

## Boundaries

- Analysis ranges remain explicitly limited to 1,048,576 points and 8 million
  channel samples. Full recording CSV export streams beyond that limit.
- Compressed text seeks decode from the beginning of the selected segment.
  No persistent data index is installed and no program cache is required.
- A model and a target require matching frequency grids and physical units.
  This is a deliberate validation error, not silent interpolation/extrapolation.
- Modal identification, software 3D, all historical formats, Excel/sensor logs,
  full offline trigger/impact/excitation and complete plot tools remain pending
  in offline-development.md. Current two-window previews do not satisfy D.
- Real NI/USB, Win7, target UNC startup P95, high DPI and interrupted update
  rollback remain separate acceptance work.
