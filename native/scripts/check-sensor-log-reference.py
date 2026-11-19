"""Sensor/legacy group and plotting comparisons against Python 3.2.41."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.diagnostic.data import load_vibration_analysis_file


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", required=True, type=Path)
    parser.add_argument("--fixture-directory", type=Path)
    args = parser.parse_args()
    checker = args.checker.resolve()
    checks = 0
    with tempfile.TemporaryDirectory(prefix="native-sensor-reference-") as temporary:
        root = Path(temporary)

        def invoke(path, options=None, *, output=None, flag="--log-view"):
            command = [str(checker), flag, str(path), "--output", str(output or root/"view.json"), "--no-dialog"]
            if options is not None:
                config = root/"options.json"
                config.write_text(json.dumps(options), encoding="utf-8")
                command += ["--log-config", str(config)]
            result = subprocess.run(command, capture_output=True, timeout=45)
            if result.returncode:
                raise RuntimeError(result.stderr.decode("utf-8", errors="replace"))
            return None if output else json.loads((root/"view.json").read_text(encoding="utf-8"))

        cases = [
            ("Date,Time,VEL_BF_X,ACC_BF_Y,PROX_1,PS_POS_X,VALUE1_A,MT_TM_1",
             ["2026-01-01,00:00:00,1,2,3,4,5,6", "2026-01-01,00:00:01,2,3,4,5,6,7"]),
            ("Date Time VEL BF X(mm/s) ACC BF Y PROX 1 VALUE 1 A OUTX1(N) TEMP A",
             ["="*80, "2026-01-01 00:00:00 1 2 3 4 5 6", "2026-01-01 00:00:01 2 3 4 5 6 7"]),
            ("2025-11-25 14:30:32+0ms\tPS_H1(um)     PS_H2(um)     VS_H1(um/s)     "
             "VFS_H1(um/s)     TS_H1(C)     WS1_X(m)     RS_Y(m)     RESERVED1     AC_H1(N)     AC_V1(N)",
             ["-"*120, "2025-11-25 14:30:32+0ms "+" ".join(str(i) for i in range(1, 11)),
              "2025-11-25 14:30:33+2ms "+" ".join(str(i+1) for i in range(1, 11))]),
            ("Date Time " + " ".join(["SN_PS_H1", "PS_H2(um)", "SN_VS_H1", "SN_VFS_H1", "SN_TS_H1",
                                     "SN_WS1_X", "SN_RS_Y", "SN_AC_V1", "SN_RESERVED1", "SN_CUSTOM_A", "SN_CUSTOM_B"]),
             ["2025-11-06 14:03:02 "+" ".join(str(i) for i in range(1, 12))]),
        ]
        for delimiter in ("\t", "     ", ",", ";"):
            header = delimiter.join(["time", "SN_PS_H1", "SN_PS_H2", "SN_PS_V1"])
            data = [delimiter.join([f"2025-11-06 14:03:0{i+2}", "68.43", "55.77", str(502.11+i)]) for i in range(4)]
            cases.append((header, data))
        for count in (34, 55):
            cases.append(("Date Time "+" ".join(f"CH{i:02d}" for i in range(1, count+1)),
                          ["2026-01-01 00:00:00 "+" ".join(str(i) for i in range(1, count+1)),
                           "2026-01-01 00:00:01 "+" ".join(str(i+1) for i in range(1, count+1)),
                           "2026-01-01 00:00:02 "+" ".join(str(i+2) for i in range(1, count+1))]))

        for case, (header, rows) in enumerate(cases):
            path = root/f"sensor-{case}.dat"
            path.write_text(header+"\n"+"\n".join(rows)+"\n", encoding="gb18030")
            baseline = load_vibration_analysis_file(path)
            native = invoke(path)
            source = native["source"]
            assert source["headers"] == baseline.table.headers, (case, source["headers"], baseline.table.headers)
            actual = {group["name"]: group["indices"] for group in source["groups"]}
            labels = {group["name"]: group["labels"] for group in source["groups"]}
            assert actual == baseline.log_groups, (case, actual, baseline.log_groups)
            assert labels == baseline.log_group_labels, (case, labels, baseline.log_group_labels)
            assert source["raw_time_text"] == baseline.table.metadata["raw_time_text"]
            assert source["sample_axis"]
            for group_index, group in enumerate(source["groups"]):
                options = {"group": group_index, "start": 1, "end": source["rows"], "demean": True}
                plotted = invoke(path, options)
                for curve, column, label in zip(plotted["curves"], group["indices"], group["labels"]):
                    y = np.asarray(baseline.table.data[:, column], dtype=float)
                    np.testing.assert_allclose(curve["data"]["y"], y-y.mean(), rtol=1e-6, atol=1e-10)
                    np.testing.assert_array_equal(curve["data"]["x"], np.arange(1, source["rows"]+1))
                    assert curve["name"] == label
                checks += 1
            if source["rows"] >= 3:
                plotted = invoke(path, {"start": 3, "end": 2, "demean": False})
                column = source["groups"][0]["indices"][0]
                np.testing.assert_array_equal(plotted["curves"][0]["data"]["x"], [2., 3.])
                np.testing.assert_allclose(plotted["curves"][0]["data"]["y"], baseline.table.data[1:3, column], rtol=1e-6, atol=1e-10)
                checks += 1
            if args.fixture_directory and case == 2:
                args.fixture_directory.mkdir(parents=True, exist_ok=True)
                (args.fixture_directory/"sensor-example.dat").write_bytes(path.read_bytes())
            if case == 2:
                imported = invoke(path, flag="--import-table")
                imported["table"]["name"] = "Data"
                tables = root/"tables.json"
                tables.write_text(json.dumps([imported["table"]]), encoding="utf-8")
                workbook = root/"sensor.xlsx"
                invoke(tables, output=workbook, flag="--export-workbook")
                restored = invoke(workbook)
                assert restored["source"]["headers"] == source["headers"]
                assert restored["source"]["raw_time_text"] == source["raw_time_text"]
                checks += 1

        missing = root/"missing.dat"
        missing.write_text("Time SN_PS_H1 SN_PS_H2\n2026-01-01 00:00:00 1 2\n"
                           "2026-01-01 00:00:01 nan nan\n2026-01-01 00:00:02 3 nan\n", encoding="utf-8")
        actual = invoke(missing, {"demean": True})
        assert actual["curves"][0]["data"]["y"] == [-1., None, 1.]
        assert actual["curves"][1]["data"]["y"] == [0., None, None]
        assert len(actual["source"]["raw_time_text"]) == 3
        checks += 1
    print(f"{checks} sensor/SN/legacy log group/range/demean/Excel checks passed.")


if __name__ == "__main__":
    main()
