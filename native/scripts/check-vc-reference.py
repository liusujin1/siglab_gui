"""Development comparisons to the shipped Python 3.2.41 VC definitions."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.ui.analysis_viewer import (
    VC_REFERENCE_NAMES,
    _vc_reference_frequency_velocity,
    _vc_reference_acceleration_psd,
    _vc_reference_acceleration_psd_for_transfer_grid,
    _vc_reference_band_edges,
)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checks = 0
    with tempfile.TemporaryDirectory(prefix="native-vc-") as temporary:
        root = Path(temporary)
        # Include densely spaced transfer points and unsorted/duplicate inputs.
        grid = np.concatenate((np.linspace(0, 1024, 8193), [np.nan, -1, 10, 10]))[::-1]
        grid_file = root / "grid.json"
        grid_file.write_text(json.dumps([v for v in grid if np.isfinite(v)]), encoding="utf-8")
        for name in VC_REFERENCE_NAMES:
            target = root / "result.json"
            subprocess.run([str(args.checker.resolve()), "--vc-reference", name,
                            "--grid", str(grid_file), "--output", str(target), "--no-dialog"],
                           check=True, timeout=30)
            actual = json.loads(target.read_text(encoding="utf-8"))
            for key, expected in (
                ("velocity", _vc_reference_frequency_velocity(name)),
                ("psd", _vc_reference_acceleration_psd(name)),
            ):
                np.testing.assert_allclose(actual[key]["x"], expected[0], rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(actual[key]["y"], expected[1], rtol=1e-6, atol=1e-10)
                checks += 1
            np.testing.assert_allclose(actual["band_edges"], _vc_reference_band_edges(name),
                                       rtol=1e-6, atol=1e-10)
            checks += 1
            expected_x, expected_y = _vc_reference_acceleration_psd_for_transfer_grid(name, grid)
            dense_x = np.asarray(actual["dense"]["x"])
            dense_y = np.asarray(actual["dense"]["y"])
            np.testing.assert_allclose(dense_x, expected_x, rtol=1e-6, atol=1e-10)
            # Rounded third-octave bands overlap at some boundaries. Python
            # argsort/unique uses an unstable tie order there; native keeps
            # the earlier band. Validate both against their actual bands.
            lower, upper = _vc_reference_band_edges(name)
            centers, velocity = _vc_reference_frequency_velocity(name)
            density = (velocity / 1e6) ** 2 / (upper - lower)
            for f, y, prior in zip(dense_x, dense_y, expected_y):
                mask = ((f >= lower - 1e-10) & (f <= upper + 1e-10)) | np.isclose(f, centers, rtol=0, atol=1e-10)
                candidates = density[mask] * (2 * np.pi * f) ** 2
                assert np.any(np.isclose(y, candidates, rtol=1e-6, atol=1e-10)), (name, f, y)
                if not np.isclose(y, prior, rtol=1e-6, atol=1e-10):
                    assert mask.sum() >= 2, (name, f, y, prior)
                    assert np.any(np.isclose(prior, candidates, rtol=1e-6, atol=1e-10)), (name, f, prior)
            checks += 1
    print(f"{checks} VC reference comparisons passed (rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
