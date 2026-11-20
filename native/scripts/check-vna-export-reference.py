"""Verify that the Python baseline can read a native VNA measurement."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

import numpy as np
from scipy.io import loadmat

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.storage import load_legacy_vna


def check_acquisition_windows(checker, root, source, config, session, reference, response, rate):
    matlab = (Path(__file__).resolve().parents[2] / "dsa/vcom/avgdef_h.m").read_text()
    kernels = matlab.split("winconv  = [...", 1)[1].split("];", 1)[0]
    rows = [line.split("%%", 1)[0] for line in kernels.splitlines() if "%%" in line]
    coefficients = [np.fromstring(row, sep=",") for row in rows[:14]]
    correction = matlab.split("PWRCORc=[", 1)[1].split("];", 1)[0]
    correction = [float(value) for value in re.findall(r"\d+\.\d+", re.sub(r"%[^\n]*", "", correction))]
    names = [
        "boxcar", "hann", "flattop", "flat301", "flat201", "potter210", "potter310",
        "hamming", "blackman", "exact_blackman", "blackman_harris_61",
        "blackman_harris_67", "blackman_harris_74", "blackman_harris_92",
    ]
    count = reference.size
    sided = np.full(count // 2 + 1, np.sqrt(2.0))
    sided[[0, -1]] = 1.0
    frame = np.stack([reference, response])
    expected_frequency = np.fft.rfftfreq(count, 1 / rate)
    output = root / "window.vna"
    report = root / "window.json"
    for index, name in enumerate(names):
        for pad in (False, True):
            weights = np.fft.irfft(np.pad(coefficients[index], (0, count // 2 - 4)), n=count) * count
            gain = weights.sum()
            if pad:
                weights[count // 2:] = 0.
            data = frame * weights
            expected = np.fft.rfft(data) * sided / gain
            session["acquisition"].update(processing_window=name, zero_padding=pad)
            config.write_text(json.dumps(session), encoding="utf-8")
            subprocess.run([str(checker), "--write-legacy-vna", str(source), "--session", str(config),
                            "--output", str(output), "--no-dialog"], check=True, timeout=15)
            slm = loadmat(output, simplify_cells=True)["SLm"]
            assert slm["winsel"] == index + 1 and slm["zpad"] == pad
            np.testing.assert_allclose(slm["wincor"], correction[index], rtol=1e-9)
            np.testing.assert_allclose(slm["fdxvec"], expected_frequency, rtol=1e-6, atol=1e-10)
            for channel, slot in enumerate((0, 2)):
                stored = slm["scmeas"][slot]
                np.testing.assert_allclose(stored["tdmeas"], frame[channel], rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(stored["fft"], expected[channel], rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(stored["aspec"], abs(expected[channel]) ** 2,
                                           rtol=1e-6, atol=1e-10)
            if pad:
                x, y = data[:, :count // 2]
                auto = np.r_[0., np.correlate(x, x, "full")] / x.size
                cross = np.r_[0., np.correlate(y, x, "full")] / x.size
                np.testing.assert_allclose(slm["scmeas"][0]["acor"], auto, rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(slm["xcmeas"][2]["ccor"], cross, rtol=1e-6, atol=1e-10)
            assert load_legacy_vna(output).measurement.metadata["legacy_config_state"]["zpad_enabled"] == pad
            subprocess.run([str(checker), "--inspect-legacy-acquisition", str(output),
                            "--output", str(report), "--no-dialog"], check=True, timeout=15)
            reloaded = json.loads(report.read_text(encoding="utf-8"))["settings"]["session"]["acquisition"]
            assert reloaded["processing_window"] == name and reloaded["zero_padding"] == pad


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    args = parser.parse_args()
    checker = args.checker.resolve()
    sample_rate = 3072.5
    count = 512
    samples = np.arange(count) / sample_rate
    harmonic = 2 * np.pi * 20 * np.arange(count) / count
    reference = np.cos(harmonic)
    response = 2 * np.sin(harmonic)
    names = ["ai2", "ai0"]
    frame = {
        "sample_rate": sample_rate, "channel_names": names,
        "volts": [response.tolist(), reference.tolist()],
        "frame_index": 0, "start_unix_ns": 0, "metadata": {"backend": "netdaq"},
    }
    session = {
        "title": "Native export", "notes": "\u53c2\u8003\u6d4b\u91cf",
        "acquisition": {"sample_rate": sample_rate, "frame_size": count, "reference_channel": "ai0"},
        "ai_channels": [
            {"name": "ai0", "label": "Reference", "sensitivity": 0.5, "engineering_unit": "N",
             "coupling": "dc", "iepe_enabled": True, "iepe_current_ma": 4.0,
             "dc_removal_enabled": True, "dc_removal_configured": True, "dc_removal_cutoff_hz": 5.25},
            {"name": "ai1", "enabled": False},
            {"name": "ai2", "label": "Response", "sensitivity": 0.02, "per_eu_mode": "/mV",
             "engineering_unit": "m/s^2"},
        ],
    }
    with tempfile.TemporaryDirectory(prefix="vna-native-export-") as temporary:
        root = Path(temporary)
        source, config, output = root / "frame.json", root / "session.json", root / "\u6d4b\u91cf.vna"
        source.write_text(json.dumps(frame), encoding="utf-8")
        config.write_text(json.dumps(session), encoding="utf-8")
        subprocess.run([str(checker), "--write-legacy-vna", str(source), "--session", str(config),
                        "--output", str(output), "--no-dialog"], check=True, timeout=30)
        stored = load_legacy_vna(output)
        result = stored.measurement
        assert result.sample_rate == sample_rate
        assert stored.config.acquisition.reference_channel == "ai0"
        assert stored.config.ai_channels[0].coupling == "dc"
        assert stored.config.ai_channels[0].iepe_enabled
        assert stored.config.ai_channels[0].iepe_current_ma == 4.
        assert stored.config.ai_channels[0].dc_removal_enabled
        assert stored.config.ai_channels[0].dc_removal_configured
        assert stored.config.ai_channels[0].dc_removal_cutoff_hz == 5.25
        assert not stored.config.ai_channels[1].enabled
        assert stored.config.ai_channels[2].engineering_unit == "m/s^2"
        assert stored.config.ai_channels[2].sensitivity == 20
        np.testing.assert_allclose(result.time_data["t"], samples, rtol=1e-6, atol=1e-10)
        np.testing.assert_allclose(result.time_data["channels"]["Reference"], reference)
        np.testing.assert_allclose(result.time_data["channels"]["Response"], response)
        np.testing.assert_allclose(result.frf["ai0->ai2"][20], -2j, rtol=1e-6, atol=1e-10)
        np.testing.assert_allclose(result.coherence["ai0->ai2"][20], 1.)
        assert "ai0->ai2" in result.cross_spectra
        assert str(loadmat(output)["Cmprssd_Notes"][0]) == session["notes"]
        report = root / "native.json"
        subprocess.run([str(checker), "--inspect-legacy-vna", str(output), "--output", str(report),
                        "--no-dialog"], check=True, timeout=30)
        native = json.loads(report.read_text(encoding="utf-8"))
        data = native["dataset"]
        assert data["channel_names"] == ["Reference", "Response"]
        assert data["metadata"]["channel_calibrations"][1]["factor"] == 20.
        assert data["metadata"]["notes"] == session["notes"]
        np.testing.assert_allclose(data["values"], [reference, response])
        frf = next(curve for curve in native["curves"] if curve["trace"] == "frf")
        np.testing.assert_allclose(frf["data"]["y"][20], [0., -80.], rtol=1e-6, atol=1e-10)
        check_acquisition_windows(checker, root, source, config, session, reference, response, sample_rate)
    print("Native VNA export passed Python cross-reading and all 28 SigLab window/padding checks.")


if __name__ == "__main__":
    main()
