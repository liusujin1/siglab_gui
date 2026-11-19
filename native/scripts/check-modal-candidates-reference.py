"""Candidate and local-preview fidelity against the Python implementation."""
import argparse
from dataclasses import asdict, replace
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.diagnostic.modal_candidates import CandidateSettings, prepare_candidate_input, search_modal_candidates
from python_vna.diagnostic.modal_identification import FRFMeasurement, ModalSettings, prepare_modal_input, fit_local_preview


def curves(frequencies=(3., 12., 52.)):
    f = np.linspace(.2, 80., 2400)
    shapes = np.array([[1., .05, .4], [.1, 2., -.3], [-.2, .8, 1.]])[:, :len(frequencies)]
    h = np.zeros((len(f), 3), complex)
    for i, frequency in enumerate(frequencies):
        q = f / frequency
        h += (-q**2 / (1-q**2+2j*.015*q))[:, None] * shapes[:, i]
    return [{"label": f"P{i}", "frequency_hz": f, "values": h[:, i]} for i in range(3)]


def encoded(values):
    return [[float(v.real), float(v.imag)] if np.isfinite(v) else None for v in values]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    count = 0
    with tempfile.TemporaryDirectory(prefix="vna-candidate-reference-") as temporary:
        root = Path(temporary)

        def invoke(flag, request, extra=()):
            source, destination = root/"request.json", root/"result.json"
            source.write_text(json.dumps(request, allow_nan=False), encoding="utf-8")
            subprocess.run([str(checker), flag, str(source), "--output", str(destination), "--no-dialog", *extra],
                check=True, timeout=90, capture_output=True)
            return json.loads(destination.read_text(encoding="utf-8"))

        for method in ("cmif", "prominence", "segmented", "consensus"):
            raw = curves()
            settings = CandidateSettings(method=method, band_width_hz=32., maximum_order=12)
            expected = search_modal_candidates(prepare_candidate_input(raw, settings))
            actual = invoke("--modal-candidates", {"curves": [{"label": c["label"],
                "frequency_hz": c["frequency_hz"].tolist(), "values": encoded(c["values"])} for c in raw],
                "settings": asdict(settings)})
            np.testing.assert_allclose(actual["frequency_hz"], expected["frequency_hz"], rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(np.asarray(actual["indicator_db"], float), expected["indicator_db"],
                rtol=1e-6, atol=1e-10, equal_nan=True)
            found = [row["frequency_hz"] for row in actual["candidates"]]
            for truth in (3., 12., 52.):
                assert any(abs(f-truth)<.15 for f in found), (method, truth, found)
            if method in ("cmif", "prominence"):
                np.testing.assert_allclose(found, [c["frequency_hz"] for c in expected["candidates"]], rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose([c["score"] for c in actual["candidates"]],
                    [c["score"] for c in expected["candidates"]], rtol=1e-6, atol=1e-10)
            if method == "consensus":
                assert all(c["confirmed"] and set(c["families"])=={"spectral", "pole"} for c in actual["candidates"])
            assert all("mass_kg" not in c for c in actual["candidates"])
            count += 1
            print(f"Candidate {method} passed.", flush=True)
        raw = curves()
        for c in raw:
            c["values"][300:340] = np.nan
        settings = CandidateSettings()
        expected = search_modal_candidates(prepare_candidate_input(raw, settings))
        actual = invoke("--modal-candidates", {"curves": [{"label": c["label"], "frequency_hz": c["frequency_hz"].tolist(),
            "values": encoded(c["values"])} for c in raw], "settings": asdict(settings)})
        assert all(v is None for v in actual["indicator_db"][300:340])
        np.testing.assert_allclose(np.asarray(actual["indicator_db"], float), expected["indicator_db"],
            rtol=1e-6, atol=1e-10, equal_nan=True)
        count += 1
        for bad in (False, True):
            raw = curves((12.,))
            if bad:
                raw[2]["values"] = np.random.default_rng(53).normal(size=2400) + 1j*np.random.default_rng(54).normal(size=2400)
            measurements = [FRFMeasurement(c["label"], "synthetic", "force", c["label"], c["label"], 0, (i,0,0),
                c["frequency_hz"], c["values"], "m/s^2") for i,c in enumerate(raw)]
            settings = ModalSettings(maximum_order=12)
            expected = fit_local_preview(prepare_modal_input(measurements, 0, settings), 12.)
            rows = []
            for m in measurements:
                row = asdict(m)
                row["frequency_hz"] = m.frequency_hz.tolist()
                row["values"] = encoded(m.values)
                row["coherence"] = []
                rows.append(row)
            actual = invoke("--modal-local", {"measurements": rows, "driving_index": 0, "settings": asdict(settings)},
                ["--frequency", "12"])
            assert actual["mass_kg"] is None and actual["preview_only"] and actual["normalization"]=="display_only"
            assert actual["accepted"] == expected["accepted"].tolist()
            for value, reference, accepted in zip(actual["coefficients"], expected["coefficients"], actual["accepted"]):
                if accepted:
                    np.testing.assert_allclose(complex(*value), reference, rtol=1e-4, atol=1e-5)
                else:
                    assert value is None
            np.testing.assert_allclose(actual["frequency_hz"], expected["frequency_hz"], rtol=1e-4)
            np.testing.assert_allclose(actual["damping_ratio"], expected["damping_ratio"], rtol=.005)
            count += 1
    print(f"{count} candidate/local-preview reference checks passed.")


if __name__ == "__main__":
    main()
