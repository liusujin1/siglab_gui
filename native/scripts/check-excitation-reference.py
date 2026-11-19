"""Compare offline deterministic excitation against Python 3.2.41."""
import argparse
from dataclasses import asdict
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.daq.ni import NIDaqBackend
from python_vna.models import ChannelConfig, SessionConfig


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", required=True, type=Path)
    args = parser.parse_args()
    checks = 0
    with tempfile.TemporaryDirectory(prefix="native-excitation-") as temporary:
        directory = Path(temporary)
        source = directory / "session.json"
        output = directory / "waveform.json"
        for count in (2, 1023, 4096):
            session = SessionConfig(ai_channels=[ChannelConfig("ai0", "ai0")])
            session.acquisition.frame_size = count
            session.acquisition.sample_rate = 8192
            excitation = session.acquisition.excitation
            excitation.enabled = True
            for mode, start, stop in (("external", 10, 2000), ("tone", 10, 2000),
                                      ("chirp", 10, 2000), ("chirp", 2000, 10), ("chirp", 200, 200)):
                excitation.mode = mode
                excitation.chirp_start_hz = start
                excitation.chirp_stop_hz = stop
                excitation.amplitude = 5.5
                excitation.offset = 7.0
                source.write_text(json.dumps(asdict(session)), encoding="utf-8")
                subprocess.run([str(args.checker.resolve()), "--excitation-waveform", str(source),
                                "--output", str(output), "--no-dialog"], check=True, timeout=15)
                actual = json.loads(output.read_text(encoding="utf-8"))
                expected = NIDaqBackend._build_excitation_waveform(None, session)
                np.testing.assert_allclose(actual, expected, rtol=1e-6, atol=1e-10)
                checks += 1
    print(f"{checks} excitation waveform comparisons passed (rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
