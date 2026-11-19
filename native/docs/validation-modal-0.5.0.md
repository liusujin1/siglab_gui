# Native modal workflow checkpoint 0.5.0

The active objective remains offline migration through stage D. This is an
intermediate preview; it does not mark that objective, stage A or production
acceptance complete. The C-drive migration worktree remains independent of
the older D-drive foundation implementation.

## Connected changes

- Four candidate search methods (CMIF, prominence, segmented poles, consensus),
  editable settings, background progress/cancellation and candidate results.
  Consensus requires spectral plus pole evidence, not two spectral detectors.
- Local SDOF fitting of a selected candidate with per-channel error checks.
  Only accepted coefficients enter the software shape. Local results never
  supply mass or replace a formally identified result. Changed inputs/settings
  invalidate reuse; failures preserve prior results.
- Reconstruction amplitude/phase plots with channel and physical-response
  selection, drag frequency zoom, cursor values and full complex CSV export.
- Shape and reconstruction BMP export through GDI, including an actual GDI
  pixel-readback test. No new image runtime is shipped.
- Modal ZIP sessions retain native raw FRFs, settings, included channels,
  mapping, lines, identification, candidates, local results and camera.
  Save is atomic; malformed dimensions and stale input/result identities reject.
- Python v1 sessions can import identified SI receptance or embedded FRF inputs.
  Cross-implementation poles are marked unstable and historical mass is cleared
  until re-identification. Original engineering conversion is not applied again.
  Native exports embed Python-readable FRFs, mapping and settings. Python must
  re-confirm physical setup and re-identify; native caches remain an extension.
- The Python amplitude-warning helper recognizes the native amplitude warning
  metadata. The native importer also preserves the baseline's transient Hann
  edge-impact warning. The production Python package/feed is not rebuilt here.
- Bounded NPY headers are checked before ndarray allocation; C/Fortran arrays,
  complex samples and missing positions retain their semantics.
- JSON float-roundtrip parsing avoids last-bit drift and input-fingerprint
  changes after restoring native sessions. Dependency versions remain pinned.
- Added an attributed MIT notice for find_peaks 0.1.5, whose crate declares MIT
  but omits a standalone license file; the builder includes the pinned notice
  and still fails for dependencies without an available notice.

## Automated evidence

- 69 Rust tests passed, including isolated host/window lifecycles, candidate
  and local runtime state, session save/reload, malformed array bounds, actual
  GDI pixel export, failed-save preservation and existing numerical coverage.
- 88 Python modal regression tests passed, 1 skipped.
- Release reference checks passed: 6 FFT/MAT, 12 offline processing, 15 MIMO,
  13 workspace, 15 recording, 14 identification, 7 candidate/local and 6 session
  interoperability cases (88 total). Existing deterministic checks retain
  rtol=1e-6/atol=1e-10 and modal domain quality gates.
- Both products passed 960x600 and 1366x768 average/load/exit smoke checks,
  shipped format-DLL roundtrips and Windows 6.1 x64 PE/import checks.

## Visual evidence and limits

The native 960x600 window was used to search a roughly 10 Hz candidate, fit it
locally and open the animated GDI shape. The formal path identified 10 Hz,
2% damping and 12 kg from synthetic FRFs, and opened amplitude/phase comparison.
Drag zoom and the selected-frequency readout were observed.

An initial reconstruction legend/title overlap was found visually and fixed.
The rebuilt release was opened with `--open native-example.vnamodal`; the
mapping, lines, settings and historical result were restored in the modal
window. The final reconstruction plot was observed with distinct heading and
legend positions. Final verification directory:
`native/target/preview-verification/baa22ff1fb504645a4665c5cf184a1bf`.
The system save dialog opened correctly. Owned-dialog UI automation did not
reliably set file-name text; a completed GUI file save is not claimed. Actual
session file IO and GDI bitmap export are covered by runtime/format/pixel tests.

Final footprint: 2,402,363-byte 7z (2.29 MiB), 6,185,707-byte ZIP (5.90 MiB),
14,040,933-byte directory (13.39 MiB), including the development checker.
All 7 payload file hashes and 79 native source hashes matched preview-build.json.

Remaining work includes full stability and AutoMAC views, GIF export, complete
historical UI-state restoration and other rows in offline-development.md.
Current Win7 hardware/driver qualification, 100 hardware starts/stops, 13-hour
recording, target share P95 timing and production updating remain unverified.
