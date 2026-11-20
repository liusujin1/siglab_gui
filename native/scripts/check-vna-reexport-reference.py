"""Cross-check recorded VNA archive re-export against Python and original MAT fields."""
import argparse
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np
from scipy.io import loadmat, savemat

repository = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(repository))
from python_vna.storage import load_legacy_vna


def unwrap(value):
    while isinstance(value, np.ndarray) and value.size == 1 and value.dtype == object:
        value = value.flat[0]
    return value


def vector(value, name):
    return np.asarray(getattr(value, name, [])).ravel()


def compare_fields(source, exported):
    original = loadmat(source, struct_as_record=False)
    result = loadmat(exported, struct_as_record=False)
    count = int(original["num_io"].flat[0])
    for field in ("num_io", "SampleRate", "CenterFreq", "vdlg1_s1", "vdlg1_s2", "ChanStat", "ChanLabel", "EULabel",
                  "hdlg1_s1", "hdlg2_s1", "vdlg2_s1", "exdlg2_s1",
                  "PythonVNAAcquisition_json", "PythonVNADcRemoval_json"):
        if field in original:
            np.testing.assert_array_equal(original[field], result[field], err_msg=field)
    old, new = (variables["SLm"].flat[0] for variables in (original, result))
    for field in ("tdxvec", "fdxvec", "rbw", "navg", "winsel"):
        np.testing.assert_array_equal(vector(old, field), vector(new, field), err_msg=field)
    if vector(old, "wincor").size:
        np.testing.assert_array_equal(vector(old, "wincor"), vector(new, "wincor"))
    np.testing.assert_array_equal(vector(old, "clist"), vector(new, "clist"), err_msg="clist")
    for channel in range(count):
        a, b = (unwrap(value.scmeas[0, channel]) for value in (old, new))
        for field in ("tdmeas", "fft", "aspec", "acor"):
            np.testing.assert_array_equal(vector(a, field), vector(b, field), err_msg=f"{field} ai{channel}")
        for field in ("label", "eu_string", "fs_val", "db_ref", "euscale_fac", "eu_on_off", "eu_val", "a_r_flag"):
            if hasattr(a, field):
                np.testing.assert_array_equal(vector(a, field), vector(b, field), err_msg=f"{field} ai{channel}")
    original_state, result_state = (unwrap(slm.xcstate.flat[0]) for slm in (old, new))
    refs = vector(original_state, "refc")
    np.testing.assert_array_equal(vector(result_state, "refc"), refs)
    for row, reference in enumerate(refs):
        response_before, response_after = (unwrap(state.resp.flat[row]) for state in (original_state, result_state))
        responses = vector(response_before, "r")
        np.testing.assert_array_equal(vector(response_after, "r"), responses)
        for response in responses:
            column = int(response) - 1
            a, b = (unwrap(value.xcmeas[row, column]) for value in (old, new))
            for field in ("xfer", "coh", "cspec", "ccor", "imp"):
                np.testing.assert_array_equal(vector(a, field), vector(b, field),
                                              err_msg=f"{field} {reference}->{response}")
    before, after = (load_legacy_vna(path) for path in (source, exported))
    assert before.config.ai_channels == after.config.ai_channels
    assert before.config.acquisition == after.config.acquisition
    for key in ("legacy_units_value", "legacy_units_label", "legacy_wincor"):
        assert before.measurement.metadata[key] == after.measurement.metadata[key], key
    for name in ("frf", "coherence", "cross_spectra", "impulse_responses"):
        a, b = (getattr(session.measurement, name) for session in (before, after))
        assert a.keys() == b.keys(), (name, a.keys(), b.keys())
        for key in a:
            np.testing.assert_array_equal(a[key], b[key])


def write_fixture(path, spectral_only=False, settings_only=False, mixed=False):
    points = 64
    bins = np.arange(17, dtype=float) * 4.
    fft = np.cos(bins) + 1j * np.sin(bins)
    fft[5] = complex(np.nan, np.nan)
    samples = np.sin(np.arange(points) * 0.2)
    singles = np.empty((1, 4), dtype=object)
    for index, label in enumerate(("Reference", "Unused", "Response 1", "Response 2")):
        singles[0, index] = {
            "label": label, "eu_string": "V",
            "tdmeas": samples * (index + 1)
            if index != 1 and not (spectral_only or settings_only or (mixed and index == 3)) else [],
            "fft": fft * (index + 1) if index != 1 and not settings_only else [],
            "aspec": bins + index if index != 1 and not settings_only else [],
            "acor": samples[::-1] if index != 1 and not settings_only else [],
        }
    pairs = np.empty((2, 4), dtype=object)
    for row in range(2):
        for column in range(4):
            pairs[row, column] = {"xfer": [], "coh": [], "cspec": [], "ccor": [], "imp": []}
    pairs[0, 3] = {"xfer": fft, "coh": bins / 64, "cspec": fft * -3j, "ccor": samples, "imp": samples * -1}
    pairs[0, 2] = {"xfer": fft * 2, "coh": bins / 128, "cspec": fft, "ccor": samples * 2, "imp": samples * 0.5}
    pairs[1, 0] = {"xfer": fft.conjugate(), "coh": bins / 64, "cspec": fft * 5j, "ccor": samples, "imp": samples}
    if settings_only:
        for entry in pairs.flat:
            for key in entry:
                entry[key] = []
    settings = np.tile([1., 1., 0., 1., 1., 0., 1.], (4, 1))
    settings[1] = [4., 0., 2., 3., 2., -1., 20.]
    savemat(path, {
        "num_io": [4., 0.], "SampleRate": 256., "vdlg1_s1": settings,
        "vdlg1_s2": np.array(["参考一~V", "未启用~m/s", "响应一~V", "响应二~V"], dtype="U19"),
        "hdlg2_s1": [1., 1., -25., 9., 2., 0., 2., 0., 0.],
        "vdlg2_s1": [1., 1., 1., 1., 2.],
        "SLm": {
            "tdxvec": [] if spectral_only or settings_only else np.arange(points) / 256,
            "fdxvec": [] if settings_only else bins, "rbw": 4., "winsel": 2.,
            "wincor": 0.625, "units": {"val": 2.5, "str": "scaled RMS"},
            "navg": 23., "clist": [4., 1., 3., 2.] if mixed else [1., 2., 3., 4.], "scmeas": singles,
            "xcstate": {"refc": [1., 4.], "resp": np.array([[{"r": [4., 3.]}, {"r": [1.]}]], dtype=object)},
            "xcmeas": pairs,
        },
    }, appendmat=False)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="native-vna-resave-") as temporary:
        directory = Path(temporary)
        fixture = directory / "多参考实测.vna"
        write_fixture(fixture)
        spectrum = directory / "只有频谱.vna"
        write_fixture(spectrum, spectral_only=True)
        mixed = directory / "混合时程与频谱.vna"
        write_fixture(mixed, mixed=True)
        sources = sorted((repository / "dsa/vna").glob("*.vna")) + [fixture, spectrum, mixed]
        for source in sources:
            exported = directory / "另存.vna"
            subprocess.run([str(args.checker.resolve()), "--convert", str(source),
                            "--output", str(exported), "--no-dialog"], check=True, timeout=30)
            compare_fields(source, exported)
            print(f"Recorded VNA arrays and channel pairs preserved: {source.name}")
        report = directory / "mixed.json"
        subprocess.run([str(args.checker.resolve()), "--inspect-legacy-vna", str(mixed),
                        "--output", str(report), "--no-dialog"], check=True, timeout=30)
        document = json.loads(report.read_text(encoding="utf-8"))
        assert document["dataset"]["channel_names"] == ["参考一", "响应一"]
        assert any(curve["trace"] == "frf" and curve["provenance"]["metadata"]["vna_channel_number"] == 4
                   for curve in document["curves"])
        settings = directory / "仅参数.vna"
        write_fixture(settings, settings_only=True)
        info = directory / "settings.json"
        checker = str(args.checker.resolve())
        subprocess.run([checker, "--inspect-legacy-acquisition", str(settings),
                        "--output", str(info), "--no-dialog"], check=True, timeout=30)
        assert info.is_file()
        rejected = subprocess.run([checker, "--inspect-legacy-vna", str(settings), "--no-dialog"], timeout=30)
        assert rejected.returncode != 0
        print("Settings-only VNA opens through the configuration importer only.")
    print(f"{len(sources)} original VNA re-export checks passed.")


if __name__ == "__main__":
    main()
