"""Optional streaming software AC coupling; ADC volts remain the input unit."""
from __future__ import annotations

import math
from collections import deque

import numpy as np

from .base import DaqBackendError


USB_STARTUP_ZERO_POLICY = "usb2404_all_adc_zero_v1"


class UsbStartupZeroPrefix:
    """Identify only the leading exact-zero run across the complete ADC stream."""

    def __init__(self, channel_names):
        self.channel_names = list(channel_names)
        self.samples = 0
        self.complete = False

    def observe(self, values):
        if self.complete:
            return 0
        active = np.flatnonzero(np.any(values != 0, axis=0))
        count = int(active[0]) if active.size else values.shape[1]
        self.samples += count
        self.complete = bool(active.size)
        return count

    def description(self):
        return {"policy": USB_STARTUP_ZERO_POLICY, "channels": list(self.channel_names),
                "samples": self.samples, "complete": self.complete}


class DcBaselineMemory:
    """Bounded raw-voltage statistics; only completed blocks enter the cache."""

    def __init__(self):
        self.baselines = {}
        self._identities = {}
        self._windows = {}

    def clear(self):
        self.baselines.clear()
        self._identities.clear()
        self._windows.clear()

    def begin(self, identities, sample_rate):
        self._windows = {}
        block_size = max(1, round(float(sample_rate) * .1))
        window_blocks = max(1, round(2 * float(sample_rate) / block_size))
        for name, identity in identities.items():
            if self._identities.get(name) != identity:
                self.baselines.pop(name, None)
            self._identities[name] = identity
            self._windows[name] = {
                "size": block_size, "minimum": math.ceil(float(sample_rate) / block_size),
                "means": deque(maxlen=window_blocks), "count": 0, "sum": 0.0, "valid": True,
            }
        return {name: self.baselines[name] for name in identities if name in self.baselines}

    def observe(self, names, data, saturated=None):
        for row, name in enumerate(names):
            window = self._windows.get(name)
            if window is None:
                continue
            values = np.asarray(data[row], dtype=float)
            valid = np.isfinite(values)
            if saturated is not None:
                valid &= ~np.asarray(saturated[row], dtype=bool)
            position = 0
            # Complete a partial 100 ms block, then reduce complete blocks in numpy.
            if window["count"]:
                count = min(values.size, window["size"] - window["count"])
                window["valid"] &= bool(valid[:count].all())
                window["sum"] += float(np.sum(np.where(valid[:count], values[:count], 0.0)))
                window["count"] += count
                position = count
                if window["count"] == window["size"]:
                    window["means"].append(
                        window["sum"] / window["size"] if window["valid"] else None)
                    window.update(count=0, sum=0.0, valid=True)
            blocks = (values.size - position) // window["size"]
            if blocks:
                end = position + blocks * window["size"]
                chunks = values[position:end].reshape(blocks, window["size"])
                usable = valid[position:end].reshape(blocks, window["size"]).all(axis=1)
                means = np.mean(np.where(np.isfinite(chunks), chunks, 0.0), axis=1)
                tail = max(0, blocks - window["means"].maxlen)
                window["means"].extend(
                    float(means[index]) if usable[index] else None for index in range(tail, blocks))
                position = end
            if position < values.size:
                window.update(count=values.size - position,
                              sum=float(np.sum(np.where(valid[position:], values[position:], 0.0))),
                              valid=bool(valid[position:].all()))
            usable = [value for value in window["means"] if value is not None]
            if len(usable) >= window["minimum"]:
                self.baselines[name] = float(np.median(usable))


class DcRemoval:
    def __init__(self, channels, sample_rate, *, initial_baselines=None):
        self.rate = float(sample_rate)
        if not math.isfinite(self.rate) or self.rate <= 0:
            raise DaqBackendError("自动去直流要求有效采样率")
        self.filters = {}
        for channel in channels:
            if not channel.enabled or not channel.dc_removal_enabled:
                continue
            cutoff = float(channel.dc_removal_cutoff_hz)
            if not math.isfinite(cutoff) or not 0 < cutoff < self.rate / 2:
                raise DaqBackendError(
                    f"{channel.name} 自动去直流截止频率必须大于 0 且小于 {self.rate / 2:g} Hz")
            from scipy.signal import butter, sosfilt_zi

            sos = butter(1, cutoff, btype="highpass", fs=self.rate, output="sos")
            baseline = (initial_baselines or {}).get(channel.name)
            if baseline is not None and not math.isfinite(float(baseline)):
                raise DaqBackendError(f"{channel.name} 记忆基线电压无效")
            self.filters[channel.name] = {
                "cutoff_hz": cutoff, "sos": sos, "initial": sosfilt_zi(sos), "state": None,
                "baseline": None if baseline is None else float(baseline),
                "initialization": ("cached_baseline_steady_state" if baseline is not None
                                   else "first_sample_steady_state"),
            }

    @property
    def enabled(self):
        return bool(self.filters)

    def description(self):
        return {
            "method": "butterworth_highpass", "order": 1,
            "initialization": ("per_channel_steady_state" if any(
                entry["initialization"] == "cached_baseline_steady_state"
                for entry in self.filters.values()) else "first_sample_steady_state"),
            "channels": {name: {
                "cutoff_hz": entry["cutoff_hz"], "initialization": entry["initialization"],
                **({"initial_baseline_v": entry["baseline"]} if entry["baseline"] is not None else {}),
            }
                         for name, entry in self.filters.items()},
        }

    def process(self, names, data, *, initial_zero_samples=0):
        values = np.asarray(data)
        if not self.enabled:
            return values
        if values.ndim != 2 or values.shape[0] != len(names):
            raise DaqBackendError("自动去直流的通道或数据形状无效")
        if (isinstance(initial_zero_samples, bool) or not isinstance(initial_zero_samples, int)
                or not 0 <= initial_zero_samples <= values.shape[1]):
            raise DaqBackendError("启动零段长度无效")
        if not np.all(np.isfinite(values)):
            raise DaqBackendError("自动去直流收到非有限电压数据")
        if initial_zero_samples and (
                np.any(values[:, :initial_zero_samples] != 0)
                or any(entry["state"] is not None for entry in self.filters.values())):
            raise DaqBackendError("启动零段不能包含非零电压或出现在有效采样之后")
        from scipy.signal import sosfilt

        result = values.astype(np.float64, copy=True)
        if values.shape[1] == initial_zero_samples:
            return result
        for row, name in enumerate(names):
            entry = self.filters.get(name)
            if entry is None:
                continue
            state = entry["state"]
            if state is None:
                if entry["baseline"] is None:
                    entry["baseline"] = float(result[row, initial_zero_samples])
                state = entry["initial"] * entry["baseline"]
            result[row, initial_zero_samples:], entry["state"] = sosfilt(
                entry["sos"], result[row, initial_zero_samples:], zi=state)
        return result

    def apply_frame(self, frame, *, initial_zero_samples=0):
        if self.enabled:
            frame.raw_data = frame.data
            frame.data = self.process(
                frame.channel_names, frame.data, initial_zero_samples=initial_zero_samples)
            if "dc_removal" in frame.metadata:
                frame.metadata["dc_removal"] = self.description()
        return frame
