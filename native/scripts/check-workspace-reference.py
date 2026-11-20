"""Compare native curve editing/derivation to Python and exercise transactions."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.analysis_curve_editing import (
    evaluate_db_control_curve, apply_db_magnitude_profile, apply_power_db_profile,
    log_frequency_grid, sample_curve_as_db_points, stitch_frequency_curves, transfer_from_db_points,
)
from python_vna.analysis_derivation import derive_psd_from_transfer, derive_time_from_transfer, synthesize_time_from_psd
from python_vna.analysis_algorithms import compute_cumulative_spectrum, compute_third_octave_velocity_rms
from python_vna.ui.analysis_viewer import _interpolate_frequency_curve, _interpolate_linear_x_curve


def real(x, y):
    return {"x": np.asarray(x).tolist(), "y": np.asarray(y).tolist()}


def complex_curve(x, y):
    y = np.asarray(y, dtype=complex)
    return {"x": np.asarray(x).tolist(), "y": np.stack((y.real, y.imag), axis=-1).tolist()}


def check_metric(curve, kind, expected, unit):
    metrics = curve["provenance"]["metadata"]["derivation_verification"]
    metric = next(item for item in metrics if item["kind"] == kind)
    assert metric["unit"] == unit
    np.testing.assert_allclose(metric["value"], expected, rtol=1e-6, atol=1e-10)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    count = 0
    with tempfile.TemporaryDirectory(prefix="vna-workspace-reference-") as temporary:
        root = Path(temporary)

        def invoke(request, mode="--curve-operation"):
            nonlocal count
            source, target = root / "request.json", root / "result.json"
            source.write_text(json.dumps(request), encoding="utf-8")
            process = subprocess.run([str(checker), mode, str(source), "--output", str(target), "--no-dialog"],
                                     capture_output=True, timeout=30)
            if process.returncode:
                raise RuntimeError(process.stderr.decode(errors="replace"))
            count += 1
            return json.loads(target.read_text(encoding="utf-8"))

        def compare(result, x, y):
            curve = result["curve"]
            actual = np.asarray(curve["y"])
            if np.iscomplexobj(y):
                actual = actual[..., 0] + 1j * actual[..., 1]
            np.testing.assert_allclose(curve["x"], x, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(actual, y, rtol=1e-6, atol=1e-10)

        frequencies = np.logspace(0, 3, 200)
        control_f = np.array([1.0, 7.0, 55.0, 310.0, 1000.0])
        control_db = np.array([0.0, 12.0, 4.0, 16.0, 3.0])
        control = real(control_f, control_db)
        source_psd = np.exp(np.sin(np.log(frequencies))) / frequencies
        source_transfer = (2 + .2*np.cos(np.log(frequencies))) * np.exp(.4j*np.log(frequencies))
        expected_f, expected = evaluate_db_control_curve(control_f, control_db, frequencies)
        compare(invoke({"operation": "db_profile", "control": control, "targets": frequencies.tolist()}),
                expected_f, expected)
        expected_f, expected = apply_db_magnitude_profile(frequencies, source_transfer, control_f, control_db)
        compare(invoke({"operation": "apply_transfer_profile", "source": complex_curve(frequencies, source_transfer),
                        "control": control}), expected_f, expected)
        expected_f, expected = apply_power_db_profile(frequencies, source_psd, control_f, control_db)
        compare(invoke({"operation": "apply_power_profile", "source": real(frequencies, source_psd),
                        "control": control}), expected_f, expected)
        for adaptive in (False, True):
            expected_f, expected = sample_curve_as_db_points(
                frequencies, source_psd, count=5, power_values=True,
                max_count=20 if adaptive else None, error_threshold_db=.02 if adaptive else None)
            compare(invoke({"operation": "sample_db_points", "source": real(frequencies, source_psd),
                            "count": 5, "power_values": True, "maximum": 20 if adaptive else None,
                            "threshold": .02 if adaptive else None}), expected_f, expected)
        right_f = np.logspace(1, 3.5, 150)
        right_p = 2 / np.sqrt(right_f)
        expected_f, expected = stitch_frequency_curves(frequencies, source_psd, right_f, right_p, 100.0)
        compare(invoke({"operation": "stitch", "left": real(frequencies, source_psd), "right": real(right_f, right_p),
                        "split_hz": 100.0, "blend_width_hz": None}), expected_f, expected)
        for direction in ("base_to_top", "top_to_base"):
            for correct_coherence in (False, True):
                coh = np.linspace(.6, .99, len(frequencies))
                expected_f, expected = derive_psd_from_transfer(
                    frequencies, source_psd, frequencies, source_transfer, direction=direction,
                    regularization_floor=.01, coherence_frequency=frequencies, coherence_values=coh,
                    coherence_correction=correct_coherence)
                compare(invoke({"operation": "derive_power", "source": real(frequencies, source_psd),
                                "transfer": complex_curve(frequencies, source_transfer), "options": {
                                    "direction": direction, "regularization_floor": .01,
                                    "coherence": real(frequencies, coh) if correct_coherence else None}}),
                        expected_f, expected)
            time = np.arange(2048) / 2048.0
            values = np.sin(2*np.pi*37*time) + .2*np.cos(2*np.pi*79*time)
            expected_t, expected = derive_time_from_transfer(
                time, values, 2048.0, frequencies, source_transfer, direction=direction, regularization_floor=.01)
            compare(invoke({"operation": "derive_time", "source": real(time, values), "sample_rate": 2048.0,
                            "transfer": complex_curve(frequencies, source_transfer), "options": {
                                "direction": direction, "regularization_floor": .01}}), expected_t, expected)

        def curve(name, power):
            return {"id": 0, "name": name, "trace": "psd", "unit": "m^2/Hz",
                    "data": {"kind": "real", "x": [1.0, 10.0], "y": [power, power]},
                    "provenance": {"description": "reference", "source_files": [], "parent_ids": [],
                                   "analysis_options": None}, "nonpositive_clipped": False}

        base = curve("Base PSD", 1)
        response = curve("Response PSD", 1)
        base_f, base_p = np.array([1., 4., 10., 17.]), np.array([1., 2., 3., 4.])
        response_f, response_p = np.array([2., 5., 11., 20.]), np.array([10., 8., 6., 3.])
        base["data"] = {"kind": "real", **real(base_f, base_p)}
        response["data"] = {"kind": "real", **real(response_f, response_p)}
        result = invoke({"commands": [
            {"command": "add", "curve": base}, {"command": "add", "curve": response},
            {"command": "psd_transfer", "base": 1, "response": 2, "name": "PSD ratio"},
            {"command": "manual_transfer", "name": "Manual transfer", "control": control},
        ]}, "--workspace-batch")
        ratio, manual = result["document"]["curves"][-2:]
        grid = np.union1d(base_f, response_f)
        grid = grid[(grid >= 2.) & (grid <= 17.)]
        compare({"curve": ratio["data"]}, grid,
                np.sqrt(np.interp(grid, response_f, response_p) / np.interp(grid, base_f, base_p)).astype(complex))
        manual_grid = log_frequency_grid(control_f[0], control_f[-1], points=512)
        ref_f, ref_h = transfer_from_db_points(control_f, control_db, manual_grid)
        compare({"curve": manual["data"]}, ref_f, ref_h.astype(complex))
        for transfer in (ratio, manual):
            assert transfer["provenance"]["metadata"]["frf_encoding"] == "magnitude_only_db"

        result = invoke({"commands": [
            {"command": "add", "curve": curve("A", 3)},
            {"command": "add", "curve": curve("B", 1)},
            {"command": "add_power", "left": 1, "right": 2, "name": "A-B", "subtract": True},
            {"command": "undo"}, {"command": "redo"}]}, "--workspace-batch")
        assert len(result["document"]["curves"]) == 3
        assert result["document"]["curves"][-1]["data"]["y"] == [2.0, 2.0]
        assert result["can_undo"] and not result["can_redo"]
        power = curve("Reference PSD", 1)
        f = np.array([2.0, 4.0, 8.0, 16.0])
        p = np.array([0.1, 0.4, 0.3, 0.2])
        power["data"] = {"kind": "real", **real(f, p)}
        time = curve("Reference time", 1)
        tx, ty = np.array([0.0, 0.2, 0.7, 1.5]), np.array([-3., 2., -2., 0.])
        time.update(trace="time", unit="m", data={"kind": "real", **real(tx, ty)})
        result = invoke({"commands": [
            {"command": "add", "curve": power}, {"command": "add", "curve": time},
            {"command": "interpolate", "id": 1, "name": "Frequency step", "step": 0.5},
            {"command": "interpolate", "id": 2, "name": "Time step", "step": 0.1},
            {"command": "synthesize", "id": 1, "name": "Synthetic time",
             "sample_rate": 64., "count": 256, "seed": 11},
        ]}, "--workspace-batch")
        interpolated_f, interpolated_t, synthetic = result["document"]["curves"][-3:]
        np.testing.assert_equal(interpolated_f["provenance"]["parent_ids"], [1])
        compare({"curve": interpolated_f["data"]}, *_interpolate_frequency_curve(f, p, .5, log_y=True))
        compare({"curve": interpolated_t["data"]}, *_interpolate_linear_x_curve(tx, ty, .1))
        for log_y in (False, True):
            compare(
                invoke([power["data"], {"frequency": {"step_hz": 0.75}}, log_y], "--plot-interpolation"),
                *_interpolate_frequency_curve(f, p, 0.75, log_y=log_y),
            )
        shifted = tx + 0.15
        shifted_data = {"kind": "real", **real(shifted, ty)}
        for grid, points in (
            ({"time_step": {"step_s": 0.1, "duration_s": 2.0}}, None),
            ({"time_points": {"count": 9, "duration_s": 2.0}}, 9),
        ):
            compare(
                invoke([shifted_data, grid, False], "--plot-interpolation"),
                *_interpolate_linear_x_curve(shifted, ty, 0.1, duration_s=2.0, point_count=points),
            )
        expected_t, expected_y, fs = synthesize_time_from_psd(f, p, 64., sample_count=256, seed=11)
        assert fs == 64. and synthetic["unit"] == "m" and synthetic["provenance"]["metadata"]["synthetic"]
        np.testing.assert_allclose(synthetic["data"]["x"], expected_t, rtol=1e-6, atol=1e-10)
        # The generators use different PRNGs. Compare spectral magnitudes and variance.
        actual_y = np.asarray(synthetic["data"]["y"])
        np.testing.assert_allclose(np.abs(np.fft.rfft(actual_y)), np.abs(np.fft.rfft(expected_y)),
                                   rtol=1e-6, atol=1e-10)
        np.testing.assert_allclose(np.var(actual_y), np.var(expected_y), rtol=1e-6, atol=1e-10)
        check_metric(synthetic, "psd_rms", np.sqrt(np.trapezoid(p, f)), "m")
        check_metric(synthetic, "synthetic_time_rms", np.sqrt(np.mean(expected_y**2)), "m")
        tx = 12.5 + np.arange(256) / 64.
        ty = np.sin(2 * np.pi * 8 * tx) + 0.1 * np.cos(2 * np.pi * 16 * tx)
        transfer = curve("Reference FRF", 1)
        transfer.update(trace="frf", unit="V/V",
                        data={"kind": "complex", **complex_curve(f, [1., 2., 1j, 3.])})
        time["data"] = {"kind": "real", **real(tx, ty)}
        commands = [{"command": "add", "curve": time}, {"command": "add", "curve": transfer}]
        directions = ["base_to_top", "top_to_base"]
        commands.extend({"command": "derive_time", "time": 1, "transfer": 2, "name": direction,
                         "output_unit": "m", "options": {"direction": direction}} for direction in directions)
        result = invoke({"commands": commands}, "--workspace-batch")
        for direction, output in zip(directions, result["document"]["curves"][-2:]):
            expected = derive_time_from_transfer(tx, ty, 64., f, [1., 2., 1j, 3.], direction=direction)
            compare({"curve": output["data"]}, *expected)
            assert output["provenance"]["parent_ids"] == [1, 2]
            check_metric(output, "time_rms", np.sqrt(np.mean(expected[1]**2)), "m")
        second = {**power, "name": "Other reference PSD", "data": {"kind": "real", **real(f, 2 * p)}}
        h = np.array([1., 2., 1j, 3.])
        coherence = curve("Measured coherence", 1)
        coh = np.array([0.2, 0.6, 0.98, 0.5])
        coherence.update(trace="coherence", unit="1", data={"kind": "real", **real(f, coh)})
        batch = {"command": "derive_batch", "targets": [1, 2], "transfer": 3, "coherence_id": 4,
                 "name_template": "{name} adjusted {mode}", "output_unit": "m^2/Hz", "trace": "psd",
                 "options": {"direction": "top_to_base", "transfer_factor": -2., "input_factor": 3.,
                             "frequency_min_hz": 3., "frequency_max_hz": 9., "regularization_floor": .25}}
        commands = [{"command": "add", "curve": item} for item in [power, second, transfer, coherence]]
        result = invoke({"commands": [*commands, batch, {"command": "undo"}]}, "--workspace-batch")
        assert len(result["document"]["curves"]) == 4 and result["can_redo"]
        result = invoke({"commands": [*commands, batch, {"command": "undo"},
                                      {"command": "redo"}]}, "--workspace-batch")
        for index, (source, curve_out) in enumerate(zip([power, second], result["document"]["curves"][4:])):
            expected_f, expected = derive_psd_from_transfer(
                f, np.asarray(source["data"]["y"]) * 9, f, -2 * h, direction="top_to_base",
                regularization_floor=.25, coherence_frequency=f, coherence_values=coh, coherence_correction=True)
            selected = (expected_f >= 3.) & (expected_f <= 9.)
            compare({"curve": curve_out["data"]}, expected_f[selected], expected[selected])
            assert curve_out["name"] == f"{source['name']} adjusted PSD"
            assert curve_out["provenance"]["parent_ids"] == [index + 1, 3, 4]
            check_metric(curve_out, "psd_rms", np.sqrt(np.trapezoid(expected[selected], expected_f[selected])), "m")
        f = np.arange(1., 129.)
        p = 1. / np.sqrt(f)
        h = (1.5 + np.sin(f / 17.) / 4.) * np.exp(1j * f / 13.)
        density = "(m/s^2)^2/Hz"
        power = {**curve("Acceleration PSD", 1), "unit": density, "data": {"kind": "real", **real(f, p)}}
        power["provenance"]["metadata"] = {"sample_rate_hz": 512.}
        transfer = {**curve("Motion transfer", 1), "trace": "frf", "unit": "1",
                    "data": {"kind": "complex", **complex_curve(f, h)}}
        commands = [{"command": "add", "curve": item} for item in [power, transfer]]
        for direction in ("base_to_top", "top_to_base"):
            expected_f, expected_p = derive_psd_from_transfer(f, p, f, h, direction=direction)
            cases = (
                ("cumulative", "cumulative", "m/s^2", compute_cumulative_spectrum(expected_f, expected_p)),
                ("foundation", "third_octave", "um/s", compute_third_octave_velocity_rms(expected_f, expected_p, 1.)),
            )
            for projection, trace, unit, expected in cases:
                command = {"command": "derive_batch", "targets": [1], "transfer": 2, "result": projection,
                           "name_template": "{name} {mode}", "output_unit": density, "trace": "psd",
                           "options": {"direction": direction}}
                result = invoke({"commands": [*commands, command]}, "--workspace-batch")
                output = result["document"]["curves"][-1]
                assert output["unit"] == unit and output["trace"] == trace
                compare({"curve": output["data"]}, *expected)
                check_metric(output, "psd_rms", np.sqrt(np.trapezoid(expected_p, expected_f)), "m/s^2")
                if projection == "foundation":
                    check_metric(output, "third_octave_peak", np.max(expected[1]), "um/s")
                else:
                    check_metric(output, "cumulative_three_sigma", expected[1][-1], "m/s^2")
            command = {"command": "derive_batch", "targets": [1], "transfer": 2, "result": "approximate_time",
                       "name_template": "{name} {mode}", "output_unit": density, "trace": "psd",
                       "options": {"direction": direction}}
            result = invoke({"commands": [*commands, command]}, "--workspace-batch")
            output = result["document"]["curves"][-1]
            assert output["trace"] == "time" and output["unit"] == "m/s^2"
            assert output["provenance"]["metadata"]["synthetic"]
            t, y, rate = synthesize_time_from_psd(expected_f, expected_p, 512., seed=0)
            assert output["provenance"]["metadata"]["sample_rate_hz"] == rate
            np.testing.assert_allclose(output["data"]["x"], t, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(np.abs(np.fft.rfft(output["data"]["y"])), np.abs(np.fft.rfft(y)),
                                       rtol=1e-6, atol=1e-10)
            check_metric(output, "psd_rms", np.sqrt(np.trapezoid(expected_p, expected_f)), "m/s^2")
            check_metric(output, "synthetic_time_rms", np.sqrt(np.mean(y**2)), "m/s^2")
    print(f"{count} workspace curve/control/derivation reference cases passed "
          "(rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
