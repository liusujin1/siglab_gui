# Native tables, legacy imports and plots 0.6.0

This is an independent development preview in the C-drive
`codex/rust-native-migration` worktree, with Python 3.2.41 (`2259c28`) as the
baseline. Rust 1.77.2, the static CRT, the format DLL and pinned dependencies
remain in use. The older D-drive foundation implementation, production
Python packages, update feeds and device electrical configuration are unchanged.

## Connected workflows

- Native table import settings select worksheet, data kind, axis, value columns,
  sample rate, units and complex FRF encoding. Complete arrays enter the
  existing offline engine; frequency curves and irregular logs do not become
  synthetic time signals for FFT.
- Excel import/export preserves blanks, complex components, metadata, Unicode,
  native curve semantics and Excel date-system differences. Source tables can
  be exported independently. Large metadata is split into indexed chunks
  below Excel's UTF-16 cell limit; missing/duplicate chunks fail explicitly.
- GB18030/UTF-16 text and IDE Trace keep actual sampling rate and the baseline
  PROX calibration once. HAC time, HAC transfer and Cangfu Graphic_Viewer text
  have separate parsers. Invalid data rows are not silently dropped; HAC time
  gaps are retained as logs instead of uniform FFT input.
- HAC transfer imports both its raw input/response signals and measured complex
  FRF/coherence. Dataset analysis and attached workspace curves publish only
  after all work succeeds. A failed compound import retains the previous
  dataset and workspace; the added curves are one undoable transaction.
- IDE SDM preserves sampling/update rate, active zero channels, original sample
  blocks, complex FFTs, power spectra, FRF and coherence. Input cross-spectrum
  records cannot be mistaken for the response transfer. FFT-only time preview
  is marked as reconstructed and carries a warning. Measured spectra remain
  available independently in the workspace and survive Excel roundtrip.
- Both main windows have wheel/box zoom, middle-button pan, per-plot ranges,
  nearest original-sample cursor, data annotations and Chinese context menus.
  Drawing clips to the view before peak-preserving downsampling. CSV export
  contains every point of the current displayed curves, including explicit
  gaps; complex source export remains available in the workspace.
- Plot BMP export copies the actual GDI drawing region. The tests check
  cropped pixel values as well as BMP encoding and failed-write preservation.
- The main plot handles right-button release directly: routing it through
  DefWindowProc would synchronously reenter WM_CONTEXTMENU while App is
  borrowed and suppress the menu. Cursor tracking has a persistent show/hide
  state instead of reappearing on the next mouse movement.
- Modal stability poles can be inspected/selected and used for manual fitting;
  AutoMAC has numeric cell inspection and highlights large off-diagonal values.

## Automated evidence

- 86 Rust tests passed after the menu fix: 43 core, 22 formats, 2 DAQ,
  11 UI and 8 process/runtime integration tests.
- The first 0.6.0 release build passed 110 independent Python comparisons:
  6 FFT/MAT, 12 offline, 15 MIMO, 13 workspace, 15 recording, 14 identification,
  7 candidate/local, 6 modal session, 9 table/Excel/IDE and 13 HAC/Cangfu/SDM.
  The subsequent menu/cursor fix changes only UI event handling; the numerical
  and format implementations used in those comparisons are unchanged.
- Comparisons retain rtol=1e-6 and atol=1e-10 and the existing modal frequency,
  damping and mass acceptance gates.
- Release verification reads a historical VNA using the shipped format DLL,
  roundtrips MAT/NPZ/CSV with every raw sample checked, checks x64/Windows 6.1
  PE headers and DLL imports, and runs both products at 960x600 and 1366x768.

## Visual checks and remaining work

At 960x600, opening an SDM through the real main window showed both raw
time channels and its separately stored complex FRF. Box zoom reduced the
time interval, retained the waveform and clipped its peaks to the selected
vertical range; the cursor read original samples.

The final 0.6.0 build also passed all four size/product smoke checks in
`preview-verification/e214bf33c9c64eea9b1a2af52ca88d02`.
After resuming, the final release's Chinese popup menu was observed directly;
adding a sample annotation worked and hidden cursor tracking stayed hidden
after moving/clicking in the plot. The validation window was closed normally.
A Windows file-dialog automation limitation prevents claiming
an end-to-end typed GUI file-save test; actual file IO, chunked workbook
roundtrips and GDI pixel export are covered separately.

This does not complete stage C/D or qualify a production migration. Remaining
offline work includes complete sensor/SN log layouts and groups, Cangfu MAT/index
variants, full physical-unit normalization, multiple datasets, remaining curve
editing, GIF export, offline excitation/trigger/first-hit/smart-hit workflows,
TCP and the rest of the baseline layout/controls checklist.
Actual Win7 and target UNC startup, high DPI, NI/USB hardware, 100 physical
start/stops, 13-hour recording and production update/rollback remain separate
acceptance work. PE headers alone are not Win7 runtime qualification.
