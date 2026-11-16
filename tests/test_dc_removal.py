"""Streaming correction and raw-record regression tests; no hardware access."""
import json

import numpy as np
import pytest
from scipy.signal import butter, sosfilt, sosfilt_zi

from python_vna.continuous_recording import ContinuousDatWriter
from python_vna.controller import VnaController
from python_vna.daq.base import BackendFrame, DaqBackendError
from python_vna.daq.dc_removal import DcBaselineMemory, DcRemoval, UsbStartupZeroPrefix
from python_vna.daq.replay import ReplayBackend, ReplayComplete, ReplaySource
from python_vna.models import SavedSession
from python_vna.storage import default_session_config, load_legacy_vna, save_legacy_vna


def session_for(rate=128, size=32):
    session = default_session_config()
    session.acquisition.sample_rate = rate
    session.acquisition.frame_size = size
    session.acquisition.excitation.enabled = False
    session.acquisition.trigger.enabled = False
    session.acquisition.modal.smart_hit_enabled = False
    for index, channel in enumerate(session.ai_channels):
        channel.enabled = index < 2
        channel.dc_removal_enabled = index == 0
        channel.dc_removal_cutoff_hz = .1
    return session


def write_raw(folder, session, data):
    writer = ContinuousDatWriter(
        folder, session, device_name=None, channel_names=["ai0", "ai1"],
        software_version="test", storage_format="binary", segment_seconds=.5)
    size = session.acquisition.frame_size
    for begin in range(0, data.shape[1], size):
        block = data[:, begin:begin + size]
        writer.write_frame(BackendFrame(session.acquisition.sample_rate, ["ai0", "ai1"], block,
                                       np.arange(block.shape[1]) / session.acquisition.sample_rate,
                                       begin // size))
    writer.close()


def test_filter_is_continuous_across_arbitrary_frames_and_preserves_dc_channel():
    s = session_for()
    t = np.arange(4096) / 128
    original = np.vstack((3 + .5 * np.sin(2 * np.pi * t), np.full(t.size, 4.0)))
    f = DcRemoval(s.ai_channels, 128)
    pieces = []
    begin = 0
    for count in [1, 13, 32, 7, 256, 2, 1500, 2285]:
        pieces.append(f.process(["ai0", "ai1"], original[:, begin:begin + count]))
        begin += count
    assert begin == 4096
    output = np.concatenate(pieces, axis=1)
    sos = butter(1, .1, btype="highpass", fs=128, output="sos")
    expected, _ = sosfilt(sos, original[0], zi=sosfilt_zi(sos) * original[0, 0])
    np.testing.assert_allclose(output[0], expected, rtol=0, atol=1e-13)
    np.testing.assert_array_equal(output[1], original[1])
    np.testing.assert_array_equal(original[1], np.full(t.size, 4))
    assert abs(output[0, -2048:].mean()) < .001
    assert np.std(output[0, -2048:]) == pytest.approx(.5 / np.sqrt(2) / np.sqrt(1.01), abs=.001)
    assert f.filters["ai0"]["state"].shape == (1, 2)


def test_constant_dc_is_removed_from_first_sample_and_disabled_mode_is_identity():
    s = session_for()
    f = DcRemoval(s.ai_channels, 128)
    data = np.full((2, 32), 2.5)
    for _ in range(5):
        corrected = f.process(["ai0", "ai1"], data)
        np.testing.assert_allclose(corrected[0], 0, atol=1e-10)
        np.testing.assert_array_equal(corrected[1], data[1])
    for c in s.ai_channels:
        c.dc_removal_enabled = False
    assert DcRemoval(s.ai_channels, 128).process(["ai0", "ai1"], data) is data


def test_baseline_memory_uses_valid_raw_blocks_and_has_bounded_history():
    memory = DcBaselineMemory()
    assert memory.begin({"ai0": ("device", "IEPE"), "ai1": ("device", "DC")}, 1000) == {}
    raw = np.vstack((np.full(2000, 3.0), np.full(2000, 4.0)))
    raw[0, 90] = 1000.0  # One impact affects one block, not the robust baseline.
    raw[0, 245] = np.nan
    saturated = np.zeros(raw.shape, dtype=bool)
    saturated[0, 499] = True
    begin = 0
    for end in (1, 99, 401, 999, 1301, 2000):
        memory.observe(["ai0", "ai1"], raw[:, begin:end], saturated[:, begin:end])
        if end == 999:
            assert memory.baselines == {}
        begin = end
    assert memory.baselines == {"ai0": 3.0, "ai1": 4.0}
    memory.observe(["ai0", "ai1"], np.full((2, 100_000), 2.0))
    assert memory.baselines == {"ai0": 2.0, "ai1": 2.0}
    assert all(len(w["means"]) == 20 and w["count"] == 0 for w in memory._windows.values())
    remembered = memory.begin({"ai0": ("device", "IEPE"), "ai1": ("device", "DC")}, 2000)
    assert remembered == {"ai0": 2.0, "ai1": 2.0}
    # Changing a physical mode invalidates that channel, but not its neighbour.
    assert memory.begin({"ai0": ("device", "DC"), "ai1": ("device", "DC")}, 2000) == {"ai1": 2.0}
    memory.clear()
    assert memory.begin({"ai1": ("device", "DC")}, 2000) == {}


def test_overload_and_invalid_blocks_cannot_establish_baseline():
    memory = DcBaselineMemory()
    memory.begin({"ai0": 1}, 1000)
    memory.observe(["ai0"], np.full((1, 2000), 10.0), np.ones((1, 2000), dtype=bool))
    assert not memory.baselines
    memory.observe(["ai0"], np.full((1, 2000), np.inf))
    assert not memory.baselines
    memory.observe(["ai0"], np.full((1, 999), 3.0))
    assert not memory.baselines
    memory.observe(["ai0"], np.full((1, 1), 3.0))
    assert memory.baselines == {"ai0": 3.0}


def test_startup_zero_prefix_does_not_advance_filter_and_preserves_later_real_zeros():
    s = session_for(rate=2560, size=4096)
    s.ai_channels[0].dc_removal_cutoff_hz = .7
    baseline = .0035856268368661404
    tail = baseline + .0002 * np.sin(2 * np.pi * 12 * np.arange(3970) / 2560 + .9)
    raw = np.vstack((np.r_[np.zeros(126), tail], np.r_[np.zeros(126), np.full(3970, .001)]))
    detector = UsbStartupZeroPrefix(["ai0", "ai1"])
    correction = DcRemoval(s.ai_channels, 2560, initial_baselines={"ai0": baseline})
    outputs = []
    for begin, end in ((0, 32), (32, 81), (81, 160), (160, 4096)):
        block = raw[:, begin:end]
        prefix = detector.observe(block)
        outputs.append(correction.process(["ai0", "ai1"], block, initial_zero_samples=prefix))
        if end <= 126:
            assert correction.filters["ai0"]["state"] is None
    output = np.concatenate(outputs, axis=1)
    np.testing.assert_array_equal(output[:, :126], raw[:, :126])
    expected = DcRemoval(s.ai_channels, 2560, initial_baselines={"ai0": baseline}).process(
        ["ai0", "ai1"], raw[:, 126:])
    np.testing.assert_allclose(output[:, 126:], expected, atol=1e-14)
    np.testing.assert_array_equal(output[1], raw[1])
    assert detector.description()["samples"] == 126 and detector.complete
    old = DcRemoval(s.ai_channels, 2560, initial_baselines={"ai0": baseline}).process(["ai0", "ai1"], raw)
    assert old[0, 0] * (9.80665 / 5) == pytest.approx(-.00702656, abs=1e-8)
    assert detector.observe(np.zeros((2, 16))) == 0
    # Actual zeros after valid samples must drive the ordinary high-pass response.
    later = correction.process(["ai0", "ai1"], np.zeros((2, 16)))
    assert later[0, 0] < -.002
    with pytest.raises(DaqBackendError, match="启动零段"):
        correction.process(["ai0", "ai1"], np.zeros((2, 16)), initial_zero_samples=16)


@pytest.mark.parametrize("storage_format", ["binary", "text"])
def test_startup_zero_prefix_raw_record_replays_subset_and_segment_offsets(tmp_path, storage_format):
    s = session_for()
    s.ai_channels[0].dc_removal_cutoff_hz = .7
    names = ["ai0", "ai1", "ai2", "ai3"]
    raw = np.full((4, 256), 3.0)
    raw[:, :40] = 0
    raw[:2, 40:45] = 0  # Other physical channels are already producing data.
    raw[:2, 64:69] = 0  # Genuine zeros at the beginning of the next file.
    detector = UsbStartupZeroPrefix(names)
    correction = DcRemoval(s.ai_channels, 128, initial_baselines={"ai0": 3.0})
    folder = tmp_path / "record"
    clock = [0.0]
    writer = ContinuousDatWriter(
        folder, s, device_name=None, channel_names=names[:2], software_version="test",
        storage_format=storage_format, segment_seconds=.5, compress_closed_segments=False,
        monotonic_fn=lambda: clock[0],
        daq_provenance=dict(dc_removed=False, dc_removal=correction.description(),
                            startup_zero_prefix=detector.description()))
    expected = []
    for begin in range(0, 256, 32):
        clock[0] = begin / 128
        block = raw[:, begin:begin + 32]
        prefix = detector.observe(block)
        expected.append(correction.process(names[:2], block[:2], initial_zero_samples=prefix))
        writer.write_frame(BackendFrame(
            128, names[:2], block[:2], np.arange(32) / 128, begin // 32,
            metadata={"startup_zero_prefix": detector.description()}))
    writer.close()
    manifest = json.loads((folder / "manifest.json").read_text())
    info = manifest["daq_provenance"]["startup_zero_prefix"]
    assert info["samples"] == 40 and info["complete"]
    paths = [folder, folder / manifest["segments"][0]["path"]]
    for path in paths:
        replay = ReplayBackend(path, realtime=False)
        replay.configure(s)
        replay.start()
        outputs = []
        try:
            while True:
                outputs.append(replay.read_frame().data)
        except ReplayComplete:
            pass
        finally:
            replay.close()
        actual = np.concatenate(outputs, axis=1)
        np.testing.assert_allclose(actual, np.concatenate(expected, axis=1)[:, :actual.shape[1]], atol=1e-12)
    np.testing.assert_array_equal(np.concatenate(list(ReplaySource(folder).blocks(17)), axis=1), raw[:2])
    later_path = folder / manifest["segments"][1]["path"]
    later = ReplayBackend(later_path, realtime=False)
    later.configure(s)
    later.start()
    try:
        assert later.source.record_start_sample == 64
        assert later.acquisition_provenance()["startup_zero_prefix"]["samples"] == 0
        assert later.read_frame().data[0, 0] < -2.9
    finally:
        later.close()
    if storage_format == "text":
        (folder / "manifest.json").unlink()
        # An isolated later DAT has an explicit source offset in its header.
        standalone = ReplayBackend(later_path, realtime=False)
        standalone.configure(s)
        standalone.start()
        try:
            assert standalone.read_frame().data[0, 0] < -2.9
        finally:
            standalone.close()
        incomplete = ReplayBackend(paths[1], realtime=False)
        incomplete.configure(s)
        assert "manifest.json" in incomplete.acquisition_provenance()["warning"]
        incomplete.close()


def test_replay_without_usb_startup_provenance_does_not_guess_zero_samples(tmp_path):
    s = session_for()
    folder = tmp_path / "ordinary"
    raw = np.full((2, 128), 3.0)
    raw[:, :16] = 0
    write_raw(folder, s, raw)
    replay = ReplayBackend(folder, realtime=False)
    replay.configure(s)
    replay.start()
    try:
        first = replay.read_frame()
        assert "startup_zero_prefix" not in first.metadata
        assert replay._dc_removal.filters["ai0"]["state"] is not None
    finally:
        replay.close()


def test_isolated_full_channel_dat_detects_startup_before_selecting_replay_channels(tmp_path):
    s = session_for()
    raw = np.full((2, 128), 3.0)
    raw[:, :20] = 0
    raw[0, 20:25] = 0
    detector = UsbStartupZeroPrefix(["ai0", "ai1"])
    correction = DcRemoval(s.ai_channels, 128, initial_baselines={"ai0": 3.0})
    folder = tmp_path / "standalone"
    writer = ContinuousDatWriter(
        folder, s, device_name=None, channel_names=["ai0", "ai1"], software_version="test",
        storage_format="text", compress_closed_segments=False,
        daq_provenance=dict(dc_removed=False, dc_removal=correction.description(),
                            startup_zero_prefix=detector.description()))
    for begin in range(0, 128, 32):
        writer.write_frame(BackendFrame(128, ["ai0", "ai1"], raw[:, begin:begin + 32],
                                       np.arange(32) / 128, begin // 32))
    writer.close()
    (folder / "manifest.json").unlink()
    s.ai_channels[1].enabled = False
    replay = ReplayBackend(folder / "segment_0001.dat", realtime=False)
    replay.configure(s)
    replay.start()
    try:
        frame = replay.read_frame()
        assert frame.metadata["startup_zero_prefix"]["samples"] == 20
        assert frame.metadata["startup_zero_prefix"]["complete"]
        np.testing.assert_array_equal(frame.data[0, :20], np.zeros(20))
        assert frame.data[0, 20] < -2.9
    finally:
        replay.close()


def test_cached_baseline_reduces_first_frame_low_frequency_transient_without_losing_samples():
    from scipy.signal import periodogram, sosfreqz

    s = session_for(rate=1000, size=512)
    s.ai_channels[0].dc_removal_cutoff_hz = .7
    time = np.arange(2000) / 1000
    raw = 3 + .02 * np.sin(2 * np.pi * 12 * time + 1.1)
    cold = DcRemoval(s.ai_channels, 1000).process(["ai0"], raw[None])[0]
    corrected = DcRemoval(s.ai_channels, 1000, initial_baselines={"ai0": 3.0})
    warm = np.concatenate([
        corrected.process(["ai0"], raw[None, i:i + 37])[0] for i in range(0, raw.size, 37)])
    assert warm.size == raw.size
    sos = butter(1, .7, btype="highpass", fs=1000, output="sos")
    _, response = sosfreqz(sos, worN=[12], fs=1000)
    steady = .02 * abs(response[0]) * np.sin(2 * np.pi * 12 * time + 1.1 + np.angle(response[0]))
    assert np.linalg.norm(warm[:512] - steady[:512]) < .1 * np.linalg.norm(cold[:512] - steady[:512])
    f, cold_psd = periodogram(cold[:512], fs=1000, window="hann", detrend=False)
    _, warm_psd = periodogram(warm[:512], fs=1000, window="hann", detrend=False)
    assert warm_psd[f < 2].sum() < .1 * cold_psd[f < 2].sum()
    naive = DcRemoval(s.ai_channels, 1000).process(["ai0"], (raw - 3)[None])[0]
    np.testing.assert_allclose(cold, naive, atol=1e-12)
    assert corrected.description()["channels"]["ai0"] == {
        "cutoff_hz": .7, "initialization": "cached_baseline_steady_state", "initial_baseline_v": 3.0}


@pytest.mark.parametrize("storage_format", ["binary", "text"])
def test_raw_record_replays_cached_initialization_exactly(tmp_path, storage_format):
    s = session_for()
    s.ai_channels[0].dc_removal_cutoff_hz = .7
    raw = np.vstack((3 + .02 * np.sin(2 * np.pi * 5 * np.arange(256) / 128 + .9),
                     np.full(256, 4.0)))
    correction = DcRemoval(s.ai_channels, 128, initial_baselines={"ai0": 3.0})
    provenance = dict(dc_removed=False, preview_dc_removed=True, stored_data="raw_voltage",
                      dc_removal=correction.description())
    folder = tmp_path / "record"
    writer = ContinuousDatWriter(
        folder, s, device_name=None, channel_names=["ai0", "ai1"], software_version="test",
        storage_format=storage_format, compress_closed_segments=False, daq_provenance=provenance)
    for begin in range(0, raw.shape[1], 32):
        writer.write_frame(BackendFrame(128, ["ai0", "ai1"], raw[:, begin:begin + 32],
                                       np.arange(32) / 128, begin // 32))
    writer.close()
    replay = ReplayBackend(folder, realtime=False)
    replay.configure(s)
    replay.start()
    outputs = []
    try:
        while True:
            frame = replay.read_frame()
            assert frame.metadata["dc_removal"]["channels"]["ai0"]["initial_baseline_v"] == 3.0
            outputs.append(frame.data)
    except ReplayComplete:
        pass
    finally:
        replay.close()
    np.testing.assert_allclose(np.concatenate(outputs, axis=1),
                               correction.process(["ai0", "ai1"], raw), atol=1e-12)
    np.testing.assert_allclose(np.concatenate(list(ReplaySource(folder).blocks(17)), axis=1), raw)


def test_explicitly_disabled_dc_removal_survives_vna_roundtrip(tmp_path):
    s = session_for()
    channel = s.ai_channels[0]
    channel.dc_removal_enabled = False
    channel.dc_removal_cutoff_hz = .7
    channel.dc_removal_configured = True
    path = tmp_path / "manual-off.vna"
    save_legacy_vna(SavedSession(config=s), path)
    restored = load_legacy_vna(path).config.ai_channels[0]
    assert restored.dc_removal_configured
    assert not restored.dc_removal_enabled


def test_old_json_dc_choices_are_explicit_but_new_defaults_remain_automatic(tmp_path):
    from python_vna.storage import load_saved_session_json, save_session_json

    path = tmp_path / "session.json"
    save_session_json(SavedSession(config=session_for()), path)
    assert not load_saved_session_json(path).config.ai_channels[0].dc_removal_configured
    payload = json.loads(path.read_text(encoding="utf-8"))
    for channel in payload["config"]["ai_channels"]:
        channel.pop("dc_removal_configured")
    path.write_text(json.dumps(payload), encoding="utf-8")
    assert load_saved_session_json(path).config.ai_channels[0].dc_removal_configured


def test_cached_initialization_keeps_first_trigger_and_first_average(tmp_path):
    s = session_for()
    s.acquisition.trigger.enabled = True
    s.acquisition.trigger.mode = "Every Frame"
    s.acquisition.trigger.source = "ai0"
    s.acquisition.trigger.level = .5
    s.acquisition.trigger.pretrigger_samples = 0
    s.acquisition.averaging.count = 2
    raw = np.full((2, 256), 3.0)
    raw[0, 1] = 4.0
    correction = DcRemoval(s.ai_channels, 128, initial_baselines={"ai0": 3.0})
    folder = tmp_path / "first_hit"
    writer = ContinuousDatWriter(
        folder, s, device_name=None, channel_names=["ai0", "ai1"], software_version="test",
        storage_format="binary", compress_closed_segments=False,
        daq_provenance=dict(dc_removed=False, dc_removal=correction.description()))
    for begin in range(0, 256, 32):
        writer.write_frame(BackendFrame(128, ["ai0", "ai1"], raw[:, begin:begin + 32],
                                       np.arange(32) / 128, begin // 32))
    writer.close()
    controller = VnaController(ReplayBackend(folder, realtime=False), s)
    controller.set_averaging_enabled(True)
    controller.configure()
    controller.start()
    try:
        result = controller.read_and_process()
        assert result.metadata["average_count"] == 1
        assert result.metadata["daq_provenance"]["trigger_sample_index"] == 1
        assert result.time_data["channels"]["ai0"].size == 32
        assert result.time_data["channels"]["ai0"][0] > .9
    finally:
        controller.close()


def test_startup_zero_prefix_cannot_false_trigger_or_lose_first_real_hit(tmp_path):
    s = session_for()
    s.acquisition.trigger.enabled = True
    s.acquisition.trigger.mode = "Every Frame"
    s.acquisition.trigger.source = "ai0"
    s.acquisition.trigger.level = .5
    s.acquisition.trigger.pretrigger_samples = 0
    raw = np.full((2, 256), 3.0)
    raw[:, :40] = 0
    raw[0, 41] = 4.0
    correction = DcRemoval(s.ai_channels, 128, initial_baselines={"ai0": 3.0})
    detector = UsbStartupZeroPrefix(["ai0", "ai1"])
    detector.observe(raw)
    folder = tmp_path / "trigger"
    writer = ContinuousDatWriter(
        folder, s, device_name=None, channel_names=["ai0", "ai1"], software_version="test",
        storage_format="binary", compress_closed_segments=False,
        daq_provenance=dict(dc_removed=False, dc_removal=correction.description(),
                            startup_zero_prefix=detector.description()))
    for begin in range(0, 256, 32):
        writer.write_frame(BackendFrame(128, ["ai0", "ai1"], raw[:, begin:begin + 32],
                                       np.arange(32) / 128, begin // 32))
    writer.close()
    controller = VnaController(ReplayBackend(folder, realtime=False), s)
    controller.set_averaging_enabled(True)
    controller.configure()
    controller.start()
    try:
        measurement = controller.read_and_process()
        assert measurement.metadata["average_count"] == 1
        assert measurement.metadata["daq_provenance"]["trigger_sample_index"] == 41
        assert measurement.time_data["channels"]["ai0"][0] > .9
    finally:
        controller.close()

@pytest.mark.parametrize("cutoff", [0, -1, float("nan"), float("inf"), 64, 65])
def test_invalid_cutoff_cannot_start(cutoff):
    s = session_for()
    s.ai_channels[0].dc_removal_cutoff_hz = cutoff
    with pytest.raises(DaqBackendError, match="截止频率"):
        DcRemoval(s.ai_channels, 128)


def test_raw_record_replay_reset_and_overlap_remain_consistent(tmp_path):
    s = session_for()
    t = np.arange(512) / 128
    data = np.vstack((3 + np.sin(t * 2 * np.pi), np.full(t.size, 4.0)))
    folder = tmp_path / "source"
    write_raw(folder, s, data)
    source = ReplaySource(folder)
    np.testing.assert_array_equal(np.concatenate(list(source.blocks(13)), axis=1), data)
    expected = DcRemoval(s.ai_channels, 128).process(["ai0", "ai1"], data)
    backend = ReplayBackend(folder, realtime=False)
    for _ in range(2):
        backend.configure(s)
        backend.start()
        outputs, raw = [], []
        try:
            while True:
                frame = backend.read_frame()
                assert frame.metadata["dc_removed"]
                outputs.append(frame.data)
                raw.append(frame.raw_data)
        except ReplayComplete:
            pass
        finally:
            backend.close()
        np.testing.assert_allclose(np.concatenate(outputs, axis=1), expected, atol=1e-13)
        np.testing.assert_array_equal(np.concatenate(raw, axis=1), data)
    s.acquisition.overlap_percent = 50
    controller = VnaController(ReplayBackend(folder, realtime=False), s)
    controller.configure()
    controller.start()
    try:
        for begin in (0, 16, 32, 48, 64):
            frame = controller._read_processing_frame()
            np.testing.assert_array_equal(frame.raw_data, data[:, begin:begin + 32])
            np.testing.assert_allclose(frame.data, expected[:, begin:begin + 32], atol=1e-13)
    finally:
        controller.close()


def test_quality_reports_raw_dc_and_rail_even_when_preview_is_centered():
    from python_vna.daq.quality import AcquisitionQuality

    s = session_for()
    frame = BackendFrame(128, ["ai0", "ai1"], np.full((2, 32), 10.0), np.arange(32) / 128, 0)
    DcRemoval(s.ai_channels, 128).apply_frame(frame)
    q = AcquisitionQuality(s.ai_channels)
    q.add(frame)
    report = q.report()["channels"]["ai0"]
    assert report["mean_v"] == 10
    assert report["rail_fraction"] == 1
    assert abs(report["processed_voltage"]["mean_v"]) < 1e-9
    assert abs(report["processed_voltage"]["last_frame_mean_v"]) < 1e-9
    np.testing.assert_allclose(frame.data[0], 0, atol=1e-9)


def test_selected_cutoff_changes_response_without_forcing_each_frame_mean_to_zero():
    s = session_for(rate=256, size=128)
    time = np.arange(256 * 60) / 256
    signal = 3.5 + .02 * np.sin(2 * np.pi * .2 * time)
    rms = []
    for cutoff in (.1, .7, 1.0):
        s.ai_channels[0].dc_removal_cutoff_hz = cutoff
        correction = DcRemoval(s.ai_channels[:1], 256)
        frames = [correction.process(["ai0"], signal[None, i:i + 128])[0]
                  for i in range(0, signal.size, 128)]
        values = np.concatenate(frames)
        assert correction.description()["channels"]["ai0"]["cutoff_hz"] == cutoff
        assert abs(values[-2560:].mean()) < 1e-7
        assert abs(frames[-1].mean()) > 1e-6
        rms.append(np.sqrt(np.mean(values[-2560:] ** 2)))
    assert rms[0] == pytest.approx(.02 / np.sqrt(2) * .2 / np.hypot(.2, .1), rel=.001)
    assert rms[1] == pytest.approx(.02 / np.sqrt(2) * .2 / np.hypot(.2, .7), rel=.001)
    assert rms[2] == pytest.approx(.02 / np.sqrt(2) * .2 / np.hypot(.2, 1), rel=.001)
    assert rms[0] > rms[2] * 4


def test_quality_keeps_raw_and_processed_statistics_separate_across_frames():
    from python_vna.daq.quality import AcquisitionQuality

    s = session_for()
    quality = AcquisitionQuality(s.ai_channels)
    for values in (np.array([.1, .2, -.1]), np.array([-.2, .3])):
        data = values[None, :]
        frame = BackendFrame(128, ["ai0"], data, np.arange(values.size) / 128, 0,
                             raw_data=data + 3)
        quality.add(frame)
    report = quality.report()["channels"]["ai0"]
    assert report["mean_v"] == pytest.approx(3.06)
    processed = report["processed_voltage"]
    assert processed["samples"] == 5
    assert processed["mean_v"] == pytest.approx(.06)
    assert processed["rms_v"] == pytest.approx(np.sqrt(.19 / 5))
    assert processed["last_frame_mean_v"] == pytest.approx(.05)


@pytest.mark.parametrize("enabled", [True, False])
def test_save_default_configuration_before_any_capture_keeps_dc_options(tmp_path, enabled):
    s = session_for()
    s.ai_channels[0].dc_removal_enabled = enabled
    s.ai_channels[0].dc_removal_cutoff_hz = .2
    path = tmp_path / "default.vna"
    save_legacy_vna(SavedSession(s), path)
    loaded = load_legacy_vna(path)
    assert loaded.config.ai_channels[0].dc_removal_enabled is enabled
    assert loaded.config.ai_channels[0].dc_removal_cutoff_hz == .2


def test_vna_configuration_and_processed_data_roundtrip_without_double_filter(tmp_path):
    s = session_for()
    data = np.vstack((3 + np.sin(np.arange(64)), np.full(64, 4.0)))
    write_raw(tmp_path / "record", s, data)
    ctrl = VnaController(ReplayBackend(tmp_path / "record", realtime=False), s)
    ctrl.configure()
    ctrl.start()
    try:
        measurement = ctrl.read_and_process()
    finally:
        ctrl.close()
    path = tmp_path / "processed.vna"
    save_legacy_vna(SavedSession(s, measurement), path)
    restored = load_legacy_vna(path)
    assert restored.config.ai_channels[0].dc_removal_enabled
    assert restored.config.ai_channels[0].dc_removal_cutoff_hz == .1
    assert restored.measurement.metadata["daq_provenance"]["dc_removed"]
    replay = ReplayBackend(path, realtime=False)
    replay.configure(restored.config)
    replay.start()
    try:
        frame = replay.read_frame()
        np.testing.assert_array_equal(frame.data[0], measurement.time_data["channels"]["ai0"])
        assert frame.raw_data is None
        assert frame.metadata["dc_removed"]
    finally:
        replay.close()
    # Recording an already processed source cannot pretend to recover raw DC.
    from python_vna.ui.main_window import ContinuousRecordingWorker

    output = tmp_path / "processed_record"
    controller = VnaController(ReplayBackend(path, realtime=False), restored.config)
    worker = ContinuousRecordingWorker(controller, None, output)
    errors = []
    worker.error.connect(errors.append)
    worker.run()
    assert not errors
    manifest = json.loads((output / "manifest.json").read_text())
    assert manifest["daq_provenance"]["dc_removed"]
    again = ReplayBackend(output, realtime=False)
    again.configure(restored.config)
    again.start()
    try:
        frame = again.read_frame()
        np.testing.assert_array_equal(frame.data[0], measurement.time_data["channels"]["ai0"])
        assert frame.raw_data is None
    finally:
        again.close()


def test_record_worker_keeps_raw_bytes_but_previews_corrected_voltage(tmp_path):
    from python_vna.ui.main_window import ContinuousRecordingWorker

    s = session_for()
    raw = np.full((2, 128), 3.0)
    source = tmp_path / "source"
    write_raw(source, s, raw)
    controller = VnaController(ReplayBackend(source, realtime=False), s)
    output = tmp_path / "output"
    worker = ContinuousRecordingWorker(controller, None, output, preview_interval_seconds=0,
                                       segment_seconds=.5)
    errors, previews = [], []
    worker.error.connect(errors.append)
    worker.preview_ready.connect(previews.append)
    worker.run()
    assert not errors
    manifest = json.loads((output / "manifest.json").read_text())
    assert manifest["completed"]
    provenance = manifest["daq_provenance"]
    assert not provenance["dc_removed"]
    assert provenance["preview_dc_removed"]
    assert provenance["dc_removal"]["channels"]["ai0"]["cutoff_hz"] == .1
    stored = np.concatenate(list(ReplaySource(output).blocks(17)), axis=1)
    np.testing.assert_array_equal(stored, raw)
    assert previews
    for preview in previews:
        np.testing.assert_allclose(preview.time_data["channels"]["ai0"], 0, atol=1e-10)
        np.testing.assert_array_equal(preview.time_data["channels"]["ai1"], np.full(32, 3.0))
        assert preview.metadata["daq_provenance"]["dc_removed"]


def test_record_header_uses_initialization_finalized_at_device_start(tmp_path, monkeypatch):
    from python_vna.ui.main_window import ContinuousRecordingWorker

    s = session_for()
    raw = np.full((2, 128), 3.0)
    source = tmp_path / "source"
    write_raw(source, s, raw)
    backend = ReplayBackend(source, realtime=False)
    start = backend.start

    def finalize_start():
        start()
        # Simulate final electrical-mode validation choosing a different state.
        backend._dc_removal.filters["ai0"].update(
            baseline=2.5, initialization="cached_baseline_steady_state")

    monkeypatch.setattr(backend, "start", finalize_start)
    output = tmp_path / "output"
    worker = ContinuousRecordingWorker(VnaController(backend, s), None, output)
    errors = []
    worker.error.connect(errors.append)
    worker.run()
    assert not errors
    manifest = json.loads((output / "manifest.json").read_text())
    setting = manifest["daq_provenance"]["dc_removal"]["channels"]["ai0"]
    assert setting["initial_baseline_v"] == 2.5
    assert setting["initialization"] == "cached_baseline_steady_state"
    replay = ReplayBackend(output, realtime=False)
    replay.configure(s)
    replay.start()
    try:
        assert replay.read_frame().data[0, 0] > .49
    finally:
        replay.close()
