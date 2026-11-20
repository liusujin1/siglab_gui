# Offline migration through stage D

For the current egui readiness audit, implementation batches and test schedule,
see [the migration roadmap](migration-roadmap.md). This file records historical
shared implementation and Win32/GDI validation.

Baseline: Python 3.2.41, commit 2259c28. This document tracks the active goal,
not just the features present in the first native preview.

The offline scope includes simulation and replay, acquisition configuration and
signal generation without hardware, all analysis/file workflows, and both UIs.
Physical NI/USB/TCP tests, actual Win7/shared-drive measurements, and stage E
production updating remain separate acceptance work.

| Requirement | Baseline sources | Current evidence |
| --- | --- | --- |
| Complete raw datasets, channel/unit provenance, single calibration | models.py, analysis_data.py | Complete loaded arrays, typed calibration and recording session calibration tested; binary seek/text streaming ranges retain sample/time provenance; full legacy calibration metadata pending |
| FFT, periodogram, Welch, tfestimate, cross spectra, FRF, coherence | analysis_algorithms.py, signal_pipeline.py | Offline core and UI connected; 12 Python reference cases, further legacy variants pending |
| Time crop, Butterworth, detrend, integration and quantity units | analysis_algorithms.py | Core/UI connected; motion/force SI normalization and source-aware differentiation/integration added; original calibration units retained; legacy unknown-unit assumptions and all historical profiles still require audit |
| All Trace/value/integration modes, correlations, impulse response | display_transforms.py, signal_pipeline.py | 13 kinds and common value modes connected, correlations/impulse tested; all legacy UI options and calibration modes not yet complete |
| Ground vibration, cumulative, third-octave and VC reference curves | analysis_algorithms.py, analysis_viewer.py | VIanalysis ground vibration window selects separate vibration and stiffness datasets, retains measured VNA/HDF5 spectrum provenance, and exports velocity, stiffness or coherence. VC A-F velocity references, PSD workspace import and deterministic dense transfer-grid core added; 24 Python comparisons, including explicit overlapping-band tie checks. |
| Workspace operations, transfer derivation, curve points, history | analysis_derivation.py, analysis_curve_editing.py | Undo/redo, native document/CSV, plotting, graphical PSD/FRF control points, fixed-step interpolation, PSD time synthesis, optional blend width, and phase-preserving forward/inverse time derivation are connected. Frequency-domain FRF operations produce PSD, 3σ cumulative spectra, third-octave velocity or marked synthetic time histories. Native and compatible Python recipes support mixed time and PSD targets with the same physical unit. A single batch can be undone together. Export preserves actual sampling and synthetic provenance. Historical filename and metadata parity remain pending. |
| Three-axis MIMO estimation, forward and inverse spectral matrices | analysis_algorithms.py, analysis_derivation.py | Native channel/model/operation window and cancellable runtime connected. Models can be estimated jointly or assembled from a complete matrix of complex workspace FRFs. Different frequency grids align within their common band. Workspace PSDs can drive forward prediction and independent-input inversion. Models save independently or with the portable project. Full inverse needs measured cross spectra. Correlated time synthesis from result matrices is connected and tested for quadrature phase and band limits. |
| VNA/MAT including historical structures and HDF5 | storage.py, analysis_data.py | Legacy VNA import/export preserves raw channels, calibration, notes and available spectra. Python 3.2.41 and Rust both reopen a reference export. Python measurement HDF5 and native extensions round-trip with calibrated spectra, compressed channels, Unicode paths and complex FRF. Simulink MAT and HDF5 cover shared or grouped time axes and sample-major/channel-major matrices. Remaining historical variants and legacy instrument UI metadata remain to qualify. |
| NPZ, JSON, text, continuous binary/text/gzip and range reading | storage.py, continuous_recording.py | Binary seeks, standalone and manifest DAT/ZIP/gzip reading, arbitrary ranges, replay and streaming CSV export. The acquisition settings expose binary or plain DAT output and segment duration. Plain DAT caches verified seek offsets per process. 22 cross-language checks cover recorded values, segmentation and timestamps. |
| Excel input/export, sensor/SN/logs, condition notes | diagnostic/data.py, diagnostic/pages.py, condition_notes.py | Worksheet/axis/column/unit/FRF controls; full raw tables and curve metadata roundtrip; sensor/SN and 34/55-column groups, timestamp layouts, sample ranges and demean native form connected. Numbered UTF-8/GBK readmes, embedded-note fallback, independent readme viewing and portable edited notes are connected. PythonVNATest updates the numbered readme entry when saving a VNA and can edit the entire file from the File menu, with conflict detection and immediate note refresh. Full UI qualification remains pending. |
| IDE/HAC/Cangfu Trace/Trans, SDM and frequency imports | diagnostic/data.py, analysis_data.py | IDE Trace, HAC time/transfer, Cangfu DAT/index and MAT/TXT independent/loop transfer, and IDE SDM connected. SDM rate controls rebase time and frequency coordinates in the current dataset and its attached source curves. Excel and portable project roundtrips retain the effective and automatic sampling. 25 Python-reference checks cover complex phase and malformed references. IDE suffix calibration applies to the current dataset or a selected batch and can reset the current dataset to recorded defaults. HAC trace presets select channels on uniform records and in the timestamped log viewer. Further historical controls and variants remain pending. |
| IVHF/IVHS paired transfer records and IVSA signals | diagnostic/data.py | Paired records retain original channels and compute complex FRFs for each pair using the recorded update rate and FFT size. IVSA sine and feedforward captures open as sample-index curves. Further historical samples remain to qualify. |
| Modal candidate search, SIMO identification, matching and reconstruction | diagnostic/modal_identification.py, modal_candidates.py | LSCF/LSFD, explicit operator confirmation, measured VNA coherence and Hann edge-impact mass gates, four candidate methods, cancellable local fit, reconstruction amplitude/phase, selectable stability poles and AutoMAC heatmap connected. 14 identification and 7 candidate/local reference cases. Remaining historical workflow qualification pending. |
| Software skeleton and mode shape rotation/pan/zoom/animation | diagnostic/pages.py | Independent pre-fit measurement skeleton, automatic connections that preserve manual edges, math projection and GDI preview, accepted-channel local preview, camera persistence, BMP and cancellable animated GIF export. CSV/Excel PointMap preserves geometry-only rows and matches numbered channels from VNA, measurement HDF5, HAC Trans, IDE SDM and IVHF/IVHS. Complete historical view settings remain pending. |
| vnamodal and analysis/session cross-reading/writing | diagnostic/modal_session.py | Eleven interoperability cases cover full embedded FRFs, calibration, coherence, force direction, identification checks, independent cameras, and historical single-frequency shapes, candidates, and local fits. Session and project files retain playback controls. |
| Offline trigger/arm/pretrigger, first hit and smart-hit rejection | software_trigger.py, impact_selection.py | Five trigger modes, signed percentage Delay, overlap, timeouts, rearm, modal windows, overload/double-hit rejection, first-hit range and smart-hit reference-pair feedback connected; 175 Python cases and isolated-host lifecycle tests; real devices remain unqualified |
| Excitation generation, overlays, simulation/replay/recording | signal_pipeline.py, daq/* | Simulation/replay/recording, context-matched overlays, plot/project export and simulation excitation (sine, log sweep, seeded Gaussian, offset, CSV) connected; waveform and real isolated-host recording/replay tests; physical AO remains unqualified |
| NetDAQ TCP backend | daq/netdaq.py, daq/netdaq_protocol.py | Native read-only descriptor probe and profile-gated, no-trigger acquisition in the isolated host. Loopback tests cover fragmented signed packed24 frames, reordered channels, negotiated sampling rate, recording, idle-read cancellation, no writes on channel mismatch, and unacknowledged stop. Physical equipment remains unqualified. |
| Native pages/controls, channels, workspaces and plots | ui/*, diagnostic/* | Two windows, all-channel selection, processing, workspace, coupling and recording-range forms; portable compressed multi-dataset project saves raw arrays, processing, editable notes, tables, workspace/log selections, MIMO model and main plot views; full page migration pending |
| Cursors, annotations, context menus, curve/image exports | plot_interactions.py | Both main plots support wheel or box zoom, middle-button pan, original-sample cursors, point annotations, independent logarithmic axes, and per-curve color, width and stroke. Projects persist view settings. Detached windows retain the current curves and styles and support zoom, pan, cursor and export. |
| Layout at 960x600, 1366x768 and high DPI | ui/* | Both main windows passed control and plot geometry checks at 192 DPI with the two requested outer sizes. Fixed workspace, settings, import, modal and other dialogs support scrolling when clipped. A constrained native test verifies scrolling and revealing a focused control. Per-monitor scaling and resizable dialog layouts still require qualification. |

Completion requires corresponding native workflows and tests, not only helper
functions or an unconnected command-line API. Python may generate development
references; shipping binaries must never invoke Python for implementation.

Native project persistence includes overlays, VC references, frequency-domain display
integration, editable modal drafts, and bounded workspace undo and redo history.
Analysis projects also restore matching identification results, candidate searches
and local fits. Changed inputs or options invalidate the corresponding cache.
Complete legacy project interoperability remains open.
These independent previews do not establish completion of C/D or physical qualification.

Preview 0.89.0 adds native PSD-ratio and manual dB transfer sources to the curve
workspace. The ratio uses the common band and the union of PSD frequency
samples, carries both source curves and units, and validates derivation
direction. Manual transfers retain the authored dB control points through
workspace and project serialization. Neither source supplies measured phase.

Preview 0.90.0 restores Python recipes for both magnitude-only transfer sources.
The workspace action binds loaded datasets by their legacy series labels and
adds generated curves together after validating the recipe. It restores the
derivation form and waits for the user to execute. A failed match leaves the
workspace document and undo history intact.

Preview 0.91.0 adds Python-compatible control point CSV import and export
plus exact numeric editing alongside the existing plot interactions.
Applied control points remain attached to the curve in saved workspaces
and projects. FRF magnitude edits preserve phase. Undo restores the
previous data and control points together.

Preview 0.92.0 connects the legacy ground-vibration ASCII exports to
VIanalysis. EU values follow the Python chart's density conversion. H and C
files pair by reference and response number, so differing column orders
preserve channel identity. Coherence aligns to its paired FRF within the
measured frequency band. The ground-vibration window accepts these
frequency-only sources and the native project embeds them without time samples.

Preview 0.93.0 restores the 14 legacy ordinary acquisition-window slots.
The acquisition FFT uses the periodic kernels and power corrections from
`dsa/vcom/avgdef_h.m`. The SigLab Zp option clears the trailing half of
the calculation input while preserving the original captured/recorded time
series and sample rate. The resulting average correlations use centered
lags and are included in VNA export. The legacy reader and writer preserve
the padding flag. `scripts/check-vna-export-reference.py` compares the
windowed and padded spectra to MATLAB kernels evaluated by NumPy.

Preview 0.63.0 adds separate acquisition channel labels, legacy VNA power display
references, and bounded axis history in main and detached plots. Saved datasets
retain the original engineering-unit reference. Stored power curves use the
same unit scaling for both the displayed power and its dB reference.

Preview 0.64.0 restores complete embedded Python FRFs before checking cached
identification. Original frequency grids, calibration, measured coherence,
and force direction groups survive reopening. Cached identification is retained
for comparison only when it matches the restored inputs. The two 3D views
retain independent cameras in modal sessions and analysis projects.

Preview 0.65.0 generates single-frequency shapes from selected complex FRFs
without requiring modal identification or fitting. It preserves phase and
mapping signs, prefers higher coherence for duplicate components, omits
unavailable samples, and saves the preview with a session or project.

Preview 0.66.0 preserves recorded full scale, coupling, offset, IEPE and DC
removal settings for legacy VNA channels with raw samples. Offline VNA
re-export retains those settings without reapplying them to the source
samples or to the live acquisition configuration. Disabled channels without
samples and the remaining instrument dialog fields are not reconstructed.

Preview 0.67.0 adds curve management in the main and detached plots. Legend
edits and reversible hiding do not change the workspace data or measurement
identity. Visible curve exports use the displayed labels; hidden curves
are excluded from auto-ranging, point picking, markers and CSV. A portable
analysis project restores both main plots' settings.

Preview 0.68.0 retains the original VNA FFT, autospectrum, FRF, cross
spectrum, coherence, correlation and impulse arrays separately from the
calibrated workspace. Saving a VNA restores its recorded grid, window,
average count, reference/response pairs and original channel numbering.
New portable projects keep the original spectra even after the source is
moved. Eight cross-language cases cover seven repository files and one
two-reference fixture with missing complex bins and sparse channel slots.
This does not restore all instrument dialog fields or expose every archived
historical trace in the legacy display UI.

Preview 0.69.0 exposes stored autocorrelation, cross-correlation and impulse
response in the legacy view and curve workspace. The stored view is
independent per plot, can filter by recorded reference, and never shows
recalculated samples as an unavailable measured trace. Correlations use signed
lag; impulses start at zero. Historical milliseconds/microseconds and reference
popup ordinals are restored. The reference checks cover calibration, lag and
amplitude, and startup profiles including a missing stored combination.

Preview 0.70.0 retains the recorded time axis and declared sample rate in
addition to channel labels and units, including slots
without recorded samples, and the source instrument's channel, acquisition,
trigger, averaging and excitation dialog parameters. Re-export retains the
original parameters after saving and reopening a portable project without its
source. The DASP sensor import preview maps selected channels into the native
acquisition session and applies host scaling without changing electrical settings.
The re-export reference check covers seven historical captures and one
multi-reference fixture containing an unused channel with a Chinese label.
It compares MAT fields and the channel and acquisition configuration returned
by Python 3.2.41. The native project test deletes the source before re-exporting.

Preview 0.71.0 connects DASP `CH n.par`/`.sts` pairs and multichannel folders
to the isolated replay host, analysis import, direct range reads and complete
streaming CSV export. It applies the same declared ADC-bin voltage mapping as
Python `daq/replay.py` and rejects mismatched channel lengths and rates. The
sample clock and electrical calibration remain marked unverified, and native
recordings of a replay retain the source conversion metadata.
The recording reference check covers a multichannel directory, a `.par`
entry point, an `.sts` entry point, and complete CSV export. Both shipped
windows were exercised with a 513-sample pair. Native integration tests
also cover the single-sample tail, cancellation, corrupt ADC codes, and
the conversion metadata after re-recording.

Preview 0.72.0 adds both full-matrix and independent-input inverse diagnostics.
It retains the target and reconstructed response matrices alongside inferred
inputs, publishes group-specific PSD, cumulative and motion-only third-octave
curves in an undoable workspace operation, and exports complex matrices and
axis labels. Projects restore the result for export and correlated synthesis
from either inferred inputs or reconstructed responses. The native tests
exercise three axes, regularization residuals, unit conversion, CSV export,
project save/reopen, response synthesis and workspace undo.

Preview 0.73.0 assembles models from phase-bearing and magnitude-only FRFs,
including mixed matrices. If phase is incomplete, workspace-PSD forward
prediction and independent inverse verification use squared gains and
publish only the per-axis powers. Model and project files retain the source
phase flags. Reconstructed-response synthesis and full correlated inversion
require complete phase. A three-axis native integration test exercises
model save/reopen, forward and inverse powers, project persistence, and
the distinction between inferred-input and reconstructed-response synthesis.

Preview 0.74.0 accepts archived VNA and HDF5 measurement spectra as full
correlated inverse targets. Channel numbers follow the original recording,
including sparse slots and an operator-selected axis order. Reversed pairs
are conjugated and reciprocal spectra are combined on the shared band.
HDF5 bin power is divided by the validated frequency resolution. Missing
channel pairs are reported, and stored curves and target channel order
survive project reopen without the source file. Older HDF5 projects need
to reimport their source to attach bandwidth and channel metadata.

Preview 0.75.0 adds multi-row removal from the fitted-mode table. Remaining
modes are refitted together with the residual terms and quality checks.
Removing every mode clears reconstruction, residuals and AutoMAC while
preserving the measured input and stability poles. Cancelled, stale or
failed edits preserve the previous fit. Native fits retain their source
pole qualification. Older mode rows without explicit qualification use
an unqualified seed when refitted. The cleared fit can be reopened from
an analysis project.
The Windows format bridge opens MAT and HDF5 files with non-inheritable
handles. Parallel acquisition-host startup no longer extends their lifetime
into a child process. The archive-removal integration group was run four
consecutive times after the bridge rebuild.

Preview 0.76.0 adds the baseline modal summary CSV with a UTF-8 BOM,
driving-point metadata, modal parameters, fit error, qualification and
coherence. Unavailable values remain blank. The result export still offers
the complete identification JSON. The plot export writes comparison samples.

Preview 0.77.0 adds the acquisition quality report and JSON export in
PythonVNATest. It computes voltage statistics and throughput before trigger
segmentation, averaging or painting. The report remains available after the
host has closed and includes the final partial packet of a recording replay.
It indicates whether the voltage rails came from reported hardware limits
or configuration.

Preview 0.78.0 adds per-channel streaming DC removal. Simulated and
replayed inputs follow the same trigger, spectrum and recording pipeline.
Software triggering sees corrected samples with channel-aligned raw
prehistory retained for overload checks. A reference integration test
matches the Python/SciPy coefficients, reopens the raw recording, and
checks that processed VNA, HDF5, NPZ and JSON snapshots are only filtered
once. The new quality report includes processed block and cumulative
statistics when correction was applied.

Preview 0.79.0 ports the USB InitAD wait, four-channel ADC zero-prefix
detector and in-process baseline memory. The memory uses 100 ms raw blocks
and the median of at most two seconds of valid block history. Changed device,
profile or input mode invalidates the associated baseline. The operator can
clear the cache in the Device menu while idle. Only first-packet and
startup metadata enter the existing raw-packet pipeline; replay continues to
use recording provenance. USB detector and cancellation tests use generated
inputs; the acquisition runtime test uses two synthetic USB packet streams
to verify restart and clear. Driver timing and actual electrode settings
remain to be qualified with the physical device.

Preview 0.80.0 adds per-backend acquisition defaults and restores the most
recently saved default after the first window paint. Defaults are versioned
JSON files in the current user's LocalAppData so the installed suite can run
from a read-only share. Saving excludes measurements, notes, captured overlays,
plot annotations and the previously selected replay file. Restoring configures
the next acquisition and keeps the existing measurement's calibration available
for export. Tests cover a fresh executable startup and subsequent acquisition,
distinct USB and NI defaults, invalid replacements and existing measurements.

Preview 0.81.0 imports acquisition and display settings from historical VNA
files, including settings-only files. It preserves supported channel fields,
timing, averaging, reference and response channels, and independently selected
plot traces and ranges. It reports the legacy analog-to-absolute trigger
mapping and leaves external/AO triggers in free run. It rejects unported
window types, 100% overlap and enabled channels beyond the four UI inputs.
The packaged format bridge is checked against the repository's `default.vna`;
integration also covers `default_original.vna` and malformed input.

Preview 0.82.0 uses power decibels for cross spectra in native live,
offline, and archived plots, retaining gaps and applying frequency
integration before the conversion. Archived VNA autospectra and PSDs
apply the original display multiplier without rescaling workspace data.
Re-export preserves the source display units and window correction fields.
Verification for 0.82.0: 219 Rust tests, 125 legacy VNA reference and GUI
checks, and eight VNA re-export comparisons passed. Both packaged windows
passed 960x600 and 1366x768 smoke checks at 192 DPI. ZIP and 7z sizes are
12,303,821 and 4,253,430 bytes.

Preview 0.83.0 restores the horizontal range from the active entry in the
historical VNA expansion history.
Chosen time and frequency units persist in VNA fields, portable projects
and acquisition defaults. Both main windows and detached plots use the
selected unit for ticks, cursor, markers, range input and plot CSV export;
data and marker coordinates remain in seconds or hertz internally.
Nyquist keeps its original real-axis coordinates when a frequency unit was saved.
Verification: 220 Rust tests, 125 legacy VNA reference and GUI checks, and
eight VNA re-export comparisons passed. Both packaged windows passed
960x600 and 1366x768 at 192 DPI. ZIP and 7z sizes are 12,330,900 and
4,254,863 bytes. Historical vertical limits and full expansion history
still require format-specific qualification.

Preview 0.84.0 reads display-space vertical limits from original MATLAB VNA
files and explicit SigLab expansion histories. Reserved auxiliary-axis rows
are excluded from the primary plot history. A Python-generated one-row
legacy matrix can contain raw-data vertical limits and keeps automatic
vertical scaling. Restored spectrum panels use the archived engineering
units and matching dB reference. Analysis and workspace arrays stay in their
calibrated units. Main and detached plot menus can step back and forward.
Native projects, acquisition defaults and the native VNA display metadata
preserve the history. Older readers use the active range in the legacy table.
Verification: 221 Rust tests, 125 legacy VNA reference and GUI checks, and
eight recorded VNA re-export checks passed. Both executables passed the
960x600 and 1366x768 window checks at 192 DPI. The ZIP and 7z integrity
checks passed at 12,380,243 and 4,226,286 bytes.

Preview 0.85.0 adds derivation verification in the VIanalysis workspace.
It keeps the PSD RMS when projecting a derived PSD into cumulative,
third-octave or approximate-time output. Direct time and synthesized
time results have distinct RMS labels. The verification follows each
curve in project, workspace and CSV/JSON exports. In-place data edits
clear the previous verification values.
Verification: 222 Rust tests and 23 Python workspace reference cases
passed, including individual PSD RMS, time RMS and third-octave peak
assertions. Opening a saved result in the native workspace showed its
11.225 N PSD RMS in the verification dialog. Packaged windows passed
960x600 and 1366x768 at 192 DPI. ZIP and 7z integrity checks passed at
12,400,022 and 4,245,491 bytes.

Preview 0.86.0 connects live and offline channel XY plots with sample-order
rendering, two-dimensional cursor and marker selection, overlays and CSV
export. Each plot can choose its own X channel and component. The setting
persists in native projects, acquisition defaults and VNA display metadata.
SigLab time-domain Lissajous profiles use the original active-channel ordinal.
Legacy FFT channel-plane profiles remain a separate compatibility case.
Verification: 224 Rust tests, 126 legacy VNA reference and GUI checks, and
eight VNA re-export checks passed. The shipped VIanalysis restored a
512-point XY pair and its overlay from an embedded project. Both packaged
windows passed 960x600 and 1366x768 at 192 DPI. ZIP and 7z integrity
checks passed at 12,430,441 and 4,271,811 bytes.

Preview 0.87.0 restores and saves SigLab FFT channel-plane settings and
exposes the same mode in native FFT plots. Archived pairs use the saved
complex bins, verify their shared frequency grid, and retain bin order,
gaps and the original optional vertical window correction. Live and
offline calculations use the FFT already computed for the current data.
Same-channel and cross-channel projections support ordinary XY interaction.
Verification: 226 Rust tests, 127 legacy VNA checks using the shipped
executables, and eight VNA re-export checks passed. The FFT reference
case used a reordered active channel list, same-channel imaginary
projections, a non-default window correction, and read back the exported
legacy fields. Both windows passed 960x600 and 1366x768 at 192 DPI.
ZIP and 7z archive checks passed at 12,435,644 and 4,279,010 bytes.
