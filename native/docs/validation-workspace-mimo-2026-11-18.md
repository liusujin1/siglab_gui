# Workspace/MIMO source checkpoint

Active goal remains: complete the original offline scope through stage D.
This checkpoint does not mark stage C or D complete.

## Build identity

The independent 0.2.0 preview ZIP/7z was built and tested before the following
workspace/MIMO additions. Its manifest correctly describes that earlier source
snapshot. These new additions currently exist in the worktree and debug builds;
they are not claimed to be present in that release archive.

No Rust dependency version was changed. Rust 1.77.2 and locked crates remain in use.
No production Python sources, update feeds or device electrical settings changed.

## New source

- core/mimo.rs: joint windowed spectral estimation, full complex spectral
  matrices, correlated/independent inputs, forward prediction, full and
  independent inverse PSDs, regularization and pseudoinverse.
- core/curves.rs: log-frequency PCHIP controls, adaptive point sampling,
  magnitude editing retaining phase, PSD addition/subtraction, stitch/blend,
  scalar PSD/time transfer derivation and coherence correction.
- core/workspace.rs: typed real/complex curves, nullable missing samples,
  units, provenance, identities, transactions, undo/redo and analysis import.
- formats/workspace.rs: atomic native workspace files, tagged curve CSV with
  complex components, Unicode and explicit missing positions.
- common.rs exposes development checks through --mimo, --curve-operation and
  --workspace-batch. These are native Rust implementations, not Python wrappers.

## Evidence

- `cargo +1.77.2 test --locked --workspace`: 45 tests passed.
- `check-mimo-reference.py`: 15 cases passed. Full-rank and supported singular
  cases compare to Python; duplicated input columns are checked against the
  canonical minimum-norm solution, since a floating-point LU in the baseline
  can sometimes accept numerical pivots and return arbitrary column splits.
- `check-workspace-reference.py`: 13 checks passed, including Python PCHIP,
  magnitude/phase editing, adaptive points, stitching, forward/inverse PSD/time
  derivation and an undo/redo batch.
- Comparisons use rtol=1e-6 and atol=1e-10, with complex components retained.
- Native workspace/CSV tests check Unicode, phase and missing-value roundtrip,
  malformed complex cells and preserving an existing file on failed save.

## Next work

1. Connect workspace management, saved curves and operations to native windows;
   make MIMO results usable there with cancellation/progress.
2. Support selection and plotting of all imported channels, multiple datasets,
   complete curve interactions/exports and analysis settings persistence.
3. Finish physical-unit normalization (including g/Gs), full legacy calibration
   and stored spectrum/FRF metadata. Do not infer a force unit from a voltage label.
4. Replace continuous-recording preview limits with range/lazy reading and
   complete text/gzip compatibility. Preserve time provenance and detect gaps.
5. Implement modal identification/candidate methods with the baseline quality
   gates, native software projection/animation and vnamodal interoperability.
6. Complete Excel, sensor/logs, IDE/HAC/Cangfu/SDM and frequency-only imports,
   then the remaining offline acquisition/trigger/smart-hit/excitation workflows.
7. Audit every row in offline-development.md before claiming the goal complete.

Win7, actual shared-drive timing, physical NI/USB and stage E publishing remain
separate acceptance work. They do not block continued offline implementation.
