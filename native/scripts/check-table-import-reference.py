"""Native table/Excel/IDE fidelity against NumPy and the Python baseline."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import warnings

import numpy as np
import openpyxl
from scipy.io import savemat

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.diagnostic.data import load_trace_analysis_file, load_vibration_analysis_file
from python_vna.analysis_data import load_analysis_path


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    parser.add_argument("--fixture-directory", type=Path)
    args = parser.parse_args()
    checker = args.checker.resolve()
    checks = 0
    with tempfile.TemporaryDirectory(prefix="native-table-reference-") as temporary:
        root = Path(temporary)

        def invoke(flag, source, *, options=None, output=None):
            destination = output or root/"result.json"
            command = [str(checker), flag, str(source), "--output", str(destination), "--no-dialog"]
            if options is not None:
                config = root/"options.json"
                config.write_text(json.dumps(options), encoding="utf-8")
                command += ["--import-config", str(config)]
            result = subprocess.run(command, capture_output=True, timeout=45)
            if result.returncode:
                raise RuntimeError(result.stderr.decode("utf-8", errors="replace"))
            if output:
                return
            return json.loads(destination.read_text(encoding="utf-8"))

        def workbook(path, sheets):
            book = openpyxl.Workbook()
            book.remove(book.active)
            for name, rows in sheets.items():
                sheet = book.create_sheet(name)
                for row in rows:
                    sheet.append(row)
            book.save(path)

        source = root/"numeric.csv"
        source.write_text("0,2\n0.01,4\n0.02,1\n", encoding="utf-8")
        baseline = load_analysis_path(source)
        imported = invoke("--import-table", source, options={"analysis_kind": "auto"})
        dataset = imported["dataset"]
        assert dataset["sample_rate"] == baseline.sample_rate
        np.testing.assert_array_equal(dataset["values"], list(baseline.channels.values()))
        checks += 1

        for mode, imported_kind, values in (
            ("psd", "psd", [4., 9., 16.]),
            ("transfer", "frf", [-20., 0., 20.]),
        ):
            for extension, paired in [("csv", True), ("dat", False), ("mat", False)]:
                source = root/f"signal.{extension}"
                frequency = [1., 2., 3.]
                if extension == "mat":
                    savemat(source, {"frequency": frequency, "Signal": values})
                else:
                    header = "Signal_x,Signal_y\n" if paired else ""
                    separator = "," if paired else " "
                    source.write_text(header + "".join(f"{x}{separator}{y}\n" for x, y in zip(frequency, values)), encoding="utf-8")
                requested = None if paired else mode
                baseline = load_analysis_path(source, import_kind=requested)
                imported = invoke("--import-table", source, options={"analysis_kind": requested or "auto"})
                assert imported["kind"] == imported_kind
                curve = imported["curves"][0]
                np.testing.assert_array_equal(curve["data"]["x"], baseline.frequency_hz)
                actual = np.array(curve["data"]["y"])
                if mode == "psd":
                    np.testing.assert_allclose(actual, next(iter(baseline.autospectrum.values())), rtol=1e-6, atol=1e-10)
                else:
                    np.testing.assert_allclose(actual[:, 0] + 1j * actual[:, 1], next(iter(baseline.frf.values())), rtol=1e-6, atol=1e-10)
                    assert curve["provenance"]["metadata"]["frf_encoding"] == "magnitude_only_db"
                checks += 1

        for mode in ("psd", "transfer"):
            source = root/f"uneven-{mode}.csv"
            source.write_text(
                f"# python_vna_plot_export=1\n# plot_kind={mode}\n"
                "A_x,A_y,B_x,B_y\n0,8,2,4\n1,2,4,16\n3,,6,36\n5,10,,\n",
                encoding="utf-8-sig",
            )
            baseline = load_analysis_path(source)
            imported = invoke("--import-table", source, options={"analysis_kind": "auto"})
            expected = baseline.autospectrum if mode == "psd" else baseline.frf
            for curve, values in zip(imported["curves"], expected.values(), strict=True):
                np.testing.assert_array_equal(curve["data"]["x"], baseline.frequency_hz)
                if mode == "psd":
                    actual = np.array(curve["data"]["y"], dtype=float)
                else:
                    actual = np.array([pair[0] if pair is not None else np.nan for pair in curve["data"]["y"]])
                    values = values.real
                np.testing.assert_allclose(actual, values, rtol=1e-6, atol=1e-10)
            checks += 1

        for mode in ("cumulative", "coherence"):
            for frequencies in ([1., 10., 100.], [1., 2., 3.]):
                source = root/f"legacy-{mode}.dat"
                source.write_text(
                    f"# python_vna_plot_export=1\n# plot_kind={mode}\nResponse_x,Response_y\n"
                    + "".join(f"{x},{y}\n" for x, y in zip(frequencies, [0.8, 1., 0.9])),
                    encoding="utf-8",
                )
                with warnings.catch_warnings():
                    warnings.simplefilter("ignore", UserWarning)
                    baseline = load_analysis_path(source)
                imported = invoke("--import-table", source, options={"analysis_kind": "auto"})
                assert imported["kind"] == "time"
                for curve, (name, values) in zip(imported["curves"], baseline.channels.items(), strict=True):
                    assert curve["trace"] == "time" and curve["name"] == name
                    np.testing.assert_array_equal(curve["data"]["x"], baseline.time_s)
                    np.testing.assert_allclose(np.array(curve["data"]["y"], dtype=float), values)
                checks += 1

        psd = root/"中文密度.csv"
        psd.write_text("# plot_kind=psd\nfrequency_hz,地面[(m/s^2)^2/Hz]\n1,4\n2,\n3,9\n", encoding="gb18030")
        imported = invoke("--import-table", psd)
        assert imported["dataset"] is None and imported["curves"][0]["trace"] == "psd"
        assert imported["curves"][0]["data"]["y"] == [4., None, 9.]
        assert imported["curves"][0]["unit"] == "(m/s^2)^2/Hz"
        checks += 1

        path = root/"frequency.xlsx"
        frequencies = np.linspace(1., 40., 300)
        values = 1/(1-(frequencies/10)**2+.04j*frequencies/10)
        rows = [["frequency_hz", "P0-X[(m/s^2)/N]", "imag"]]
        rows += [[float(f), float(v.real), float(v.imag)] for f, v in zip(frequencies, values)]
        workbook(path, {"说明": [["名称", "内容"], ["原始", "保留"]], "复数FRF": rows})
        imported = invoke("--import-table", path, options={"kind": "frf", "sheet": "复数FRF"})
        actual = np.array(imported["curves"][0]["data"]["y"])
        np.testing.assert_allclose(actual[..., 0]+1j*actual[..., 1], values, rtol=1e-6, atol=1e-10)
        assert imported["dataset"] is None
        checks += 1

        for kind in ("magnitude_phase", "decibels_phase"):
            amplitudes = abs(values) if kind == "magnitude_phase" else 20*np.log10(abs(values))
            rows = [["frequency_hz", "幅值[m/N]", "phase"]]
            rows += [[float(f), float(a), float(p)] for f, a, p in zip(frequencies, amplitudes, np.angle(values, deg=True))]
            source = root/f"{kind}.xlsx"
            workbook(source, {"FRF": rows})
            imported = invoke("--import-table", source, options={"kind": "frf", "frf_encoding": kind})
            actual = np.array(imported["curves"][0]["data"]["y"])
            np.testing.assert_allclose(actual[..., 0]+1j*actual[..., 1], values, rtol=1e-6, atol=1e-10)
            checks += 1

        source = root/"time-ms.csv"
        source.write_text("time[ms],force[N],response[m/s^2]\n0,1,2\n10,3,4\n20,5,6\n", encoding="utf-8")
        imported = invoke("--import-table", source)
        np.testing.assert_allclose(imported["dataset"]["sample_rate"], 100., rtol=1e-6, atol=1e-10)
        assert imported["dataset"]["units"] == ["N", "m/s^2"]
        checks += 1

        source = root/"log.csv"
        timestamps = ["2026-11-18 09:00:00.000", "2026-11-18 09:00:00.200", "2026-11-18 09:00:00.700"]
        source.write_text("timestamp,SN_PS_X[um]\n"+"\n".join(f"{time},{i}" for i, time in enumerate(timestamps)), encoding="utf-8")
        imported = invoke("--import-table", source)
        # The baseline stores datetime timestamps as f64 seconds too.
        epoch = np.array([datetime.fromisoformat(value).replace(tzinfo=timezone.utc).timestamp() for value in timestamps])
        np.testing.assert_allclose(imported["curves"][0]["data"]["x"], epoch-epoch[0], rtol=1e-6, atol=1e-10)
        assert imported["dataset"] is None and imported["table"]["rows"][1][0]["value"] == timestamps[1]
        checks += 1
        source = root/"dates-1904.xlsx"
        book = openpyxl.Workbook()
        book.epoch = openpyxl.utils.datetime.CALENDAR_MAC_1904
        sheet = book.active
        sheet.append(["timestamp", "SN_PS_X[um]"])
        for i, value in enumerate(timestamps):
            sheet.append([datetime.fromisoformat(value), i])
            sheet.cell(i+2, 1).number_format = "yyyy-mm-dd hh:mm:ss.000"
        book.save(source)
        imported = invoke("--import-table", source)
        np.testing.assert_allclose(imported["curves"][0]["data"]["x"], epoch-epoch[0], rtol=1e-6, atol=1e-10)
        assert imported["table"]["rows"][0][0]["kind"] == "date_time"
        checks += 1

        source = root/"ide.txt"
        raw = np.stack((np.sin(np.arange(128)*.2), np.cos(np.arange(128)*.1)), axis=1)
        source.write_text("Sample frequency: 2048\nUndersample: 2\nSignal num: 2\nBuffer length: 128\nForce[N];INPXPROX[um]\n"+
            "\n".join(" ".join(f"{value:.17g}" for value in row) for row in raw), encoding="utf-8")
        baseline = load_trace_analysis_file(source)
        imported = invoke("--import-table", source)
        np.testing.assert_allclose(imported["dataset"]["values"], np.array(list(baseline.channels.values())), rtol=1e-6, atol=1e-10)
        assert imported["dataset"]["sample_rate"] == baseline.sample_rate
        calibration = imported["dataset"]["metadata"]["channel_calibrations"]
        assert [value["factor"] for value in calibration] == list(baseline.channel_eu.values())
        tables_json = root/"tables.json"
        imported["table"]["name"] = "Data"
        tables_json.write_text(json.dumps([imported["table"]], ensure_ascii=False), encoding="utf-8")
        exported = root/"ide.xlsx"
        invoke("--export-workbook", tables_json, output=exported)
        restored = invoke("--import-table", exported)
        assert restored["dataset"]["metadata"]["channel_calibrations"] == calibration
        np.testing.assert_allclose(restored["dataset"]["sample_rate"], baseline.sample_rate, rtol=1e-6)
        analyzed = invoke("--offline-analyze", exported)
        np.testing.assert_allclose(analyzed["channels"][1]["time"], raw[:, 1]*3.75, rtol=1e-6, atol=1e-10)
        checks += 1

        book = openpyxl.load_workbook(exported, data_only=True)
        assert list(book["Data"].values)[0] == tuple(imported["table"]["headers"])
        book.close()
        checks += 1

        paired_path = root / "IVHF_pairs.dat"
        random = np.random.default_rng(42)
        first = random.normal(size=1536)
        second = random.normal(size=1536)
        paired = np.column_stack([first, 2 * np.roll(first, 2), second, -.75 * np.roll(second, 3)])
        paired_path.write_text(
            "Update Rate: 3\nSamples: 256\nAverage: 6\nX_in[V];X_out[V];Y_in[V];Y_out[V]\n"
            + "\n".join(";".join(f"{value:.17g}" for value in row) for row in paired),
            encoding="utf-8",
        )
        baseline = load_vibration_analysis_file(paired_path)
        result = invoke("--import-table", paired_path)
        np.testing.assert_allclose(result["dataset"]["sample_rate"], baseline.table.metadata["sample_rate"])
        np.testing.assert_array_equal(result["dataset"]["values"], paired.T)
        for actual, magnitude, phase in zip(result["curves"], baseline.frequency_pairs, baseline.table.metadata["phase_pairs"], strict=True):
            assert actual["name"] == magnitude.label and actual["trace"] == "frf"
            assert actual["provenance"]["metadata"]["fft_size"] == 256
            np.testing.assert_allclose(actual["data"]["x"], magnitude.x, rtol=1e-6, atol=1e-10)
            real, imag = np.asarray(actual["data"]["y"]).T
            expected = np.power(10., magnitude.y / 20.) * np.exp(1j * np.deg2rad(phase.y))
            np.testing.assert_allclose(real + 1j * imag, expected, rtol=1e-6, atol=1e-10)
        checks += 1

        signal_path = root / "IVSA_SFF_demo.dat"
        signal_path.write_text(
            "Feedforward signal test\nUpdate: 5\nSamples: 3\n"
            "X_ACC[um/s^2]\tY_ACC[um/s^2]\tZ_ACC[um/s^2]\tDrive[V]\n"
            "1\t2\t3\t4\n5\t6\t7\t8\n9\t10\t11\t12\n",
            encoding="utf-8",
        )
        baseline = load_vibration_analysis_file(signal_path)
        result = invoke("--import-table", signal_path)
        assert result["dataset"] is None and result["kind"] == "xy"
        for actual, expected in zip(result["curves"], baseline.frequency_pairs, strict=True):
            np.testing.assert_array_equal(actual["data"]["x"], expected.x)
            np.testing.assert_array_equal(actual["data"]["y"], expected.y)
        checks += 1

        if args.fixture_directory:
            args.fixture_directory.mkdir(parents=True, exist_ok=True)
            for source in (psd, path, exported):
                (args.fixture_directory/source.name).write_bytes(source.read_bytes())
    print(f"{checks} table/Excel/IDE reference checks passed (rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
