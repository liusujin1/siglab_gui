"""Export development-only references from the frozen Python 3.2.41 baseline."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

import numpy as np
import scipy
from scipy import signal

from python_vna import __version__
from python_vna.daq.base import BackendFrame
from python_vna.signal_pipeline import compute_fft


def complex_pairs(values):
    array = np.asarray(values)
    return np.stack([array.real, array.imag], axis=-1).tolist()


def export(output: Path) -> None:
    if __version__ != "3.2.41":
        raise SystemExit("Reference baseline has changed; review before regenerating golden data.")
    rng = np.random.default_rng(20261117)
    cases = []
    for size in (63, 64, 255, 256, 1024):
        for window_name in ("boxcar", "hann"):
            rate = 2560.125
            time = np.arange(size) / rate
            values = rng.normal(size=size) + .2 + np.sin(2 * np.pi * 97 * time)
            frame = BackendFrame(
                sample_rate=rate, channel_names=["ai0"], data=values[np.newaxis, :],
                timestamps=time, frame_index=0, metadata={"processing_window": window_name},
            )
            frequencies, fft = compute_fft(frame)
            _, psd = signal.periodogram(values, rate, window=window_name, detrend="constant")
            cases.append({
                "name": f"{window_name}-{size}", "size": size, "rate": rate,
                "window": window_name, "input": values.tolist(),
                "frequencies": frequencies.tolist(), "rms_fft": complex_pairs(fft[0]),
                "psd": psd.tolist(),
            })
    frames = []
    powers, crosses = [], []
    rate, size = 2048.0, 128
    for _ in range(5):
        reference = rng.normal(size=size)
        response = 2 * np.roll(reference, 3) + .1 * rng.normal(size=size)
        frames.append([reference.tolist(), response.tolist()])
        _, pxx = signal.periodogram(reference, rate, window="hann", detrend="constant")
        _, pyy = signal.periodogram(response, rate, window="hann", detrend="constant")
        _, pxy = signal.csd(reference, response, rate, window="hann", nperseg=size,
                            noverlap=0, detrend="constant", scaling="density")
        powers.append([pxx, pyy])
        crosses.append([pxx.astype(complex), pxy])
    psd = np.mean(powers, axis=0)
    cross = np.mean(crosses, axis=0)
    frf = cross / psd[0]
    coherence = np.abs(cross) ** 2 / (psd[0] * psd)
    payload = {
        "baseline": __version__, "numpy": np.__version__, "scipy": scipy.__version__,
        "rtol": 1e-6, "atol": 1e-10, "cases": cases,
        "averaging": {
            "rate": rate, "frames": frames, "psd": psd.tolist(),
            "cross": complex_pairs(cross), "frf": complex_pairs(frf),
            "coherence": coherence.tolist(),
        },
    }
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps(payload, indent=2, allow_nan=False) + "\n", encoding="utf-8")
    print(f"Reference: {output} ({len(cases)} FFT/PSD cases + averaged FRF/coherence)")


def inventory(output: Path) -> None:
    samples = []
    for path in sorted((ROOT / "dsa" / "vna").glob("*")):
        if path.suffix.lower() not in (".mat", ".vna"):
            continue
        samples.append({
            "path": path.relative_to(ROOT).as_posix(), "bytes": path.stat().st_size,
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "native_read": "not_implemented", "win7_read": "not_tested",
        })
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(json.dumps({
        "baseline": __version__,
        "git_head": subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
        "samples": samples,
        "missing_sample_categories": ["continuous_recording", "sensor_logs", "Excel", "vnamodal"],
    }, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--output", type=Path, default=ROOT / "native/baseline/golden.json")
    parser.add_argument("--inventory", action="store_true")
    args = parser.parse_args()
    export(args.output)
    if args.inventory:
        inventory(ROOT / "native/baseline/historical-files.json")
