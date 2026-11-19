"""Verify measurement HDF5 interoperability with Python's h5py format."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import h5py
import numpy as np
from scipy.io import savemat


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    checker = parser.parse_args().checker.resolve()
    count = 512
    rate = 3072.5
    time = np.arange(count) / rate
    phase = 2 * np.pi * 20 * np.arange(count) / count
    reference, response = np.cos(phase), 2 * np.sin(phase)
    response_name = "\u901a\u90532"
    with tempfile.TemporaryDirectory(prefix="vna-hdf5-") as temporary:
        root = Path(temporary)
        report = root / "report.json"

        def inspect(path):
            subprocess.run([str(checker), "--inspect-hdf5", str(path), "--output",
                            str(report), "--no-dialog"], check=True, timeout=30)
            return json.loads(report.read_text(encoding="utf-8"))

        def dump(path):
            subprocess.run([str(checker), "--dump-dataset", str(path), "--output",
                            str(report), "--no-dialog"], check=True, timeout=30)
            return json.loads(report.read_text(encoding="utf-8"))

        python_file = root / "\u539f\u59cb.h5"
        with h5py.File(python_file, "w") as file:
            file.attrs["sample_rate"] = rate
            file.create_dataset("time_data/t", data=time + 3)
            file.create_dataset(f"time_data/{response_name}", data=response, compression="gzip")
            file.create_dataset("time_data/ai0", data=reference)
            file.create_dataset("spectra/f", data=np.fft.rfftfreq(count, 1 / rate))
            file.create_dataset(f"frf/ai0->{response_name}", data=np.full(count // 2 + 1, -2j))
        restored = inspect(python_file)
        assert restored["dataset"]["sample_rate"] == rate
        assert restored["dataset"]["metadata"]["time_origin_seconds"] == 3
        np.testing.assert_allclose(restored["dataset"]["values"], [reference, response])
        np.testing.assert_allclose(restored["curves"][0]["data"]["y"][20], [0., -2.])
        meta = restored["curves"][0]["provenance"]["metadata"]
        assert (meta["source_reference_number"], meta["source_response_number"]) == (1, 2)
        assert (meta["source_reference_unit"], meta["source_response_unit"]) == ("V", "V")

        source, config, target = root / "frame.json", root / "session.json", root / "\u5bfc\u51fa.h5"
        session = {"title": "HDF5", "notes": "\u6d4b\u8bd5", "acquisition": {
            "sample_rate": rate, "frame_size": count, "reference_channel": "ai0"},
            "ai_channels": [{"name": "ai0", "sensitivity": 2., "engineering_unit": "N"},
                            {"name": response_name, "sensitivity": 3., "engineering_unit": "m/s^2"}]}
        source.write_text(json.dumps({"sample_rate": rate, "channel_names": [response_name, "ai0"],
                                     "volts": [response.tolist(), reference.tolist()],
                                     "frame_index": 0, "start_unix_ns": 0}), encoding="utf-8")
        config.write_text(json.dumps(session), encoding="utf-8")
        subprocess.run([str(checker), "--write-hdf5", str(source), "--session", str(config),
                        "--output", str(target), "--no-dialog"], check=True, timeout=30)
        with h5py.File(target) as file:
            assert file.attrs["sample_rate"] == rate
            np.testing.assert_allclose(file["time_data/t"], time, atol=1e-10)
            np.testing.assert_allclose(file[f"time_data/{response_name}"], response)
            np.testing.assert_allclose(file[f"frf/ai0->{response_name}"][20], -2j)
        restored = inspect(target)
        assert restored["dataset"]["channel_names"] == [response_name, "ai0"]
        assert restored["dataset"]["metadata"]["notes"] == session["notes"]
        frf = next(curve for curve in restored["curves"] if curve["name"] == f"ai0->{response_name} · frf")
        np.testing.assert_allclose(frf["data"]["y"][20], [0., -3.], atol=1e-10)
        meta = frf["provenance"]["metadata"]
        assert (meta["source_reference_number"], meta["source_response_number"]) == (2, 1)
        assert (meta["source_reference_unit"], meta["source_response_unit"]) == ("N", "m/s^2")

        invalid = root / "external.h5"
        with h5py.File(invalid, "w") as file:
            file.attrs["sample_rate"] = rate
            file["time_data"] = h5py.ExternalLink(str(python_file), "/time_data")
        process = subprocess.run([str(checker), "--inspect-hdf5", str(invalid), "--no-dialog"],
                                 capture_output=True, timeout=30)
        assert process.returncode != 0

        simulink = root / "simulink.mat"
        time = 2. + np.arange(8) * .125
        control = 10. + time
        short_time = time[::2]
        short_data = 5. * short_time
        with h5py.File(simulink, "w") as file:
            file.create_dataset("tout", data=time)
            file.create_dataset("motor_speed", data=np.arange(8))
            file.create_dataset("controller", data=np.column_stack((time, control)), compression="gzip")
            file.create_dataset("transposed", data=np.vstack((time + 20., time + 30.)))
            file.create_dataset("nested/time", data=short_time)
            file.create_dataset("nested/signals/linear/values", data=short_data)
            file["ignore_external"] = h5py.ExternalLink(str(python_file), "/time_data")
        result = inspect(simulink)["dataset"]
        assert result["sample_rate"] == 8.
        assert result["metadata"]["source"] == "simulink_mat"
        assert result["metadata"]["time_origin_seconds"] == 2.
        channels = dict(zip(result["channel_names"], result["values"]))
        assert set(channels) == {"controller", "motor_speed", "nested.signals.linear", "transposed_1", "transposed_2"}
        np.testing.assert_allclose(channels["controller"], control)
        np.testing.assert_allclose(channels["motor_speed"], np.arange(8))
        np.testing.assert_allclose(channels["nested.signals.linear"], np.interp(time, short_time, short_data))
        np.testing.assert_allclose(channels["transposed_1"], time + 20.)
        np.testing.assert_allclose(channels["transposed_2"], time + 30.)
        assert result["metadata"]["resampled_channels"] == ["nested.signals.linear"]
        assert dump(simulink) == result

        matlab = root / "structure-with-time.mat"
        savemat(matlab, {
            "tout": time,
            "controller": np.column_stack((time, control)),
            "simout": {"time": time, "signals": {"values": np.column_stack((time + 20., time + 30.)), "label": "plant"}},
            "complex": time + 1j * control,
        }, do_compression=True)
        result = dump(matlab)
        channels = dict(zip(result["channel_names"], result["values"]))
        assert set(channels) == {"complex.real", "complex.imag", "controller", "plant_1", "plant_2"}
        assert result["sample_rate"] == 8.
        assert result["metadata"]["time_origin_seconds"] == 2.
        np.testing.assert_allclose(channels["complex.real"], time)
        np.testing.assert_allclose(channels["complex.imag"], control)
        np.testing.assert_allclose(channels["controller"], control)
        np.testing.assert_allclose(channels["plant_1"], time + 20.)
        np.testing.assert_allclose(channels["plant_2"], time + 30.)

        matrix = root / "embedded-axis.hdf5"
        with h5py.File(matrix, "w") as file:
            file.create_dataset("capture", data=np.column_stack((time, control)))
        result = inspect(matrix)["dataset"]
        assert result["channel_names"] == ["capture"]
        np.testing.assert_allclose(result["values"][0], control)
        invalid = root / "irregular-axis.hdf5"
        with h5py.File(invalid, "w") as file:
            file.create_dataset("tout", data=[0., 1., 2., 4.])
            file.create_dataset("signal", data=[1., 0., -1., 0.])
        process = subprocess.run([str(checker), "--inspect-hdf5", str(invalid), "--no-dialog"],
                                 capture_output=True, timeout=30)
        assert process.returncode != 0
    print("Python/native HDF5 measurements and Simulink MAT/HDF5 time-series fixtures passed.")


if __name__ == "__main__":
    main()
