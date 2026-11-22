"""Read actual Python recordings with the independent native range reader."""
import argparse
import gzip
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.analysis_data import load_continuous_channels, load_continuous_recording
from python_vna.continuous_recording import ContinuousDatWriter, iter_dat_frames
from python_vna.daq.base import BackendFrame
from python_vna.daq.replay import ReplaySource
from python_vna.storage import default_session_config


def check_dasp(checker, root):
    directory = root / "DASP 多通道"
    directory.mkdir()
    numbers = (-8388608, -4194304, -1, 0, 1, 4194304, 8388607)
    first = directory / "CH 2.par"
    second = directory / "CH 4.par"
    for path, channel, label, limits, unit, codes in [
        (first, 2, "力锤", (-10000, 10000), "mV", numbers),
        (second, 4, "响应", (-2, 6), "V", numbers[::-1]),
    ]:
        path.write_bytes((
            f"[Setup]\nChannel no={channel}\nName={label}\nAD Bit=24\nRange from=-8388608\n"
            f"Range to=8388607\nVoltage from={limits[0]}\nVoltage to={limits[1]}\n"
            f"Voltage Unit={unit}\nSample rate=128000\nOffset comp=4096\nSensitivity=50\n"
        ).encode("gbk"))
        np.asarray(codes, dtype="<i4").tofile(path.with_suffix(".sts"))
    result = root / "dasp-range.json"
    for source in (directory, first, second.with_suffix(".sts")):
        expected = ReplaySource(source)
        values = np.concatenate(list(expected.blocks(2)), axis=1)
        subprocess.run([str(checker), "--recording-range", str(source),
                        "--start-sample", "1", "--end-sample", "7", "--output", str(result),
                        "--no-dialog"], check=True, timeout=30)
        dataset = json.loads(result.read_text(encoding="utf-8"))
        assert dataset["channel_names"] == expected.names
        assert dataset["sample_rate"] == expected.rate
        assert dataset["metadata"]["time_origin_seconds"] == 1 / expected.rate
        assert dataset["metadata"]["dasp_conversion"] == expected.header["dasp_conversion"]
        assert dataset["metadata"]["sample_rate_basis"] == expected.header["sample_rate_basis"]
        assert "sample_unix_ns" not in dataset["metadata"]
        np.testing.assert_array_equal(dataset["values"], values[:, 1:])
    exported = root / "dasp-complete.csv"
    subprocess.run([str(checker), "--export-recording", str(directory), "--output", str(exported),
                    "--no-dialog"], check=True, timeout=30)
    actual = np.loadtxt(exported, delimiter=",", skiprows=1)
    expected = ReplaySource(directory)
    np.testing.assert_array_equal(actual[:, 0], np.arange(7) / expected.rate)
    np.testing.assert_array_equal(actual[:, 1:].T, next(expected.blocks(7)))
    return 4


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    checks = 0
    with tempfile.TemporaryDirectory(prefix="vna-recording-reference-") as temporary:
        root = Path(temporary)
        session = default_session_config()
        session.acquisition.sample_rate = 1024.0
        names = ["ai2", "ai0"]
        for storage, compressed in [("binary", False), ("text", False), ("text", True)]:
            path = root / f"{storage}-{compressed}"
            clock = [0.0]
            writer = ContinuousDatWriter(path, session, device_name="reference",
                channel_names=names, software_version="reference", storage_format=storage,
                segment_seconds=0.015625, compress_closed_segments=compressed,
                time_fn=lambda: 1700000000000000000 + round(clock[0] * 1e9),
                monotonic_fn=lambda: clock[0])
            writer.start()
            values = []
            try:
                for frame_index in range(5):
                    clock[0] = frame_index * 0.015625
                    samples = np.arange(16, dtype=float) + frame_index * 16
                    data = np.array([np.sin(samples * 0.13), samples / 7.0 - 2.0])
                    values.append(data)
                    writer.write_frame(BackendFrame(sample_rate=1024.0, channel_names=names,
                        data=data, timestamps=samples / 1024.0, frame_index=frame_index,
                        metadata={"frame_start_unix_ns": 1700000000000000000 + frame_index * 15625000}))
            finally:
                writer.close()
            expected = np.concatenate(values, axis=1)
            if compressed:
                assert list(path.glob("*.zip")), "Python writer did not produce compressed segments"
            for start, end in [(0, 80), (13, 33), (63, 80), (35, 42)]:
                result = root / "range.json"
                subprocess.run([str(checker), "--recording-range", str(path),
                    "--start-sample", str(start), "--end-sample", str(end),
                    "--output", str(result), "--no-dialog"], check=True, timeout=30)
                dataset = json.loads(result.read_text(encoding="utf-8"))
                assert dataset["channel_names"] == names
                assert dataset["sample_rate"] == 1024.0
                assert dataset["metadata"]["recording_sample_start"] == start
                assert dataset["metadata"]["total_samples"] == 80
                np.testing.assert_allclose(dataset["values"], expected[:, start:end], rtol=1e-6, atol=1e-10)
                checks += 1
            exported = root / "complete.csv"
            subprocess.run([str(checker), "--export-recording", str(path), "--output", str(exported),
                            "--no-dialog"], check=True, timeout=30)
            restored = np.loadtxt(exported, delimiter=",", skiprows=1)
            np.testing.assert_allclose(restored[:, 0], np.arange(80) / 1024.0, rtol=1e-6, atol=1e-10)
            np.testing.assert_allclose(restored[:, 1:].T, expected, rtol=1e-6, atol=1e-10)
            checks += 1
            if storage == "text":
                manifest = json.loads((path / "manifest.json").read_text(encoding="utf-8"))
                segment = manifest["segments"][1]
                start = manifest["segments"][0]["samples"]
                original = path / segment["path"]
                variants = [original]
                if not compressed:
                    gzip_path = root / "copied-segment.dat.gz"
                    gzip_path.write_bytes(gzip.compress(original.read_bytes()))
                    variants.append(gzip_path)
                for standalone in variants:
                    result = root / "standalone.json"
                    subprocess.run([str(checker), "--recording-range", str(standalone),
                                    "--start-sample", "2", "--end-sample", "9",
                                    "--output", str(result), "--no-dialog"], check=True, timeout=30)
                    dataset = json.loads(result.read_text(encoding="utf-8"))
                    assert dataset["channel_names"] == names
                    assert dataset["metadata"]["recording_source_sample_start"] == start + 2
                    assert dataset["metadata"]["time_origin_seconds"] == (start + 2) / 1024.0
                    assert dataset["metadata"]["sample_unix_ns"][0] == 1700000000000000000 + round((start + 2) * 1e9 / 1024)
                    np.testing.assert_allclose(dataset["values"], expected[:, start + 2:start + 9],
                                               rtol=1e-6, atol=1e-10)
                    checks += 1
                    subprocess.run([str(checker), "--export-recording", str(standalone),
                                    "--output", str(exported), "--no-dialog"], check=True, timeout=30)
                    count = segment["samples"]
                    restored = np.loadtxt(exported, delimiter=",", skiprows=1)
                    np.testing.assert_allclose(restored[:, 0], np.arange(start, start + count) / 1024.,
                                               rtol=1e-6, atol=1e-10)
                    np.testing.assert_allclose(restored[:, 1:].T, expected[:, start:start + count],
                                               rtol=1e-6, atol=1e-10)
                    checks += 1
            if storage == "text" and compressed:
                manifest_path = path / "manifest.json"
                manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
                segment = manifest["segments"][1]
                np.asarray(expected[:, 16:32].T, dtype="<f8").tofile(path / "mixed.BIN")
                segment["path"] = "mixed.BIN"
                manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
                source = load_continuous_recording(manifest_path)
                for lower, upper, start, end in [
                    (14.75, 18.25, 15, 20),
                    (30.75, 33.25, 30, 34),
                ]:
                    time, samples = load_continuous_channels(
                        source, names, start_s=lower / 1024., end_s=upper / 1024.,
                    )
                    np.testing.assert_array_equal(time, np.arange(start, end) / 1024.)
                    subprocess.run([str(checker), "--recording-range", str(path),
                                    "--start-sample", str(start), "--end-sample", str(end),
                                    "--output", str(result), "--no-dialog"], check=True, timeout=30)
                    dataset = json.loads(result.read_text(encoding="utf-8"))
                    assert dataset["metadata"]["recording_binary_spans"] == [[16, 32]]
                    np.testing.assert_allclose(dataset["values"], [samples[name] for name in names],
                                               rtol=1e-6, atol=1e-10)
                    checks += 1
        frame_path = root / "native-frame.json"
        session_path = root / "native-session.json"
        native_record = root / "native-text"
        original = np.arange(512).reshape(2, 256).astype(float) / 7
        timestamps = [1700000000000000017 + 976563 * index for index in range(256)]
        frame_path.write_text(json.dumps({
            "channel_names": names, "volts": original.tolist(), "sample_rate": 1024,
            "frame_index": 4, "start_unix_ns": 0, "metadata": {"sample_unix_ns": timestamps},
        }), encoding="utf-8")
        session_path.write_text(json.dumps({"acquisition": {
            "sample_rate": 1024, "recording": {"format": "text", "segment_seconds": 0.125},
        }}), encoding="utf-8")
        subprocess.run([str(checker), "--write-recording", str(frame_path), "--session", str(session_path),
                        "--output", str(native_record), "--no-dialog"], check=True, timeout=30)
        output = []
        for index, segment in enumerate(sorted(native_record.glob("*.dat"))):
            [(header, frame)] = list(iter_dat_frames(segment))
            assert header["sample_rate"] == 1024
            assert frame["channel_names"] == names and frame["sample_count"] == 128
            assert frame["frame_unix_ns"] == timestamps[index * 128]
            output.append(frame["data"])
        assert len(output) == 2
        np.testing.assert_equal(np.concatenate(output, axis=1), original)
        checks += 1
        checks += check_dasp(checker, root)
    print(f"{checks} Python binary/plain/ZIP/gzip/mixed/DASP recording range/export checks passed.")


if __name__ == "__main__":
    main()
