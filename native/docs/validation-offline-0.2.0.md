# Offline processing preview 0.2.0

Baseline: Python 3.2.41. Source: codex/rust-native-migration worktree.
This is an intermediate checkpoint toward the active stage-D offline goal,
not stage-D completion.

## Implemented and checked

- Full loaded arrays remain in an Arc<Dataset>; the former 4096-point frame no
  longer limits offline analysis or raw dataset export.
- Distinct raw-to-engineering conversion type; numerical calibration applied once.
- Range selection, Butterworth high/low/band-pass, linear detrend, outer padding,
  forward/backward filtering and edge cropping.
- Welch, periodogram and symmetric-Hann Matlab tfestimate conventions.
- Complex FFT/cross/FRF, coherence, correlations, impulse response, quantity
  integration, cumulative 3-sigma, third-octave velocity and dynamic stiffness.
- Core reference comparisons preserve complex phase and undefined positions.
  Mean-removed rectangular DC is explicitly zero, rather than an arbitrary
  ratio of floating-point residuals.
- Loading, analysis and saves run off the control/UI thread; cancel is supported
  between processing blocks/channels; a failed job retains the prior dataset/result.
- A native parameter form and 13 plot kinds are connected to the two-window app.
- Workspace Rust tests: 33 passed, including full-data/processing/export/failure
  integration and both executables' host/exit checks.
- Undefined integration DC and NaN magnitudes stay missing instead of becoming
  a finite logarithmic display floor.
- 12 cases against the actual Python analysis code and SciPy, with
  rtol=1e-6 and atol=1e-10. Inputs cover odd/even blocks, nonzero overlap,
  three estimators, filters, detrend, integrations and correlations.
- Visible 960x600 analysis window: form fits, coefficients/units/reference are
  editable, calculation returns normally, autocorrelation shows negative lags.

## Pending

The active inventory remains native/docs/offline-development.md. It still
includes workspace operations, MIMO, modal identification and software 3D,
historical format variants, Excel, native modal sessions, full plot interaction,
all-channel selection and more. Sensor-specific unit normalization and imported
legacy spectral/calibration metadata need additional cases.

Continuous recording directory import still has a one-million-sample preview
limit. Its status must say preview; this checkpoint does not claim full-record
analysis/export. Arbitrary range/lazy reading is part of the remaining work.

No real hardware, Win7, high-DPI or target shared-drive acceptance was performed
in this offline checkpoint. No production update channel is enabled.
