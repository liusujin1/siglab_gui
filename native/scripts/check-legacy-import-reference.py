"""Compare native historical imports to real Python readers and fixture writers."""
import argparse
import ast
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

import numpy as np
from scipy.io import savemat

REPOSITORY = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPOSITORY))
from python_vna.diagnostic.data import load_trace_analysis_file


def fixture_writers():
    # Reuse the baseline's actual fixture generators without importing its Qt UI tests.
    source = REPOSITORY / "tests/test_diagnostic_app.py"
    wanted = {"_write_ide_trans_sdm_fixture", "_write_hac_trans_csv_fixture"}
    tree = ast.parse(source.read_text(encoding="utf-8-sig"))
    tree.body = [node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name in wanted]
    namespace = {"Path": Path, "np": np, "struct": struct}
    exec(compile(tree, str(source), "exec"), namespace)
    return namespace


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", required=True, type=Path)
    parser.add_argument("--fixture-directory", type=Path)
    args = parser.parse_args()
    checker = args.checker.resolve()
    generators = fixture_writers()
    checks = 0
    with tempfile.TemporaryDirectory(prefix="native-legacy-reference-") as temporary:
        root = Path(temporary)

        def invoke(source, *, output=None, flag="--import-table", fail=False, config=None):
            target = output or root / "result.json"
            command = [str(checker), flag, str(source), "--output", str(target), "--no-dialog"]
            if config is not None:
                config_path = root / "import-options.json"
                config_path.write_text(json.dumps(config), encoding="utf-8")
                command.extend(["--import-config", str(config_path)])
            result = subprocess.run(
                command, capture_output=True, timeout=45,
            )
            if fail:
                assert result.returncode != 0, f"{source} unexpectedly succeeded"
                return
            if result.returncode:
                raise RuntimeError(result.stderr.decode("utf-8", errors="replace"))
            return None if output else json.loads(target.read_text(encoding="utf-8"))

        def match_dataset(native, baseline):
            actual = native["dataset"]
            assert actual is not None
            np.testing.assert_allclose(actual["sample_rate"], baseline.sample_rate, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(actual["values"], np.array(list(baseline.channels.values())), rtol=1e-6, atol=1e-10)
            return actual

        def curve(native, trace, index=0):
            return [value for value in native["curves"] if value["trace"] == trace][index]["data"]

        def complex_y(data):
            values = np.array(data["y"])
            return values[:, 0] + 1j * values[:, 1]

        for times in ("bad_time,1,2\nbad_time2,3,4\nbad_time3,5,6",
                      "2026-11-18 09:00:00.000,1,2\n2026-11-18 09:00:00.010,3,4\n2026-11-18 09:00:00.020,5,6"):
            path = root / "hac.csv"
            path.write_text("Period(ms),10\ntime,位移1,速度1,\n" + times + "\n", encoding="gb18030")
            baseline = load_trace_analysis_file(path)
            native = invoke(path)
            dataset = match_dataset(native, baseline)
            assert dataset["metadata"]["source_metadata"]["import_kind"] == "hac_trace"
            origin = dataset["metadata"]["time_origin_seconds"]
            time = np.arange(len(times.splitlines())) / dataset["sample_rate"]
            np.testing.assert_allclose(time, baseline.time_s, rtol=1e-6, atol=1e-10)
            assert (origin > 1e9) == times.startswith("2026")
            checks += 1

        path = root / "hac-transfer.csv"
        generators["_write_hac_trans_csv_fixture"](path)
        baseline = load_trace_analysis_file(path)
        native = invoke(path)
        match_dataset(native, baseline)
        frf = curve(native, "frf")
        np.testing.assert_allclose(frf["x"], baseline.table.metadata["ide_trans_frequency_hz"], rtol=1e-6, atol=1e-10)
        np.testing.assert_allclose(complex_y(frf), baseline.table.metadata["ide_trans_transfer"], rtol=1e-6, atol=1e-10)
        np.testing.assert_allclose(curve(native, "coherence")["y"], baseline.table.metadata["ide_trans_coherence"], rtol=1e-6, atol=1e-10)
        tables = root / "source-tables.json"
        native["table"]["name"] = "Data"
        tables.write_text(json.dumps([native["table"]]), encoding="utf-8")
        workbook = root / "hac-transfer.xlsx"
        invoke(tables, flag="--export-workbook", output=workbook)
        restored = invoke(workbook)
        np.testing.assert_allclose(complex_y(curve(restored, "frf")), complex_y(frf), rtol=1e-6, atol=1e-10)
        match_dataset(restored, baseline)
        checks += 1

        for sample_header in ("", "Sample rate: 100\n"):
            path = root / "Pos_1.dat"
            path.write_text("Graphic_Viewer  LS_X[um] LS_Y[um]\n20240429_142011\n" +
                            sample_header + "2\n4\nLS_X\n[um]\nLS_Y\n[um]\n" +
                            "\n".join(f"{i}\t{1+i*.5}\t{2+i*.5}" for i in range(4)), encoding="utf-8")
            baseline = load_trace_analysis_file(path)
            native = invoke(path)
            match_dataset(native, baseline)
            assert native["dataset"]["channel_names"] == ["LS_X", "LS_Y"]
            assert native["dataset"]["units"] == ["um", "um"]
            checks += 1

        trace_directory = root / "Ctrl_Error_Trace_Data"
        trace_directory.mkdir()
        first = trace_directory / "横向.dat"
        second = root / "vertical.dat"
        header = "Graphic_Viewer\nSample rate: 100\n"
        first.write_text(header + "Horizontal\n[um]\n1 2\n2 4\n3 6\n4 8\n", encoding="utf-8")
        second.write_text(header + "Vertical\n[mm]\n10 3\n11 6\n12 9\n", encoding="utf-8")
        index_path = root / "Trace.rpt"
        index_text = "Trace data file\n./Ctrl_Error_Trace_Data/横向.dat;\n./vertical.dat;\n"
        index_path.write_text(index_text, encoding="utf-8")
        native = invoke(index_path)
        dataset = match_dataset(native, load_trace_analysis_file(index_path))
        assert dataset["channel_names"] == ["横向_Horizontal", "vertical_Vertical"]
        assert dataset["units"] == ["um", "mm"]
        paths = json.loads(native["table"]["metadata"]["referenced_files"])
        assert [Path(path).name for path in paths] == [first.name, second.name]
        assert dataset["metadata"]["time_origin_seconds"] == 0.0
        checks += 1
        second.write_text(header + "Vertical\n[mm]\n10 3\n12 6\n13 9\n", encoding="utf-8")
        invoke(index_path, fail=True)
        second.write_text(header.replace("100", "200") + "Vertical\n[mm]\n10 3\n11 6\n12 9\n", encoding="utf-8")
        invoke(index_path, fail=True)
        index_path.write_text(index_text + "./missing.dat;\n", encoding="utf-8")
        invoke(index_path, fail=True)
        checks += 3

        independent = root / "独立采集.mat"
        independent_sidecar = independent.with_suffix(".txt")
        independent_sidecar.write_text("Independent Tracing\nTrace1: 横向[um]\nTrace2: 纵向[mm]\n", encoding="utf-8")
        matrices = np.empty((3, 1), dtype=object)
        matrices[0, 0] = {"fs": 250, "signal": "undefined", "trace": np.array([1., 2., 3., 4.])}
        matrices[1, 0] = {"fs": 250, "signal": "undefined", "trace": np.array([4., 3., 2., 1.])}
        matrices[2, 0] = {"signal": "undefined"}
        savemat(independent, {"trace_data": matrices, "trace_info": {"type": "independent"}})
        for source in (independent, independent_sidecar):
            native = invoke(source)
            dataset = match_dataset(native, load_trace_analysis_file(source))
            assert dataset["channel_names"] == ["横向", "纵向"]
            assert dataset["units"] == ["um", "mm"]
            checks += 1

        loop_file = root / "环路.mat"
        loop_sidecar = loop_file.with_suffix(".txt")
        loop_sidecar.write_text("Open Loop Transfer Function Test\nSampling frequency: 2500\n", encoding="utf-8")
        rng = np.random.default_rng(20261118)
        input_signal = rng.normal(size=(255, 3))
        output_signal = 1.8 * np.roll(input_signal, 3, axis=0) + 0.1 * rng.normal(size=(255, 3))
        input_signal[3, 1] = np.nan
        output_signal[94, 2] = np.nan
        matrices = np.empty((2, 1), dtype=object)
        matrices[0, 0] = input_signal
        matrices[1, 0] = output_signal
        savemat(loop_file, {"trace_data": matrices, "trace_info": {"type": "looptf", "fs": 2500,
                                                                   "loopinfo": "Acceleration: Z"}})
        for source in (loop_file, loop_sidecar):
            native = invoke(source)
            baseline = load_trace_analysis_file(source)
            assert native["dataset"] is None
            data = curve(native, "frf")
            np.testing.assert_allclose(data["x"], baseline.table.data[:, 0], rtol=1e-6, atol=1e-10)
            expected = 10 ** (baseline.table.data[:, 1] / 20) * np.exp(1j * np.deg2rad(baseline.table.data[:, 2]))
            np.testing.assert_allclose(complex_y(data), expected, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(curve(native, "coherence")["y"], baseline.table.data[:, 3], rtol=1e-6, atol=1e-10)
            checks += 1
        if args.fixture_directory:
            args.fixture_directory.mkdir(parents=True, exist_ok=True)
            for fixture in (loop_file, loop_sidecar, independent, independent_sidecar):
                (args.fixture_directory / fixture.name).write_bytes(fixture.read_bytes())
        native["table"]["name"] = "Data"
        tables.write_text(json.dumps([native["table"]]), encoding="utf-8")
        workbook = root / "cangfu-loop.xlsx"
        invoke(tables, flag="--export-workbook", output=workbook)
        restored = invoke(workbook)
        np.testing.assert_array_equal(complex_y(curve(restored, "frf")), complex_y(curve(native, "frf")))
        np.testing.assert_array_equal(curve(restored, "coherence")["y"], curve(native, "coherence")["y"])
        checks += 1

        for index, options in enumerate((
            {}, {"include_raw_time": False},
            {"sample_frequency_hz": 2000, "update_rate": 4},
            {"include_cross_spectrum": True, "pad_inactive_records": True},
            {"transfer_gain": -.75 + .125j},
            {"include_raw_time": False, "include_cross_spectrum": True,
             "pad_inactive_records": True, "sample_frequency_hz": 25600, "update_rate": 32},
        )):
            path = root / f"mobility-{index}.sdm"
            generators["_write_ide_trans_sdm_fixture"](path, **options)
            baseline = load_trace_analysis_file(path)
            native = invoke(path)
            dataset = match_dataset(native, baseline)
            assert dataset["metadata"]["source_metadata"]["time_source"] == baseline.table.metadata["ide_trans_time_source"]
            frequencies = baseline.table.metadata["ide_trans_frequency_hz"]
            for trace, key in (("frf", "ide_trans_transfer"), ("fft", "ide_trans_time_spectrum_input"),
                               ("coherence", "ide_trans_coherence"), ("autospectrum", "ide_trans_autospectrum_input")):
                actual = curve(native, trace)
                np.testing.assert_allclose(actual["x"], frequencies, rtol=1e-6, atol=1e-10)
                y = complex_y(actual) if trace in {"frf", "fft"} else actual["y"]
                np.testing.assert_allclose(y, baseline.table.metadata[key], rtol=1e-6, atol=1e-10)
            assert bool(native["warnings"]) == (not options.get("include_raw_time", True))
            if args.fixture_directory and index == 3:
                args.fixture_directory.mkdir(parents=True, exist_ok=True)
                (args.fixture_directory / "native-example.sdm").write_bytes(path.read_bytes())
            if index == 0:
                for saved in (item for item in native["curves"] if item["trace"] in {"frf", "coherence"}):
                    meta = saved["provenance"]["metadata"]
                    assert (meta["source_reference_number"], meta["source_response_number"]) == (1, 2)
                sampling = {"sdm_sampling": {"sample_frequency_hz": 6400, "update_rate": 8}}
                adjusted = invoke(path, config=sampling)
                rate = 800
                sample_count = len(dataset["values"][0])
                np.testing.assert_allclose(adjusted["dataset"]["sample_rate"], rate, rtol=1e-10)
                np.testing.assert_array_equal(adjusted["dataset"]["values"], dataset["values"])
                time_axis = [row[0]["value"] for row in adjusted["table"]["rows"]]
                np.testing.assert_allclose(time_axis, np.arange(sample_count) / rate, rtol=1e-6, atol=1e-10)
                for original, updated in zip(native["curves"], adjusted["curves"], strict=True):
                    assert updated["trace"] == original["trace"]
                    assert updated["data"]["y"] == original["data"]["y"]
                    np.testing.assert_allclose(updated["data"]["x"], np.arange(sample_count // 2) * rate / sample_count)
                adjusted["table"]["name"] = "Data"
                tables.write_text(json.dumps([adjusted["table"]]), encoding="utf-8")
                workbook = root / "sdm-adjusted.xlsx"
                invoke(tables, flag="--export-workbook", output=workbook)
                adjusted_workbook = invoke(workbook)
                np.testing.assert_allclose(adjusted_workbook["dataset"]["sample_rate"], rate, rtol=1e-10)
                assert adjusted_workbook["curves"] == adjusted["curves"]
                invalid = {"sdm_sampling": {"sample_frequency_hz": 6400, "update_rate": 0}}
                invoke(path, fail=True, config=invalid)
                checks += 3
                native["table"]["name"] = "Data"
                tables.write_text(json.dumps([native["table"]]), encoding="utf-8")
                workbook = root / "sdm.xlsx"
                invoke(tables, flag="--export-workbook", output=workbook)
                restored = invoke(workbook)
                match_dataset(restored, baseline)
                np.testing.assert_allclose(complex_y(curve(restored, "frf")), complex_y(curve(native, "frf")), rtol=1e-6, atol=1e-10)
                checks += 1
            checks += 1

        bad = root / "truncated.sdm"
        bad.write_bytes(path.read_bytes()[:-16])
        target = root / "existing.json"
        target.write_bytes(b"preserve previous export")
        invoke(bad, output=target, fail=True)
        assert target.read_bytes() == b"preserve previous export"
        checks += 1
    print(f"{checks} HAC/Cangfu/SDM reference checks passed (rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
