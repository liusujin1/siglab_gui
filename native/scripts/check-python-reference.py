"""Development-only comparison; Python is never used by the shipped preview."""

import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import numpy as np
from scipy import signal
from scipy.io import loadmat


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--preview-directory", type=Path, required=True)
    args = parser.parse_args()
    checker = args.preview_directory.resolve() / "vna-native-check.exe"
    random = np.random.default_rng(20261117)
    cases = 0
    with tempfile.TemporaryDirectory(prefix="vna-native-reference-") as temporary:
        root = Path(temporary)

        def invoke(*arguments):
            subprocess.run(
                [str(checker), *map(str, arguments), "--no-dialog"],
                check=True,
                timeout=20,
                capture_output=True,
            )

        for count in (127, 128, 1023, 1024, 4095, 4096):
            sample_rate = 4096.0
            values = random.normal(size=(4, count))
            values[1] = -2.5 * values[0]
            values[2] += 0.25
            path = root / f"reference-{count}.npz"
            np.savez_compressed(
                path,
                sample_rate=np.array(sample_rate),
                **{f"time_ai{i}": row for i, row in enumerate(values)},
            )
            output = root / "result.json"
            invoke("--analyze", path, "--output", output)
            actual = json.loads(output.read_text(encoding="utf-8"))
            frequencies, psd = signal.periodogram(
                values, fs=sample_rate, window="boxcar", detrend=False, axis=-1,
            )
            scale = np.full(count // 2 + 1, np.sqrt(2.0))
            scale[0] = 1.0
            if count % 2 == 0:
                scale[-1] = 1.0
            transform = np.fft.rfft(values, axis=-1) * scale / count
            cross = transform[0].conj() * transform
            encoded_fft = np.asarray(actual["fft"])
            encoded_cross = np.asarray(actual["cross_spectrum"])
            encoded_frf = np.asarray(actual["frf"])
            pairs = (
                (actual["frequencies"], frequencies),
                (encoded_fft[..., 0] + 1j * encoded_fft[..., 1], transform),
                (actual["autospectrum"], np.abs(transform) ** 2),
                (actual["psd"], psd),
                (encoded_cross[..., 0] + 1j * encoded_cross[..., 1], cross),
                (encoded_frf[..., 0] + 1j * encoded_frf[..., 1], cross / np.abs(transform[0]) ** 2),
                (actual["coherence"], np.ones_like(psd)),
            )
            for observed, expected in pairs:
                np.testing.assert_allclose(observed, expected, rtol=1e-6, atol=1e-10)
            # Verify MAT output with an independent reader as well as Rust's own.
            exported = root / f"reference-{count}.mat"
            invoke("--convert", path, "--output", exported)
            mat = loadmat(exported)
            np.testing.assert_allclose(mat["raw_volts"].T, values, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(mat["time"].ravel(), np.arange(count) / sample_rate)
            cases += 1
    print(f"{cases} four-channel NumPy/SciPy spectrum and MAT cases passed "
          "(rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
