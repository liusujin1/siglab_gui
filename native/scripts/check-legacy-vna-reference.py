"""Verify legacy VNA calibration and stored curves against the Python reader."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

repository = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(repository))
from python_vna.analysis_data import dataset_from_saved_session
from python_vna.storage import load_legacy_vna


def read_egui_plots(executable, source, directory, top_trace):
    report = directory / "egui-plots.json"
    report.unlink(missing_ok=True)
    subprocess.run([str(executable.resolve()), "--open", str(source), "--report", str(report),
                    "--size", "960x600", "--smoke-ms", "2200", "--no-dialog"],
                   check=True, timeout=20)
    result = json.loads(report.read_text(encoding="utf-8"))
    assert result["frontend"] == "egui" and result["error"] is None and result["frames_painted"] >= 1
    assert result["main_layout_fits"] and result["single_plot"] and result["top_trace"] == top_trace
    return result["plots"]


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", required=True, type=Path)
    parser.add_argument("--test-app", type=Path)
    parser.add_argument("--egui-test-app", type=Path)
    args = parser.parse_args()
    if args.egui_test_app and not args.test_app:
        parser.error("--egui-test-app requires --test-app for comparison with Win32")
    checks = 0
    egui_checks = 0
    with tempfile.TemporaryDirectory(prefix="native-legacy-vna-") as temporary:
        directory = Path(temporary)
        output = directory / "result.json"
        from scipy.io import loadmat, savemat

        sample = repository / "dsa/vna/sample.vna"
        fixture = directory / "校准.vna"
        variables = {key: value for key, value in loadmat(sample).items() if not key.startswith("__")}
        settings = variables["vdlg1_s1"].astype(float)
        settings[0, 6], settings[1, 6] = 2.5, 4.0
        settings[0, [0, 2, 5]] = [4, 2, -0.125]
        settings[1, [0, 2, 5]] = [11, 1, 0.25]
        variables["vdlg1_s1"] = settings
        variables["PythonVNADcRemoval_json"] = json.dumps({"version": 1, "channels": {
            "ai0": {"enabled": True, "cutoff_hz": 3.25, "configured": True},
            "ai1": {"enabled": True, "cutoff_hz": 1e9, "configured": True},
        }})
        slm = variables["SLm"]
        variables["SLm"] = {name: slm[name][0, 0] for name in slm.dtype.names}
        variables["SLm"]["units"] = {"val": 2.5, "str": "scaled RMS"}
        savemat(fixture, variables, appendmat=False)
        for source in (sample, fixture):
            saved = load_legacy_vna(source)
            expected = dataset_from_saved_session(saved)
            subprocess.run([str(args.checker.resolve()), "--inspect-legacy-vna", str(source),
                            "--output", str(output), "--no-dialog"], check=True, timeout=30)
            result = json.loads(output.read_text(encoding="utf-8"))
            dataset = result["dataset"]
            assert dataset["channel_names"] == [series.display_name for series in expected.series]
            assert dataset["units"] == [series.unit for series in expected.series]
            np.testing.assert_allclose(dataset["values"], np.array(list(expected.channels.values())),
                                       rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose([value["factor"] for value in dataset["metadata"]["channel_calibrations"]],
                                       [series.scale for series in expected.series], rtol=1e-6, atol=1e-10)
            recorded = dataset["metadata"]["legacy_recorded_channel_settings"]
            assert [item["channel_index"] for item in recorded] == dataset["metadata"]["legacy_channel_indices"]
            for item in recorded:
                channel = saved.config.ai_channels[item["channel_index"]]
                for key, value in item.items():
                    if key != "channel_index":
                        assert value == getattr(channel, key), (source, key, value, getattr(channel, key))
            checks += 1
            legacy_state = saved.measurement.metadata.get("legacy_display_state", {})
            if legacy_state:
                stored = dataset["metadata"]["legacy_display"]
                assert stored["single"] == (legacy_state["layout"] == "single")
                for index, key in enumerate(("top", "bottom")):
                    if key in legacy_state:
                        assert stored["panels"][index]["trace"] == legacy_state[key]["mode"]
                        assert stored["panels"][index]["log_axes"][0] == (legacy_state[key]["xscale"] == "log")
                if source == sample:
                    axes = variables["xplot_axes"]
                    for index, panel in enumerate(stored["panels"]):
                        rows = axes[index * 5:index * 5 + 4]
                        active = next(row for row in rows if row[4] == 1)
                        np.testing.assert_allclose(panel["y"], active[2:4])
                        assert panel["original_display_units"] is True
            entries = {curve["name"]: curve for curve in result["curves"]}
            curves = {name: curve["data"] for name, curve in entries.items()}
            gain = saved.measurement.metadata["legacy_units_value"]
            assert dataset["metadata"].get("legacy_units_value", 1.0) == gain
            for series in expected.series:
                if series.channel_key not in expected.autospectrum:
                    continue
                archived = entries[f"{series.display_name} 实测 PSD"]
                curve = archived["data"]
                assert archived["provenance"]["metadata"].get("legacy_units_value", 1.0) == gain
                np.testing.assert_allclose(curve["x"], expected.frequency_hz, rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(curve["y"], np.abs(expected.autospectrum[series.channel_key])
                                           * (series.scale * 9.80665) ** 2 * expected.wincor / expected.rbw_hz,
                                           rtol=1e-6, atol=1e-10)
                checks += 1
            for pair, values in expected.frf.items():
                source_key, target_key = pair.split("->")
                reference = expected.series[int(source_key[2:])]
                response = expected.series[int(target_key[2:])]
                pair_label = f"{reference.display_name} → {response.display_name}"
                curve = curves[f"{pair_label} 实测 FRF"]
                data = np.array(curve["y"])
                np.testing.assert_allclose(curve["x"], expected.frequency_hz, rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(data[:, 0] + 1j * data[:, 1], values * response.scale / reference.scale,
                                           rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(curves[f"{pair_label} 实测相干性"]["y"], expected.coherence[pair],
                                           rtol=1e-6, atol=1e-10)
                checks += 1
            slm = loadmat(source, struct_as_record=False)["SLm"][0, 0]
            rate = dataset["sample_rate"]
            for index, series in enumerate(expected.series):
                raw = slm.scmeas[0, index].acor.ravel()
                data = curves[f"{series.display_name} 实测自相关"]
                np.testing.assert_allclose(data["x"], (np.arange(raw.size) - raw.size / 2) / rate)
                np.testing.assert_allclose(data["y"], raw * (series.scale * 9.80665) ** 2, rtol=1e-6, atol=1e-10)
                checks += 1
            state = slm.xcstate[0, 0]
            for row, reference_channel in enumerate(state.refc.ravel()):
                reference = expected.series[int(reference_channel) - 1]
                for response_channel in state.resp.flat[row].r.ravel():
                    response = expected.series[int(response_channel) - 1]
                    pair_label = f"{reference.display_name} → {response.display_name}"
                    cell = slm.xcmeas[row, int(response_channel) - 1]
                    for field, label, scale in (
                        ("ccor", "互相关", reference.scale * response.scale * 9.80665**2),
                        ("imp", "冲激响应", response.scale / reference.scale),
                    ):
                        raw = getattr(cell, field).ravel()
                        if not raw.size:
                            continue
                        data = curves[f"{pair_label} 实测{label}"]
                        center = raw.size / 2 if field == "ccor" else 0
                        np.testing.assert_allclose(data["x"], (np.arange(raw.size) - center) / rate)
                        np.testing.assert_allclose(data["y"], raw * scale, rtol=1e-6, atol=1e-10)
                        checks += 1
        if args.test_app:
            for value_index, mode, log_axes in [(6, "phase", [True, False]), (8, "nyquist", [False, False])]:
                variables["xplot_s1"] = np.array([
                    {"ypu1sel": 3, "ypu2sel": value_index, "xpu1sel": 2, "xpu2sel": 3, "xcref": 1,
                     "plot_mode": 1, "ylcb": [0, 1, 0, 0]},
                    {"ypu1sel": 2, "ypu2sel": 4, "xpu1sel": 1, "yapcor": 2},
                ], dtype=object)
                axes = np.full((10, 5), -1.0)
                axes[0] = [1., 1.e6, -180., 180., 0.]
                axes[1] = [600., 6000., -60., 60., 1.] if mode == "phase" else [-2., 4., -3., 3., 1.]
                axes[2] = [900., 3000., -30., 30., 0.]
                variables["xplot_axes"] = axes
                render_fixture = directory / f"legacy-{mode}.vna"
                savemat(render_fixture, variables, appendmat=False)
                subprocess.run([str(args.test_app.resolve()), "--open", str(render_fixture), "--report",
                                str(output), "--size", "960x600", "--smoke-ms", "2200", "--no-dialog"],
                               check=True, timeout=20)
                result = json.loads(output.read_text(encoding="utf-8"))
                assert result["error"] is None and result["frames_painted"] >= 1 and result["main_layout_fits"]
                assert result["single_plot"] and result["top_trace"] == "frf" and result["top_value_mode"] == mode
                assert result["top_log_axes"] == log_axes
                assert result["top_x_unit"] == ("rpm" if mode == "phase" else "native")
                np.testing.assert_allclose(result["top_x_range"], [10., 100.] if mode == "phase" else [-2., 4.])
                np.testing.assert_allclose(result["top_y_range"], [-60., 60.] if mode == "phase" else [-3., 3.])
                assert result["plot_history_counts"][0] == [1, 1]
                assert result["top_measured_vna_curves"] == 1
                assert result["bottom_trace"] == "autospectrum" and result["bottom_value_mode"] == "power"
                assert result["bottom_legacy_window_correction"] is True
                checks += 1
                if args.egui_test_app:
                    top, bottom = read_egui_plots(args.egui_test_app, render_fixture, directory, "frf")
                    assert top["value_mode"] == mode and top["log_axes"] == log_axes
                    assert top["x_unit"] == ("rpm" if mode == "phase" else "native")
                    for actual, axis in zip(top["ranges"], ("top_x_range", "top_y_range")):
                        np.testing.assert_allclose(actual, result[axis], rtol=1e-6, atol=1e-10)
                    assert top["history_counts"] == [1, 1] and len(top["series_points"]) == 1
                    assert bottom["value_mode"] == "power" and bottom["window_correction"] is True
                    egui_checks += 1
            for trace, trace_index, reference, response, expected_curves in [
                ("auto_correlation", 6, 1, 2, 1),
                ("cross_correlation", 7, 1, 2, 1),
                ("impulse_response", 8, 3, 7, 1),
                ("cross_correlation", 7, 2, 3, 0),
            ]:
                flags = np.eye(8)[response - 1]
                variables["xplot_s1"] = np.array([
                    {"ypu1sel": trace_index, "ypu2sel": 2, "xpu1sel": 1, "xpu2sel": 2, "xcref": reference,
                     "plot_mode": 1, "ylcb": flags},
                    {"ypu1sel": 2, "ypu2sel": 4, "xpu1sel": 1},
                ], dtype=object)
                axes = np.full((10, 5), -1.0)
                axes[0] = [0. if trace == "impulse_response" else -15., 15., 0., 1., 1.]
                variables["xplot_axes"] = axes
                render_fixture = directory / f"archive-{trace}-{reference}.vna"
                savemat(render_fixture, variables, appendmat=False)
                subprocess.run([str(args.test_app.resolve()), "--open", str(render_fixture), "--report",
                                str(output), "--size", "960x600", "--smoke-ms", "1600", "--no-dialog"],
                               check=True, timeout=20)
                result = json.loads(output.read_text(encoding="utf-8"))
                assert result["error"] is None and result["main_layout_fits"] and result["top_trace"] == trace
                assert result["top_value_mode"] == "mag" and result["vna_archive_display"][0] is True
                assert result["top_x_unit"] == "milliseconds"
                np.testing.assert_allclose(result["top_x_range"], [0. if trace == "impulse_response" else -0.015, 0.015])
                assert result["top_y_range"] is None
                assert result["vna_display_references"][0] == expected.series[reference - 1].display_name
                assert result["top_measured_vna_curves"] == result["top_archive_rendered_curves"] == expected_curves
                checks += 1
                if args.egui_test_app:
                    top, _ = read_egui_plots(args.egui_test_app, render_fixture, directory, trace)
                    assert top["value_mode"] == "mag" and top["uses_vna_spectra"]
                    assert top["x_unit"] == "milliseconds" and top["ranges"][1] is None
                    np.testing.assert_allclose(top["ranges"][0], result["top_x_range"], rtol=1e-6, atol=1e-10)
                    assert top["vna_reference"] == expected.series[reference - 1].display_name
                    assert len(top["series_points"]) == expected_curves
                    egui_checks += 1
        frame = directory / "frame.json"
        session = directory / "session.json"
        profile = directory / "display.json"
        native_vna = directory / "native-display.vna"
        waveform = np.sin(2 * np.pi * np.arange(512) / 128)
        frame.write_text(json.dumps({
            "sample_rate": 1024, "channel_names": ["ai0", "ai1"],
            "volts": [waveform.tolist(), (waveform * 2).tolist()],
            "frame_index": 0, "start_unix_ns": 0,
        }), encoding="utf-8")
        session.write_text(json.dumps({
            "acquisition": {"sample_rate": 1024, "frame_size": 512, "reference_channel": "ai0"},
            "ai_channels": [{"name": "ai0"}, {"name": "ai1"}],
        }), encoding="utf-8")
        display = {"single": True, "panels": [
            {"trace": "frf", "value_mode": "phase", "log_axes": [True, False],
             "x": [10, 100], "x_unit": "kilohertz", "y": [-90, 90], "channels": ["ai1"], "reference": "ai0",
             "integration_index": 2, "history": {"previous": [[None, None]], "next": [[[20, 50], [-30, 30]]]}},
            {"trace": "psd", "value_mode": "power_per_hz", "log_axes": [True, True],
             "x": [5, 200], "x_unit": "krpm", "channels": ["ai0"], "integration_index": 1, "window_correction": True},
        ]}
        profile.write_text(json.dumps(display), encoding="utf-8")
        subprocess.run([str(args.checker.resolve()), "--write-legacy-vna", str(frame), "--session", str(session),
                        "--vna-display", str(profile), "--output", str(native_vna), "--no-dialog"],
                       check=True, timeout=30)
        legacy = load_legacy_vna(native_vna).measurement.metadata["legacy_display_state"]
        assert legacy["layout"] == "single"
        assert legacy["top"]["mode"] == "frf" and legacy["top"]["value_mode"] == "phase"
        assert legacy["top"]["legacy_x_unit_index"] == 2 and legacy["bottom"]["legacy_x_unit_index"] == 4
        for panel, expected_range in [("top", [10., 100.]), ("bottom", [5., 200.])]:
            axis = legacy[panel]["axis_range"]
            np.testing.assert_allclose([axis["xmin"], axis["xmax"]], expected_range)
        assert legacy["top"]["axis_range"]["ymin"] == -90 and legacy["top"]["axis_range"]["ymax"] == 90
        assert legacy["top"]["legacy_yintfac_index"] == 2
        assert legacy["bottom"]["value_mode"] == "log_power_per_hz"
        assert legacy["bottom"]["legacy_yapcor_index"] == 2
        subprocess.run([str(args.checker.resolve()), "--inspect-legacy-vna", str(native_vna), "--output",
                        str(output), "--no-dialog"], check=True, timeout=30)
        result = json.loads(output.read_text(encoding="utf-8"))
        assert result["dataset"]["metadata"]["legacy_display"] == display
        checks += 1
        if args.test_app:
            variables["xplot_s1"] = np.array([
                {"ypu1sel": 1, "ypu2sel": 1, "xpu1sel": 3, "xpu2sel": 1,
                 "plot_mode": 1, "ylcb": [0, 1, 0, 0, 0, 0, 0, 0]},
                {"ypu1sel": 2, "ypu2sel": 4},
            ], dtype=object)
            variables["xplot_axes"] = np.full((10, 5), -1.0)
            xy_file = directory / "legacy-xy.vna"
            savemat(xy_file, variables, appendmat=False)
            subprocess.run([str(args.test_app.resolve()), "--open", str(xy_file), "--report", str(output),
                            "--size", "960x600", "--smoke-ms", "2200", "--no-dialog"], check=True, timeout=20)
            result = json.loads(output.read_text(encoding="utf-8"))
            reference, response = expected.series[:2]
            assert result["error"] is None and result["main_layout_fits"] and result["top_trace"] == "xy"
            assert result["top_xy_channel"] == reference.display_name and result["top_xy_x_mode"] == "mag"
            assert result["top_xy_points"] == len(expected.channels[reference.channel_key])
            np.testing.assert_allclose(result["top_xy_preview"], [
                np.abs(expected.channels[reference.channel_key][:4] * reference.scale),
                expected.channels[response.channel_key][:4] * response.scale,
            ], rtol=1e-6, atol=1e-10)
            checks += 1
            variables["xplot_s1"] = np.array([
                {"ypu1sel": 9, "ypu2sel": 3, "xpu1sel": 4, "xpu2sel": 2, "yapcor": 2,
                 "plot_mode": 1, "ylcb": [0, 1, 0, 0, 0, 0, 0, 0]},
                {"ypu1sel": 2, "ypu2sel": 4},
            ], dtype=object)
            # Match the SigLab popup's ordinal into a non-identity channel list.
            variables["SLm"]["clist"] = [4, 2, 1, 3, 5, 6, 7, 8]
            variables["SLm"]["wincor"] = 0.36
            fft_plane = directory / "legacy-fft-plane.vna"
            savemat(fft_plane, variables, appendmat=False)
            subprocess.run([str(args.test_app.resolve()), "--open", str(fft_plane), "--report", str(output),
                            "--size", "960x600", "--smoke-ms", "2200", "--no-dialog"], check=True, timeout=20)
            result = json.loads(output.read_text(encoding="utf-8"))
            assert result["error"] is None and result["main_layout_fits"] and result["top_trace"] == "fft"
            assert result["top_xy_channel"] == response.display_name and result["top_xy_x_mode"] == "imag"
            assert result["top_x_unit"] == "native" and result["top_measured_vna_curves"] == 1
            raw = loadmat(fft_plane, struct_as_record=False)["SLm"][0, 0].scmeas[0, 1].fft.ravel()
            assert result["top_xy_points"] == raw.size
            si_imag = raw[:4].imag * response.scale * 9.80665
            np.testing.assert_allclose(result["top_xy_preview"], [
                si_imag,
                si_imag * np.sqrt(0.36) * 2.5,
            ], rtol=1e-6, atol=1e-10)
            xy_export = directory / "fft-plane-resaved.vna"
            subprocess.run([str(args.checker.resolve()), "--convert", str(fft_plane),
                            "--output", str(xy_export), "--no-dialog"], check=True, timeout=30)
            resaved = loadmat(xy_export, struct_as_record=False)
            panel = resaved["xplot_s1"].flat[0]
            active = resaved["SLm"].flat[0].clist.ravel()
            assert int(panel.xpu1sel.item()) == 4 and active[int(panel.xpu2sel.item()) - 1] == 2
            assert int(panel.yapcor.item()) == 2
            checks += 1
            if args.egui_test_app:
                xy_expected = [
                    np.abs(expected.channels[reference.channel_key][:4] * reference.scale),
                    expected.channels[response.channel_key][:4] * response.scale,
                ]
                fft_expected = [si_imag, si_imag * np.sqrt(0.36) * 2.5]
                cases = (
                    (xy_file, "xy", reference.display_name, "mag",
                     len(expected.channels[reference.channel_key]), xy_expected),
                    (fft_plane, "fft", response.display_name, "imag", raw.size, fft_expected),
                )
                for source, trace, channel, mode, points, expected_plane in cases:
                    panel, _ = read_egui_plots(args.egui_test_app, source, directory, trace)
                    assert panel["x_channel"] == channel and panel["plane_x_mode"] == mode
                    assert panel["series_points"] == [points]
                    np.testing.assert_allclose(panel["plane_preview"], expected_plane, rtol=1e-6, atol=1e-10)
                    egui_checks += 1
    print(f"{checks} legacy VNA calibration, stored spectra, lag, impulse and XY checks passed.")
    if args.egui_test_app:
        print(f"{egui_checks} egui legacy VNA plot checks passed.")


if __name__ == "__main__":
    main()
