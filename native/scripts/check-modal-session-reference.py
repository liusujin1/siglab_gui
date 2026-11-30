"""Cross-read modal archives without invoking Python from shipping binaries."""
import argparse
from copy import deepcopy
from dataclasses import asdict, replace
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.analysis_data import AnalysisDataset, AnalysisSeries, load_analysis_path
from python_vna.diagnostic.modal_candidates import CandidateSettings, prepare_candidate_input, search_modal_candidates
from python_vna.diagnostic.modal_identification import (
    FRFMeasurement, ModalSettings, fit_local_preview, identify_modes, prepare_modal_input,
)
from python_vna.diagnostic.modal_session import load_modal_session, save_modal_session


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    parser.add_argument("--fixture-directory", type=Path)
    args = parser.parse_args()
    checker = args.checker.resolve()
    with tempfile.TemporaryDirectory(prefix="native-modal-session-") as temporary:
        root = Path(temporary)
        f = np.linspace(.5, 40., 700)
        q = f/10.
        h = -q*q/(1-q*q+.04j*q)/12.
        measurements = [FRFMeasurement(
            f"P{i}-X", f"中文{i}.vna", "force", "response", f"P{i}", 0, (i, 0, 0),
            f.copy(), h*scale, "m/s^2", force_axis=0,
        ) for i, scale in enumerate((1., .5, -.3))]
        settings = ModalSettings(maximum_order=10)
        reference = prepare_modal_input(measurements, 0, settings)
        identified = identify_modes(reference)
        assert len(identified["modes"]) == 1
        line_rows = [[True, "P0", "P1", "manual"], [False, "P1", "P2", "auto"], [True, "P2", "", "manual"]]
        state = {
            "datasets": [], "points": [], "lines": line_rows,
            "preview_tab": 1, "phase_index": 12,
            "controls": {"mode_gain_spin": 7.5, "gif_frame_count_spin": 48},
            "cameras": {
                "layout_plot": {"center": [0., 1., 0.], "distance": 4., "azimuth": 15., "elevation": 25., "fov": 60.},
                "mode_plot": {"center": [1., 2., 3.], "distance": 5., "azimuth": 13.5, "elevation": 23.5, "fov": 45.},
            },
            "identification": {"schema_version": 1, "files": {}, "controls": {},
                "driver": "P0", "direction": 0, "force_confirm": True, "driver_confirm": True,
                "selected_result": 0, "stale": False, "result": identified},
        }
        source = root/"旧版模态.vnamodal"
        save_modal_session(source, state)
        native_json = root/"native.json"

        def run(*command):
            result = subprocess.run([str(checker), *map(str, command), "--no-dialog"],
                capture_output=True, timeout=60)
            if result.returncode:
                raise RuntimeError(result.stderr.decode("utf-8", errors="replace"))
            return result

        run("--modal-session", source, "--output", native_json)
        document = json.loads(native_json.read_text(encoding="utf-8"))
        assert document["lines"] == [["P0", "P1"]]
        assert document["line_rows"] == [
            {"enabled": enabled, "endpoints": [start, end], "source": source}
            for enabled, start, end, source in line_rows
        ]
        restored = document["identified"]
        actual = np.array(restored["input"]["receptance"])
        actual = actual[..., 0]+1j*actual[..., 1]
        np.testing.assert_allclose(actual, reference.receptance, rtol=1e-6, atol=1e-10)
        np.testing.assert_allclose(restored["result"]["reconstructed"],
            np.stack((identified["reconstructed"].real, identified["reconstructed"].imag), axis=-1),
            rtol=1e-6, atol=1e-10)
        assert restored["result"]["modes"][0]["mass_kg"] is None
        assert all(not row["stable"] for row in restored["result"]["poles"])
        for native_key, python_key in (("skeleton", "layout_plot"), ("mode_shape", "mode_plot")):
            expected_camera = {
                **state["cameras"][python_key], "pan": [0., 0.], "zoom": 1., "legacy_projection": True,
            }
            assert document["preview_views"][native_key] == expected_camera
        assert document["preview_views"]["mode_selected"]
        assert document["preview_views"]["current_result_row"] == 0
        assert document["preview_views"]["playback"] == {
            "gain": 7.5, "gif_frames": 48, "phase_turns": .25, "animate": False, "original": True,
        }
        print("Python identified archive import and stale-quality suppression passed.", flush=True)
        native_json.write_text(json.dumps(document, ensure_ascii=False), encoding="utf-8")
        target = root/"原生模态.vnamodal"
        run("--modal-session-save", native_json, "--output", target)
        reloaded_json = root/"reloaded.json"
        run("--modal-session", target, "--output", reloaded_json)
        reloaded = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert reloaded == document
        print("Native archive exact document/camera/result roundtrip passed.", flush=True)
        loaded = load_modal_session(target)
        assert loaded["identification"]["selected_result"] == 0
        legacy_result = loaded["identification"]["result"]
        assert legacy_result["historical"]
        for field in ("frequency_hz", "measured", "reconstructed", "residual_coefficients",
                      "channel_errors", "automac"):
            np.testing.assert_allclose(legacy_result[field], identified[field], rtol=1e-6, atol=1e-10)
        for actual, expected in zip(legacy_result["modes"], identified["modes"], strict=True):
            np.testing.assert_allclose(actual["shape"], expected["shape"], rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(actual["coefficients"], expected["coefficients"], rtol=1e-6, atol=1e-10)
            assert actual["mass_kg"] is None
        assert all(not pole["stable"] and pole["stable_count"] == 0 for pole in legacy_result["poles"])
        from PySide6 import QtWidgets
        from python_vna.diagnostic.pages import ModalShapePage

        app = QtWidgets.QApplication.instance() or QtWidgets.QApplication([])
        page = ModalShapePage()
        page.import_session(target)
        assert page.modal_result_table.rowCount() == 1 and page.modal_result_table.currentRow() == 0
        assert page.modal_mac_table.rowCount() == 1 and page.last_mode["identified"]
        plotted = {item.name() for item in page.modal_fit_plot.listDataItems()}
        assert {"实测", "重构"} <= plotted, plotted
        assert page.modal_pole_table.rowCount() == len(legacy_result["poles"])
        assert page._identification_stale and not page.modal_export_result_button.isEnabled()
        page.close()
        app.processEvents()
        print("Original Python window restored the Rust result table, complex mode and fit checks.", flush=True)

        empty = deepcopy(document)
        empty_result = empty["identified"]["result"]
        empty_result.update(modes=[], automac=[], reconstructed=None, channel_errors=None,
                            residual_coefficients=None)
        empty_source = root / "empty-result.json"
        empty_source.write_text(json.dumps(empty, ensure_ascii=False), encoding="utf-8")
        empty_target = root / "空识别结果.vnamodal"
        run("--modal-session-save", empty_source, "--output", empty_target)
        empty_result = load_modal_session(empty_target)["identification"]["result"]
        assert empty_result["automac"].shape == (0, 0) and not empty_result["modes"]
        assert empty_result["reconstructed"] is None and empty_result["poles"]
        print("An identification with no accepted mode retains its pole diagnostics in Python.", flush=True)
        assert loaded["lines"] == line_rows
        assert loaded["preview_tab"] == 1
        assert loaded["phase_index"] == 12
        assert loaded["controls"]["mode_gain_spin"] == 7.5
        assert loaded["controls"]["gif_frame_count_spin"] == 48
        for name, expected in state["cameras"].items():
            camera = loaded["cameras"][name]
            for key in ("distance", "azimuth", "elevation", "fov"):
                np.testing.assert_allclose(camera[key], expected[key])
            assert camera["center"] == expected["center"]
        assert len(loaded["datasets"]) == 3 and len(loaded["points"]) == 3
        assert all(isinstance(item, AnalysisDataset) for item in loaded["datasets"])
        regenerated = []
        for dataset, row in zip(loaded["datasets"], loaded["points"]):
            assert isinstance(dataset.series[0], AnalysisSeries)
            assert dataset.series[0].unit == "N"
            options = loaded["identification"]["files"][str(dataset.path)]
            assert options["response_unit"] == "m"
            assert row[3:6] == ["2", "0", "0"]
            regenerated.append(FRFMeasurement(
                dataset.name, str(dataset.path), "ai0", "ai1", row[1], 0,
                tuple(float(v) for v in row[9:12]), dataset.frequency_hz, dataset.frf["ai0->ai1"],
                options["response_unit"], options["force_unit"],
                float(row[6])*options["response_factor"], options["force_factor"], force_axis=0,
            ))
        roundtrip_input = prepare_modal_input(regenerated, 0, settings)
        np.testing.assert_allclose(roundtrip_input.receptance, reference.receptance, rtol=1e-6, atol=1e-10)
        assert loaded["identification"]["controls"]["modal_frequency_tol"] == settings.frequency_tolerance
        assert loaded["identification"]["stale"]
        print("Native archive to Python embedded FRFs, mapping, units and settings passed.", flush=True)
        loaded.pop("native_state")
        raw_source = root/"未识别会话.vnamodal"
        save_modal_session(raw_source, loaded)
        run("--modal-session", raw_source, "--output", reloaded_json)
        raw = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert raw["line_rows"] == document["line_rows"]
        assert raw["lines"] == document["lines"]
        assert raw["identified"] is None and len(raw["measurements"]) == 3
        np.testing.assert_allclose(raw["measurements"][0]["values"], document["measurements"][0]["values"],
            rtol=1e-6, atol=1e-10)
        assert raw["settings"] == document["settings"]
        print("Python unrecognized/embedded-input archive recovery passed.", flush=True)
        dataset = loaded["datasets"][0]
        dataset.metadata = {"processing_window": "hann"}
        force = np.zeros(1000)
        force[20] = 1.
        dataset.channels["ai0"] = force
        save_modal_session(raw_source, loaded)
        run("--modal-session", raw_source, "--output", reloaded_json)
        warning_document = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert "Hanning" in warning_document["measurements"][0]["mass_warning"]
        native_json.write_text(json.dumps(warning_document), encoding="utf-8")
        risk_target = root/"幅值风险.vnamodal"
        run("--modal-session-save", native_json, "--output", risk_target)
        risk = load_modal_session(risk_target)
        from python_vna.diagnostic.modal_identification_ui import ModalIdentificationMixin
        assert ModalIdentificationMixin._modal_impact_window_warning(risk["datasets"][0], "ai0") == warning_document["measurements"][0]["mass_warning"]
        print("Transient Hann amplitude-risk qualification survives both directions.", flush=True)
        embedded_settings = ModalSettings(minimum_hz=5., maximum_hz=22., maximum_order=10)
        embedded_measurements = []
        loaded["identification"]["controls"].update(
            modal_frequency_min=5., modal_frequency_max=22., modal_max_order=10,
        )
        loaded["identification"]["stale"] = False
        for i, (dataset, row) in enumerate(zip(loaded["datasets"], loaded["points"])):
            # The VNA reader maps a packed series name to an instrument channel alias.
            dataset.metadata = {"legacy_channels": {
                "ai0": {"label": "力", "eu_string": "kN", "euscale_fac": 99.},
                "ai1": {"label": "响应", "eu_string": "m", "euscale_fac": 99.},
            }}
            dataset.series[0].channel_key = "力"
            dataset.series[0].scale = 2.
            dataset.series[1].channel_key = "响应"
            dataset.series[1].scale = 4.
            dataset.series[1].unit = "mm"
            dataset.frf["ai0->ai1"] = (1000. * h * (1., .5, -.3)[i]).copy()
            dataset.coherence["ai0->ai1"] = np.full_like(f, 0.99 - .01 * i)
            options = loaded["identification"]["files"][str(dataset.path)]
            options.update(response_unit="按通道单位", force_axis="Y" if i == 2 else "X")
            row[6] = "0.5"
            if i < 2:
                embedded_measurements.append(FRFMeasurement(
                    f"{row[1]}-X", str(dataset.path), "ai0", "ai1", row[1], 0,
                    tuple(float(v) for v in row[9:12]), f, dataset.frf["ai0->ai1"],
                    "mm", "N", 2., 2., dataset.coherence["ai0->ai1"], force_axis=0,
                ))
        cached = identify_modes(prepare_modal_input(embedded_measurements, 0, embedded_settings))
        loaded["identification"]["result"] = cached
        save_modal_session(raw_source, loaded)
        run("--modal-session", raw_source, "--output", reloaded_json)
        raw = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert raw["included"] == [True, True, True]
        assert raw["reference_axis"] == 0
        assert raw["measurements"][2]["force_axis"] == 1
        assert raw["measurements"][0]["frequency_hz"] == f.tolist()
        assert raw["measurements"][0]["response_unit"] == "mm"
        assert raw["measurements"][0]["response_factor"] == 2.
        assert raw["measurements"][0]["force_factor"] == 2.
        np.testing.assert_allclose(raw["measurements"][0]["coherence"], .99)
        assert raw["identified"]["input"]["frequency_hz"] == cached["frequency_hz"].tolist()
        assert all(row["mass_kg"] is None for row in raw["identified"]["result"]["modes"])
        native_json.write_text(json.dumps(raw, ensure_ascii=False), encoding="utf-8")
        qualified_target = root/"embedded-reopened.vnamodal"
        run("--modal-session-save", native_json, "--output", qualified_target)
        reloaded = load_modal_session(qualified_target)
        np.testing.assert_allclose(reloaded["datasets"][0].coherence["ai0->ai1"], .99)
        assert reloaded["identification"]["files"][str(reloaded["datasets"][2].path)]["force_axis"] == "Y"
        assert reloaded["points"][2][0] is True
        print("Identified Python sessions retain full FRFs, calibrated endpoints, coherence and force groups.", flush=True)

        del cached["modes"]
        save_modal_session(raw_source, loaded)
        run("--modal-session", raw_source, "--output", reloaded_json)
        malformed = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert malformed["identified"] is None and malformed["measurements"] == raw["measurements"]
        loaded["identification"]["result"] = identify_modes(
            prepare_modal_input(embedded_measurements, 0, embedded_settings),
        )
        loaded["datasets"][0].frf["ai0->ai1"] *= 2.
        save_modal_session(raw_source, loaded)
        run("--modal-session", raw_source, "--output", reloaded_json)
        changed = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert changed["identified"] is None
        np.testing.assert_allclose(changed["measurements"][0]["values"], np.stack((
            loaded["datasets"][0].frf["ai0->ai1"].real, loaded["datasets"][0].frf["ai0->ai1"].imag,
        ), axis=-1))
        loaded["identification"]["stale"] = True
        save_modal_session(raw_source, loaded)
        run("--modal-session", raw_source, "--output", reloaded_json)
        stale = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert stale["identified"] is None
        cached = loaded["identification"]["result"]
        frequency = cached["frequency_hz"]
        magnitude = 20 * np.log10(np.maximum(
            np.linalg.norm(cached["measured"] * (2 * np.pi * frequency[:, None]) ** 2, axis=1), 1e-300,
        ))
        historical_cmif = stale["preview_views"]["historical_cmif"]
        np.testing.assert_allclose(historical_cmif, np.column_stack((frequency, magnitude)), atol=1e-10, rtol=0)
        native_json.write_text(json.dumps(stale, ensure_ascii=False), encoding="utf-8")
        stale_target = root/"historical-cmif.vnamodal"
        run("--modal-session-save", native_json, "--output", stale_target)
        run("--modal-session", stale_target, "--output", reloaded_json)
        restored = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert restored["identified"] is None
        assert restored["preview_views"]["historical_cmif"] == historical_cmif
        print("Stale CMIF survives reopening as a preview without restoring cached identification.", flush=True)

        coordinates = np.array([[0., 0., 0.], [3., 0., 0.]])
        displacements = np.array([[1. + 2.j, 0., 0.], [0., -0.5j, 0.]])
        loaded["last_mode"] = {
            "requested_frequency": 10.25, "actual_frequency": 10.2,
            "coords": coordinates, "disp_complex": displacements,
            "labels": ["测点甲", "测点乙"], "base_scale": .4, "scale": 3.,
            "lines": [{"start": "测点甲", "end": "测点乙", "source": "manual"}],
            "raw_frequency_preview": True,
        }
        save_modal_session(raw_source, loaded)
        run("--modal-session", raw_source, "--output", reloaded_json)
        single = json.loads(reloaded_json.read_text(encoding="utf-8"))
        preview = single["preview_views"]["single_frequency"]
        assert preview["shape"]["preview_only"] and preview["shape"]["lines"] == [[0, 1]]
        assert preview["shape"]["frequency_hz"] == 10.2 and preview["requested_frequency_hz"] == 10.25
        native_json.write_text(json.dumps(single, ensure_ascii=False), encoding="utf-8")
        single_target = root/"单频点.vnamodal"
        run("--modal-session-save", native_json, "--output", single_target)
        restored_mode = load_modal_session(single_target)["last_mode"]
        assert restored_mode["raw_frequency_preview"] and not restored_mode.get("identified", False)
        assert restored_mode["labels"] == ["测点甲", "测点乙"] and restored_mode["scale"] == 3.
        np.testing.assert_array_equal(restored_mode["coords"], coordinates)
        np.testing.assert_array_equal(restored_mode["disp_complex"], displacements)
        print("Saved single-frequency shape, phase geometry and playback scale survive both directions.", flush=True)
        candidate_settings = CandidateSettings(minimum_hz=5., maximum_hz=22.)
        candidates = search_modal_candidates(prepare_candidate_input([
            {"label": "测点甲", "frequency_hz": f, "values": h},
        ], candidate_settings))
        assert candidates["candidates"]
        loaded["candidate_search"] = {"settings": asdict(candidate_settings), "result": candidates}
        loaded["auto_peaks"] = [row["frequency_hz"] for row in candidates["candidates"]]
        candidate_source = root/"历史候选.vnamodal"
        save_modal_session(candidate_source, loaded)
        run("--modal-session", candidate_source, "--output", reloaded_json)
        candidate_document = json.loads(reloaded_json.read_text(encoding="utf-8"))
        recovered = candidate_document["candidates"]
        assert recovered["stale"]
        assert recovered["candidates"] == candidates["candidates"]
        native_json.write_text(json.dumps(candidate_document, ensure_ascii=False), encoding="utf-8")
        candidate_target = root/"保留候选.vnamodal"
        run("--modal-session-save", native_json, "--output", candidate_target)
        candidate_result = load_modal_session(candidate_target)["candidate_search"]["result"]
        assert candidate_result["stale"] and candidate_result["candidates"] == candidates["candidates"]
        print("Historical candidates survive both directions with a stale marker.", flush=True)
        local = fit_local_preview(prepare_modal_input(embedded_measurements, 0, embedded_settings), 10.)
        loaded["last_mode"].update(
            requested_frequency=10., actual_frequency=local["frequency_hz"],
            preview_only=True, local_fit=local, raw_frequency_preview=False,
        )
        local_source = root/"历史局部拟合.vnamodal"
        save_modal_session(local_source, loaded)
        run("--modal-session", local_source, "--output", reloaded_json)
        local_document = json.loads(reloaded_json.read_text(encoding="utf-8"))
        historical = local_document["preview_views"]["single_frequency"]["historical_fit"]
        assert local_document["local"] is None
        assert historical["accepted"] == local["accepted"].tolist()
        np.testing.assert_array_equal(historical["errors"], local["errors"])
        native_json.write_text(json.dumps(local_document, ensure_ascii=False), encoding="utf-8")
        local_target = root/"保留局部拟合.vnamodal"
        run("--modal-session-save", native_json, "--output", local_target)
        local_mode = load_modal_session(local_target)["last_mode"]
        assert local_mode["preview_only"] and local_mode["local_fit"]["mass_kg"] is None
        np.testing.assert_array_equal(local_mode["local_fit"]["coefficients"], local["coefficients"])
        print("Historical local fit retains its complex preview and errors without becoming a current result.", flush=True)

        shared_path = str(root / "中文同源.vna")
        point = {
            "point": "三轴校准", "file_name": shared_path, "enabled": True,
            "channels": [2, 3, 4], "factors": [2., -3., 5.], "coordinates": [1., 2., 3.],
        }
        orphan = dict(point, point="待加载", file_name="未传输", enabled=False)
        base = raw["measurements"][0]
        grouped = {
            "measurements": [
                dict(base, label="三轴校准-X", point=point["point"], file_name=shared_path,
                     coordinates=point["coordinates"], response_key="ai1", axis=0, response_factor=2.),
                dict(base, label="三轴校准-Z", point=point["point"], file_name=shared_path,
                     coordinates=point["coordinates"], response_key="ai3", axis=2, response_factor=5.),
            ],
            "included": [True, True],
            "geometry_points": [point, orphan],
        }
        native_json.write_text(json.dumps(grouped, ensure_ascii=False), encoding="utf-8")
        grouped_target = root / "分组会话.vnamodal"
        run("--modal-session-save", native_json, "--output", grouped_target)
        grouped_mirror = load_modal_session(grouped_target)
        assert len(grouped_mirror["datasets"]) == 1
        restored_file = grouped_mirror["datasets"][0]
        assert str(restored_file.path) == shared_path
        assert set(restored_file.frf) == {"ai0->ai1", "ai0->ai3"}
        assert len(grouped_mirror["points"]) == 2
        row = grouped_mirror["points"][0]
        assert row[2] == shared_path and row[3:6] == ["2", "3", "4"]
        assert list(map(float, row[6:9])) == point["factors"]
        np.testing.assert_allclose(restored_file.coherence["ai0->ai3"], base["coherence"])
        grouped_mirror.pop("native_state")
        row[2] = "中文同源"
        mirror_target = root / "仅旧格式分组会话.vnamodal"
        save_modal_session(mirror_target, grouped_mirror)
        run("--modal-session", mirror_target, "--output", reloaded_json)
        reconstructed = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert reconstructed["geometry_points"] == [point, orphan]
        assert [item["axis"] for item in reconstructed["measurements"]] == [0, 2]
        assert all(item["file_name"] == shared_path for item in reconstructed["measurements"])
        assert reconstructed["measurements"][1]["response_factor"] == 5.
        assert any("未找到对应复数 FRF" in item for item in reconstructed["warnings"])
        print("One embedded source retains both FRFs, the missing axis and a missing-file mapping.", flush=True)

        # Switch to a reference never used by the saved mapping, with no original file.
        offline = root / "原始文件未复制.vna"
        restored_file.path = offline
        restored_file.series.append(AnalysisSeries(
            dataset_id=restored_file.id, channel_index=4, channel_key="ai4",
            display_name="备用力信号", unit="kN", scale=5.,
        ))
        alternate = (3. - 0.5j) * restored_file.frf["ai0->ai1"]
        restored_file.frf["ai4->ai1"] = alternate
        restored_file.coherence["ai4->ai1"] = np.full_like(f, .83)
        row[2], row[3:6], row[6] = str(offline), ["2", "0", "0"], "0.5"
        grouped_mirror["points"] = [row]
        identification = grouped_mirror["identification"]
        identification.update(driver=row[1], force_confirm=True, driver_confirm=True)
        options = identification["files"].pop(shared_path)
        options.update(force_key="ai0", force_unit_auto=True, force_factor=3., response_factor=2., force_axis="X")
        identification["files"][str(offline)] = options
        grouped_mirror.update(manual_peaks=[9., 13.], auto_peaks=[9., 11.], active_frequency=10.5)
        grouped_mirror["controls"]["frequency_edit"] = 15.
        python_pair = root / "双力参考-Python.vnamodal"
        save_modal_session(python_pair, grouped_mirror)
        run("--modal-session", python_pair, "--output", reloaded_json)
        pair = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert {item["force_key"] for item in pair["embedded_sources"]} == {"ai0", "ai4"}
        assert pair["file_options"][str(offline).replace("\\", "/").lower()]["response_factor"] == 2.
        assert pair["candidate_list"] == {
            "manual": [9., 13.], "automatic": [9., 11.], "active_hz": 10.5, "editor_hz": 15.,
        }
        native_pair = root / "双力参考-Rust.vnamodal"
        run("--modal-session-save", reloaded_json, "--output", native_pair)
        exported = load_modal_session(native_pair)
        assert len(exported["datasets"]) == 1
        assert exported["manual_peaks"] == grouped_mirror["manual_peaks"]
        assert exported["auto_peaks"] == grouped_mirror["auto_peaks"]
        assert exported["active_frequency"] == 10.5 and exported["controls"]["frequency_edit"] == 15.
        np.testing.assert_allclose(exported["datasets"][0].frf["ai4->ai1"], alternate)
        np.testing.assert_allclose(exported["datasets"][0].coherence["ai4->ai1"], .83)
        page = ModalShapePage()
        page.import_session(native_pair)
        assert page.candidate_list.count() == 3
        assert page._candidate_frequency(page.candidate_list.currentItem()) == 9.
        page.candidate_list.setCurrentRow(2)
        assert page._active_frequency == 11. and page.last_mode["requested_frequency"] == 11.
        page.delete_selected_peak()
        assert page._active_frequency is None and page.last_mode is None
        assert page.candidate_list.count() == 2
        force = page.modal_input_table.cellWidget(0, 1)
        force.setCurrentIndex(force.findData("ai4"))
        reference_input, _ = page._modal_input_snapshot()
        saved_response = reference_input.measurements[0]
        assert saved_response.force_key == "ai4" and saved_response.force_unit == "kN"
        assert saved_response.force_factor == 15. and saved_response.response_factor == 1.
        np.testing.assert_allclose(saved_response.values, alternate)
        assert not offline.exists()
        page.close()
        app.processEvents()
        print("Both force references, scale and coherence survive a source-free Python–Rust–Python switch.", flush=True)
        print("Manual peaks, automatic peaks, applied frequency and the frequency editor roundtrip independently.", flush=True)

        spectrum_path = root / "只有自谱.vna"
        frequency = np.arange(11, dtype=float) * 10.
        values = np.array([2., 4., 6.])[:, None] * (1. + frequency / 100.)
        spectrum = AnalysisDataset(
            id=1, path=spectrum_path, name=spectrum_path.stem, sample_rate=200.,
            frequency_hz=frequency,
            series=[AnalysisSeries(dataset_id=1, channel_index=i, channel_key=f"ai{i}",
                                   display_name=f"自谱{i}", unit="V", scale=i + 2.)
                    for i in range(3)],
            autospectrum={key: row for key, row in zip(("自谱0", "ai1", "3"), values)},
        )
        spectrum_state = {
            "datasets": [spectrum],
            "points": [[True, "P1", spectrum_path.name, "1", "2", "3", "1", "-2", "1", "0", "0", "0"]],
            "lines": [], "controls": dict(exported["controls"], frequency_edit=5.),
        }
        python_spectrum = root / "自谱-Python.vnamodal"
        save_modal_session(python_spectrum, spectrum_state)
        page = ModalShapePage()
        page.import_session(python_spectrum)
        assert not page.find_peaks()
        mode = page.extract_mode()
        assert mode["actual_frequency"] == 0.
        np.testing.assert_allclose(mode["disp_complex"], [[1., -4., 3.]])
        page.export_session(python_spectrum)
        page.close()
        app.processEvents()
        run("--modal-session", python_spectrum, "--output", reloaded_json)
        autospectrum_document = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert autospectrum_document["measurements"] == [] and autospectrum_document["candidates"] is None
        assert len(autospectrum_document["embedded_autospectra"]) == 3
        native_spectrum = root / "自谱-Rust.vnamodal"
        run("--modal-session-save", reloaded_json, "--output", native_spectrum)
        restored_spectrum = load_modal_session(native_spectrum)["datasets"][0]
        assert not restored_spectrum.frf
        for index, row in enumerate(values):
            np.testing.assert_array_equal(restored_spectrum.autospectrum[f"ai{index}"], row)
        page = ModalShapePage()
        page.import_session(native_spectrum)
        assert page.last_mode["actual_frequency"] == 0.
        page.frequency_edit.setValue(26.)
        page.apply_frequency()
        mode = page.extract_mode()
        assert mode["actual_frequency"] == 30. and not spectrum_path.exists()
        np.testing.assert_allclose(mode["disp_complex"], [[1., -4., 3.]])
        page.close()
        app.processEvents()
        print("Autospectrum-only archives retain the raw bins and can recompute a shape without a source file.", flush=True)

        transfer_path = root / "三轴传函.vna"
        transfer_grid = frequency + 14.
        transfer_values = (0. + 2.j, 2. + 2.j, 4. + 2.j)
        transfers = AnalysisDataset(
            id=2, path=transfer_path, name=transfer_path.stem, sample_rate=200.,
            frequency_hz=transfer_grid,
            series=[AnalysisSeries(dataset_id=2, channel_index=i, channel_key=f"ai{i}",
                                   display_name=f"ai{i}", unit="N" if i == 0 else "m/s^2")
                    for i in range(4)],
            frf={f"ai0->ai{i}": np.full(11, value) for i, value in enumerate(transfer_values, start=1)},
            autospectrum={"ai1": np.full(11, 100.)},
        )
        mixed = dict(spectrum_state, datasets=[spectrum, transfers],
                     controls=dict(spectrum_state["controls"], frequency_edit=26.),
                     points=[[True, "自谱点", spectrum_path.name, "1", "0", "0", "-1", "1", "1", "0", "0", "0"],
                             [True, "传函点", transfer_path.name, "2", "3", "4", "1", "1", "1", "2", "0", "0"]],
                     lines=[[True, "自谱点", "传函点", "manual"]])
        python_mixed = root / "混合谱-Python.vnamodal"
        save_modal_session(python_mixed, mixed)
        page = ModalShapePage()
        page.import_session(python_mixed)
        mode = page.extract_mode()
        assert mode["actual_frequency"] == 27. and mode["labels"] == ["自谱点", "传函点"]
        np.testing.assert_allclose(mode["disp_complex"], [[-1., 0., 0.], np.asarray(transfer_values) / 2.6])
        grid, magnitude = page._aggregate_frf_curve()
        assert grid[0] == 10.
        np.testing.assert_allclose(magnitude[0], 20. * np.log10(2.2))
        page.export_session(python_mixed)
        page.close()
        app.processEvents()
        run("--modal-session", python_mixed, "--output", reloaded_json)
        mixed_document = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert [key[0] for key in mixed_document["point_order"]] == ["自谱点", "传函点"]
        assert len(mixed_document["measurements"]) == 3
        native_mixed = root / "混合谱-Rust.vnamodal"
        run("--modal-session-save", reloaded_json, "--output", native_mixed)
        page = ModalShapePage()
        page.import_session(native_mixed)
        assert not spectrum_path.exists() and not transfer_path.exists()
        assert page.last_mode["actual_frequency"] == 27.
        result = page.extract_mode()
        assert result["labels"] == mode["labels"] and result["actual_frequency"] == 27.
        np.testing.assert_allclose(result["disp_complex"], mode["disp_complex"])
        reopened_grid, reopened_magnitude = page._aggregate_frf_curve()
        np.testing.assert_array_equal(reopened_grid, grid)
        np.testing.assert_allclose(reopened_magnitude, magnitude)
        page.close()
        app.processEvents()
        print("Mixed autospectra and FRFs retain point order, phase, frequency and aggregate after archive conversion.", flush=True)

        from python_vna.ui.analysis_viewer import AnalysisDataStore

        store = AnalysisDataStore()
        page = ModalShapePage(data_store=store)
        page.import_session(python_spectrum)
        old_id = store.datasets[0].id
        independent = replace(store.datasets[0], id=40)
        store.datasets.append(independent)
        store.next_dataset_id = 41
        page.import_session(python_spectrum)
        assert all(dataset.id != old_id for dataset in store.datasets)
        assert store.datasets[0] is independent
        assert store.datasets[1].path == independent.path
        assert [dataset.id for dataset in store.datasets] == [40, 41]
        page.close()
        app.processEvents()
        print("Replacing a modal session keeps independently loaded data with the same path.", flush=True)

        original = replace(
            transfers,
            time_s=np.arange(5, dtype=float) / 200. - .01,
            channels={"ai0": np.array([0., -1., 2., 3., 4.]),
                      "ai1": np.array([5., 4., np.nan, 2., -1.])},
            cross_spectra={"ai0->ai1": (1. - 3.j) * np.arange(11, dtype=float)},
            coherence={"ai0->ai1": np.linspace(.6, .9, 11)},
            rbw_hz=2.5,
            wincor=1.25,
            metadata={"autospectrum_kind": "psd", "notes": "源内备注", "legacy_yapcor_index": 2},
            readme_path=root / "工况.txt",
            readme_text="014: 轴向冲击",
            condition_number="014",
            condition_text="轴向冲击",
            notes_fallback="会话备注",
        )
        original.cross_spectra["ai0->ai1"][3] = np.nan + np.nan * 1j
        embedded_input = root / "完整内嵌-Python.vnamodal"
        embedded_output = root / "完整内嵌-Rust.vnamodal"
        save_modal_session(embedded_input, dict(mixed, datasets=[spectrum, original]))
        run("--modal-session-save", embedded_input, "--output", embedded_output)
        state_with_raw = load_modal_session(embedded_output)
        raw_by_path = {dataset.path: dataset for dataset in state_with_raw["datasets"]}
        assert list(raw_by_path) == [spectrum.path, original.path]
        reopened = raw_by_path[original.path]
        assert not original.path.exists()
        for key in ("path", "name", "sample_rate", "rbw_hz", "wincor", "metadata",
                    "readme_path", "readme_text", "condition_number", "condition_text", "notes_fallback"):
            assert getattr(reopened, key) == getattr(original, key), key
        assert [replace(series, dataset_id=original.id) for series in reopened.series] == original.series
        for key in ("time_s", "frequency_hz"):
            np.testing.assert_array_equal(getattr(reopened, key), getattr(original, key), strict=True)
        for key in ("channels", "autospectrum", "frf", "coherence", "cross_spectra"):
            after, before = getattr(reopened, key), getattr(original, key)
            assert after.keys() == before.keys(), key
            for channel in before:
                np.testing.assert_array_equal(after[channel], before[channel], strict=True)
        assert raw_by_path[spectrum.path].autospectrum.keys() == spectrum.autospectrum.keys()
        page = ModalShapePage()
        page.import_session(embedded_output)
        assert page.extract_mode()["actual_frequency"] == 27.
        page.close()
        app.processEvents()
        print("Embedded samples, density convention, raw spectra and condition notes survive Rust re-export.", flush=True)

        transfer_text = root / "Hxysv00014 - 中文_Z.txt"
        coherence_text = root / "Cxysv00014 - 中文_Z.txt"
        for path, heading, columns, rows in (
            (transfer_text, "H1, 2", "\tPhase", "0\t0.1\t0\n40\t0.2\t90\n80\t0.4\t-45\n"),
            (coherence_text, "C1, 2", "", "0\t0.9\n40\t0.8\n80\t0.7\n"),
        ):
            units = "g / N\t" if columns else ""
            path.write_text(
                "Data written for 1 signals in a group signal\n"
                "Ref Chan:Resp Chan\t0-Z:0-Z\nChannel Names\tI1 : I2\nChannel Comments\t\n\n"
                f"\t{heading}\nFrequency\tMag{columns}\n\tRatio\n\nUnits:\nHz\t{units}\n{rows}",
                encoding="utf-8",
            )
        external = load_analysis_path(transfer_text, fs_hint=200.)
        assert external.metadata["source"] == "floor_response_transfer_ascii"
        assert external.frf.keys() == external.coherence.keys() == {"ai0->ai1"}
        external.frequency_hz = external.frequency_hz.astype(">f2")
        external.frf["ai0->ai1"] = external.frf["ai0->ai1"].astype(">c8")
        external.coherence["ai0->ai1"] = external.coherence["ai0->ai1"].astype("<f2")
        assert external.sample_rate == 0. and external.time_s is None
        store = AnalysisDataStore()
        store.datasets.append(external)
        page = ModalShapePage(data_store=store)
        page.sync_from_data_store()
        assert page.file_list.count() == 1
        page._insert_point_row([True, "外部传函", transfer_text.name, "2", "", "", "1", "1", "1",
                                "1", "0", "0"])
        page.frequency_edit.setValue(40.)
        expected_shape = page.extract_mode()
        assert expected_shape["actual_frequency"] == 40.
        external_point = expected_shape["labels"].index("外部传函")
        assert abs(expected_shape["disp_complex"][external_point, 1]) > 0.
        external_input = root / "文本传函-Python.vnamodal"
        external_output = root / "文本传函-Rust.vnamodal"
        page.export_session(external_input)
        page.close()
        transfer_text.unlink()
        coherence_text.unlink()
        run("--modal-session-save", external_input, "--output", external_output)
        restored = load_modal_session(external_output)["datasets"][0]
        assert restored.path == external.path and restored.metadata == external.metadata
        assert restored.sample_rate == 0. and restored.time_s is None and not restored.channels
        assert [replace(series, dataset_id=external.id) for series in restored.series] == external.series
        np.testing.assert_array_equal(restored.frequency_hz, external.frequency_hz)
        for key in ("frf", "coherence"):
            after, before = getattr(restored, key), getattr(external, key)
            assert after.keys() == before.keys()
            for channel, values in before.items():
                np.testing.assert_array_equal(after[channel], values)
        page = ModalShapePage()
        page.import_session(external_output)
        restored_shape = page.extract_mode()
        assert restored_shape["actual_frequency"] == 40.
        np.testing.assert_allclose(restored_shape["disp_complex"], expected_shape["disp_complex"])
        page.close()
        app.processEvents()
        print("Imported text FRF, coherence and narrow numeric arrays round-trip without the source files.", flush=True)

        # Historical non-VNA session with non-numeric NumPy arrays (<U, |S) and real autospectra.
        non_vna_state = load_modal_session(external_input)
        non_vna_ds = non_vna_state["datasets"][0]
        non_vna_ds.autospectrum["ai1"] = np.array([1.25, 2.5, 3.75], dtype=np.float32)
        non_vna_ds.metadata["channel_tags_u"] = np.array(["力锤", "响应Z"], dtype="<U4")
        non_vna_ds.metadata["channel_tags_s"] = np.array([b"CH1", b"CH2"], dtype="|S4")
        non_vna_state["last_mode"]["labels"] = np.array(non_vna_state["last_mode"]["labels"], dtype="<U8")
        non_vna_input = root / "非VNA非数值数组-Python.vnamodal"
        non_vna_output = root / "非VNA非数值数组-Rust.vnamodal"
        save_modal_session(non_vna_input, non_vna_state)
        run("--modal-session", non_vna_input, "--output", reloaded_json)
        non_vna_doc = json.loads(reloaded_json.read_text(encoding="utf-8"))
        assert len(non_vna_doc["embedded_autospectra"]) == 1
        assert "外部传函" in [
            point["label"]
            for point in non_vna_doc["preview_views"]["single_frequency"]["shape"]["points"]
        ]
        run("--modal-session-save", non_vna_input, "--output", non_vna_output)
        non_vna_restored = load_modal_session(non_vna_output)
        restored_ds = non_vna_restored["datasets"][0]
        assert restored_ds.metadata["channel_tags_u"] == ["力锤", "响应Z"]
        assert restored_ds.metadata["channel_tags_s"] == ["CH1", "CH2"]
        np.testing.assert_allclose(restored_ds.autospectrum["ai1"], [1.25, 2.5, 3.75], rtol=1e-6)
        print("Historical non-VNA session with non-numeric NumPy arrays and real autospectra passed.", flush=True)

        before = target.read_bytes()
        if args.fixture_directory:
            args.fixture_directory.mkdir(parents=True, exist_ok=True)
            (args.fixture_directory/"native-example.vnamodal").write_bytes(before)
            (args.fixture_directory/"python-example.vnamodal").write_bytes(source.read_bytes())
            (args.fixture_directory/"python-single-frequency.vnamodal").write_bytes(raw_source.read_bytes())
            (args.fixture_directory/"native-two-references.vnamodal").write_bytes(native_pair.read_bytes())
            (args.fixture_directory/"native-autospectrum.vnamodal").write_bytes(native_spectrum.read_bytes())
            (args.fixture_directory/"native-mixed-spectra.vnamodal").write_bytes(native_mixed.read_bytes())
            (args.fixture_directory/"native-embedded-data.vnamodal").write_bytes(embedded_output.read_bytes())
            (args.fixture_directory/"native-external-transfer.vnamodal").write_bytes(external_output.read_bytes())
        document["identified"]["result"]["modes"][0]["shape"] = []
        native_json.write_text(json.dumps(document), encoding="utf-8")
        result = subprocess.run([str(checker), "--modal-session-save", str(native_json),
            "--output", str(target), "--no-dialog"], capture_output=True, timeout=30)
        assert result.returncode != 0 and target.read_bytes() == before
        print("Corrupt result rejection and preservation of existing archive passed.", flush=True)
    print("22 modal session interoperability checks passed.")


if __name__ == "__main__":
    main()
