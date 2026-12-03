"""Native LSCF/LSFD acceptance against the actual Python modal implementation."""
import argparse
from dataclasses import asdict, replace
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

REPOSITORY = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPOSITORY))
from python_vna.diagnostic.modal_identification import (
    FRFMeasurement, ModalSettings, fit_selected_poles, identify_modes, prepare_modal_input,
)


def measurements(modes, *, unit="m/s^2", minimum=.5, maximum=40, noise=0.):
    f = np.linspace(minimum, maximum, 1200)
    w = 2 * np.pi * f
    shapes = np.array([[1., .5, -.3], [1., -.7, .8], [1., .9, .2]])
    h = np.zeros((len(f), 3), dtype=complex)
    for shape, (frequency, damping, mass) in zip(shapes, modes):
        wn = 2 * np.pi * frequency
        h += shape[None, :] / mass / (wn**2 - w[:, None]**2 + 2j * damping * wn * w[:, None])
    if unit != "m":
        h *= -w[:, None]**2
    if unit == "g":
        h /= 9.80665
    if noise:
        rng = np.random.default_rng(422)
        h += noise * np.max(abs(h), axis=0) * (rng.normal(size=h.shape) + 1j * rng.normal(size=h.shape))
    return [FRFMeasurement(f"P{i}-X", "synthetic", "force", f"ai{i}", f"P{i}", 0, (i, 0, 0),
        f.copy(), h[:, i].copy(), unit, force_axis=0) for i in range(3)]


def encoded_measurement(measurement):
    raw = asdict(measurement)
    raw["frequency_hz"] = measurement.frequency_hz.tolist()
    raw["values"] = np.column_stack((measurement.values.real, measurement.values.imag)).tolist()
    raw["coherence"] = [] if measurement.coherence is None else [
        float(v) if np.isfinite(v) else None for v in measurement.coherence]
    return raw


def native_pole(pole):
    return {"frequency_hz": pole["frequency_hz"], "damping_ratio": pole["damping_ratio"],
        "order": pole.get("order", 6), "stable": pole.get("stable", True), "stable_count": 3,
        "frequency_change": None, "damping_change": None, "shape_mac": None,
        "stability_reason": "reference", "vector": [], "relative_contribution": 1.}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    cases = 0
    with tempfile.TemporaryDirectory(prefix="vna-modal-reference-") as temporary:
        root = Path(temporary)

        def invoke(raw, settings, selected=None):
            source, output = root / "request.json", root / "result.json"
            request = {"measurements": [encoded_measurement(m) for m in raw],
                "driving_index": 0, "settings": asdict(settings),
                "selected_poles": None if selected is None else [native_pole(p) for p in selected]}
            source.write_text(json.dumps(request, ensure_ascii=False, allow_nan=False), encoding="utf-8")
            completed = subprocess.run([str(checker), "--modal-identify", str(source), "--output", str(output),
                "--no-dialog"], capture_output=True, text=True, timeout=90)
            if completed.returncode:
                raise AssertionError(completed.stderr)
            return json.loads(output.read_text(encoding="utf-8"))

        for modes in [
            [(10., .02, 12.)],
            [(10., .02, 12.), (24., .035, 30.)],
            [(10., .02, 12.), (10.8, .025, 30.)],
        ]:
            settings = ModalSettings(maximum_order=14)
            raw = measurements(modes)
            baseline = identify_modes(prepare_modal_input(raw, 0, settings))
            native = invoke(raw, settings)
            assert len(native["modes"]) == len(baseline["modes"]) == len(modes), native["diagnostics"]
            for result, expected, truth in zip(native["modes"], baseline["modes"], modes):
                np.testing.assert_allclose(result["frequency_hz"], [truth[0]], rtol=.002)
                np.testing.assert_allclose(result["damping_ratio"], [truth[1]], rtol=.05)
                np.testing.assert_allclose(result["mass_kg"], [truth[2]], rtol=.02)
                np.testing.assert_allclose(result["mass_kg"], expected["mass_kg"], rtol=.02)
                assert result["status"] == "有效", result["status"]
                shape = np.asarray(result["shape"])
                np.testing.assert_allclose(shape[:, 0] + 1j * shape[:, 1], expected["shape"], rtol=1e-6, atol=1e-10)
            assert max(native["channel_errors"]) < 1e-6
            assert any(p["stable_count"] >= 3 for p in native["poles"])
            cases += 1
            print(f"Modal exact case {cases} passed.", flush=True)

        modes = [(325., .004, 12.), (361., .002, 30.), (374., .003, 20.)]
        raw = measurements(modes, unit="m", minimum=300, maximum=420)
        native = invoke(raw, ModalSettings())
        assert len(native["modes"]) == 3, native["diagnostics"]
        for actual, truth in zip(native["modes"], modes):
            np.testing.assert_allclose(actual["frequency_hz"], truth[0], rtol=.002)
            np.testing.assert_allclose(actual["damping_ratio"], truth[1], rtol=.05)
            np.testing.assert_allclose(actual["mass_kg"], truth[2], rtol=.02)
        assert max(native["channel_errors"]) < 1e-6
        cases += 1
        print("High-frequency zoom case passed.", flush=True)

        settings = ModalSettings(maximum_order=10)
        for raw, mass in [
            (measurements([(10., .02, 12.)], unit="g"), 12.),
            ([replace(m, force_factor=2.) for m in measurements([(10., .02, 12.)])], 24.),
        ]:
            native = invoke(raw, settings)
            np.testing.assert_allclose(native["modes"][0]["mass_kg"], mass, rtol=.02)
            cases += 1

        raw = measurements([(10., .02, 12.)])
        poles = [{"frequency_hz": 10., "damping_ratio": .02, "order": 6}]
        for altered, settings, selected, phrase in [
            ([replace(m, values=-m.values) for m in raw], ModalSettings(), poles, "非正"),
            ([replace(m, values=m.values*(1+1j)) for m in raw], ModalSettings(), poles, "复模态"),
            ([replace(raw[0], values=raw[0].values*1e-6), *raw[1:]], ModalSettings(), poles, "节点"),
            (raw, ModalSettings(minimum_hz=9.8), poles, "带宽"),
            (raw, ModalSettings(), [{**poles[0], "stable": False}], "尚未连续稳定"),
            ([replace(m, coherence=np.full(len(m.frequency_hz), .5)) for m in raw], ModalSettings(), poles, "相干性"),
            ([replace(m, mass_warning="锤击加窗幅值风险") for m in raw], ModalSettings(), poles, "幅值风险"),
        ]:
            expected = fit_selected_poles(prepare_modal_input(altered, 0, settings), selected)
            native = invoke(altered, settings, selected)
            assert native["modes"][0]["mass_kg"] is None
            assert expected["modes"][0]["mass_kg"] is None
            assert phrase in native["modes"][0]["status"], native["modes"][0]
            cases += 1
        noisy = measurements([(10., .02, 12.)], noise=.0002)[:2]
        noisy[1] = replace(noisy[1], frequency_hz=noisy[1].frequency_hz[::2], values=noisy[1].values[::2])
        native = invoke(noisy, ModalSettings(maximum_order=12))
        nearby = min(native["modes"], key=lambda mode: abs(mode["frequency_hz"]-10.))
        np.testing.assert_allclose(nearby["frequency_hz"], 10., rtol=.01)
        np.testing.assert_allclose(nearby["mass_kg"], 12., rtol=.05)
        cases += 1
        source = REPOSITORY / "dsa/vna/default.vna"
        measured = root / "measured.json"
        subprocess.run([str(checker), "--inspect-legacy-vna", str(source),
                        "--output", str(measured), "--no-dialog"], check=True, timeout=30)
        curves = json.loads(measured.read_text(encoding="utf-8"))["curves"]
        transfer = next(curve for curve in curves if curve["trace"] == "frf")
        coherence = next(curve for curve in curves if curve["trace"] == "coherence")
        metadata = transfer["provenance"]["metadata"]
        assert metadata["vna_reference_unit"] == "N"
        assert metadata["vna_response_unit"] == "m/s^2"
        warning = metadata["native_modal_amplitude_warning"]
        assert warning
        raw = [FRFMeasurement(
            transfer["name"], str(source), "ai0", "ai1", "P1", 0, (0., 0., 0.),
            np.asarray(transfer["data"]["x"]),
            np.asarray([complex(*value) if value is not None else complex(np.nan, np.nan)
                        for value in transfer["data"]["y"]]),
            metadata["vna_response_unit"], force_unit=metadata["vna_reference_unit"],
            force_axis=0, coherence=np.asarray(coherence["data"]["y"], dtype=float), mass_warning=warning,
        )]
        for settings in [ModalSettings(minimum_hz=195., maximum_hz=242., maximum_order=14), ModalSettings()]:
            expected = identify_modes(prepare_modal_input(raw, 0, settings))
            native = invoke(raw, settings)
            assert native["modes"] and native["reconstructed"] is not None, native["diagnostics"]
            assert all(mode["mass_kg"] is None and warning in mode["status"] for mode in native["modes"])
            if settings.maximum_hz:
                assert len(native["modes"]) == len(expected["modes"]) == 1
                np.testing.assert_allclose(native["modes"][0]["frequency_hz"], expected["modes"][0]["frequency_hz"], rtol=.002)
                np.testing.assert_allclose(native["modes"][0]["damping_ratio"], expected["modes"][0]["damping_ratio"], rtol=.05)
                np.testing.assert_allclose(native["channel_errors"], expected["channel_errors"], rtol=1e-6, atol=1e-10)
                rust = np.asarray(native["reconstructed"])
                np.testing.assert_allclose(rust[..., 0] + 1j * rust[..., 1], expected["reconstructed"],
                                           rtol=2e-4, atol=1e-10)
            else:
                assert len(native["modes"]) == len(expected["modes"]) == 2
                np.testing.assert_allclose(
                    [mode["frequency_hz"] for mode in native["modes"]],
                    [mode["frequency_hz"] for mode in expected["modes"]], rtol=0, atol=2e-5,
                )
                np.testing.assert_allclose(
                    [mode["damping_ratio"] for mode in native["modes"]],
                    [mode["damping_ratio"] for mode in expected["modes"]], rtol=0, atol=1e-8,
                )
                np.testing.assert_allclose(native["channel_errors"], expected["channel_errors"], rtol=1e-8)
                assert all(mode["mass_kg"] is None for mode in expected["modes"])
                assert all(1e-5 < mode["damping_ratio"] < .5 for mode in native["modes"])
                assert any("阻尼拟合到达约束边界" in mode["status"] for mode in native["modes"])
            cases += 1
        print("Measured force-reference VNA: reconstruction, damping bounds, and mass qualification checked.", flush=True)
    print(f"{cases} native modal identification/quality acceptance cases passed.")


if __name__ == "__main__":
    main()
