"""Development-only checks against the Python joint estimator/PSD derivation."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.analysis_algorithms import compute_mimo_transfer_function_welch
from python_vna.analysis_derivation import (
    diagonal_psd_matrix, fully_correlated_psd_matrix, invert_mimo_independent_input_psd,
    invert_mimo_input_psd, predict_mimo_response_psd, solve_mimo_independent_psd,
)


def encoded(frequencies, matrix):
    matrix = np.asarray(matrix, dtype=complex)
    return {"frequencies": list(frequencies),
            "values": np.stack((matrix.real, matrix.imag), axis=-1).tolist()}


def decoded(spectrum):
    data = np.asarray(spectrum["values"], dtype=float)
    return np.asarray(spectrum["frequencies"]), data[..., 0] + 1j * data[..., 1]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    count = 0
    with tempfile.TemporaryDirectory(prefix="vna-mimo-reference-") as temporary:
        root = Path(temporary)

        def invoke(request):
            nonlocal count
            source, destination = root / "request.json", root / "result.json"
            source.write_text(json.dumps(request), encoding="utf-8")
            result = subprocess.run([str(checker), "--mimo", str(source), "--output", str(destination), "--no-dialog"],
                                    timeout=30, capture_output=True)
            if result.returncode:
                raise RuntimeError(result.stderr.decode(errors="replace"))
            count += 1
            return json.loads(destination.read_text(encoding="utf-8"))

        def compare(result, frequencies, values):
            native_f, native_values = decoded(result["spectrum"])
            np.testing.assert_allclose(native_f, frequencies, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(native_values, values, rtol=1e-6, atol=1e-10)

        frequencies = np.array([1.0, 2.0, 3.0])
        psd = np.array([[3, 2, 1], [1, 4, 2], [2, 3, 5]], dtype=float)
        phases = np.array([0.2, -0.3, 0.7])
        independent = diagonal_psd_matrix(psd)
        correlated = fully_correlated_psd_matrix(psd, phases)
        compare(invoke({"operation": "diagonal", "frequencies": frequencies.tolist(), "psd": psd.tolist()}),
                frequencies, independent)
        compare(invoke({"operation": "fully_correlated", "frequencies": frequencies.tolist(),
                        "psd": psd.tolist(), "phase": [phases.tolist()]}), frequencies, correlated)
        h = np.tile(np.array([[1+.2j, .2, .1j], [.1j, 2, -.3j], [.2, .1j, 1.5]], complex), (3, 1, 1))
        transfer = encoded(frequencies, h)
        for source_psd in (independent, correlated):
            out_f, output = predict_mimo_response_psd(frequencies, h, source_psd)
            compare(invoke({"operation": "predict", "transfer": transfer,
                            "input_psd": encoded(frequencies, source_psd)}), out_f, output)
            for floor in (0.0, .01):
                inv_f, expected = invert_mimo_input_psd(frequencies, h, output, regularization_floor=floor)
                compare(invoke({"operation": "invert", "transfer": transfer,
                                "target_psd": encoded(frequencies, output), "regularization_floor": floor}),
                        inv_f, expected)
        target = np.real(np.diagonal(predict_mimo_response_psd(frequencies, h, independent)[1], axis1=1, axis2=2))
        for floor in (0.0, .01):
            result = invoke({"operation": "invert_independent", "transfer": transfer,
                             "target_psd": target.tolist(), "regularization_floor": floor})["solution"]
            expected_f, expected = invert_mimo_independent_input_psd(frequencies, h, target, regularization_floor=floor)
            np.testing.assert_allclose(result["frequencies"], expected_f, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(result["input_psd"], expected, rtol=1e-6, atol=1e-10)

        # The diagonal of the prediction is independent of unavailable FRF phases.
        magnitude = np.abs(h)
        for floor in (0.0, .25):
            result = invoke({"operation": "invert_independent", "transfer": encoded(frequencies, magnitude),
                             "target_psd": target.tolist(), "regularization_floor": floor})["solution"]
            expected_f, expected_input, expected_response = solve_mimo_independent_psd(
                frequencies, h, target, regularization_floor=floor)
            native_f, native_response = decoded(result["predicted_psd"])
            np.testing.assert_allclose(native_f, expected_f, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(result["input_psd"], expected_input, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(np.diagonal(native_response.real, axis1=1, axis2=2),
                                       expected_response, rtol=1e-6, atol=1e-10)

        rng = np.random.default_rng(623)
        independent_time = rng.normal(size=(3, 8192))
        inputs = independent_time.copy()
        inputs[1] += .7 * inputs[0]
        inputs[2] += .3 * inputs[0] - .2 * inputs[1]
        mix = np.array([[2, -.4, .1], [.3, 1.2, -.7], [.4, -.6, 1.7]])
        outputs = mix @ inputs
        for block, overlap, floor in ((512, 0.0, 1e-9), (513, 50.0, 1e-9), (4096, 0.0, 0.0)):
            expected_f, expected = compute_mimo_transfer_function_welch(
                inputs, outputs, 1024.0, block, overlap_percent=overlap, regularization_floor=floor)
            result = invoke({"operation": "estimate", "inputs": inputs.tolist(), "outputs": outputs.tolist(),
                             "sample_rate": 1024.0, "options": {
                                 "block_size": block, "overlap_percent": overlap, "regularization_floor": floor}})
            compare(result, expected_f, expected)
        singular = np.vstack((independent_time[0], np.zeros_like(independent_time[0])))
        response = (singular[0] * 3)[None, :]
        expected_f, expected = compute_mimo_transfer_function_welch(
            singular, response, 1024.0, 512, overlap_percent=0.0, regularization_floor=0.0)
        compare(invoke({"operation": "estimate", "inputs": singular.tolist(), "outputs": response.tolist(),
                        "sample_rate": 1024.0, "options": {
                            "block_size": 512, "overlap_percent": 0.0, "regularization_floor": 0.0}}),
                expected_f, expected)
        # Duplicated columns are not individually identifiable. NumPy's solve
        # sometimes accepts roundoff pivots and yields arbitrary coefficients;
        # explicitly require the canonical minimum-norm answer here.
        duplicated = np.vstack((independent_time[0], independent_time[0]))
        response = (duplicated[0] * 3)[None, :]
        duplicate_result = invoke({"operation": "estimate", "inputs": duplicated.tolist(),
            "outputs": response.tolist(), "sample_rate": 1024.0, "options": {
                "block_size": 512, "overlap_percent": 0.0, "regularization_floor": 0.0}})
        duplicate_f, duplicate_h = decoded(duplicate_result["spectrum"])
        np.testing.assert_allclose(duplicate_h, np.full_like(duplicate_h, 1.5), rtol=1e-6, atol=1e-10)
    print(f"{count} joint MIMO/full spectral matrix reference cases passed "
          "(rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
