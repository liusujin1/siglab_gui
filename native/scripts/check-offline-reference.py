"""Compare native offline processing with the project's Python 3.2.41 code."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np
from scipy import signal

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna import analysis_algorithms as baseline


def close(actual, expected, name):
    try:
        dtype = complex if np.iscomplexobj(expected) else float
        np.testing.assert_allclose(np.asarray(actual, dtype=dtype), expected, rtol=1e-6, atol=1e-10,
                                   equal_nan=True)
    except AssertionError as error:
        raise AssertionError(name) from error


def complex_values(value):
    value = np.asarray(value, dtype=float)
    return value[..., 0] + 1j * value[..., 1]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    rng = np.random.default_rng(20261117)
    cases = [
        {},
        {"block_size": 513, "overlap_percent": 50.0},
        {"method": "periodogram", "window": "boxcar", "block_size": 4096},
        {"method": "periodogram", "window": "hann_symmetric", "detrend": False},
        {"method": "matlab_tfestimate", "block_size": 512, "overlap_percent": 0.0},
        {"quantity": "velocity"},
        {"quantity": "displacement", "integration_highpass_hz": 8.0},
        {"filter": {"detrend_enabled": True}},
        {"filter": {"lowpass_enabled": True, "lowpass_hz": 120.0}},
        {"filter": {"highpass_enabled": True, "highpass_hz": 10.0, "order": 3}},
        {"filter": {"lowpass_enabled": True, "lowpass_hz": 120.0,
                    "highpass_enabled": True, "highpass_hz": 10.0, "order": 2}},
        {"sample_start": 123, "sample_end": 2350, "correlations": True},
    ]
    with tempfile.TemporaryDirectory(prefix="vna-offline-reference-") as temporary:
        root = Path(temporary)
        count, rate = 4097, 1024.0
        time = np.arange(count) / rate
        raw = rng.normal(size=(3, count))
        raw[1] += 2 * np.sin(2 * np.pi * 35 * time) + 0.1 * time
        raw[2] = -2.5 * raw[0] + 0.01 * raw[2]
        source = root / "source.npz"
        np.savez_compressed(source, sample_rate=np.array(rate),
                            **{f"time_ai{i}": row for i, row in enumerate(raw)})
        for index, updates in enumerate(cases):
            options = {
                "block_size": 512, "overlap_percent": 50.0, "sample_start": 0,
                "method": "welch", "window": "hann_periodic", "detrend": True,
                "quantity": "acceleration", "trim_filter_edges": True, "correlations": False,
                "calibrations": [{"factor": factor, "unit": "m/s^2"} for factor in (2.0, 0.5, 3.0)],
                **updates,
            }
            config, output = root / "options.json", root / "result.json"
            config.write_text(json.dumps(options), encoding="utf-8")
            subprocess.run([str(checker), "--offline-analyze", str(source),
                            "--analysis-config", str(config), "--output", str(output), "--no-dialog"],
                           check=True, capture_output=True, timeout=30)
            actual = json.loads(output.read_text(encoding="utf-8"))
            start, end = options["sample_start"], options.get("sample_end", count)
            work = raw[:, start:end] * np.array([2.0, 0.5, 3.0])[:, None]
            filter_config = baseline.FilterConfig(**options.get("filter", {}))
            filtered = [baseline.apply_filter_to_signal(row, rate, filter_config) for row in work]
            trim = filtered[0][1] if options["trim_filter_edges"] else 0
            work = np.array([row[trim:len(row)-trim] if trim else row for row, _ in filtered])
            close(actual["time_axis"], np.arange(start + trim, end - trim) / rate, f"{index}: time axis")
            block = work.shape[1] if options["method"] == "periodogram" else min(options["block_size"], work.shape[1])
            window = options["window"]
            if options["method"] == "matlab_tfestimate":
                window = "hann_symmetric"
            weights = np.ones(block) if window == "boxcar" else (
                np.hanning(block) if window == "hann_symmetric" else signal.windows.hann(block, sym=False))
            detrend = options["detrend"] and options["method"] != "matlab_tfestimate"
            overlap = 0 if options["method"] == "periodogram" else round(block * options["overlap_percent"] / 100)
            kwargs = dict(fs=rate, window=weights, nperseg=block, noverlap=overlap,
                          detrend="constant" if detrend else False, scaling="density")
            frequencies, reference_psd = signal.welch(work[0], **kwargs)
            close(actual["frequencies"], frequencies, f"{index}: frequency")
            for channel, row in enumerate(work):
                result = actual["channels"][channel]
                converted = baseline.convert_acceleration_time_series(row, rate, options["quantity"],
                    highpass_enabled="integration_highpass_hz" in options,
                    highpass_hz=options.get("integration_highpass_hz", 5.0))
                close(result["time"], converted, f"{index}/{channel}: calibrated, filtered quantity")
                _, power = signal.welch(row, **kwargs)
                _, cross = signal.csd(work[0], row, **kwargs)
                if window == "boxcar" and detrend:
                    # The Python public analysis functions omit DC entirely.
                    # The native uniform axis retains it as undefined transfer/coherence.
                    reference_psd[0] = power[0] = 0.0
                    cross[0] = 0.0
                transfer = np.divide(cross, reference_psd, out=np.zeros_like(cross), where=reference_psd > 0)
                with np.errstate(invalid="ignore", divide="ignore"):
                    coherence = abs(cross)**2 / (reference_psd * power)
                close(complex_values(result["cross_psd"]), cross, f"{index}/{channel}: cross")
                close(complex_values(result["frf"]), transfer, f"{index}/{channel}: transfer")
                close(result["coherence"], coherence, f"{index}/{channel}: coherence")
                close(result["impulse_response"], np.fft.irfft(transfer), f"{index}/{channel}: impulse")
                cf, cp = baseline.convert_acceleration_psd(frequencies, power, options["quantity"],
                    highpass_enabled="integration_highpass_hz" in options,
                    highpass_hz=options.get("integration_highpass_hz", 5.0))
                actual_psd = np.asarray(result["psd"])
                select = np.isin(frequencies, cf)
                close(actual_psd[select], cp, f"{index}/{channel}: quantity PSD")
                cumulative_f, cumulative = baseline.compute_cumulative_spectrum(frequencies, actual_psd)
                close(result["cumulative"]["x"], cumulative_f, f"{index}/{channel}: cumulative frequency")
                close(result["cumulative"]["y"], cumulative, f"{index}/{channel}: cumulative")
                octave_f, octave = baseline.compute_third_octave_velocity_rms(frequencies, power, rate / block)
                close(result["third_octave"]["x"], octave_f, f"{index}/{channel}: octave frequency")
                close(result["third_octave"]["y"], octave, f"{index}/{channel}: octave")
                stiffness_f, stiffness = baseline.compute_dynamic_stiffness(frequencies, transfer, 1.0, 1.0)
                close(result["dynamic_stiffness"]["x"], stiffness_f, f"{index}/{channel}: stiffness frequency")
                close(result["dynamic_stiffness"]["y"], stiffness, f"{index}/{channel}: stiffness")
                if options["correlations"]:
                    close(result["auto_correlation"], signal.correlate(row, row, mode="full"), f"{index}/{channel}: autocorrelation")
                    close(result["cross_correlation"], signal.correlate(row, work[0], mode="full"), f"{index}/{channel}: cross correlation")
            print(f"Offline reference case {index + 1}/{len(cases)} passed.")
    print("Offline baseline comparisons passed (rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
