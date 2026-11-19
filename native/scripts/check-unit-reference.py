"""Physical-unit normalization against analytic motion and NumPy/SciPy spectra."""
import argparse
import json
from pathlib import Path
import subprocess
import tempfile

import numpy as np
from scipy import signal


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", required=True, type=Path)
    args = parser.parse_args()
    checker = args.checker.resolve()
    profiles = [
        ("m/s^2", 2, 1.), ("mm/s²", 2, 1e-3), ("um/s2", 2, 1e-6),
        ("g", 2, 9.80665), ("Gs", 2, 9.80665),
        ("m/s", 1, 1.), ("mm/s", 1, 1e-3), ("µm/s", 1, 1e-6),
        ("m", 0, 1.), ("mm", 0, 1e-3), ("um", 0, 1e-6), ("nm", 0, 1e-9),
    ]
    rate, count = 512., 4096
    time = np.arange(count)/rate
    force = np.sin(2*np.pi*7*time) + .2*np.cos(2*np.pi*19*time)

    def motion(order):
        values = np.zeros(count)
        for frequency, amplitude, phase in ((7., 2e-6, .3), (19., 4e-7, -.2)):
            values += amplitude*(2*np.pi*frequency)**order*np.sin(2*np.pi*frequency*time+phase+order*np.pi/2)
        return values

    def complex_array(values):
        values = np.array(values)
        return values[..., 0]+1j*values[..., 1]

    checks = 0
    with tempfile.TemporaryDirectory(prefix="native-unit-reference-") as temporary:
        root = Path(temporary)
        for unit, order, scale in profiles:
            actual_source = motion(order)
            source = root/"motion.npz"
            np.savez_compressed(source, sample_rate=np.array(rate),
                                time_ai0=force/(.001*2.), time_ai1=actual_source/(scale*2.5))
            for quantity, target_order, target_scale, target_unit in (
                ("original", order, 1./scale, unit),
                ("acceleration", 2, 1., "m/s^2"), ("velocity", 1, 1e6, "um/s"), ("displacement", 0, 1e6, "um"),
            ):
                config = root/"options.json"
                config.write_text(json.dumps({"method": "periodogram", "window": "boxcar", "detrend": False,
                    "quantity": quantity, "calibrations": [{"factor": 2., "unit": "mN"}, {"factor": 2.5, "unit": unit}]}), encoding="utf-8")
                destination = root/"result.json"
                command = [str(checker), "--offline-analyze", str(source), "--analysis-config", str(config),
                           "--output", str(destination), "--no-dialog"]
                result = subprocess.run(command, capture_output=True, timeout=45)
                if result.returncode:
                    raise RuntimeError(result.stderr.decode("utf-8", errors="replace"))
                actual = json.loads(destination.read_text(encoding="utf-8"))
                response = actual["channels"][1]
                assert response["calibration_unit"] == unit
                assert response["source_unit"] == ("m", "m/s", "m/s^2")[order]
                assert response["unit"] == target_unit
                np.testing.assert_allclose(response["time"], motion(target_order)*target_scale, rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(actual["channels"][0]["time"], force*(1000. if quantity=="original" else 1.), rtol=1e-6, atol=1e-10)
                assert actual["channels"][0]["unit"] == ("mN" if quantity=="original" else "N")
                assert actual["channels"][0]["third_octave"]["x"] == []
                kwargs = dict(fs=rate, window="boxcar", detrend=False, nperseg=count, noverlap=0)
                frequencies, raw_psd = signal.welch(actual_source, **kwargs)
                _, force_psd = signal.welch(force, **kwargs)
                _, cross = signal.csd(force, actual_source, **kwargs)
                with np.errstate(divide="ignore", invalid="ignore"):
                    gain = (2*np.pi*frequencies)**(2*(target_order-order))*target_scale**2
                if target_order != order:
                    gain[0] = 0.
                np.testing.assert_allclose(response["psd"], raw_psd*gain, rtol=1e-6, atol=1e-10)
                np.testing.assert_allclose(complex_array(response["cross_psd"]), cross, rtol=1e-6, atol=1e-10)
                transfer = complex_array(response["frf"])
                # Verify measured-frequency FRF at the actually excited bins.
                excited = (np.isclose(frequencies, 7.) | np.isclose(frequencies, 19.))
                np.testing.assert_allclose(transfer[excited], (cross/np.maximum(force_psd, 1e-300))[excited], rtol=1e-6, atol=1e-10)
                stiffness = response["dynamic_stiffness"]
                stiffness_f = np.array(stiffness["x"])
                positions = np.searchsorted(frequencies, stiffness_f)
                expected = (2*np.pi*stiffness_f)**order/abs(transfer[positions])
                np.testing.assert_allclose(stiffness["y"], expected, rtol=1e-6, atol=1e-10)
                checks += 1
    print(f"{checks} unit/derivative/phase/PSD/FRF/stiffness reference cases passed (rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
