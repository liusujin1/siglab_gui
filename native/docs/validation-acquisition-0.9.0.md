# Native trigger and smart-hit acquisition, 0.9.0

This independent preview continues offline migration through stage D. It does
not qualify physical devices, complete stage A, or replace the Python release.
Source remains the C-drive Rust migration worktree and Python 3.2.41 baseline.

## Connected workflows

- Five software trigger modes, absolute positive/negative pulse detection,
  signed frame-percentage Delay, cross-packet prehistory, overlap and manual Arm.
- Trigger waiting/timeouts update status without a fake frame or average count.
  First-hit software threshold changes apply before scanning the rest of a
  packet. Captured frames retain optional per-sample timestamps and source offsets.
- Acquisition parameter tabs expose reference/response channels, linear,
  exponential and peak averaging, force/exponential windows, overload and
  double-hit rejection, consistency bands/channels and engineering force limits.
- Smart-hit establishes a consistent reference pair, removes an unsuitable
  first hit, rejects amplitude/phase outliers, and preserves the last accepted
  averaged spectra. Rejected data may update raw time preview but not averages.
- First hit changes software ranges/thresholds while preserving raw voltage.
  The report explicitly states that hardware was not reconfigured.
- Session JSON save/load and bounded rejection history CSV export are connected.
  Finite replay closes its isolated host and preserves a one-sample recording
  tail, which cannot become a complete analysis/average frame.

## Evidence

- Rust 1.77.2, locked dependencies and explicit MSVC target: 117 tests passed,
  including four new acquisition/process lifecycle tests.
- `check-acquisition-reference.py`: 175 Python trigger/window/impact comparisons
  passed at rtol=1e-6, atol=1e-10, with exact trigger indices and raw samples.
- Release verification:
  `native/target/preview-verification/f11304c36576417a8bedb7e8e1c549a8`.
  Both products passed 960x600 and 1366x768 window smoke checks. A packaged
  five-hit replay accepted three hits, rejected two inconsistent hits and
  reported software-only first-hit settings.
- Actual desktop inspection observed switching smart-hit and four-channel
  calibration pages with readable controls in the compact window.
- ZIP: 9,678,943 bytes; 7z: 3,512,402 bytes. Both fit one LAN file.
  First paint after Rust entry was 95-154 ms in smoke runs; this is neither
  process-launch timing nor target shared-drive P95.

## Outstanding acceptance

Real NI/USB, hardware output, Win7 drivers/current build, 100 starts/stops,
13-hour recording and the complete DPI/monitor matrix remain untested.
Excitation and the remaining offline development rows continue separately.
