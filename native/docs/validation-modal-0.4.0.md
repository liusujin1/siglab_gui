# Native modal checkpoint 0.4.0

Active goal: complete the original offline scope through stage D. This is an
intermediate delivery and does not mark that goal complete.

## Numerical implementation

- Band-centered complex LSCF with bilinear mapping and QR-eliminated numerators,
  normalized SVD solves and polynomial companion eigenvalues.
- LSFD with second-order receptance coefficients, constant and 1/s^2 residuals.
- Bounded nonlinear refinement using pinned levenberg-marquardt 0.13.1 and
  nalgebra 0.32.6 on Rust 1.77.2. Frequency and damping bounds are transformed
  smoothly; fitting keeps the baseline's channel/omega weighting.
- Consecutive-order frequency/damping/MAC matching; pole-zero cancellation
  rejects unobservable poles. No peak-to-mass shortcut.
- Quality gates retain polarity, node, complexity, imaginary driving residue,
  fit/local errors, band-edge coverage, coherence, contribution and amplitude
  risk. A failed gate suppresses mass, stiffness and damping coefficients.
- Units require explicit force and response semantics. g/Gs and metric
  acceleration/velocity/displacement scales convert to SI receptance.
- Missing internal FRF samples, duplicate DOFs and mixed force axes reject;
  differing grids align within common coverage on the coarsest native grid.

## Connected native workflows

- Workspace complex FRFs feed editable point, coordinate and axis mapping.
- Frequency band/order and stability/quality settings are exposed in forms.
- Background identify/cancel, mode results, stable pole table, diagnostics,
  manual pole fitting and JSON export are connected to the shared runtime.
- Previous results survive errors. Using historical poles after an input
  change cannot carry their former stability into a reliable mass result.
- Software GDI shape preview uses complex coefficients and supports explicit
  skeleton lines, animation, original skeleton, camera rotation/pan/zoom,
  fit-to-view and amplitude. Source data and identified coefficients are intact.
- The camera applies yaw before tilt. A regression test covers the X-aligned
  model which previously stayed horizontal under an elevation drag.

## Evidence so far

- 60 Rust tests passed in the final locked 0.4.0 preview build.
- 14 native/Python acceptance cases: SDOF, separated and close modes, narrow
  high-frequency zoom, g and force factors, bad polarity, complex modes, nodes,
  band edges, unstable poles, low coherence, amplitude risk and noisy/differing
  grids. Exact gates: frequency <=0.2%, damping relative <=5%, mass <=2%;
  exact reconstruction/channel errors <1e-6.
- Runtime integration checks model export, retaining results on an invalid
  request and suppressing mass after stale pole reuse.
- Visible 960x600 GUI: three synthetic FRFs identified 10 Hz, 2% damping,
  12 kg; the result opened the native software 3D window and animated.
  The final release was rechecked after the camera fix: the X-aligned points
  correctly changed projected inclination under dragging, the orientation
  indicator stayed clear of point labels, and pause/scroll zoom worked.
- The final EXE passed all 75 reference checks: 14 modal, 12 offline, 15 MIMO,
  13 workspace, 15 recording, 6 FFT/MAT. Existing numerical checks retained
  rtol=1e-6/atol=1e-10; modal cases used the stated domain acceptance gates.
- Both shipped products passed 960x600/1366x768 average/load/exit smoke tests,
  shipped format-DLL roundtrips and x64/Windows 6.1 PE/import checks.
  Verification directory: native/target/preview-verification/621e69d46b0f468591780f72668a8ead.
- Final size: 2,183,116-byte 7z, 5,264,697-byte ZIP, 12,382,404-byte directory
  including the development checker and third-party notices.
- UI automation could click and drag owned dialogs but did not reliably type
  into their edits. Edited skeleton-line entry, right-button panning and
  advanced parameter entry are not claimed as visually automated checks;
  skeleton edge validation and camera pan/rotation are covered in Rust tests.

## Still pending

Candidate CMIF/prominence/segmented/consensus search, local SDOF preview,
reconstruction comparison plots, modal session cross-reading/writing,
camera persistence, plot/image exports and full modal workflow parity.
find_peaks 0.1.5 was inspected for the next candidate work; it is cached but
not a shipping dependency yet. Its plateau midpoint must use the inclusive
left/right midpoint to match SciPy (the published helper's range is exclusive).

The rest of offline-development.md also remains active. Real Win7, hardware,
shared-drive P95 and production update acceptance remain separate work.
