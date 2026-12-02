"""Development-only trigger/impact comparisons against the Python 3.2.41 code."""
import argparse
import copy
from dataclasses import asdict
import json
from pathlib import Path
import subprocess
import sys
import tempfile

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from python_vna.daq.base import BackendFrame
from python_vna.daq.software_trigger import SoftwareTrigger
from python_vna.models import AcquisitionConfig, ChannelConfig, SessionConfig
from python_vna.signal_pipeline import FrameProcessor, analyze_double_hit


def session(channels=3, size=512, rate=1024.):
    config = AcquisitionConfig(sample_rate=rate, frame_size=size, bandwidth_hz=min(400., rate/2),
                               reference_channel="ai0", response_channels=[f"ai{i}" for i in range(1, channels)])
    config.averaging.count = 3
    config.modal.smart_hit_auto_range_enabled = False
    return SessionConfig(ai_channels=[ChannelConfig(f"ai{i}", f"ai{i}") for i in range(channels)], acquisition=config)


def impact(index=0, amplitude=1., gain=2., delay=3, other_gain=3.):
    data = np.zeros((3, 512))
    data[0, 32] = amplitude
    data[1, (32+delay) % 512] = amplitude*gain
    data[2, 37] = amplitude*other_gain
    return BackendFrame(1024., ["ai0", "ai1", "ai2"], data, np.arange(512)/1024., index,
                        {"channel_full_scales": dict(ai0=100., ai1=100., ai2=100.)})


def encoded(frame):
    return dict(sample_rate=frame.sample_rate, channel_names=frame.channel_names, volts=frame.data.tolist(),
                frame_index=frame.frame_index, start_unix_ns=frame.metadata.get("frame_start_unix_ns", 0),
                metadata=frame.metadata)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--checker", type=Path, required=True)
    parser.add_argument("--fixture-directory", type=Path)
    args = parser.parse_args()
    checker = args.checker.resolve()
    checks = 0
    with tempfile.TemporaryDirectory(prefix="native-acquisition-reference-") as temporary:
        root = Path(temporary)

        def invoke(command, value):
            source, target = root/"input.json", root/"output.json"
            source.write_text(json.dumps(value, allow_nan=False), encoding="utf-8")
            process = subprocess.run([str(checker), command, str(source), "--output", str(target), "--no-dialog"],
                                     capture_output=True, text=True, timeout=20, encoding="utf-8")
            if process.returncode:
                raise AssertionError(process.stderr or process.stdout)
            return json.loads(target.read_text(encoding="utf-8"))

        # Both polarities, signed percentage delay, and real cross-packet history.
        for size in (8, 10, 31):
            for sign in (-1., 1.):
                for delay in (-50, -5, 0, 5, 50, 100):
                    for packet in (1, 3, size):
                        cfg = session(1, size, 1000.)
                        trigger = cfg.acquisition.trigger
                        trigger.enabled, trigger.mode, trigger.source, trigger.level = True, "Every Frame", "ai0", 1.
                        trigger.pretrigger_samples = delay
                        values = np.zeros(size*6)
                        values[size+1:size+3] = sign*2
                        packets = []
                        for start in range(0, len(values), packet):
                            chunk = values[start:start+packet]
                            packets.append(BackendFrame(1000., ["ai0"], chunk[None], np.arange(len(chunk))/1000.,
                                                        start//packet, dict(sample_start_index=start,
                                                        frame_start_unix_ns=1_000_000_000+start*1_000_000)))
                        blocks = iter(packets)
                        baseline = SoftwareTrigger(cfg.acquisition, ["ai0"], lambda: next(blocks), lambda: None)
                        expected = []
                        while True:
                            try:
                                expected.append(baseline.read_frame())
                            except StopIteration:
                                break
                        actual = invoke("--trigger-stream", dict(session=asdict(cfg), packets=list(map(encoded, packets))))["frames"]
                        assert len(actual) == len(expected), (size, sign, delay, packet)
                        for current, prior in zip(actual, expected):
                            np.testing.assert_array_equal(current["volts"], prior.data)
                            for key in ("sample_start_index", "trigger_sample_index", "trigger_delay_samples", "software_trigger"):
                                assert current["metadata"][key] == prior.metadata[key], (key, current, prior.metadata)
                            assert current["start_unix_ns"] == prior.metadata["frame_start_unix_ns"]
                        checks += 1
        for mode in ("First Frame", "1st Frame", "Every Frame"):
            cfg = session(1, 8, 8.)
            cfg.acquisition.trigger.enabled = True
            cfg.acquisition.trigger.source = "ai0"
            cfg.acquisition.trigger.mode = mode
            cfg.acquisition.trigger.level = 1.
            values = np.arange(64)/10
            packets = [BackendFrame(8., ["ai0"], values[i:i+8][None], np.arange(8)/8., i//8, {})
                       for i in range(0, 64, 8)]
            blocks = iter(packets)
            baseline = SoftwareTrigger(cfg.acquisition, ["ai0"], lambda: next(blocks), lambda: None)
            expected = []
            while True:
                try:
                    expected.append(baseline.read_frame())
                except StopIteration:
                    break
            actual = invoke("--trigger-stream", dict(session=asdict(cfg), packets=list(map(encoded, packets))))["frames"]
            assert len(actual) == len(expected)
            for current, prior in zip(actual, expected):
                np.testing.assert_array_equal(current["volts"], prior.data)
                assert current["metadata"]["software_trigger"] == prior.metadata["software_trigger"]
            checks += 1

        # Independent peak/valley cases, including opposite ringing and plateaus.
        rng = np.random.default_rng(20261118)
        for index in range(40):
            cfg = session()
            signal = rng.normal(0, .001, 512)
            signal[32:35] += np.array([.4, 1., .4])
            if index % 4 != 0:
                second = 36+index*4
                signal[second:second+3] += np.array([.3, .8, .3]) * (-1 if index % 4 == 1 else 1)
            if index % 4 == 2:
                signal[100:104] = .9
            if index % 2:
                signal *= -1
            cfg.acquisition.modal.double_hit_delay_fraction = (index % 7)/10
            cfg.acquisition.modal.double_hit_threshold = .5 if index % 3 else 50.
            prior = analyze_double_hit(signal, cfg.acquisition.modal.double_hit_threshold,
                                       cfg.acquisition.modal.double_hit_delay_fraction, sample_rate=1024.)
            actual = invoke("--double-hit", dict(values=signal.tolist(), sample_rate=1024., modal=asdict(cfg.acquisition.modal)))
            for key, value in asdict(prior).items():
                if isinstance(value, float):
                    np.testing.assert_allclose(actual[key], value, rtol=1e-6, atol=1e-10, err_msg=f"double hit {index} {key}")
                else:
                    assert actual[key] == value, (index, key, actual[key], value)
            checks += 1

        cases = []
        for scenario in ("consistent", "bad-first", "gain", "phase", "force", "channels", "overload",
                         "double", "thin", "first-range", "first-range-response-overload", "first-range-noise"):
            cfg = session()
            cfg.acquisition.trigger.enabled, cfg.acquisition.trigger.source = True, "ai0"
            cfg.acquisition.trigger.mode, cfg.acquisition.trigger.level = "Every Frame", .5
            frames = [impact(i, amplitude) for i, amplitude in enumerate((.8, 1.1, .9))]
            if scenario == "bad-first":
                frames = [impact(i, gain=gain) for i, gain in enumerate((10, 2, 2, 2))]
            elif scenario in ("gain", "phase"):
                frames = [impact(0), impact(1), impact(2, gain=8 if scenario == "gain" else 2,
                                                          delay=20 if scenario == "phase" else 3), impact(3)]
            elif scenario == "force":
                cfg.ai_channels[0].sensitivity, cfg.ai_channels[0].per_eu_mode = .8, "/mV"
                cfg.ai_channels[0].engineering_unit = "N"
                cfg.acquisition.modal.smart_hit_force_limits = True
                cfg.acquisition.modal.smart_hit_force_min, cfg.acquisition.modal.smart_hit_force_max = 500., 1000.
                frames = [impact(i, amplitude) for i, amplitude in enumerate((1., .1, .9, 1.1))]
            elif scenario == "channels":
                cfg.acquisition.modal.smart_hit_response_channels = ["ai1"]
                frames = [impact(i, other_gain=gain) for i, gain in enumerate((3, 8, 12))]
            elif scenario == "overload":
                frames[0].metadata["overload"] = True
            elif scenario == "double":
                frames[0].data[0, 200] = .8
            elif scenario == "thin":
                for frame in frames:
                    frame.data[1] = 0
            elif scenario.startswith("first-range"):
                cfg.acquisition.modal.smart_hit_auto_range_enabled = True
                if scenario == "first-range-response-overload":
                    frames[0].metadata["channel_full_scales"]["ai1"] = .1
                if scenario == "first-range-noise":
                    frames[0].data[0] += .6
            cases.append((scenario, cfg, frames))
        for window in ("force", "exponential", "both"):
            cfg = session()
            cfg.acquisition.modal.smart_hit_enabled = False
            cfg.acquisition.modal.enabled = True
            cfg.acquisition.modal.force_window_enabled = window != "exponential"
            cfg.acquisition.modal.force_window_fraction = .2
            cfg.acquisition.modal.exponential_window_enabled = window != "force"
            for mode in ("linear", "exponential", "peak", "off"):
                current = copy.deepcopy(cfg)
                current.acquisition.averaging.mode = mode
                cases.append((window+"-"+mode, current, [impact(i, amp) for i, amp in enumerate((1., .5, .8))]))
        for label, cfg, frames in cases:
            baseline = FrameProcessor(cfg.acquisition, channel_configs=cfg.ai_channels)
            expected = [baseline.process(frame) for frame in frames]
            actual = invoke("--impact-stream", dict(session=asdict(cfg), frames=list(map(encoded, frames))))
            # In these fixtures ai2 independently agrees with every hit.
            # The native rule accepts any one of physical channels 2–4;
            # Python requires all of its configured judgment channels.
            any_response_passes = label in {"bad-first", "gain", "phase", "thin"}
            if any_response_passes:
                reference_counts = {
                    "bad-first": [0, 0, 2, 3],
                    "gain": [0, 2, 2, 3],
                    "phase": [0, 2, 2, 3],
                    "thin": [0, 0, 0],
                }
                assert [m.metadata["average_count"] for m in expected] == reference_counts[label]
                assert [row["measurement"]["average_count"] for row in actual] == [0, 2, 3] + [3] * (len(frames) - 3)
                witness = actual[1 if label in {"bad-first", "thin"} else 2]["measurement"]["metadata"]
                assert witness["smart_hit_state"] == "accepted"
                assert witness["smart_hit_channel"] == "ai2"
                assert witness["smart_hit_deviation"] < 1e-10
                # Independently calculate spectra from the three accepted input
                # frames, including their original (possibly outlying) channels.
                unselected = copy.deepcopy(cfg.acquisition)
                unselected.modal.smart_hit_enabled = False
                average = FrameProcessor(unselected, channel_configs=cfg.ai_channels)
                averages = [average.process(frame) for frame in frames[:3]]
                comparisons = zip(actual[1:], [averages[1], averages[2], *[averages[2]] * (len(frames) - 3)])
            else:
                comparisons = zip(actual, expected)
            for current, prior in comparisons:
                measure, meta = current["measurement"], prior.metadata
                assert measure["average_count"] == meta["average_count"], (label, meta, measure["metadata"])
                for key in ("smart_hit_state", "smart_hit_reason", "smart_hit_accepted", "smart_hit_attempted",
                            "smart_hit_channel", "smart_hit_force_unit", "smart_hit_complete", "overload_rejected", "double_hit_rejected"):
                    if key in meta:
                        if key == "smart_hit_channel" and measure["metadata"][key] != meta[key]:
                            # A worst-channel label is numerically indeterminate
                            # when all deviations are at floating-point zero.
                            left, right = measure["metadata"]["smart_hit_deviation"], meta["smart_hit_deviation"]
                            assert left is not None and right is not None and abs(left) < 1e-10 and abs(right) < 1e-10, (label, key, left, right)
                            continue
                        assert measure["metadata"][key] == meta[key], (label, key, measure["metadata"][key], meta[key])
                if "smart_hit_deviation" in meta:
                    if meta["smart_hit_deviation"] is None:
                        assert measure["metadata"]["smart_hit_deviation"] is None
                    else:
                        np.testing.assert_allclose(measure["metadata"]["smart_hit_deviation"], meta["smart_hit_deviation"],
                                                   rtol=1e-6, atol=1e-10, err_msg=label)
                for name, fft in prior.spectra["fft"].items():
                    index = measure["channel_names"].index(name)
                    complex_values = np.array(measure["fft"][index])
                    np.testing.assert_allclose(complex_values[:, 0]+1j*complex_values[:, 1], fft, rtol=1e-6, atol=1e-10, err_msg=label)
                    np.testing.assert_allclose(measure["autospectrum"][index], prior.spectra["autospectrum"][name], rtol=1e-6, atol=1e-10, err_msg=label)
                for pair, frf in prior.frf.items():
                    index = measure["channel_names"].index(pair.split("->")[1])
                    values = np.array(measure["frf"][index])
                    np.testing.assert_allclose(values[:, 0]+1j*values[:, 1], frf, rtol=1e-6, atol=1e-10, err_msg=label)
                    np.testing.assert_allclose(measure["coherence"][index], prior.coherence[pair], rtol=1e-6, atol=1e-10, err_msg=label)
                if current["first_hit"] and "smart_hit_auto_range" in meta:
                    for key in ("channel", "peak_v", "full_scale_v", "trigger_level_v"):
                        assert current["first_hit"][key] == meta["smart_hit_auto_range"][key], (label, key)
            checks += 1
    if args.fixture_directory:
        folder = args.fixture_directory.resolve()
        folder.mkdir(parents=True, exist_ok=True)
        cfg = session(4)
        cfg.acquisition.trigger.enabled, cfg.acquisition.trigger.source = True, "ai0"
        cfg.acquisition.trigger.mode, cfg.acquisition.trigger.level = "Every Frame", .5
        cfg.acquisition.trigger.pretrigger_samples = -10
        cfg.acquisition.trigger.timeout_seconds = .5
        cfg.acquisition.modal.smart_hit_auto_range_enabled = True
        samples = np.zeros((4, 4608))
        for index, gain in enumerate((8., 2., 2., 8., 2.)):
            start = 128+768*index
            samples[0, start] = 1.
            samples[1, start+3] = gain
            samples[2, start+5] = 3.
            samples[3, start+8] = 4.
        np.savez_compressed(folder/"hammer-replay.npz", sample_rate=np.array(1024.),
                            **{f"time_ai{i}": row for i, row in enumerate(samples)})
        (folder/"hammer-session.json").write_text(json.dumps(asdict(cfg), ensure_ascii=False), encoding="utf-8")
    print(f"{checks} trigger/double-hit/modal-window/smart-hit reference cases passed (rtol=1e-6, atol=1e-10).")


if __name__ == "__main__":
    main()
