"""Cross-read modal archives without invoking Python from shipping binaries."""
import argparse
from dataclasses import asdict
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.analysis_data import AnalysisDataset, AnalysisSeries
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
        state = {
            "datasets": [], "points": [], "lines": [[True, "P0", "P1", "manual"]],
            "preview_tab": 1, "phase_index": 12,
            "controls": {"mode_gain_spin": 7.5, "gif_frame_count_spin": 48},
            "cameras": {
                "layout_plot": {"center": [0., 1., 0.], "distance": 4., "azimuth": 15., "elevation": 25., "fov": 60.},
                "mode_plot": {"center": [1., 2., 3.], "distance": 5., "azimuth": 13.5, "elevation": 23.5, "fov": 45.},
            },
            "identification": {"schema_version": 1, "files": {}, "controls": {},
                "driver": "P0", "direction": 0, "force_confirm": True, "driver_confirm": True,
                "stale": False, "result": identified},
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
        assert json.loads(reloaded_json.read_text(encoding="utf-8"))["identified"] is None
        print("Stale or mismatched cached identification is discarded without discarding embedded FRFs.", flush=True)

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
        before = target.read_bytes()
        if args.fixture_directory:
            args.fixture_directory.mkdir(parents=True, exist_ok=True)
            (args.fixture_directory/"native-example.vnamodal").write_bytes(before)
            (args.fixture_directory/"python-example.vnamodal").write_bytes(source.read_bytes())
            (args.fixture_directory/"python-single-frequency.vnamodal").write_bytes(raw_source.read_bytes())
        document["identified"]["result"]["modes"][0]["shape"] = []
        native_json.write_text(json.dumps(document), encoding="utf-8")
        result = subprocess.run([str(checker), "--modal-session-save", str(native_json),
            "--output", str(target), "--no-dialog"], capture_output=True, timeout=30)
        assert result.returncode != 0 and target.read_bytes() == before
        print("Corrupt result rejection and preservation of existing archive passed.", flush=True)
    print("11 modal session interoperability checks passed.")


if __name__ == "__main__":
    main()
